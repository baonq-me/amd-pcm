//! CPU identification (CPUID), socket layout, populated channels (EDAC) and DIMM info (DMI).
use crate::dmi::{self, MemDevice};
use crate::pmu;
use raw_cpuid::CpuId;
use std::collections::BTreeMap;
use std::fs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum ZenGen {
    Zen1,
    Zen2,
    Zen3,
    Zen4,
    Zen5,
    Unknown,
}

impl ZenGen {
    pub fn from_family_model(family: u32, model: u32) -> Self {
        match family {
            0x17 => match model {
                0x00..=0x2F => ZenGen::Zen1,
                _ => ZenGen::Zen2,
            },
            0x19 => match model {
                0x10..=0x1F | 0x60..=0x7F | 0xA0..=0xAF => ZenGen::Zen4,
                _ => ZenGen::Zen3,
            },
            0x1A => ZenGen::Zen5,
            _ => ZenGen::Unknown,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            ZenGen::Zen1 => "Zen 1",
            ZenGen::Zen2 => "Zen 2",
            ZenGen::Zen3 => "Zen 3",
            ZenGen::Zen4 => "Zen 4",
            ZenGen::Zen5 => "Zen 5",
            ZenGen::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CpuInfo {
    pub vendor: String,
    pub brand: String,
    pub family: u32,
    pub model: u32,
    pub stepping: u32,
    pub gen: ZenGen,
}

impl CpuInfo {
    pub fn detect() -> Self {
        let id = CpuId::new();
        let vendor = id
            .get_vendor_info()
            .map(|v| v.as_str().to_string())
            .unwrap_or_default();
        let brand = id
            .get_processor_brand_string()
            .map(|b| b.as_str().trim().to_string())
            .unwrap_or_else(|| "unknown CPU".into());
        let (family, model, stepping) = id
            .get_feature_info()
            .map(|f| {
                (
                    f.family_id() as u32,
                    f.model_id() as u32,
                    f.stepping_id() as u32,
                )
            })
            .unwrap_or((0, 0, 0));
        let gen = ZenGen::from_family_model(family, model);
        Self {
            vendor,
            brand,
            family,
            model,
            stepping,
            gen,
        }
    }
    pub fn is_amd(&self) -> bool {
        self.vendor == "AuthenticAMD" || self.vendor == "HygonGenuine"
    }
}

#[derive(Debug, Clone)]
pub struct Topology {
    pub cpu: CpuInfo,
    pub sockets: Vec<usize>,
    /// socket -> populated UMC indices (from EDAC); empty map if EDAC unavailable.
    pub edac_channels: BTreeMap<usize, Vec<usize>>,
    pub dimms: Vec<MemDevice>,
}

impl Topology {
    pub fn detect() -> Self {
        let cpu = CpuInfo::detect();
        let mut sockets: Vec<usize> = (0..num_cpus_possible()).map(pmu::cpu_package).collect();
        sockets.sort();
        sockets.dedup();
        if sockets.is_empty() {
            sockets.push(0);
        }
        Self {
            cpu,
            sockets,
            edac_channels: read_edac(),
            dimms: dmi::read_mem_devices(),
        }
    }

    /// Data rate (MT/s) of populated DIMMs, preferring the configured speed.
    pub fn mts(&self) -> Option<u32> {
        self.dimms
            .iter()
            .filter(|d| d.populated())
            .map(|d| {
                if d.configured_mts > 0 {
                    d.configured_mts
                } else {
                    d.speed_mts
                }
            })
            .filter(|&s| s > 0)
            .min()
    }

    pub fn mem_type(&self) -> Option<&'static str> {
        self.dimms
            .iter()
            .find(|d| d.populated())
            .map(|d| d.type_name())
    }

    /// Peak bytes/s for one 64-bit channel (DDR4) — DDR5 has 2x32-bit subchannels, same total.
    pub fn channel_peak_mbs(&self) -> Option<f64> {
        self.mts().map(|m| m as f64 * 8.0)
    }

    /// Best-effort board label (A..H) for each populated UMC: zip sorted UMC ids with
    /// the sorted letters of populated DIMM slots on the same socket.
    pub fn channel_labels(&self) -> BTreeMap<(usize, usize), String> {
        let mut out = BTreeMap::new();
        for (sock, umcs) in &self.edac_channels {
            let mut letters: Vec<char> = self
                .dimms
                .iter()
                .filter(|d| d.populated() && d.socket() == *sock)
                .filter_map(|d| d.channel_letter())
                .collect();
            letters.sort();
            letters.dedup();
            if letters.len() == umcs.len() {
                for (u, l) in umcs.iter().zip(letters) {
                    out.insert((*sock, *u), l.to_string());
                }
            }
        }
        out
    }
}

fn num_cpus_possible() -> usize {
    fs::read_to_string("/sys/devices/system/cpu/online")
        .map(|s| {
            pmu::parse_cpulist(&s)
                .into_iter()
                .max()
                .map(|m| m + 1)
                .unwrap_or(1)
        })
        .unwrap_or(1)
}

/// Parse amd64_edac: /sys/devices/system/edac/mc/mc<N>/{rank*,dimm*}/dimm_location
/// "csrow X channel Y" with size > 0  => UMC Y populated on node N.
pub fn read_edac() -> BTreeMap<usize, Vec<usize>> {
    let mut out: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let Ok(rd) = fs::read_dir("/sys/devices/system/edac/mc") else {
        return out;
    };
    for mc in rd.flatten() {
        let name = mc.file_name().to_string_lossy().to_string();
        let Some(node) = name
            .strip_prefix("mc")
            .and_then(|n| n.parse::<usize>().ok())
        else {
            continue;
        };
        let Ok(inner) = fs::read_dir(mc.path()) else {
            continue;
        };
        for e in inner.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !(n.starts_with("rank") || n.starts_with("dimm")) {
                continue;
            }
            let size: u64 = fs::read_to_string(e.path().join("size"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            let loc = fs::read_to_string(e.path().join("dimm_location")).unwrap_or_default();
            if size == 0 {
                continue;
            }
            if let Some(ch) = parse_edac_channel(&loc) {
                out.entry(node).or_default().push(ch);
            }
        }
    }
    for v in out.values_mut() {
        v.sort();
        v.dedup();
    }
    out
}

pub fn parse_edac_channel(loc: &str) -> Option<usize> {
    let mut it = loc.split_whitespace();
    while let Some(tok) = it.next() {
        if tok == "channel" {
            return it.next()?.parse().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gens() {
        assert_eq!(ZenGen::from_family_model(0x19, 0x08), ZenGen::Zen3); // TR PRO 5965WX
        assert_eq!(ZenGen::from_family_model(0x19, 0x11), ZenGen::Zen4); // Genoa
        assert_eq!(ZenGen::from_family_model(0x19, 0x61), ZenGen::Zen4); // Raphael
        assert_eq!(ZenGen::from_family_model(0x17, 0x31), ZenGen::Zen2); // Rome
        assert_eq!(ZenGen::from_family_model(0x1A, 0x02), ZenGen::Zen5);
    }
    #[test]
    fn edac_loc() {
        assert_eq!(parse_edac_channel("csrow 1 channel 5 "), Some(5));
        assert_eq!(parse_edac_channel("garbage"), None);
    }
}
