//! Layer B for NICs: kernel byte counters.
//!   netdev: /sys/class/net/<if>/statistics/{tx,rx}_bytes  (tx = CPU→NIC, rx = NIC→CPU)
//!   RDMA  : /sys/class/infiniband/<dev>/ports/<p>/counters/port_{xmit,rcv}_data (×4 bytes),
//!           used when the function has no netdev (native InfiniBand).
use super::DevSource;
use crate::pcie::PcieDevice;
use std::fs;
use std::path::PathBuf;

enum Kind {
    Net(Vec<String>),
    Rdma(Vec<PathBuf>),
}

pub struct NetdevSource {
    per_dev: Vec<Option<Kind>>,
}

fn read_u64(p: impl AsRef<std::path::Path>) -> Option<u64> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

impl NetdevSource {
    pub fn open(devs: &[PcieDevice], enabled: bool) -> Self {
        let per_dev = devs
            .iter()
            .map(|d| {
                if !enabled {
                    return None;
                }
                if !d.netdevs.is_empty() {
                    return Some(Kind::Net(d.netdevs.clone()));
                }
                let ports: Vec<PathBuf> = d
                    .rdma
                    .iter()
                    .flat_map(|r| {
                        let base = PathBuf::from(format!("/sys/class/infiniband/{r}/ports"));
                        fs::read_dir(&base)
                            .map(|rd| {
                                rd.flatten()
                                    .map(|e| e.path().join("counters"))
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default()
                    })
                    .collect();
                (!ports.is_empty()).then_some(Kind::Rdma(ports))
            })
            .collect();
        Self { per_dev }
    }

    pub fn active(&self) -> bool {
        self.per_dev.iter().any(|k| k.is_some())
    }

    pub fn source(&self, i: usize) -> Option<DevSource> {
        match self.per_dev.get(i)? {
            Some(Kind::Net(_)) => Some(DevSource::Netdev),
            Some(Kind::Rdma(_)) => Some(DevSource::Rdma),
            None => None,
        }
    }

    pub fn fill(&self, out: &mut [Option<(f64, f64)>]) {
        for (i, k) in self.per_dev.iter().enumerate() {
            if out[i].is_some() {
                continue; // a richer source already filled it
            }
            out[i] = match k {
                Some(Kind::Net(ifs)) => {
                    let (mut tx, mut rx) = (0u64, 0u64);
                    for n in ifs {
                        let s = format!("/sys/class/net/{n}/statistics");
                        tx += read_u64(format!("{s}/tx_bytes")).unwrap_or(0);
                        rx += read_u64(format!("{s}/rx_bytes")).unwrap_or(0);
                    }
                    Some((tx as f64, rx as f64))
                }
                Some(Kind::Rdma(ports)) => {
                    let (mut tx, mut rx) = (0u64, 0u64);
                    for p in ports {
                        tx += read_u64(p.join("port_xmit_data")).unwrap_or(0);
                        rx += read_u64(p.join("port_rcv_data")).unwrap_or(0);
                    }
                    Some((tx as f64 * 4.0, rx as f64 * 4.0))
                }
                None => None,
            };
        }
    }
}
