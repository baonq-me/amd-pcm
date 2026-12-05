//! PCIe device discovery for the IO bandwidth tools (all from sysfs, no privileges needed).
//!
//! For every GPU, accelerator and network function we record its BDF, the root complex it
//! hangs off, the AMD IOMMU unit that translates its DMA (`/sys/class/iommu/ivhdN`, whose
//! perf PMU is `amd_iommu_N`), the IOMMU domain type, link speed/width, NUMA node and the
//! netdev/RDMA names the kernel gave it.
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DevKind {
    Gpu,
    Accel,
    Nic,
}

impl DevKind {
    pub fn label(&self) -> &'static str {
        match self {
            DevKind::Gpu => "GPU",
            DevKind::Accel => "ACC",
            DevKind::Nic => "NIC",
        }
    }
}

/// How the IOMMU treats the device's DMA (from `iommu_group/type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IommuMode {
    /// DMA / DMA-FQ domains: every request is translated and counted by `mem_trans_total`.
    Translated,
    /// identity (passthrough, `iommu=pt`): requests bypass translation.
    Identity,
    /// no IOMMU group (IOMMU off, or device not behind one).
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Link {
    pub gts: f64,
    pub width: u32,
}

impl Link {
    pub fn generation(&self) -> u32 {
        match self.gts {
            g if g >= 63.0 => 6,
            g if g >= 31.0 => 5,
            g if g >= 15.0 => 4,
            g if g >= 7.0 => 3,
            g if g >= 4.0 => 2,
            g if g > 0.0 => 1,
            _ => 0,
        }
    }
    /// Payload capacity per direction in bytes/s after line coding (8b/10b up to Gen2,
    /// 128b/130b from Gen3; Gen6 FLIT ~242/256).
    pub fn bytes_per_sec(&self) -> f64 {
        let enc = match self.generation() {
            1 | 2 => 0.8,
            6 => 242.0 / 256.0,
            _ => 128.0 / 130.0,
        };
        self.gts * 1e9 * self.width as f64 * enc / 8.0
    }
    pub fn short(&self) -> String {
        format!("G{}x{}", self.generation(), self.width)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PcieDevice {
    /// "0000:41:00.0"
    pub bdf: String,
    pub domain: u32,
    pub bus: u8,
    pub devfn: u8,
    pub kind: DevKind,
    pub class: u32,
    pub vendor: u16,
    pub device: u16,
    pub name: String,
    pub driver: Option<String>,
    /// root complex as "domain:bus", e.g. "0000:40"
    pub root: String,
    /// N of ivhdN / amd_iommu_N
    pub iommu: Option<usize>,
    pub iommu_mode: IommuMode,
    pub numa: Option<i32>,
    /// currently negotiated link (idle GPUs often downtrain to Gen1)
    pub link: Option<Link>,
    pub max_link: Option<Link>,
    /// best link the device and its upstream port can both do: used for capacity
    pub cap_link: Option<Link>,
    pub netdevs: Vec<String>,
    pub rdma: Vec<String>,
    /// sum of netdev link speeds in Mb/s (only ports with link)
    pub port_speed_mbps: Option<u64>,
}

impl PcieDevice {
    /// 16-bit requester ID used by the IOMMU PMU `devid` filter.
    pub fn requester_id(&self) -> u16 {
        ((self.bus as u16) << 8) | self.devfn as u16
    }
    pub fn short_bdf(&self) -> String {
        self.bdf.get(5..).unwrap_or(&self.bdf).to_string()
    }
    /// Capacity per direction in bytes/s: the PCIe link, or the network port if slower.
    pub fn capacity_bps(&self) -> Option<f64> {
        let link = self
            .cap_link
            .or(self.link)
            .map(|l| l.bytes_per_sec())
            .filter(|v| *v > 0.0);
        let port = self.port_speed_mbps.map(|m| m as f64 * 1e6 / 8.0);
        match (link, port) {
            (Some(l), Some(p)) => Some(l.min(p)),
            (a, b) => a.or(b),
        }
    }
    pub fn capacity_label(&self) -> String {
        match (self.kind, self.port_speed_mbps, self.link) {
            (DevKind::Nic, Some(m), _) if m >= 1000 => format!("{}GbE", m / 1000),
            (DevKind::Nic, Some(m), _) => format!("{m}Mb"),
            _ => self
                .cap_link
                .or(self.link)
                .map(|l| l.short())
                .unwrap_or("?".into()),
        }
    }
    /// Display name: "GPU RTX 4090" / "NIC enp36s0f0".
    pub fn display(&self) -> String {
        match (self.kind, self.netdevs.first(), self.rdma.first()) {
            (DevKind::Nic, Some(n), _) => n.clone(),
            (DevKind::Nic, None, Some(r)) => r.clone(),
            _ => self.name.clone(),
        }
    }
}

/// Discover devices from the live sysfs.
pub fn discover() -> Vec<PcieDevice> {
    discover_from(Path::new("/sys"), &PciIds::load())
}

pub struct Options {
    /// include BMC display adapters (ASPEED, Matrox G200) which are hidden by default
    pub include_bmc: bool,
}

pub fn discover_from(sys: &Path, ids: &PciIds) -> Vec<PcieDevice> {
    discover_with(sys, ids, &Options { include_bmc: false })
}

fn read_trim(p: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn read_hex(p: impl AsRef<Path>) -> Option<u32> {
    let s = read_trim(p)?;
    u32::from_str_radix(s.trim_start_matches("0x"), 16).ok()
}

fn parse_link_speed(s: &str) -> Option<f64> {
    // "16.0 GT/s PCIe", "8.0 GT/s PCIe", "2.5 GT/s PCIe", "Unknown"
    s.split_whitespace().next()?.parse().ok()
}

fn link_at(dir: &Path, prefix: &str) -> Option<Link> {
    let gts = parse_link_speed(&read_trim(dir.join(format!("{prefix}_link_speed")))?)?;
    let width: u32 = read_trim(dir.join(format!("{prefix}_link_width")))?
        .parse()
        .ok()?;
    (width > 0 && gts > 0.0).then_some(Link { gts, width })
}

/// Parse "0000:41:00.0" → (domain, bus, devfn).
pub fn parse_bdf(s: &str) -> Option<(u32, u8, u8)> {
    let mut it = s.split(':');
    let dom = u32::from_str_radix(it.next()?, 16).ok()?;
    let bus = u8::from_str_radix(it.next()?, 16).ok()?;
    let (d, f) = it.next()?.split_once('.')?;
    let d = u8::from_str_radix(d, 16).ok()?;
    let f = u8::from_str_radix(f, 16).ok()?;
    (d < 32 && f < 8).then_some((dom, bus, (d << 3) | f))
}

fn kind_of(class: u32) -> Option<DevKind> {
    match class >> 16 {
        0x03 => Some(DevKind::Gpu),
        0x12 => Some(DevKind::Accel),
        0x02 => Some(DevKind::Nic),
        _ => None,
    }
}

const BMC_VENDORS: [u16; 2] = [0x1a03 /* ASPEED */, 0x102b /* Matrox */];

fn list_names(dir: PathBuf) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn iommu_index(sys: &Path, bdf: &str) -> Option<usize> {
    for unit in list_names(sys.join("class/iommu")) {
        if sys
            .join("class/iommu")
            .join(&unit)
            .join("devices")
            .join(bdf)
            .exists()
        {
            let digits: String = unit.chars().filter(|c| c.is_ascii_digit()).collect();
            return digits.parse().ok();
        }
    }
    None
}

pub fn discover_with(sys: &Path, ids: &PciIds, opts: &Options) -> Vec<PcieDevice> {
    let base = sys.join("bus/pci/devices");
    let mut out = Vec::new();
    for bdf in list_names(base.clone()) {
        let dir = base.join(&bdf);
        let Some(class) = read_hex(dir.join("class")) else {
            continue;
        };
        let Some(kind) = kind_of(class) else { continue };
        let vendor = read_hex(dir.join("vendor")).unwrap_or(0) as u16;
        let device = read_hex(dir.join("device")).unwrap_or(0) as u16;
        if kind == DevKind::Gpu && !opts.include_bmc && BMC_VENDORS.contains(&vendor) {
            continue;
        }
        let Some((domain, bus, devfn)) = parse_bdf(&bdf) else {
            continue;
        };
        let real = fs::canonicalize(&dir).unwrap_or(dir.clone());
        let root = real
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .find_map(|c| c.strip_prefix("pci"))
            .map(str::to_string)
            .unwrap_or_else(|| format!("{domain:04x}:{bus:02x}"));
        let iommu_mode = match read_trim(dir.join("iommu_group/type")).as_deref() {
            Some("identity") => IommuMode::Identity,
            Some(_) => IommuMode::Translated,
            None if dir.join("iommu_group").exists() => IommuMode::Translated,
            None => IommuMode::None,
        };
        let netdevs = list_names(dir.join("net"));
        let rdma = list_names(dir.join("infiniband"));
        let speeds: Vec<u64> = netdevs
            .iter()
            .filter_map(|n| read_trim(sys.join("class/net").join(n).join("speed")))
            .filter_map(|s| s.parse::<i64>().ok())
            .filter(|s| *s > 0)
            .map(|s| s as u64)
            .collect();
        out.push(PcieDevice {
            name: ids.name(vendor, device),
            driver: fs::read_link(dir.join("driver"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string())),
            root,
            iommu: iommu_index(sys, &bdf),
            iommu_mode,
            numa: read_trim(dir.join("numa_node"))
                .and_then(|s| s.parse().ok())
                .filter(|n: &i32| *n >= 0),
            link: link_at(&dir, "current"),
            max_link: link_at(&dir, "max"),
            cap_link: {
                let mine = link_at(&dir, "max");
                let up = real.parent().and_then(|p| link_at(p, "max"));
                match (mine, up) {
                    (Some(a), Some(b)) => Some(Link {
                        gts: a.gts.min(b.gts),
                        width: a.width.min(b.width),
                    }),
                    (a, b) => a.or(b),
                }
            },
            port_speed_mbps: (!speeds.is_empty()).then(|| speeds.iter().sum()),
            netdevs,
            rdma,
            bdf,
            domain,
            bus,
            devfn,
            kind,
            class,
            vendor,
            device,
        });
    }
    out
}

/// Minimal pci.ids lookup (vendor + device names only).
#[derive(Default)]
pub struct PciIds {
    text: String,
}

impl PciIds {
    pub fn load() -> Self {
        for p in [
            "/usr/share/misc/pci.ids",
            "/usr/share/hwdata/pci.ids",
            "/usr/share/pci.ids",
        ] {
            if let Ok(t) = fs::read_to_string(p) {
                return Self { text: t };
            }
        }
        Self::default()
    }
    pub fn from_text(t: &str) -> Self {
        Self { text: t.into() }
    }
    /// "GeForce RTX 4090" (bracketed marketing name preferred), else "vvvv:dddd".
    pub fn name(&self, vendor: u16, device: u16) -> String {
        let v = format!("{vendor:04x}");
        let d = format!("\t{device:04x}");
        let mut in_vendor = false;
        let mut vname = None;
        for line in self.text.lines() {
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            if !line.starts_with('\t') {
                if in_vendor {
                    break;
                }
                if line.starts_with(&v) {
                    in_vendor = true;
                    vname = Some(line[4..].trim().to_string());
                }
                continue;
            }
            if in_vendor && line.starts_with(&d) && !line.starts_with("\t\t") {
                let full = line[d.len()..].trim();
                return shorten(full);
            }
        }
        match vname {
            Some(vn) => format!(
                "{} {device:04x}",
                vn.split_whitespace().next().unwrap_or("")
            ),
            None => format!("{vendor:04x}:{device:04x}"),
        }
    }
}

fn shorten(full: &str) -> String {
    if let (Some(a), Some(b)) = (full.find('['), full.rfind(']')) {
        if b > a + 1 {
            let inner = &full[a + 1..b];
            // "[GeForce RTX 4090]" or "[RTX A3000 Mobile / Embedded]"
            return inner
                .split(" / ")
                .next()
                .unwrap_or(inner)
                .trim()
                .to_string();
        }
    }
    full.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_capacity() {
        let g4 = Link {
            gts: 16.0,
            width: 16,
        };
        assert_eq!(g4.generation(), 4);
        assert!((g4.bytes_per_sec() / 1e9 - 31.508).abs() < 0.01);
        let g2 = Link { gts: 5.0, width: 4 };
        assert!((g2.bytes_per_sec() / 1e9 - 2.0).abs() < 1e-9);
        assert_eq!(g4.short(), "G4x16");
    }

    #[test]
    fn bdf_parsing() {
        assert_eq!(parse_bdf("0000:41:00.0"), Some((0, 0x41, 0)));
        assert_eq!(parse_bdf("0000:24:00.1"), Some((0, 0x24, 1)));
        assert_eq!(parse_bdf("0001:c1:1f.7"), Some((1, 0xc1, (0x1f << 3) | 7)));
        assert_eq!(parse_bdf("junk"), None);
    }

    #[test]
    fn pci_ids_names() {
        let ids = PciIds::from_text(
            "# c\n10de  NVIDIA Corporation\n\t2684  AD102 [GeForce RTX 4090]\n\t24b8  GA104GLM [RTX A3000 Mobile]\n\t\t1028 0a3f  sub\n8086  Intel Corporation\n\t1563  Ethernet Controller X550\n",
        );
        assert_eq!(ids.name(0x10de, 0x2684), "GeForce RTX 4090");
        assert_eq!(ids.name(0x10de, 0x24b8), "RTX A3000 Mobile");
        assert_eq!(ids.name(0x8086, 0x1563), "Ethernet Controller X550");
        assert_eq!(ids.name(0x8086, 0x9999), "Intel 9999");
        assert_eq!(ids.name(0x1234, 0x5678), "1234:5678");
    }
}
