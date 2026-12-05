//! Collects every counter the sensor server exposes and turns two raw ticks into metrics.
//! Sources (each optional — missing PMUs are skipped with a warning):
//!   * DRAM per channel  — memory backend (amd_df / amd_umc / msr)
//!   * package energy    — `power` PMU (RAPL energy-pkg), per socket
//!   * core energy       — `power_core` PMU (RAPL energy-core), per physical core
//!   * cycles/instr      — core PMU (PERF_TYPE_HARDWARE), per logical CPU
//!   * L3 access/miss    — `amd_l3` PMU, per CCX (L3 complex)
//!   * PCIe per device   — IOMMU PMU + NVML/netdev (CPU↔GPU, CPU↔NIC), see `io`
use crate::backend::{self, BackendOptions, Channel, ChannelReading, CounterBackend};
use crate::pmu::{cpu_package, PerfCounter, Pmu, Reading};
use crate::sampler::{delta_bytes, Sampler};
use crate::topology::Topology;
use anyhow::Result;
use serde::Serialize;
use std::fs;
use std::time::Instant;

const PERF_TYPE_HARDWARE: u32 = 0;
const HW_CPU_CYCLES: u64 = 0;
const HW_INSTRUCTIONS: u64 = 1;
const L3_EVENT_LOOKUP: u64 = 0x04;
const L3_UMASK_ALL: u64 = 0xff;
const L3_UMASK_MISS: u64 = 0x01;

#[derive(Debug, Clone, Serialize)]
pub struct CpuId {
    pub cpu: usize,
    pub core: usize,
    pub socket: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct CcxId {
    pub ccx: usize,
    pub socket: usize,
    pub cpu: usize,
}

/// Static description of what is being measured.
#[derive(Debug, Clone, Serialize)]
pub struct Inventory {
    pub cpu_model: String,
    pub generation: String,
    pub memory_backend: String,
    pub memory: String,
    pub sockets: Vec<usize>,
    pub channels: Vec<Channel>,
    pub cpus: Vec<CpuId>,
    pub energy_pkg_sockets: Vec<usize>,
    pub energy_cores: Vec<CpuId>,
    pub ccx: Vec<CcxId>,
    pub channel_peak_mbs: Option<f64>,
    pub warnings: Vec<String>,
    /// PCIe devices monitored for CPU↔GPU / CPU↔NIC bandwidth
    pub io: Option<crate::io::IoInventory>,
}

/// One raw sample of every counter (cumulative values).
#[derive(Debug, Clone)]
pub struct RawTick {
    pub at: Instant,
    pub wall: f64,
    pub mem: Vec<ChannelReading>,
    pub cores: Vec<(Reading, Reading)>, // (cycles, instructions)
    pub pkg: Vec<Reading>,
    pub core_energy: Vec<Reading>,
    pub l3: Vec<(Reading, Reading)>, // (accesses, misses)
    pub io: Option<crate::io::IoTick>,
}

pub struct Collector {
    pub inv: Inventory,
    mem: Option<Box<dyn CounterBackend>>,
    mem_split: bool,
    bytes_per_count: f64,
    cores: Vec<(PerfCounter, PerfCounter)>,
    pkg: Vec<PerfCounter>,
    pkg_scale: f64,
    core_energy: Vec<PerfCounter>,
    core_scale: f64,
    l3: Vec<(PerfCounter, PerfCounter)>,
    io: Option<crate::io::IoMonitor>,
}

fn read_scale(pmu: &str, ev: &str) -> f64 {
    fs::read_to_string(format!(
        "/sys/bus/event_source/devices/{pmu}/events/{ev}.scale"
    ))
    .ok()
    .and_then(|s| s.trim().parse().ok())
    .unwrap_or(2.3283064365386963e-10)
}

fn read_event_cfg(pmu: &Pmu, ev: &str) -> Option<u64> {
    let txt = fs::read_to_string(format!(
        "/sys/bus/event_source/devices/{}/events/{ev}",
        pmu.name
    ))
    .ok()?;
    let mut fields = Vec::new();
    for kv in txt.trim().split(',') {
        let (k, v) = kv.split_once('=')?;
        let v = u64::from_str_radix(
            v.trim_start_matches("0x"),
            if v.starts_with("0x") { 16 } else { 10 },
        )
        .ok()?;
        fields.push((k.to_string(), v));
    }
    let refs: Vec<(&str, u64)> = fields.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    pmu.config(&refs).ok()
}

fn sysfs_usize(path: String) -> Option<usize> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn online_cpus() -> Vec<usize> {
    fs::read_to_string("/sys/devices/system/cpu/online")
        .map(|s| crate::pmu::parse_cpulist(&s))
        .unwrap_or_default()
}

fn enable_all<'a>(it: impl IntoIterator<Item = &'a PerfCounter>) -> Result<()> {
    for c in it {
        c.enable()?;
    }
    Ok(())
}

impl Collector {
    pub fn new(topo: &Topology, mem_opts: &BackendOptions) -> Result<Self> {
        Self::with_io(topo, mem_opts, None)
    }

    /// Like `new`, plus PCIe per-device bandwidth when `io` is given.
    pub fn with_io(
        topo: &Topology,
        mem_opts: &BackendOptions,
        io: Option<&crate::io::IoOptions>,
    ) -> Result<Self> {
        let mut warnings = Vec::new();
        // --- memory
        let mem = match backend::create(topo, mem_opts) {
            Ok(b) => Some(b),
            Err(e) => {
                warnings.push(format!("memory bandwidth disabled: {e:#}"));
                None
            }
        };
        let (channels, mem_split, bytes_per_count, mem_name) = match &mem {
            Some(b) => (
                b.channels().to_vec(),
                b.split_rw(),
                b.bytes_per_count(),
                b.name(),
            ),
            None => (vec![], false, 64.0, "none".into()),
        };
        // --- per-CPU cycles / instructions
        let mut cpus = Vec::new();
        let mut cores = Vec::new();
        for cpu in online_cpus() {
            let pair = PerfCounter::open(PERF_TYPE_HARDWARE, HW_CPU_CYCLES, cpu).and_then(|c| {
                Ok((
                    c,
                    PerfCounter::open(PERF_TYPE_HARDWARE, HW_INSTRUCTIONS, cpu)?,
                ))
            });
            match pair {
                Ok(p) => {
                    cpus.push(CpuId {
                        cpu,
                        core: sysfs_usize(format!(
                            "/sys/devices/system/cpu/cpu{cpu}/topology/core_id"
                        ))
                        .unwrap_or(cpu),
                        socket: cpu_package(cpu),
                    });
                    cores.push(p);
                }
                Err(e) => {
                    warnings.push(format!("core counters disabled: {e:#}"));
                    cpus.clear();
                    cores.clear();
                    break;
                }
            }
        }
        // --- package energy
        let mut pkg = Vec::new();
        let mut energy_pkg_sockets = Vec::new();
        if let Ok(p) = Pmu::load("power") {
            if let Some(cfg) = read_event_cfg(&p, "energy-pkg") {
                for &cpu in &p.cpumask {
                    match PerfCounter::open(p.type_id, cfg, cpu) {
                        Ok(c) => {
                            pkg.push(c);
                            energy_pkg_sockets.push(cpu_package(cpu));
                        }
                        Err(e) => warnings.push(format!("package energy disabled: {e:#}")),
                    }
                }
            }
        } else {
            warnings.push("no `power` PMU: package energy unavailable".into());
        }
        // --- per-core energy
        let mut core_energy = Vec::new();
        let mut energy_cores = Vec::new();
        if let Ok(p) = Pmu::load("power_core") {
            if let Some(cfg) = read_event_cfg(&p, "energy-core") {
                for &cpu in &p.cpumask {
                    match PerfCounter::open(p.type_id, cfg, cpu) {
                        Ok(c) => {
                            core_energy.push(c);
                            energy_cores.push(CpuId {
                                cpu,
                                core: sysfs_usize(format!(
                                    "/sys/devices/system/cpu/cpu{cpu}/topology/core_id"
                                ))
                                .unwrap_or(cpu),
                                socket: cpu_package(cpu),
                            });
                        }
                        Err(e) => {
                            warnings.push(format!("core energy disabled: {e:#}"));
                            core_energy.clear();
                            energy_cores.clear();
                            break;
                        }
                    }
                }
            }
        }
        // --- L3 per CCX
        let mut l3 = Vec::new();
        let mut ccx = Vec::new();
        if let Ok(p) = Pmu::load("amd_l3") {
            for &cpu in &p.cpumask {
                let r = p
                    .config(&[("event", L3_EVENT_LOOKUP), ("umask", L3_UMASK_ALL)])
                    .and_then(|a| PerfCounter::open(p.type_id, a, cpu))
                    .and_then(|a| {
                        let m = PerfCounter::open(
                            p.type_id,
                            p.config(&[("event", L3_EVENT_LOOKUP), ("umask", L3_UMASK_MISS)])?,
                            cpu,
                        )?;
                        Ok((a, m))
                    });
                match r {
                    Ok(pair) => {
                        l3.push(pair);
                        ccx.push(CcxId {
                            ccx: sysfs_usize(format!(
                                "/sys/devices/system/cpu/cpu{cpu}/cache/index3/id"
                            ))
                            .unwrap_or(ccx.len()),
                            socket: cpu_package(cpu),
                            cpu,
                        });
                    }
                    Err(e) => {
                        warnings.push(format!("L3 counters disabled: {e:#}"));
                        l3.clear();
                        ccx.clear();
                        break;
                    }
                }
            }
        }
        let io = io.and_then(|o| match crate::io::IoMonitor::new(o) {
            Ok(m) => {
                warnings.extend(m.inv.warnings.iter().map(|w| format!("io: {w}")));
                Some(m)
            }
            Err(e) => {
                warnings.push(format!("PCIe bandwidth disabled: {e:#}"));
                None
            }
        });
        enable_all(cores.iter().flat_map(|(a, b)| [a, b]))?;
        enable_all(pkg.iter())?;
        enable_all(core_energy.iter())?;
        enable_all(l3.iter().flat_map(|(a, b)| [a, b]))?;
        let inv = Inventory {
            cpu_model: topo.cpu.brand.clone(),
            generation: topo.cpu.gen.label().into(),
            memory_backend: mem_name,
            memory: match (topo.mem_type(), topo.mts()) {
                (Some(t), Some(m)) => format!("{t}-{m}"),
                _ => "unknown".into(),
            },
            sockets: topo.sockets.clone(),
            channels,
            cpus,
            energy_pkg_sockets,
            energy_cores,
            ccx,
            channel_peak_mbs: topo.channel_peak_mbs(),
            warnings,
            io: io.as_ref().map(|m| m.inv.clone()),
        };
        Ok(Self {
            inv,
            mem,
            mem_split,
            bytes_per_count,
            cores,
            pkg,
            pkg_scale: read_scale("power", "energy-pkg"),
            core_energy,
            core_scale: read_scale("power_core", "energy-core"),
            l3,
            io,
        })
    }

    pub fn read(&mut self) -> Result<RawTick> {
        let at = Instant::now();
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let mem = match self.mem.as_mut() {
            Some(m) => m.read()?,
            None => vec![],
        };
        let cores = self
            .cores
            .iter()
            .map(|(c, i)| Ok((c.read()?, i.read()?)))
            .collect::<Result<_>>()?;
        let pkg = self.pkg.iter().map(|c| c.read()).collect::<Result<_>>()?;
        let core_energy = self
            .core_energy
            .iter()
            .map(|c| c.read())
            .collect::<Result<_>>()?;
        let l3 = self
            .l3
            .iter()
            .map(|(a, m)| Ok((a.read()?, m.read()?)))
            .collect::<Result<_>>()?;
        let io = match self.io.as_mut() {
            Some(m) => Some(m.read()?),
            None => None,
        };
        Ok(RawTick {
            at,
            wall,
            mem,
            cores,
            pkg,
            core_energy,
            l3,
            io,
        })
    }

    pub fn calc(&self) -> Calc {
        Calc {
            inv: self.inv.clone(),
            mem_split: self.mem_split,
            bytes_per_count: self.bytes_per_count,
            pkg_scale: self.pkg_scale,
            core_scale: self.core_scale,
            io: self.io.as_ref().map(|m| m.calc()),
        }
    }
}

// ---------------------------------------------------------------- metrics

#[derive(Debug, Clone, Serialize)]
pub struct CoreMetrics {
    pub cpu: usize,
    pub core: usize,
    pub socket: usize,
    pub instructions_per_s: f64,
    pub cycles_per_s: f64,
    pub ipc: f64,
    /// unhalted cycles per wall second, in GHz (= active frequency x utilisation)
    pub effective_ghz: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoreEnergyMetrics {
    pub cpu: usize,
    pub core: usize,
    pub socket: usize,
    pub watts: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CcxMetrics {
    pub ccx: usize,
    pub socket: usize,
    pub l3_accesses_per_s: f64,
    pub l3_misses_per_s: f64,
    pub l3_hit_ratio: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SocketMetrics {
    /// None for the system-wide aggregate
    pub socket: Option<usize>,
    pub package_watts: Option<f64>,
    pub cores_watts: Option<f64>,
    pub dram_read_mbs: Option<f64>,
    pub dram_write_mbs: Option<f64>,
    pub dram_total_mbs: f64,
    pub instructions_per_s: f64,
    pub cycles_per_s: f64,
    pub ipc: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Metrics {
    pub timestamp: f64,
    pub interval_s: f64,
    pub system: SocketMetrics,
    pub sockets: Vec<SocketMetrics>,
    pub memory: Option<crate::sampler::Snapshot>,
    pub cores: Vec<CoreMetrics>,
    pub core_energy: Vec<CoreEnergyMetrics>,
    pub ccx: Vec<CcxMetrics>,
    pub io: Option<crate::io::IoSnapshot>,
}

/// Everything needed to turn two RawTicks into Metrics (cheap to clone; no fds).
#[derive(Debug, Clone)]
pub struct Calc {
    pub inv: Inventory,
    pub mem_split: bool,
    pub bytes_per_count: f64,
    pub pkg_scale: f64,
    pub core_scale: f64,
    pub io: Option<crate::io::IoCalc>,
}

fn rate(a: &Reading, b: &Reading, dt: f64) -> f64 {
    delta_bytes(a, b, 1.0).0 / dt
}

impl Calc {
    pub fn compute(&self, a: &RawTick, b: &RawTick) -> Metrics {
        let dt = b.at.duration_since(a.at).as_secs_f64().max(1e-9);
        let memory = (!a.mem.is_empty()).then(|| {
            let s = Sampler::new(
                self.inv.channels.clone(),
                self.mem_split,
                self.bytes_per_count,
                self.inv.channel_peak_mbs,
            );
            let mut snap = s.compute(dt, &a.mem, &b.mem);
            snap.timestamp = b.wall;
            snap
        });
        let cores: Vec<CoreMetrics> = self
            .inv
            .cpus
            .iter()
            .zip(a.cores.iter().zip(&b.cores))
            .map(|(id, ((c0, i0), (c1, i1)))| {
                let cyc = rate(c0, c1, dt);
                let ins = rate(i0, i1, dt);
                CoreMetrics {
                    cpu: id.cpu,
                    core: id.core,
                    socket: id.socket,
                    instructions_per_s: ins,
                    cycles_per_s: cyc,
                    ipc: if cyc > 0.0 { ins / cyc } else { 0.0 },
                    effective_ghz: cyc / 1e9,
                }
            })
            .collect();
        let core_energy: Vec<CoreEnergyMetrics> = self
            .inv
            .energy_cores
            .iter()
            .zip(a.core_energy.iter().zip(&b.core_energy))
            .map(|(id, (e0, e1))| CoreEnergyMetrics {
                cpu: id.cpu,
                core: id.core,
                socket: id.socket,
                watts: rate(e0, e1, dt) * self.core_scale,
            })
            .collect();
        let ccx: Vec<CcxMetrics> = self
            .inv
            .ccx
            .iter()
            .zip(a.l3.iter().zip(&b.l3))
            .map(|(id, ((a0, m0), (a1, m1)))| {
                let acc = rate(a0, a1, dt);
                let miss = rate(m0, m1, dt);
                CcxMetrics {
                    ccx: id.ccx,
                    socket: id.socket,
                    l3_accesses_per_s: acc,
                    l3_misses_per_s: miss,
                    l3_hit_ratio: (acc > 0.0).then(|| (1.0 - miss / acc).clamp(0.0, 1.0)),
                }
            })
            .collect();
        let mut sockets = Vec::new();
        for &s in &self.inv.sockets {
            let pkg_w: Vec<f64> = self
                .inv
                .energy_pkg_sockets
                .iter()
                .zip(a.pkg.iter().zip(&b.pkg))
                .filter(|(sock, _)| **sock == s)
                .map(|(_, (e0, e1))| rate(e0, e1, dt) * self.pkg_scale)
                .collect();
            let cw: Vec<f64> = core_energy
                .iter()
                .filter(|c| c.socket == s)
                .map(|c| c.watts)
                .collect();
            let mem_s = memory
                .as_ref()
                .and_then(|m| m.sockets.iter().find(|x| x.socket == s));
            let ins: f64 = cores
                .iter()
                .filter(|c| c.socket == s)
                .map(|c| c.instructions_per_s)
                .fold(0.0, |a, b| a + b);
            let cyc: f64 = cores
                .iter()
                .filter(|c| c.socket == s)
                .map(|c| c.cycles_per_s)
                .fold(0.0, |a, b| a + b);
            sockets.push(SocketMetrics {
                socket: Some(s),
                package_watts: (!pkg_w.is_empty()).then(|| pkg_w.iter().sum()),
                cores_watts: (!cw.is_empty()).then(|| cw.iter().sum()),
                dram_read_mbs: mem_s.and_then(|m| m.read_mbs),
                dram_write_mbs: mem_s.and_then(|m| m.write_mbs),
                dram_total_mbs: mem_s.map(|m| m.total_mbs).unwrap_or(0.0),
                instructions_per_s: ins,
                cycles_per_s: cyc,
                ipc: if cyc > 0.0 { ins / cyc } else { 0.0 },
            });
        }
        let sum_opt = |f: fn(&SocketMetrics) -> Option<f64>| -> Option<f64> {
            sockets.iter().map(f).sum::<Option<f64>>()
        };
        let ins: f64 = sockets
            .iter()
            .map(|s| s.instructions_per_s)
            .fold(0.0, |a, b| a + b);
        let cyc: f64 = sockets
            .iter()
            .map(|s| s.cycles_per_s)
            .fold(0.0, |a, b| a + b);
        let system = SocketMetrics {
            socket: None,
            package_watts: sum_opt(|s| s.package_watts),
            cores_watts: sum_opt(|s| s.cores_watts),
            dram_read_mbs: sum_opt(|s| s.dram_read_mbs),
            dram_write_mbs: sum_opt(|s| s.dram_write_mbs),
            dram_total_mbs: sockets
                .iter()
                .map(|s| s.dram_total_mbs)
                .fold(0.0, |a, b| a + b),
            instructions_per_s: ins,
            cycles_per_s: cyc,
            ipc: if cyc > 0.0 { ins / cyc } else { 0.0 },
        };
        let io = match (&self.io, &a.io, &b.io) {
            (Some(c), Some(x), Some(y)) => Some(c.compute(x, y)),
            _ => None,
        };
        Metrics {
            timestamp: b.wall,
            interval_s: dt,
            system,
            sockets,
            memory,
            cores,
            core_energy,
            ccx,
            io,
        }
    }
}
