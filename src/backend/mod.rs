//! Counter backends. Each returns cumulative readings per channel; the sampler takes deltas.
pub mod df;
pub mod msr;
pub mod umc;

use crate::pmu::Reading;
use crate::topology::{Topology, ZenGen};
use anyhow::{bail, Result};

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Channel {
    pub socket: usize,
    pub umc: usize,
    pub label: Option<String>,
}

/// Cumulative counts for one channel. When `write` is None, `read` holds the combined total.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ChannelReading {
    pub read: Reading,
    pub write: Option<Reading>,
}

pub trait CounterBackend: Send {
    fn name(&self) -> String;
    fn channels(&self) -> &[Channel];
    fn split_rw(&self) -> bool;
    fn read(&mut self) -> Result<Vec<ChannelReading>>;
    /// Bytes represented by one count.
    fn bytes_per_count(&self) -> f64 {
        crate::events::BYTES_PER_COUNT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Auto,
    Df,
    Umc,
    Msr,
}

#[derive(Debug, Clone)]
pub struct BackendOptions {
    pub kind: BackendKind,
    /// Show every channel the hardware has, not only populated ones.
    pub all_channels: bool,
    /// Count combined traffic only (halves counter usage; avoids multiplexing).
    pub total_only: bool,
    /// User label overrides: (umc, label), applied on every socket.
    pub label_map: Vec<(usize, String)>,
}

pub fn create(topo: &Topology, opts: &BackendOptions) -> Result<Box<dyn CounterBackend>> {
    let has_umc = !crate::pmu::list_pmus("amd_umc_").is_empty();
    let kind = match opts.kind {
        BackendKind::Auto => {
            if matches!(topo.cpu.gen, ZenGen::Zen4 | ZenGen::Zen5) && has_umc {
                BackendKind::Umc
            } else if matches!(topo.cpu.gen, ZenGen::Zen4 | ZenGen::Zen5) {
                bail!(
                    "{} needs the amd_umc PMU (Linux 6.7+, amd_uncore module). Try: sudo modprobe amd_uncore",
                    topo.cpu.gen.label()
                );
            } else {
                BackendKind::Df
            }
        }
        k => k,
    };
    match kind {
        BackendKind::Df => Ok(Box::new(df::DfBackend::new(topo, opts)?)),
        BackendKind::Umc => Ok(Box::new(umc::UmcBackend::new(topo, opts)?)),
        BackendKind::Msr => Ok(Box::new(msr::MsrBackend::new(topo, opts)?)),
        BackendKind::Auto => unreachable!(),
    }
}

/// Resolve the label for a channel: user map > DMI/EDAC heuristic > none.
pub fn label_for(
    topo: &Topology,
    opts: &BackendOptions,
    socket: usize,
    umc: usize,
) -> Option<String> {
    if let Some((_, l)) = opts.label_map.iter().find(|(u, _)| *u == umc) {
        return Some(l.clone());
    }
    topo.channel_labels().get(&(socket, umc)).cloned()
}

/// A backend fed from a closure — used by tests and the self-test mode.
pub struct MockBackend {
    pub chans: Vec<Channel>,
    pub split: bool,
    pub gen: Box<dyn FnMut() -> Vec<ChannelReading> + Send>,
}

impl CounterBackend for MockBackend {
    fn name(&self) -> String {
        "mock".into()
    }
    fn channels(&self) -> &[Channel] {
        &self.chans
    }
    fn split_rw(&self) -> bool {
        self.split
    }
    fn read(&mut self) -> Result<Vec<ChannelReading>> {
        Ok((self.gen)())
    }
}
