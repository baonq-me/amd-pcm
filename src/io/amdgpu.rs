//! Layer B for AMD GPUs: amdgpu `pcie_bw` ("<received> <sent> <max payload>").
//! Reading the file blocks for ~1 s while the driver samples, so a background thread reads
//! it in a loop and integrates count × payload into cumulative bytes (an upper bound: every
//! message is assumed to carry a full payload).
use crate::pcie::PcieDevice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub struct AmdgpuSource {
    slot: Vec<Option<usize>>,
    cum: Arc<Mutex<Vec<(f64, f64)>>>,
    stop: Arc<AtomicBool>,
}

/// Parse "count0 count1 mps" → (received bytes, sent bytes) for a 1 s window.
pub fn parse_pcie_bw(s: &str) -> Option<(f64, f64)> {
    let v: Vec<u64> = s
        .split_whitespace()
        .filter_map(|x| x.parse().ok())
        .collect();
    match v.as_slice() {
        [rx, tx, mps, ..] if *mps > 0 => Some(((*rx * *mps) as f64, (*tx * *mps) as f64)),
        _ => None,
    }
}

impl AmdgpuSource {
    pub fn open(devs: &[PcieDevice]) -> Option<Self> {
        let mut slot = vec![None; devs.len()];
        let mut files = Vec::new();
        for (i, d) in devs.iter().enumerate() {
            if d.vendor != 0x1002 || d.driver.as_deref() != Some("amdgpu") {
                continue;
            }
            let f = format!("/sys/bus/pci/devices/{}/pcie_bw", d.bdf);
            if std::fs::metadata(&f).is_ok() {
                slot[i] = Some(files.len());
                files.push(f);
            }
        }
        if files.is_empty() {
            return None;
        }
        let cum = Arc::new(Mutex::new(vec![(0.0, 0.0); files.len()]));
        let stop = Arc::new(AtomicBool::new(false));
        for (k, f) in files.into_iter().enumerate() {
            let (c, s) = (cum.clone(), stop.clone());
            let _ = std::thread::Builder::new()
                .name(format!("amdgpu-bw-{k}"))
                .spawn(move || {
                    while !s.load(Ordering::Relaxed) {
                        let t0 = std::time::Instant::now();
                        let r = std::fs::read_to_string(&f)
                            .ok()
                            .and_then(|t| parse_pcie_bw(&t));
                        let dt = t0.elapsed().as_secs_f64().max(1.0);
                        match r {
                            // GPU received = CPU→GPU (h2d); sent = d2h; values are per ~1 s window
                            Some((rx, tx)) => {
                                if let Ok(mut c) = c.lock() {
                                    c[k].0 += rx;
                                    c[k].1 += tx;
                                }
                            }
                            None => std::thread::sleep(std::time::Duration::from_secs_f64(dt)),
                        }
                    }
                });
        }
        Some(Self { slot, cum, stop })
    }

    pub fn has(&self, i: usize) -> bool {
        self.slot.get(i).map(|s| s.is_some()).unwrap_or(false)
    }

    pub fn fill(&self, out: &mut [Option<(f64, f64)>]) {
        let cum = self.cum.lock().map(|c| c.clone()).unwrap_or_default();
        for (i, s) in self.slot.iter().enumerate() {
            if let Some(s) = s {
                out[i] = cum.get(*s).copied();
            }
        }
    }
}

impl Drop for AmdgpuSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pcie_bw_parse() {
        assert_eq!(
            super::parse_pcie_bw("1000 10 256\n"),
            Some((256000.0, 2560.0))
        );
        assert_eq!(super::parse_pcie_bw("1 2 0"), None);
        assert_eq!(super::parse_pcie_bw(""), None);
    }
}
