//! Integration tests: sampler math with a MockBackend (no hardware needed).
use amd_pcm::backend::{Channel, ChannelReading, CounterBackend, MockBackend};
use amd_pcm::pmu::Reading;
use amd_pcm::sampler::{delta_bytes, Sampler};
use std::time::{Duration, Instant};

fn rd(value: u64, enabled: u64, running: u64) -> Reading {
    Reading {
        value,
        enabled,
        running,
    }
}

#[test]
fn rate_without_multiplexing() {
    let chans = vec![Channel {
        socket: 0,
        umc: 0,
        label: Some("A".into()),
    }];
    let mut s = Sampler::new(chans, true, 64.0, Some(25600.0));
    let t0 = Instant::now();
    s.push(
        t0,
        vec![ChannelReading {
            read: rd(0, 0, 0),
            write: Some(rd(0, 0, 0)),
        }],
    );
    // 1 s: 156_250_000 reads * 64 B = 10_000 MB/s; 31_250_000 writes = 2_000 MB/s
    let snap = s
        .push(
            t0 + Duration::from_secs(1),
            vec![ChannelReading {
                read: rd(156_250_000, 1, 1),
                write: Some(rd(31_250_000, 1, 1)),
            }],
        )
        .unwrap();
    let c = &snap.channels[0];
    assert!((c.read_mbs.unwrap() - 10_000.0).abs() < 1e-6);
    assert!((c.write_mbs.unwrap() - 2_000.0).abs() < 1e-6);
    assert!((c.util_pct.unwrap() - 46.875).abs() < 1e-9);
    assert_eq!(snap.system_total_mbs, 12_000.0);
}

#[test]
fn multiplex_scaling_and_coverage() {
    // counter ran half the time => count doubled
    let (b, cov) = delta_bytes(&rd(100, 1000, 1000), &rd(200, 3000, 2000), 64.0);
    assert_eq!(b, 100.0 * 2.0 * 64.0);
    assert_eq!(cov, 0.5);
    // never ran => zero, not NaN
    assert_eq!(delta_bytes(&rd(5, 0, 0), &rd(5, 10, 0), 64.0), (0.0, 0.0));
}

#[test]
fn counter_wraparound() {
    let (b, _) = delta_bytes(&rd(u64::MAX - 9, 0, 0), &rd(10, 1, 1), 1.0);
    assert_eq!(b, 20.0);
}

#[test]
fn multi_socket_totals_and_mock_backend() {
    let chans: Vec<Channel> = (0..2)
        .flat_map(|s| {
            (0..2).map(move |u| Channel {
                socket: s,
                umc: u,
                label: None,
            })
        })
        .collect();
    let mut tick = 0u64;
    let mut be = MockBackend {
        chans: chans.clone(),
        split: false,
        gen: Box::new(move || {
            tick += 1;
            (0..4)
                .map(|i| ChannelReading {
                    read: rd(tick * 1_000_000 * (i + 1), tick, tick),
                    write: None,
                })
                .collect()
        }),
    };
    let mut s = Sampler::new(be.channels().to_vec(), be.split_rw(), 64.0, None);
    let t0 = Instant::now();
    s.push(t0, be.read().unwrap());
    let snap = s
        .push(t0 + Duration::from_secs(1), be.read().unwrap())
        .unwrap();
    assert_eq!(snap.sockets.len(), 2);
    assert!(snap.system_read_mbs.is_none());
    assert_eq!(snap.sockets[0].total_mbs, 64.0 * 3.0);
    assert_eq!(snap.sockets[1].total_mbs, 64.0 * 7.0);
    assert_eq!(snap.system_total_mbs, 64.0 * 10.0);
    let csv_h = amd_pcm::render::csv::header(&snap);
    assert!(csv_h.contains("SKT1Ch1Total"));
    let prom = amd_pcm::render::prom::exposition(&snap);
    assert!(prom.contains("dir=\"total\""));
}
