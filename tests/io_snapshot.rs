//! IoCalc end to end on synthetic ticks: per-device fusion, root-complex rollup with
//! unlisted ("other") DMA, totals, and the Prometheus families the sensor server exposes.
use amd_pcm::io::{DevSource, IoCalc, IoInventory, IoTick, IommuUnit};
use amd_pcm::pcie::{DevKind, IommuMode, Link, PcieDevice};
use amd_pcm::pmu::Reading;
use std::time::{Duration, Instant};

fn dev(
    bdf: &str,
    kind: DevKind,
    root: &str,
    iommu: usize,
    net: &[&str],
    port: Option<u64>,
) -> PcieDevice {
    let (domain, bus, devfn) = amd_pcm::pcie::parse_bdf(bdf).unwrap();
    let g4 = Link {
        gts: 16.0,
        width: 16,
    };
    PcieDevice {
        bdf: bdf.into(),
        domain,
        bus,
        devfn,
        kind,
        class: 0,
        vendor: 0x10de,
        device: 0,
        name: "Test".into(),
        driver: None,
        root: root.into(),
        iommu: Some(iommu),
        iommu_mode: IommuMode::Translated,
        numa: Some(0),
        link: Some(g4),
        max_link: Some(g4),
        cap_link: Some(g4),
        netdevs: net.iter().map(|s| s.to_string()).collect(),
        rdma: vec![],
        port_speed_mbps: port,
    }
}

fn inv() -> IoInventory {
    IoInventory {
        devices: vec![
            dev("0000:41:00.0", DevKind::Gpu, "0000:40", 1, &[], None),
            dev("0000:42:00.0", DevKind::Gpu, "0000:40", 1, &[], None),
            dev(
                "0000:24:00.0",
                DevKind::Nic,
                "0000:20",
                2,
                &["eth0"],
                Some(10000),
            ),
        ],
        iommu_counted: vec![true, true, true],
        dev_source: vec![Some(DevSource::Nvml), None, Some(DevSource::Netdev)],
        units: vec![
            IommuUnit {
                iommu: 1,
                root: "0000:40".into(),
            },
            IommuUnit {
                iommu: 2,
                root: "0000:20".into(),
            },
        ],
        sources: vec!["IOMMU".into(), "NVML".into(), "netdev".into()],
        bytes_per_read: 128.0,
        bytes_per_write: 64.0,
        warnings: vec![],
    }
}

fn r(v: u64, k: u64) -> Reading {
    Reading {
        value: v,
        enabled: k * 1_000_000_000,
        running: k * 1_000_000_000,
    }
}

fn tick(at: Instant, k: u64) -> IoTick {
    // per second: GPU 41 = 150M reads (19.2 GB/s up), GPU 42 = 10M requests, NIC 8M requests,
    // RC 40 has 1M extra requests from an unlisted device
    IoTick {
        at,
        wall: k as f64,
        iommu_dev: vec![
            Some(r(k * 150_000_000, k)),
            Some(r(k * 10_000_000, k)),
            Some(r(k * 8_000_000, k)),
        ],
        iommu_unit: vec![r(k * 161_000_000, k), r(k * 8_000_000, k)],
        dev: vec![
            Some((k as f64 * 20.0e9, k as f64 * 2.4e9)), // NVML rx/tx (tx = read overhead only)
            None,
            Some((k as f64 * 100e6, k as f64 * 900e6)), // netdev tx, rx
        ],
    }
}

#[test]
fn snapshot_fuses_and_rolls_up() {
    let t0 = Instant::now();
    let a = tick(t0, 1);
    let b = tick(t0 + Duration::from_secs(1), 2);
    let s = IoCalc { inv: inv() }.compute(&a, &b);

    let g = &s.devices[0];
    assert!((g.h2d_mbs.unwrap() - 19200.0).abs() < 1.0, "{g:?}");
    assert_eq!(g.d2h_mbs, Some(0.0));
    assert!((g.util_pct.unwrap() - 19200.0 / 31507.7 * 100.0).abs() < 0.1);
    assert_eq!(g.sources, "I+N");
    assert!(!g.disagree);

    let u = &s.devices[1]; // IOMMU only: direction unknown, range 640–1280 MB/s
    assert_eq!(u.h2d_mbs, None);
    assert_eq!(u.total_range_mbs, Some((640.0, 1280.0)));
    assert_eq!(u.sources, "I");

    let n = &s.devices[2];
    assert_eq!((n.h2d_mbs, n.d2h_mbs), (Some(100.0), Some(900.0)));
    assert_eq!(n.capacity_mbs, Some(1250.0));
    assert_eq!(n.link, "10GbE");

    let rc40 = s.roots.iter().find(|r| r.root == "0000:40").unwrap();
    assert_eq!(rc40.iommu, Some(1));
    assert_eq!(rc40.other_requests_per_s, Some(1_000_000.0));
    assert!((s.gpu.total_mbs - (19200.0 + 960.0)).abs() < 1.0);
    assert_eq!(s.nic.total_mbs, 1000.0);

    // JSON round trip keeps the io section shape
    let j: serde_json::Value = serde_json::to_value(&s).unwrap();
    assert_eq!(j["devices"][0]["kind"], "gpu");
    assert_eq!(j["devices"][1]["h2d_mbs"], serde_json::Value::Null);
}
