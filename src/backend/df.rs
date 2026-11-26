//! Zen 2/3 Data Fabric backend over perf_event_open (`amd_df` PMU).
use super::{label_for, BackendOptions, Channel, ChannelReading, CounterBackend};
use crate::events::*;
use crate::pmu::{cpu_package, PerfCounter, Pmu};
use crate::topology::Topology;
use anyhow::{bail, Result};
use std::time::Duration;

struct ChanCounters {
    read: PerfCounter,
    write: Option<PerfCounter>,
}

pub struct DfBackend {
    chans: Vec<Channel>,
    counters: Vec<ChanCounters>,
    split: bool,
    note: String,
}

impl DfBackend {
    pub fn new(topo: &Topology, opts: &BackendOptions) -> Result<Self> {
        let pmu = Pmu::load("amd_df")?;
        if pmu.cpumask.is_empty() {
            bail!("amd_df PMU has an empty cpumask");
        }
        let split = !opts.total_only && df_rw_split_supported(topo.cpu.gen);
        let mut chans = Vec::new();
        let mut counters = Vec::new();
        let mut note = String::new();
        // One representative CPU per socket (DF is per-socket on Zen 2/3).
        let mut reps: Vec<(usize, usize)> =
            pmu.cpumask.iter().map(|&c| (cpu_package(c), c)).collect();
        reps.sort();
        reps.dedup_by_key(|r| r.0);
        for (socket, cpu) in reps {
            let list: Vec<usize> = if opts.all_channels {
                (0..DF_MAX_CHANNELS).collect()
            } else if let Some(v) = topo.edac_channels.get(&socket) {
                v.iter().copied().filter(|&c| c < DF_MAX_CHANNELS).collect()
            } else {
                note = "channels detected by traffic probe (EDAC unavailable)".into();
                probe_active(&pmu, cpu)?
            };
            for umc in list {
                let ev = df_channel_event(umc);
                let (read, write) = if split {
                    let r = PerfCounter::open(
                        pmu.type_id,
                        pmu.config(&[("event", ev), ("umask", DF_UMASK_READ)])?,
                        cpu,
                    )?;
                    let w = PerfCounter::open(
                        pmu.type_id,
                        pmu.config(&[("event", ev), ("umask", DF_UMASK_WRITE)])?,
                        cpu,
                    )?;
                    (r, Some(w))
                } else {
                    (
                        PerfCounter::open(
                            pmu.type_id,
                            pmu.config(&[("event", ev), ("umask", DF_UMASK_TOTAL)])?,
                            cpu,
                        )?,
                        None,
                    )
                };
                chans.push(Channel {
                    socket,
                    umc,
                    label: label_for(topo, opts, socket, umc),
                });
                counters.push(ChanCounters { read, write });
            }
        }
        if chans.is_empty() {
            bail!("no memory channels found");
        }
        for c in &counters {
            c.read.enable()?;
            if let Some(w) = &c.write {
                w.enable()?;
            }
        }
        Ok(Self {
            chans,
            counters,
            split,
            note,
        })
    }
}

/// Count all 8 channels briefly; channels with zero traffic are treated as empty.
fn probe_active(pmu: &Pmu, cpu: usize) -> Result<Vec<usize>> {
    let ctrs: Vec<PerfCounter> = (0..DF_MAX_CHANNELS)
        .map(|c| {
            PerfCounter::open(
                pmu.type_id,
                pmu.config(&[("event", df_channel_event(c)), ("umask", DF_UMASK_TOTAL)])?,
                cpu,
            )
        })
        .collect::<Result<_>>()?;
    for c in &ctrs {
        c.enable()?;
    }
    std::thread::sleep(Duration::from_millis(200));
    let mut v = Vec::new();
    for (i, c) in ctrs.iter().enumerate() {
        if c.read()?.value > 0 {
            v.push(i);
        }
    }
    Ok(v)
}

impl CounterBackend for DfBackend {
    fn name(&self) -> String {
        let mut s = format!(
            "amd_df via perf_event{}",
            if self.split { "" } else { ", combined R+W" }
        );
        if !self.note.is_empty() {
            s.push_str(&format!(" ({})", self.note));
        }
        s
    }
    fn channels(&self) -> &[Channel] {
        &self.chans
    }
    fn split_rw(&self) -> bool {
        self.split
    }
    fn read(&mut self) -> Result<Vec<ChannelReading>> {
        self.counters
            .iter()
            .map(|c| {
                Ok(ChannelReading {
                    read: c.read.read()?,
                    write: match &c.write {
                        Some(w) => Some(w.read()?),
                        None => None,
                    },
                })
            })
            .collect()
    }
}
