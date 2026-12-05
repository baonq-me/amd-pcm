//! Layer A: AMD IOMMU performance counters (`perf/amd_iommu`, one PMU per IOMMU unit).
//!
//! Per device: `mem_trans_total` (or `mem_pass_untrans` for identity/passthrough domains)
//! filtered with `devid=<requester id>,devid_mask=0xffff`. Per unit: one unfiltered
//! `mem_trans_total` for the root-complex total. Each unit has 8 counters (2 banks × 4);
//! beyond that perf rotates events and `time_running/time_enabled` scales the counts.
//!
//! Kernel quirk: `perf_iommu_read()` *adds* the whole 48-bit hardware count to the event on
//! every read ("the counter always starts with value zero"), so reading an enabled event
//! periodically double counts (interval n reports the count since enable). Each sample
//! therefore stops the events (stop → one correct accumulation), reads them, and restarts
//! them (start with RELOAD zeroes the hardware counter). The gap is a few microseconds.
use crate::pcie::{IommuMode, PcieDevice};
use crate::pmu::{PerfCounter, Pmu, Reading};
use std::collections::BTreeMap;
use std::fs;

use super::IommuUnit;

pub struct IommuCounters {
    dev: Vec<Option<PerfCounter>>,
    unit: Vec<PerfCounter>,
}

fn event_csource(pmu: &Pmu, ev: &str, fallback: u64) -> u64 {
    fs::read_to_string(format!(
        "{}/{}/events/{ev}",
        crate::pmu::SYSFS_PMU,
        pmu.name
    ))
    .ok()
    .and_then(|t| {
        t.trim().split(',').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k == "csource")
                .then(|| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok())
                .flatten()
        })
    })
    .unwrap_or(fallback)
}

impl IommuCounters {
    /// Opens what it can; returns None when no IOMMU PMU is usable at all.
    pub fn open(devs: &[PcieDevice], warnings: &mut Vec<String>) -> Option<(Self, Vec<IommuUnit>)> {
        let mut pmus: BTreeMap<usize, Option<Pmu>> = BTreeMap::new();
        let mut dev = Vec::with_capacity(devs.len());
        let mut any = false;
        let mut perm_err: Option<String> = None;
        for d in devs {
            let (Some(n), true) = (d.iommu, d.iommu_mode != IommuMode::None) else {
                dev.push(None);
                continue;
            };
            let pmu = pmus
                .entry(n)
                .or_insert_with(|| Pmu::load(&format!("amd_iommu_{n}")).ok())
                .clone();
            let Some(pmu) = pmu else {
                dev.push(None);
                continue;
            };
            let (ev, fb) = match d.iommu_mode {
                IommuMode::Identity => ("mem_pass_untrans", 0x01),
                _ => ("mem_trans_total", 0x05),
            };
            if d.iommu_mode == IommuMode::Identity {
                warnings.push(format!(
                    "{}: IOMMU passthrough domain, counting {ev} (not validated)",
                    d.bdf
                ));
            }
            let words = pmu.config_words(&[
                ("csource", event_csource(&pmu, ev, fb)),
                ("devid", d.requester_id() as u64),
                ("devid_mask", 0xffff),
            ]);
            let cpu = pmu.cpumask.first().copied().unwrap_or(0);
            match words.and_then(|w| PerfCounter::open_words(pmu.type_id, w, cpu)) {
                Ok(c) => {
                    any = true;
                    dev.push(Some(c));
                }
                Err(e) => {
                    if perm_err.is_none() {
                        perm_err = Some(format!("{e:#}"));
                    }
                    dev.push(None);
                }
            }
        }
        // one unfiltered counter per IOMMU unit that has devices, plus every other unit
        let mut unit = Vec::new();
        let mut units = Vec::new();
        for name in crate::pmu::list_pmus("amd_iommu_") {
            let Some(n) = name.trim_start_matches("amd_iommu_").parse::<usize>().ok() else {
                continue;
            };
            let Ok(pmu) = Pmu::load(&name) else { continue };
            let cpu = pmu.cpumask.first().copied().unwrap_or(0);
            let r = pmu
                .config_words(&[("csource", event_csource(&pmu, "mem_trans_total", 0x05))])
                .and_then(|w| PerfCounter::open_words(pmu.type_id, w, cpu));
            match r {
                Ok(c) => {
                    any = true;
                    unit.push(c);
                    units.push(IommuUnit {
                        iommu: n,
                        root: unit_root(n).unwrap_or_else(|| format!("iommu{n}")),
                    });
                }
                Err(e) => {
                    if perm_err.is_none() {
                        perm_err = Some(format!("{e:#}"));
                    }
                }
            }
        }
        if let Some(e) = perm_err {
            warnings.push(format!("IOMMU counters: {e}"));
        }
        if !any {
            if crate::pmu::list_pmus("amd_iommu_").is_empty() {
                warnings.push(
                    "no amd_iommu PMU (IOMMU disabled in BIOS/kernel, or not an AMD IOMMU): CPU-side counts unavailable"
                        .into(),
                );
            }
            return None;
        }
        let me = Self { dev, unit };
        for c in me.dev.iter().flatten().chain(me.unit.iter()) {
            if let Err(e) = c.enable() {
                warnings.push(format!("IOMMU counter enable: {e:#}"));
            }
        }
        Some((me, units))
    }

    pub fn has(&self, i: usize) -> bool {
        self.dev.get(i).map(|c| c.is_some()).unwrap_or(false)
    }

    pub fn read(&self) -> anyhow::Result<(Vec<Option<Reading>>, Vec<Reading>)> {
        let all: Vec<&PerfCounter> = self.dev.iter().flatten().chain(self.unit.iter()).collect();
        for c in &all {
            c.disable()?;
        }
        let r = self.read_stopped();
        for c in &all {
            c.enable()?;
        }
        r
    }

    fn read_stopped(&self) -> anyhow::Result<(Vec<Option<Reading>>, Vec<Reading>)> {
        let dev = self
            .dev
            .iter()
            .map(|c| c.as_ref().map(|c| c.read()).transpose())
            .collect::<anyhow::Result<_>>()?;
        let unit = self
            .unit
            .iter()
            .map(|c| c.read())
            .collect::<anyhow::Result<_>>()?;
        Ok((dev, unit))
    }
}

/// Root complex of IOMMU unit N: `/sys/class/iommu/ivhdN` → `.../pci0000:40/0000:40:00.2/iommu/ivhdN`.
fn unit_root(n: usize) -> Option<String> {
    let p = fs::canonicalize(format!("/sys/class/iommu/ivhd{n}")).ok()?;
    p.components()
        .filter_map(|c| c.as_os_str().to_str())
        .find_map(|c| c.strip_prefix("pci"))
        .map(str::to_string)
}
