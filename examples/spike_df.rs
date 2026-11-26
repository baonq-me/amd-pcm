//! Phase-0 spike: sweep DF umask bits for one channel and print MB/s per umask.
//! Usage: sudo spike_df [channel=5] [seconds=1]   (run membench r|w|c in parallel)
use amd_pcm::events::df_channel_event;
use amd_pcm::pmu::{PerfCounter, Pmu};
use std::time::Duration;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let ch: usize = a.get(1).and_then(|s| s.parse().ok()).unwrap_or(5);
    let secs: f64 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let pmu = Pmu::load("amd_df")?;
    let cpu = pmu.cpumask[0];
    for grp in [[0x38u64, 0x20, 0x08, 0x10], [0x01, 0x02, 0x04, 0x40]] {
        let ctrs: Vec<PerfCounter> = grp
            .iter()
            .map(|&u| {
                PerfCounter::open(
                    pmu.type_id,
                    pmu.config(&[("event", df_channel_event(ch)), ("umask", u)])?,
                    cpu,
                )
            })
            .collect::<anyhow::Result<_>>()?;
        for c in &ctrs {
            c.enable()?;
        }
        std::thread::sleep(Duration::from_secs_f64(secs));
        for (u, c) in grp.iter().zip(&ctrs) {
            let r = c.read()?;
            println!(
                "ch{ch} umask={u:#04x}  {:>9.0} MB/s  (running {:.0}%)",
                r.value as f64 * 64.0 / secs / 1e6,
                100.0 * r.running as f64 / r.enabled.max(1) as f64
            );
        }
    }
    Ok(())
}
