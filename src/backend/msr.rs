//! Raw-MSR fallback for Zen 2/3 Data Fabric counters (no amd_uncore needed; root + `msr` module).
//! DF_PERF_CTL[i] = 0xC0010240 + 2i, DF_PERF_CTR[i] = 0xC0010241 + 2i, 4 counters, 48-bit.
//! More events than counters are time-multiplexed in userspace by a background thread,
//! reporting enabled/running times exactly like perf so the sampler scales the same way.
use super::{label_for, BackendOptions, Channel, ChannelReading, CounterBackend};
use crate::events::*;
use crate::pmu::{cpu_package, FieldFormat, Reading};
use crate::topology::Topology;
use anyhow::{bail, Context, Result};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const DF_CTL_BASE: u32 = 0xC001_0240;
const DF_NUM_COUNTERS: usize = 4;
const CTR_MASK: u64 = (1 << 48) - 1;
const ENABLE: u64 = 1 << 22;
const SLICE: Duration = Duration::from_millis(4);

pub fn df_ctl_value(event: u64, umask: u64) -> u64 {
    // Same bit layout as the amd_df sysfs format on Zen 2/3.
    let ev = FieldFormat {
        word: "config".into(),
        ranges: vec![(0, 7), (32, 35), (59, 60)],
    };
    let um = FieldFormat {
        word: "config".into(),
        ranges: vec![(8, 15)],
    };
    ev.encode(event).unwrap_or(0) | um.encode(umask).unwrap_or(0) | ENABLE
}

struct SocketMsr {
    file: File,
    events: Vec<u64>, // CTL values
    acc: Arc<Mutex<Vec<Reading>>>,
}

pub struct MsrBackend {
    chans: Vec<Channel>,
    split: bool,
    // per channel: (socket slot, read event idx, write event idx)
    map: Vec<(usize, usize, Option<usize>)>,
    accs: Vec<Arc<Mutex<Vec<Reading>>>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

fn rdmsr(f: &File, reg: u32) -> Result<u64> {
    let mut b = [0u8; 8];
    f.read_exact_at(&mut b, reg as u64)
        .with_context(|| format!("rdmsr {reg:#x}"))?;
    Ok(u64::from_le_bytes(b))
}
fn wrmsr(f: &File, reg: u32, v: u64) -> Result<()> {
    f.write_all_at(&v.to_le_bytes(), reg as u64)
        .with_context(|| format!("wrmsr {reg:#x}"))
}

impl MsrBackend {
    pub fn new(topo: &Topology, opts: &BackendOptions) -> Result<Self> {
        let split = !opts.total_only && df_rw_split_supported(topo.cpu.gen);
        // first online CPU of each socket
        let mut reps: Vec<(usize, usize)> = Vec::new();
        for s in &topo.sockets {
            let cpu = (0..4096).find(|&c| {
                std::path::Path::new(&format!("/dev/cpu/{c}/msr")).exists() && cpu_package(c) == *s
            });
            if let Some(c) = cpu {
                reps.push((*s, c));
            }
        }
        if reps.is_empty() {
            bail!("/dev/cpu/*/msr not found — run `sudo modprobe msr` and run as root");
        }
        let mut sockets = Vec::new();
        let mut chans = Vec::new();
        let mut map = Vec::new();
        for (slot, (socket, cpu)) in reps.iter().enumerate() {
            let file = File::options()
                .read(true)
                .write(true)
                .open(format!("/dev/cpu/{cpu}/msr"))
                .context("open msr device (root required)")?;
            let list: Vec<usize> = if opts.all_channels {
                (0..DF_MAX_CHANNELS).collect()
            } else {
                topo.edac_channels
                    .get(socket)
                    .cloned()
                    .unwrap_or_else(|| (0..DF_MAX_CHANNELS).collect())
            };
            let mut events = Vec::new();
            for umc in list {
                let ev = df_channel_event(umc);
                if split {
                    events.push(df_ctl_value(ev, DF_UMASK_READ));
                    events.push(df_ctl_value(ev, DF_UMASK_WRITE));
                    map.push((slot, events.len() - 2, Some(events.len() - 1)));
                } else {
                    events.push(df_ctl_value(ev, DF_UMASK_TOTAL));
                    map.push((slot, events.len() - 1, None));
                }
                chans.push(Channel {
                    socket: *socket,
                    umc,
                    label: label_for(topo, opts, *socket, umc),
                });
            }
            let acc = Arc::new(Mutex::new(vec![Reading::default(); events.len()]));
            sockets.push(SocketMsr { file, events, acc });
        }
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        let mut accs = Vec::new();
        for s in sockets {
            accs.push(s.acc.clone());
            let stop = stop.clone();
            threads.push(std::thread::spawn(move || rotate(s, stop)));
        }
        Ok(Self {
            chans,
            split,
            map,
            accs,
            stop,
            threads,
        })
    }
}

/// Program groups of up to 4 events round-robin; accumulate counts and enabled/running ns.
fn rotate(s: SocketMsr, stop: Arc<AtomicBool>) {
    let groups: Vec<Vec<usize>> = (0..s.events.len())
        .collect::<Vec<_>>()
        .chunks(DF_NUM_COUNTERS)
        .map(|c| c.to_vec())
        .collect();
    let saved: Vec<u64> = (0..DF_NUM_COUNTERS)
        .map(|i| rdmsr(&s.file, DF_CTL_BASE + 2 * i as u32).unwrap_or(0))
        .collect();
    let mut g = 0;
    while !stop.load(Ordering::Relaxed) {
        let grp = &groups[g];
        for (i, &e) in grp.iter().enumerate() {
            let ctl = DF_CTL_BASE + 2 * i as u32;
            let _ = wrmsr(&s.file, ctl, 0);
            let _ = wrmsr(&s.file, ctl + 1, 0);
            let _ = wrmsr(&s.file, ctl, s.events[e]);
        }
        let t0 = Instant::now();
        std::thread::sleep(SLICE);
        let vals: Vec<u64> = grp
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let ctl = DF_CTL_BASE + 2 * i as u32;
                let _ = wrmsr(&s.file, ctl, 0);
                rdmsr(&s.file, ctl + 1).unwrap_or(0) & CTR_MASK
            })
            .collect();
        let dt = t0.elapsed().as_nanos() as u64;
        if let Ok(mut acc) = s.acc.lock() {
            for r in acc.iter_mut() {
                r.enabled += dt;
            }
            for (k, &e) in grp.iter().enumerate() {
                acc[e].value = acc[e].value.wrapping_add(vals[k]);
                acc[e].running += dt;
            }
        }
        g = (g + 1) % groups.len();
    }
    for (i, v) in saved.iter().enumerate() {
        let _ = wrmsr(&s.file, DF_CTL_BASE + 2 * i as u32, *v);
    }
}

impl CounterBackend for MsrBackend {
    fn name(&self) -> String {
        format!(
            "DF via /dev/cpu/*/msr (userspace mux){}",
            if self.split { "" } else { ", combined R+W" }
        )
    }
    fn channels(&self) -> &[Channel] {
        &self.chans
    }
    fn split_rw(&self) -> bool {
        self.split
    }
    fn read(&mut self) -> Result<Vec<ChannelReading>> {
        let snaps: Vec<Vec<Reading>> = self
            .accs
            .iter()
            .map(|a| a.lock().unwrap().clone())
            .collect();
        Ok(self
            .map
            .iter()
            .map(|&(slot, r, w)| ChannelReading {
                read: snaps[slot][r],
                write: w.map(|w| snaps[slot][w]),
            })
            .collect())
    }
}

impl Drop for MsrBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ctl_encoding() {
        assert_eq!(
            df_ctl_value(0x147, 0x20),
            0x47 | (1 << 32) | (0x20 << 8) | ENABLE
        );
        assert_eq!(df_ctl_value(0x07, 0x38), 0x07 | 0x3800 | ENABLE);
    }
}
