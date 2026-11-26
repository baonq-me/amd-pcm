//! Zen 4/5 Unified Memory Controller backend (`amd_umc_*` PMUs, Linux 6.7+).
//! Each amd_umc_<n> PMU is treated as one memory channel; CAS read/write commands are 64 B.
//! NOTE: written against the upstream perf JSON (umc_cas_cmd.rd/wr); not validated on hardware yet.
use super::{label_for, BackendOptions, Channel, ChannelReading, CounterBackend};
use crate::events::*;
use crate::pmu::{cpu_package, list_pmus, PerfCounter, Pmu};
use crate::topology::Topology;
use anyhow::{bail, Result};
use std::collections::BTreeMap;

pub struct UmcBackend {
    chans: Vec<Channel>,
    counters: Vec<(PerfCounter, Option<PerfCounter>)>,
    split: bool,
}

impl UmcBackend {
    pub fn new(topo: &Topology, opts: &BackendOptions) -> Result<Self> {
        let names = list_pmus("amd_umc_");
        if names.is_empty() {
            bail!("no amd_umc_* PMUs (needs Linux 6.7+ and a Zen 4/5 CPU)");
        }
        let split = !opts.total_only;
        let mut per_socket: BTreeMap<usize, usize> = BTreeMap::new();
        let mut chans = Vec::new();
        let mut counters = Vec::new();
        for n in names {
            let pmu = Pmu::load(&n)?;
            let Some(&cpu) = pmu.cpumask.first() else {
                continue;
            };
            let socket = cpu_package(cpu);
            let idx = per_socket.entry(socket).or_insert(0);
            let umc = *idx;
            *idx += 1;
            if !opts.all_channels {
                if let Some(pop) = topo.edac_channels.get(&socket) {
                    if !pop.contains(&umc) {
                        continue;
                    }
                }
            }
            let has_mask = pmu.formats.contains_key("rdwrmask");
            let rd_cfg = if has_mask && split {
                pmu.config(&[("event", UMC_EVENT_CAS), ("rdwrmask", UMC_RDWR_READ)])?
            } else {
                pmu.config(&[("event", UMC_EVENT_CAS)])?
            };
            let r = PerfCounter::open(pmu.type_id, rd_cfg, cpu)?;
            let w = if has_mask && split {
                Some(PerfCounter::open(
                    pmu.type_id,
                    pmu.config(&[("event", UMC_EVENT_CAS), ("rdwrmask", UMC_RDWR_WRITE)])?,
                    cpu,
                )?)
            } else {
                None
            };
            chans.push(Channel {
                socket,
                umc,
                label: label_for(topo, opts, socket, umc),
            });
            counters.push((r, w));
        }
        if chans.is_empty() {
            bail!("no usable UMC channels");
        }
        let split = counters.iter().all(|c| c.1.is_some());
        for (r, w) in &counters {
            r.enable()?;
            if let Some(w) = w {
                w.enable()?;
            }
        }
        Ok(Self {
            chans,
            counters,
            split,
        })
    }
}

impl CounterBackend for UmcBackend {
    fn name(&self) -> String {
        "amd_umc via perf_event".into()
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
            .map(|(r, w)| {
                Ok(ChannelReading {
                    read: r.read()?,
                    write: match w {
                        Some(w) => Some(w.read()?),
                        None => None,
                    },
                })
            })
            .collect()
    }
}
