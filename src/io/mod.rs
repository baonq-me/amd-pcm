//! CPU↔device PCIe bandwidth (GPUs, accelerators, NICs).
//!
//! Three layers, fused per device and interval:
//!   A. CPU side — AMD IOMMU PMU (`amd_iommu_N`, `mem_trans_total` filtered by requester ID):
//!      DMA requests per device. Vendor neutral, but has no direction.
//!   B. Device side — NVML (NVIDIA), amdgpu `pcie_bw`, netdev / RDMA byte counters: direction.
//!   C. Fabric — reserved (DF IO-master events, not yet decoded).
//!
//! Direction convention: **h2d** = CPU→device = the device *reads* host memory (GPU upload,
//! NIC transmit); **d2h** = device→CPU = the device *writes* host memory (GPU download,
//! NIC receive).
pub mod amdgpu;
pub mod iommu;
pub mod netdev;
pub mod nvml;

use crate::pcie::{self, DevKind, PcieDevice};
use crate::pmu::Reading;
use crate::sampler::delta_bytes;
use anyhow::Result;
use serde::Serialize;
use std::time::Instant;

/// Bytes moved per IOMMU translation, measured on Zen 3 with RTX 4090 / A3000:
/// 128 B per device read request, 64 B per device write.
pub const DEFAULT_BYTES_PER_READ: f64 = 128.0;
pub const DEFAULT_BYTES_PER_WRITE: f64 = 64.0;
/// NVML TX bytes per H2D payload byte caused by read requests/completions overhead,
/// measured 0.09–0.14 on RTX 4090 / A3000 (Gen4 x16).
pub const NVML_TX_READ_OVERHEAD: f64 = 0.11;
/// A direction carrying less than this share of NVML traffic is treated as idle (it is
/// within the read-request overhead noise).
pub const NVML_MINOR_SNAP: f64 = 0.06;
/// NVML throughput is a sampled 20 ms window; allow more slack before flagging.
pub const DISAGREE_REL_NVML: f64 = 0.35;
/// Disagreement flag: relative and absolute thresholds.
pub const DISAGREE_REL: f64 = 0.15;
pub const DISAGREE_ABS_BPS: f64 = 50e6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DevSource {
    Nvml,
    Amdgpu,
    Netdev,
    Rdma,
}

impl DevSource {
    pub fn letter(&self) -> char {
        match self {
            DevSource::Nvml => 'N',
            DevSource::Amdgpu => 'A',
            DevSource::Netdev | DevSource::Rdma => 'D',
        }
    }
}

#[derive(Debug, Clone)]
pub struct IoOptions {
    pub iommu: bool,
    pub nvml: bool,
    pub netdev: bool,
    pub amdgpu: bool,
    pub gpus: bool,
    pub nics: bool,
    /// only these BDFs (short "41:00.0" or full); empty = all
    pub devices: Vec<String>,
    pub include_bmc: bool,
    pub bytes_per_read: f64,
    pub bytes_per_write: f64,
    pub nvml_mode: nvml::NvmlMode,
}

impl Default for IoOptions {
    fn default() -> Self {
        Self {
            iommu: true,
            nvml: true,
            netdev: true,
            amdgpu: true,
            gpus: true,
            nics: true,
            devices: vec![],
            include_bmc: false,
            bytes_per_read: DEFAULT_BYTES_PER_READ,
            bytes_per_write: DEFAULT_BYTES_PER_WRITE,
            nvml_mode: nvml::NvmlMode::Auto,
        }
    }
}

/// One IOMMU unit / root complex being counted unfiltered.
#[derive(Debug, Clone, Serialize)]
pub struct IommuUnit {
    pub iommu: usize,
    pub root: String,
}

/// Static description (cheap to clone, no fds).
#[derive(Debug, Clone, Serialize)]
pub struct IoInventory {
    pub devices: Vec<PcieDevice>,
    /// per device: does it have an IOMMU counter
    pub iommu_counted: Vec<bool>,
    /// per device: device-side source
    pub dev_source: Vec<Option<DevSource>>,
    pub units: Vec<IommuUnit>,
    pub sources: Vec<String>,
    pub bytes_per_read: f64,
    pub bytes_per_write: f64,
    pub warnings: Vec<String>,
}

impl IoInventory {
    pub fn source_letters(&self, i: usize) -> String {
        let mut s = String::new();
        if self.iommu_counted[i] {
            s.push('I');
        }
        if let Some(d) = self.dev_source[i] {
            if !s.is_empty() {
                s.push('+');
            }
            s.push(d.letter());
        }
        if s.is_empty() {
            s.push('-');
        }
        s
    }
}

/// One raw sample (cumulative values).
#[derive(Debug, Clone)]
pub struct IoTick {
    pub at: Instant,
    pub wall: f64,
    pub iommu_dev: Vec<Option<Reading>>,
    pub iommu_unit: Vec<Reading>,
    /// cumulative device-side bytes (h2d, d2h) as reported by the source
    pub dev: Vec<Option<(f64, f64)>>,
}

pub struct IoMonitor {
    pub inv: IoInventory,
    iommu: Option<iommu::IommuCounters>,
    nvml: Option<nvml::NvmlSource>,
    amdgpu: Option<amdgpu::AmdgpuSource>,
    netdev: netdev::NetdevSource,
    /// last IOMMU count per device, to gate expensive device-side polling
    last_req: std::sync::Mutex<Vec<Option<u64>>>,
}

/// A device counts as active (worth polling NVML for) above this many requests per sample.
const ACTIVE_REQUESTS: u64 = 100_000;

fn wanted(d: &PcieDevice, o: &IoOptions) -> bool {
    let kind_ok = match d.kind {
        DevKind::Gpu | DevKind::Accel => o.gpus,
        DevKind::Nic => o.nics,
    };
    let dev_ok = o.devices.is_empty()
        || o.devices
            .iter()
            .any(|b| d.bdf == *b || d.short_bdf() == *b || d.bdf.ends_with(b.as_str()));
    kind_ok && dev_ok
}

impl IoMonitor {
    pub fn new(o: &IoOptions) -> Result<Self> {
        let all = pcie::discover_with(
            std::path::Path::new("/sys"),
            &pcie::PciIds::load(),
            &pcie::Options {
                include_bmc: o.include_bmc,
            },
        );
        let mut devices: Vec<PcieDevice> = all.into_iter().filter(|d| wanted(d, o)).collect();
        let mut warnings = Vec::new();
        let mut sources = Vec::new();

        let nvml = if o.nvml && devices.iter().any(|d| d.vendor == 0x10de) {
            match nvml::NvmlSource::open(&mut devices, o.nvml_mode) {
                Ok(n) => {
                    sources.push("NVML".into());
                    if n.mode.starts_with("throughput samples (") {
                        warnings.push(format!(
                            "NVML PCIe {}: direction split is approximate",
                            n.mode
                        ));
                    }
                    Some(n)
                }
                Err(e) => {
                    warnings.push(format!("NVML unavailable: {e:#}"));
                    None
                }
            }
        } else {
            None
        };
        let amdgpu = if o.amdgpu {
            amdgpu::AmdgpuSource::open(&devices)
        } else {
            None
        };
        if amdgpu.is_some() {
            sources.push("amdgpu".into());
        }
        let netdev = netdev::NetdevSource::open(&devices, o.netdev);
        if netdev.active() {
            sources.push("netdev".into());
        }
        let (iommu, units) = if o.iommu {
            match iommu::IommuCounters::open(&devices, &mut warnings) {
                Some((c, u)) => {
                    sources.insert(0, "IOMMU".into());
                    (Some(c), u)
                }
                None => (None, vec![]),
            }
        } else {
            (None, vec![])
        };
        let iommu_counted = (0..devices.len())
            .map(|i| iommu.as_ref().map(|c| c.has(i)).unwrap_or(false))
            .collect();
        let dev_source = (0..devices.len())
            .map(|i| {
                nvml.as_ref()
                    .and_then(|n| n.has(i).then_some(DevSource::Nvml))
                    .or_else(|| {
                        amdgpu
                            .as_ref()
                            .and_then(|a| a.has(i).then_some(DevSource::Amdgpu))
                    })
                    .or_else(|| netdev.source(i))
            })
            .collect();
        if devices.is_empty() {
            warnings.push("no GPU, accelerator or network PCIe functions found".into());
        }
        let n_dev = devices.len();
        Ok(Self {
            inv: IoInventory {
                devices,
                iommu_counted,
                dev_source,
                units,
                sources,
                bytes_per_read: o.bytes_per_read,
                bytes_per_write: o.bytes_per_write,
                warnings,
            },
            last_req: std::sync::Mutex::new(vec![None; n_dev]),
            iommu,
            nvml,
            amdgpu,
            netdev,
        })
    }

    pub fn read(&self) -> Result<IoTick> {
        let at = Instant::now();
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let n = self.inv.devices.len();
        let (iommu_dev, iommu_unit) = match &self.iommu {
            Some(c) => c.read()?,
            None => (vec![None; n], vec![]),
        };
        if let (Some(nv), Ok(mut last)) = (&self.nvml, self.last_req.lock()) {
            for (i, r) in iommu_dev.iter().enumerate() {
                if let Some(r) = r {
                    if let Some(prev) = last[i] {
                        nv.set_active(i, r.value.wrapping_sub(prev) >= ACTIVE_REQUESTS);
                    }
                    last[i] = Some(r.value);
                }
            }
        }
        let mut dev = vec![None; n];
        if let Some(nv) = &self.nvml {
            nv.fill(&mut dev);
        }
        if let Some(a) = &self.amdgpu {
            a.fill(&mut dev);
        }
        self.netdev.fill(&mut dev);
        Ok(IoTick {
            at,
            wall,
            iommu_dev,
            iommu_unit,
            dev,
        })
    }

    pub fn calc(&self) -> IoCalc {
        IoCalc {
            inv: self.inv.clone(),
        }
    }
}

// ---------------------------------------------------------------- fusion

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FuseOut {
    pub h2d: Option<f64>,
    pub d2h: Option<f64>,
    pub total: f64,
    /// bytes/s range when only IOMMU requests are known
    pub range: Option<(f64, f64)>,
    pub disagree: bool,
}

/// NVML (rx, tx) → overhead-corrected (h2d, d2h) estimate.
pub fn nvml_estimate(rx: f64, tx: f64) -> (f64, f64) {
    let mut h = rx.max(0.0);
    let mut d = (tx - NVML_TX_READ_OVERHEAD * rx).max(0.0);
    if d < NVML_MINOR_SNAP * h {
        d = 0.0;
    }
    if h < NVML_MINOR_SNAP * d {
        h = 0.0;
    }
    (h, d)
}

/// Combine IOMMU requests/s (`req`) with device-side raw bytes/s (`dev` = (h2d, d2h) as
/// reported by `src`). All values are per second.
///
/// NVML: its throughput samples are noisy in absolute terms (0.9–1.5× under contention) but
/// rx and tx are sampled together, so only the H2D *share* s is taken from NVML and the
/// IOMMU request count fixes the volume: T·s/br + T·(1−s)/bw = C.
pub fn fuse(
    req: Option<f64>,
    dev: Option<(f64, f64)>,
    src: Option<DevSource>,
    br: f64,
    bw: f64,
) -> FuseOut {
    let differs = |a: f64, b: f64, rel: f64| {
        let d = (a - b).abs();
        d > DISAGREE_ABS_BPS && d > rel * a.max(b)
    };
    match (req, dev, src) {
        (Some(c), Some((rx, tx)), Some(DevSource::Nvml)) => {
            let (hn, dn) = nvml_estimate(rx, tx);
            if hn + dn <= 0.0 {
                // NVML saw nothing: direction unknown; flag if the IOMMU saw real traffic
                return FuseOut {
                    h2d: None,
                    d2h: None,
                    total: c * (br + bw) / 2.0,
                    range: Some((c * bw, c * br)),
                    disagree: c * bw > DISAGREE_ABS_BPS,
                };
            }
            let s = hn / (hn + dn);
            let t = c / (s / br + (1.0 - s) / bw);
            FuseOut {
                h2d: Some(t * s),
                d2h: Some(t * (1.0 - s)),
                total: t,
                range: None,
                disagree: differs(t, hn + dn, DISAGREE_REL_NVML),
            }
        }
        // NIC / amdgpu: device counters give payload per direction; IOMMU is a cross-check.
        (Some(c), Some((h, d)), Some(_)) => {
            let hi = br * c;
            let disagree = (h + d) > hi * (1.0 + DISAGREE_REL) + DISAGREE_ABS_BPS
                || (bw * c) > 4.0 * (h + d) + 2.0 * DISAGREE_ABS_BPS;
            FuseOut {
                h2d: Some(h),
                d2h: Some(d),
                total: h + d,
                range: None,
                disagree,
            }
        }
        (None, Some((rx, tx)), Some(DevSource::Nvml)) => {
            let (h, d) = nvml_estimate(rx, tx);
            FuseOut {
                h2d: Some(h),
                d2h: Some(d),
                total: h + d,
                range: None,
                disagree: false,
            }
        }
        (None, Some((h, d)), _) => FuseOut {
            h2d: Some(h),
            d2h: Some(d),
            total: h + d,
            range: None,
            disagree: false,
        },
        (Some(c), _, _) => FuseOut {
            h2d: None,
            d2h: None,
            total: c * (br + bw) / 2.0,
            range: Some((c * bw, c * br)),
            disagree: false,
        },
        (None, None, _) => FuseOut {
            h2d: None,
            d2h: None,
            total: 0.0,
            range: None,
            disagree: false,
        },
    }
}

// ---------------------------------------------------------------- snapshot

#[derive(Debug, Clone, Serialize)]
pub struct IoDeviceRate {
    pub bdf: String,
    pub kind: DevKind,
    pub name: String,
    pub root: String,
    pub iommu: Option<usize>,
    pub numa: Option<i32>,
    pub link: String,
    pub capacity_mbs: Option<f64>,
    /// CPU→device MB/s (None = direction unknown)
    pub h2d_mbs: Option<f64>,
    /// device→CPU MB/s
    pub d2h_mbs: Option<f64>,
    pub total_mbs: f64,
    pub total_range_mbs: Option<(f64, f64)>,
    pub util_pct: Option<f64>,
    pub iommu_requests_per_s: Option<f64>,
    pub device_h2d_raw_mbs: Option<f64>,
    pub device_d2h_raw_mbs: Option<f64>,
    pub sources: String,
    pub disagree: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct IoRootRate {
    pub root: String,
    pub iommu: Option<usize>,
    pub h2d_mbs: f64,
    pub d2h_mbs: f64,
    pub total_mbs: f64,
    /// all translated DMA requests on this IOMMU (incl. unlisted devices, e.g. NVMe)
    pub iommu_requests_per_s: Option<f64>,
    /// requests from devices not in the table
    pub other_requests_per_s: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct IoTotals {
    pub h2d_mbs: f64,
    pub d2h_mbs: f64,
    pub total_mbs: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct IoSnapshot {
    pub timestamp: f64,
    pub interval_s: f64,
    pub sources: Vec<String>,
    pub devices: Vec<IoDeviceRate>,
    pub roots: Vec<IoRootRate>,
    pub gpu: IoTotals,
    pub nic: IoTotals,
}

#[derive(Debug, Clone)]
pub struct IoCalc {
    pub inv: IoInventory,
}

fn count_rate(a: &Option<Reading>, b: &Option<Reading>, dt: f64) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(delta_bytes(a, b, 1.0).0 / dt),
        _ => None,
    }
}

impl IoCalc {
    pub fn compute(&self, a: &IoTick, b: &IoTick) -> IoSnapshot {
        let dt = b.at.duration_since(a.at).as_secs_f64().max(1e-9);
        let inv = &self.inv;
        let (br, bw) = (inv.bytes_per_read, inv.bytes_per_write);
        let mut devices = Vec::with_capacity(inv.devices.len());
        for (i, d) in inv.devices.iter().enumerate() {
            let req = count_rate(&a.iommu_dev[i], &b.iommu_dev[i], dt);
            let dev = match (a.dev[i], b.dev[i]) {
                (Some((h0, d0)), Some((h1, d1))) => {
                    Some((((h1 - h0) / dt).max(0.0), ((d1 - d0) / dt).max(0.0)))
                }
                _ => None,
            };
            let f = fuse(req, dev, inv.dev_source[i], br, bw);
            let cap = d.capacity_bps();
            let busiest = f.h2d.unwrap_or(0.0).max(f.d2h.unwrap_or(0.0));
            let busiest = if f.h2d.is_none() { f.total } else { busiest };
            devices.push(IoDeviceRate {
                bdf: d.bdf.clone(),
                kind: d.kind,
                name: d.display(),
                root: d.root.clone(),
                iommu: d.iommu,
                numa: d.numa,
                link: d.capacity_label(),
                capacity_mbs: cap.map(|c| c / 1e6),
                h2d_mbs: f.h2d.map(|v| v / 1e6),
                d2h_mbs: f.d2h.map(|v| v / 1e6),
                total_mbs: f.total / 1e6,
                total_range_mbs: f.range.map(|(l, h)| (l / 1e6, h / 1e6)),
                util_pct: cap.map(|c| (busiest / c * 100.0).min(999.0)),
                iommu_requests_per_s: req,
                device_h2d_raw_mbs: dev.map(|x| x.0 / 1e6),
                device_d2h_raw_mbs: dev.map(|x| x.1 / 1e6),
                sources: inv.source_letters(i),
                disagree: f.disagree,
            });
        }
        // root complexes: every root that has a device or a counted IOMMU unit
        let mut roots: Vec<IoRootRate> = Vec::new();
        let mut root_names: Vec<String> = inv.devices.iter().map(|d| d.root.clone()).collect();
        root_names.extend(inv.units.iter().map(|u| u.root.clone()));
        root_names.sort();
        root_names.dedup();
        for r in root_names {
            let mine: Vec<(usize, &IoDeviceRate)> = devices
                .iter()
                .enumerate()
                .filter(|(_, d)| d.root == r)
                .collect();
            let unit_idx = inv.units.iter().position(|u| u.root == r);
            let unit_req = unit_idx.and_then(|k| {
                count_rate(
                    &a.iommu_unit.get(k).copied(),
                    &b.iommu_unit.get(k).copied(),
                    dt,
                )
            });
            let listed: f64 = mine
                .iter()
                .filter_map(|(_, d)| d.iommu_requests_per_s)
                .fold(0.0, |x, y| x + y);
            roots.push(IoRootRate {
                iommu: unit_idx
                    .map(|k| inv.units[k].iommu)
                    .or_else(|| mine.first().and_then(|(_, d)| d.iommu)),
                h2d_mbs: mine
                    .iter()
                    .filter_map(|(_, d)| d.h2d_mbs)
                    .fold(0.0, |x, y| x + y),
                d2h_mbs: mine
                    .iter()
                    .filter_map(|(_, d)| d.d2h_mbs)
                    .fold(0.0, |x, y| x + y),
                total_mbs: mine
                    .iter()
                    .map(|(_, d)| d.total_mbs)
                    .fold(0.0, |x, y| x + y),
                iommu_requests_per_s: unit_req,
                other_requests_per_s: unit_req.map(|u| (u - listed).max(0.0)),
                root: r,
            });
        }
        let totals = |want: &dyn Fn(DevKind) -> bool| {
            let mut t = IoTotals::default();
            for d in devices.iter().filter(|d| want(d.kind)) {
                t.h2d_mbs += d.h2d_mbs.unwrap_or(0.0);
                t.d2h_mbs += d.d2h_mbs.unwrap_or(0.0);
                t.total_mbs += d.total_mbs;
            }
            t
        };
        IoSnapshot {
            timestamp: b.wall,
            interval_s: dt,
            sources: inv.sources.clone(),
            gpu: totals(&|k| k != DevKind::Nic),
            nic: totals(&|k| k == DevKind::Nic),
            devices,
            roots,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const BR: f64 = 128.0;
    const BW: f64 = 64.0;

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol * b.abs().max(1.0)
    }

    #[test]
    fn nvml_pure_h2d() {
        // measured: bench 23.16 GB/s up; IOMMU 184.0M req/s; NVML rx 21.82 tx 2.96
        let f = fuse(
            Some(184.0e6),
            Some((21.82e9, 2.96e9)),
            Some(DevSource::Nvml),
            BR,
            BW,
        );
        assert!(close(f.h2d.unwrap(), 23.55e9, 0.01), "{f:?}");
        assert_eq!(f.d2h, Some(0.0));
        assert!(!f.disagree);
    }

    #[test]
    fn nvml_pure_d2h() {
        // measured: bench 24.01 GB/s down; 375.8M req/s; NVML rx 0 tx 22.43
        let f = fuse(
            Some(375.8e6),
            Some((0.0, 22.43e9)),
            Some(DevSource::Nvml),
            BR,
            BW,
        );
        assert!(close(f.d2h.unwrap(), 24.05e9, 0.01), "{f:?}");
        assert_eq!(f.h2d, Some(0.0));
    }

    #[test]
    fn nvml_bidirectional() {
        // measured: bench 11.94 / 11.94; 280.7M req/s; NVML rx 11.45 tx 12.34
        let f = fuse(
            Some(280.7e6),
            Some((11.45e9, 12.34e9)),
            Some(DevSource::Nvml),
            BR,
            BW,
        );
        assert!(close(f.h2d.unwrap(), 11.94e9, 0.05), "{f:?}");
        assert!(close(f.d2h.unwrap(), 11.94e9, 0.05), "{f:?}");
    }

    #[test]
    fn nvml_noisy_volume_does_not_matter() {
        // 5-GPU contention: NVML rx 6.78 GB/s for a 4.62 GB/s upload; IOMMU 38.9M req/s
        let f = fuse(
            Some(38.9e6),
            Some((6.78e9, 0.66e9)),
            Some(DevSource::Nvml),
            BR,
            BW,
        );
        assert!(close(f.h2d.unwrap(), 4.98e9, 0.01), "{f:?}");
        assert_eq!(f.d2h, Some(0.0));
    }

    #[test]
    fn iommu_traffic_invisible_to_device_is_flagged() {
        let f = fuse(
            Some(412.6e6 / BR),
            Some((0.0, 0.0)),
            Some(DevSource::Nvml),
            BR,
            BW,
        );
        assert!(f.disagree);
        assert_eq!(f.h2d, None);
    }

    #[test]
    fn iommu_only_gives_range() {
        let f = fuse(Some(1e6), None, None, BR, BW);
        assert_eq!(f.h2d, None);
        assert_eq!(f.range, Some((64e6, 128e6)));
        assert_eq!(f.total, 96e6);
    }

    #[test]
    fn nic_uses_device_bytes() {
        // 941 MB/s rx, 118 MB/s tx, plausible request count
        let f = fuse(
            Some(20e6),
            Some((118e6, 941e6)),
            Some(DevSource::Netdev),
            BR,
            BW,
        );
        assert_eq!(f.h2d, Some(118e6));
        assert_eq!(f.d2h, Some(941e6));
        assert!(!f.disagree);
        // device claims far more than the IOMMU could have moved
        let f = fuse(
            Some(1e6),
            Some((118e6, 941e6)),
            Some(DevSource::Netdev),
            BR,
            BW,
        );
        assert!(f.disagree);
    }

    #[test]
    fn nothing_is_zero() {
        let f = fuse(None, None, None, BR, BW);
        assert_eq!(f.total, 0.0);
        assert!(f.total.is_sign_positive());
    }
}
