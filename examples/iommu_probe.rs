//! Read one amd_iommu event every second (debug aid for the IOMMU source).
//! usage: iommu_probe <iommu index> <devid hex or "all"> [seconds]
use amd_pcm::pmu::{PerfCounter, Pmu};
fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let pmu = Pmu::load(&format!("amd_iommu_{}", a[1]))?;
    let mut f: Vec<(&str, u64)> = vec![("csource", 5)];
    if a[2] != "all" {
        f.push(("devid", u64::from_str_radix(&a[2], 16)?));
        f.push(("devid_mask", 0xffff));
    }
    let w = pmu.config_words(&f)?;
    println!("type {} words {:#x?}", pmu.type_id, w);
    let c = PerfCounter::open_words(pmu.type_id, w, 0)?;
    c.enable()?;
    let mut prev = c.read()?;
    for _ in 0..a.get(3).map(|s| s.parse().unwrap()).unwrap_or(3) {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let cur = if std::env::var_os("RAW").is_some() {
            c.read()?
        } else {
            c.disable()?;
            let r = c.read()?;
            c.enable()?;
            r
        };
        println!(
            "dv {} de {} dr {}",
            cur.value - prev.value,
            cur.enabled - prev.enabled,
            cur.running - prev.running
        );
        prev = cur;
    }
    Ok(())
}
