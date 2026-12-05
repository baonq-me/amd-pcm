//! Sensor-server tests with synthetic counter ticks (no hardware needed).
use amd_pcm::backend::{Channel, ChannelReading};
use amd_pcm::collector::{Calc, CcxId, CpuId, Inventory, RawTick};
use amd_pcm::pmu::Reading;
use amd_pcm::server::{prometheus, route, Body, History, Shared};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

fn r(v: u64, t: u64) -> Reading {
    Reading {
        value: v,
        enabled: t,
        running: t,
    }
}

fn inv() -> Inventory {
    Inventory {
        cpu_model: "test".into(),
        generation: "Zen 3".into(),
        memory_backend: "mock".into(),
        memory: "DDR4-3200".into(),
        sockets: vec![0],
        channels: vec![Channel {
            socket: 0,
            umc: 0,
            label: Some("A".into()),
        }],
        cpus: vec![
            CpuId {
                cpu: 0,
                core: 0,
                socket: 0,
            },
            CpuId {
                cpu: 1,
                core: 0,
                socket: 0,
            },
        ],
        energy_pkg_sockets: vec![0],
        energy_cores: vec![CpuId {
            cpu: 0,
            core: 0,
            socket: 0,
        }],
        ccx: vec![CcxId {
            ccx: 0,
            socket: 0,
            cpu: 0,
        }],
        channel_peak_mbs: Some(25600.0),
        warnings: vec![],
        io: None,
    }
}

/// Tick k at k seconds: every rate is constant.
fn tick(base: Instant, k: u64) -> RawTick {
    let t = k * 1_000_000_000;
    RawTick {
        at: base + Duration::from_secs(k),
        wall: k as f64,
        mem: vec![ChannelReading {
            read: r(k * 100_000_000, t),
            write: Some(r(k * 50_000_000, t)),
        }], // 6400 / 3200 MB/s
        cores: vec![
            (r(k * 3_000_000_000, t), r(k * 6_000_000_000, t)),
            (r(k * 1_000_000_000, t), r(k * 500_000_000, t)),
        ],
        pkg: vec![r(k * 100 * (1u64 << 32), t)], // scale 2^-32 J => 100 W
        core_energy: vec![r(k * 5 * (1u64 << 32), t)], // 5 W
        l3: vec![(r(k * 1000, t), r(k * 250, t))],
        io: None,
    }
}

fn shared(n: u64) -> Arc<Shared> {
    let base = Instant::now();
    let mut h = History::new(10);
    for k in 0..n {
        h.push(tick(base, k));
    }
    let scale = 1.0 / (1u64 << 32) as f64;
    Arc::new(Shared {
        hist: RwLock::new(h),
        calc: Calc {
            inv: inv(),
            mem_split: true,
            bytes_per_count: 64.0,
            pkg_scale: scale,
            core_scale: scale,
            io: None,
        },
        interval: 1.0,
    })
}

fn json(b: Body) -> serde_json::Value {
    match b {
        Body::Json(s) => serde_json::from_str(&s).unwrap(),
        _ => panic!("expected json"),
    }
}

#[test]
fn persecond_values() {
    let s = shared(5);
    let v = json(route(&s, "/persecond", ""));
    let sys = &v["system"];
    assert!((sys["dram_read_mbs"].as_f64().unwrap() - 6400.0).abs() < 1e-6);
    assert!((sys["dram_write_mbs"].as_f64().unwrap() - 3200.0).abs() < 1e-6);
    assert!((sys["package_watts"].as_f64().unwrap() - 100.0).abs() < 1e-6);
    assert!((sys["cores_watts"].as_f64().unwrap() - 5.0).abs() < 1e-6);
    // 6.5e9 instr / 4e9 cycles
    assert!((sys["ipc"].as_f64().unwrap() - 1.625).abs() < 1e-9);
    assert_eq!(v["cores"][0]["ipc"].as_f64().unwrap(), 2.0);
    assert_eq!(v["cores"][0]["effective_ghz"].as_f64().unwrap(), 3.0);
    assert_eq!(v["ccx"][0]["l3_hit_ratio"].as_f64().unwrap(), 0.75);
    assert!(sys["socket"].is_null());
}

#[test]
fn persecond_window() {
    let s = shared(8);
    let v = json(route(&s, "/persecond/4", ""));
    assert!((v["interval_s"].as_f64().unwrap() - 4.0).abs() < 1e-9);
    // window larger than history -> 404
    assert!(matches!(
        route(&s, "/persecond/1000", ""),
        Body::NotFound(_)
    ));
    assert!(matches!(route(&s, "/persecond/abc", ""), Body::NotFound(_)));
}

#[test]
fn warming_up_is_503() {
    let s = shared(1);
    assert!(matches!(route(&s, "/metrics", ""), Body::Unavailable(_)));
}

#[test]
fn content_negotiation_and_routes() {
    let s = shared(3);
    assert!(matches!(route(&s, "/", "text/html"), Body::Html(_)));
    assert!(matches!(route(&s, "/", "application/json"), Body::Json(_)));
    assert!(matches!(route(&s, "/", "text/plain"), Body::Text(_)));
    assert!(matches!(route(&s, "/metrics/", ""), Body::Text(_)));
    assert!(matches!(route(&s, "/dashboard", ""), Body::Json(_)));
    assert!(matches!(route(&s, "/inventory", ""), Body::Json(_)));
    assert!(matches!(route(&s, "/missing", ""), Body::NotFound(_)));
}

#[test]
fn prometheus_is_well_formed() {
    let s = shared(3);
    let h = s.hist.read().unwrap();
    let (a, b) = h.window(1.0).unwrap();
    let text = prometheus(&s.calc.compute(a, b));
    let mut families = 0;
    for line in text.lines() {
        if line.starts_with("# TYPE") {
            families += 1;
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let (name_labels, value) = line.rsplit_once(' ').unwrap();
        assert!(value.parse::<f64>().is_ok(), "bad value in {line}");
        assert!(name_labels.starts_with("amd_pcm_"), "bad name in {line}");
        assert_eq!(
            name_labels.matches('{').count(),
            name_labels.matches('}').count()
        );
    }
    assert!(families >= 14);
    assert!(text.contains("amd_pcm_dram_channel_bytes_per_second{socket=\"0\",channel=\"0\",slot=\"A\",dir=\"read\"} 6400000000"));
    assert!(text.contains("amd_pcm_l3_hit_ratio{socket=\"0\",ccx=\"0\"} 0.75000"));
}

#[test]
fn history_is_bounded() {
    let base = Instant::now();
    let mut h = History::new(4);
    for k in 0..20 {
        h.push(tick(base, k));
    }
    assert_eq!(h.ticks.len(), 4);
    let (a, b) = h.window(100.0).unwrap();
    assert_eq!(b.wall - a.wall, 3.0);
}

#[test]
fn empty_inventory_reports_positive_zero() {
    // A host where every PMU is blocked (e.g. an unprivileged container) must not emit -0.0.
    let base = Instant::now();
    let empty = |k: u64| RawTick {
        at: base + Duration::from_secs(k),
        wall: k as f64,
        mem: vec![],
        cores: vec![],
        pkg: vec![],
        core_energy: vec![],
        l3: vec![],
        io: None,
    };
    let mut inv = inv();
    inv.channels.clear();
    inv.cpus.clear();
    inv.energy_pkg_sockets.clear();
    inv.energy_cores.clear();
    inv.ccx.clear();
    let calc = Calc {
        inv,
        mem_split: true,
        bytes_per_count: 64.0,
        pkg_scale: 1.0,
        core_scale: 1.0,
        io: None,
    };
    let m = calc.compute(&empty(0), &empty(1));
    for v in [
        m.system.instructions_per_s,
        m.system.cycles_per_s,
        m.system.dram_total_mbs,
    ] {
        assert!(v == 0.0 && v.is_sign_positive(), "got {v:?}");
    }
    assert!(!amd_pcm::server::to_json(&m).contains("-0.0"));
}
