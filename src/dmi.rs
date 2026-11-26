//! SMBIOS type-17 (Memory Device) parsing from /sys/firmware/dmi/entries.
use std::fs;

#[derive(Debug, Clone, PartialEq)]
pub struct MemDevice {
    pub locator: String,
    pub bank_locator: String,
    pub size_mb: u64,
    pub speed_mts: u32,
    pub configured_mts: u32,
    pub mem_type: u8,
}

impl MemDevice {
    pub fn populated(&self) -> bool {
        self.size_mb > 0
    }
    /// Channel letter from bank locators like "P0 CHANNEL A" / "CHANNEL B" / "BANK C".
    pub fn channel_letter(&self) -> Option<char> {
        let up = self.bank_locator.to_uppercase();
        let idx = up
            .find("CHANNEL")
            .map(|i| i + 7)
            .or_else(|| up.find("BANK").map(|i| i + 4))?;
        up[idx..]
            .trim()
            .chars()
            .next()
            .filter(|c| c.is_ascii_alphabetic())
    }
    /// Socket number from "P0 ..." / "P1 ..." prefixes (defaults to 0).
    pub fn socket(&self) -> usize {
        let up = self.bank_locator.to_uppercase();
        up.strip_prefix('P')
            .and_then(|r| r.chars().next())
            .and_then(|c| c.to_digit(10))
            .map(|d| d as usize)
            .unwrap_or(0)
    }
    pub fn type_name(&self) -> &'static str {
        match self.mem_type {
            0x1A => "DDR4",
            0x22 => "DDR5",
            0x1E => "LPDDR4",
            0x23 => "LPDDR5",
            _ => "DRAM",
        }
    }
}

/// Parse one raw type-17 structure (formatted area + string table).
pub fn parse_type17(raw: &[u8]) -> Option<MemDevice> {
    if raw.len() < 0x17 || raw[0] != 17 {
        return None;
    }
    let len = raw[1] as usize;
    let fmt = &raw[..len.min(raw.len())];
    let strings: Vec<String> = raw[len.min(raw.len())..]
        .split(|b| *b == 0)
        .take_while(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).trim().to_string())
        .collect();
    let s = |idx: u8| -> String {
        if idx == 0 {
            String::new()
        } else {
            strings.get(idx as usize - 1).cloned().unwrap_or_default()
        }
    };
    let w = |off: usize| -> u16 {
        if off + 1 < fmt.len() {
            u16::from_le_bytes([fmt[off], fmt[off + 1]])
        } else {
            0
        }
    };
    let size_raw = w(0x0C);
    let size_mb = match size_raw {
        0 | 0xFFFF => 0,
        0x7FFF if fmt.len() >= 0x20 => {
            u32::from_le_bytes([fmt[0x1C], fmt[0x1D], fmt[0x1E], fmt[0x1F]]) as u64 & 0x7FFF_FFFF
        }
        v if v & 0x8000 != 0 => ((v & 0x7FFF) as u64) / 1024, // KB granularity
        v => v as u64,
    };
    Some(MemDevice {
        locator: s(*fmt.get(0x10)?),
        bank_locator: s(*fmt.get(0x11)?),
        size_mb,
        mem_type: *fmt.get(0x12).unwrap_or(&0),
        speed_mts: w(0x15) as u32,
        configured_mts: if fmt.len() >= 0x22 { w(0x20) as u32 } else { 0 },
    })
}

/// Read all memory devices; empty if not permitted (DMI entries need root).
pub fn read_mem_devices() -> Vec<MemDevice> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir("/sys/firmware/dmi/entries") else {
        return out;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("17-"))
        .collect();
    names.sort_by_key(|n| n[3..].parse::<u32>().unwrap_or(0));
    for n in names {
        if let Ok(raw) = fs::read(format!("/sys/firmware/dmi/entries/{n}/raw")) {
            if let Some(d) = parse_type17(&raw) {
                out.push(d);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(size: u16, bank: &str, speed: u16, conf: u16) -> Vec<u8> {
        let mut f = vec![0u8; 0x28];
        f[0] = 17;
        f[1] = 0x28;
        f[0x0C..0x0E].copy_from_slice(&size.to_le_bytes());
        f[0x10] = 1;
        f[0x11] = 2;
        f[0x12] = 0x1A;
        f[0x15..0x17].copy_from_slice(&speed.to_le_bytes());
        f[0x20..0x22].copy_from_slice(&conf.to_le_bytes());
        if size == 0x7FFF {
            f[0x1C..0x20].copy_from_slice(&32768u32.to_le_bytes()); // extended size in MB
        }
        f.extend_from_slice(b"DIMM 0\0");
        f.extend_from_slice(bank.as_bytes());
        f.extend_from_slice(b"\0\0");
        f
    }

    #[test]
    fn parses_populated_dimm() {
        let d = parse_type17(&build(0x7FFF, "P0 CHANNEL C", 3200, 3200)).unwrap();
        assert_eq!(d.size_mb, 32768);
        assert_eq!(d.channel_letter(), Some('C'));
        assert_eq!(d.socket(), 0);
        assert_eq!(d.configured_mts, 3200);
        assert_eq!(d.type_name(), "DDR4");
        assert!(d.populated());
    }

    #[test]
    fn small_dimm_direct_size() {
        assert_eq!(
            parse_type17(&build(16384, "P0 CHANNEL A", 3200, 3200))
                .unwrap()
                .size_mb,
            16384
        );
    }

    #[test]
    fn empty_slot() {
        let d = parse_type17(&build(0, "P1 CHANNEL H", 0, 0)).unwrap();
        assert!(!d.populated());
        assert_eq!(d.socket(), 1);
        assert_eq!(d.channel_letter(), Some('H'));
    }
}
