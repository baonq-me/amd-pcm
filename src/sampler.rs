//! Turns cumulative counter readings into MB/s per channel, socket and system.
use crate::backend::{Channel, ChannelReading};
use crate::pmu::Reading;
use serde::Serialize;
use std::time::Instant;

#[derive(Debug, Clone, Serialize)]
pub struct ChannelRate {
    pub socket: usize,
    pub channel: usize,
    pub label: Option<String>,
    pub read_mbs: Option<f64>,
    pub write_mbs: Option<f64>,
    pub total_mbs: f64,
    pub util_pct: Option<f64>,
    /// fraction of the interval the counters were actually running (1.0 = no multiplexing)
    pub coverage: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SocketRate {
    pub socket: usize,
    pub read_mbs: Option<f64>,
    pub write_mbs: Option<f64>,
    pub total_mbs: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub timestamp: f64,
    pub interval_s: f64,
    pub split_rw: bool,
    pub channels: Vec<ChannelRate>,
    pub sockets: Vec<SocketRate>,
    pub system_read_mbs: Option<f64>,
    pub system_write_mbs: Option<f64>,
    pub system_total_mbs: f64,
}

/// Bytes counted between two readings, scaled for multiplexing; also returns coverage.
pub fn delta_bytes(prev: &Reading, cur: &Reading, bytes_per_count: f64) -> (f64, f64) {
    let dv = cur.value.wrapping_sub(prev.value) as f64;
    let de = cur.enabled.saturating_sub(prev.enabled) as f64;
    let dr = cur.running.saturating_sub(prev.running) as f64;
    if dr <= 0.0 || de <= 0.0 {
        return (0.0, 0.0);
    }
    (dv * (de / dr) * bytes_per_count, (dr / de).min(1.0))
}

pub struct Sampler {
    channels: Vec<Channel>,
    split: bool,
    bytes_per_count: f64,
    peak_mbs: Option<f64>,
    prev: Option<(Instant, Vec<ChannelReading>)>,
    first: Option<(Instant, Vec<ChannelReading>)>,
}

impl Sampler {
    pub fn new(
        channels: Vec<Channel>,
        split: bool,
        bytes_per_count: f64,
        peak_mbs: Option<f64>,
    ) -> Self {
        Self {
            channels,
            split,
            bytes_per_count,
            peak_mbs,
            prev: None,
            first: None,
        }
    }

    /// Feed a new reading; returns a snapshot for the interval since the previous one.
    pub fn push(&mut self, now: Instant, cur: Vec<ChannelReading>) -> Option<Snapshot> {
        let snap = self
            .prev
            .as_ref()
            .map(|(t, p)| self.compute(now.duration_since(*t).as_secs_f64(), p, &cur));
        if self.first.is_none() {
            self.first = Some((now, cur.clone()));
        }
        self.prev = Some((now, cur));
        snap
    }

    /// Average over everything since the first reading.
    pub fn overall(&self) -> Option<Snapshot> {
        let (t0, f) = self.first.as_ref()?;
        let (t1, l) = self.prev.as_ref()?;
        let dt = t1.duration_since(*t0).as_secs_f64();
        (dt > 0.0).then(|| self.compute(dt, f, l))
    }

    pub fn compute(&self, dt: f64, prev: &[ChannelReading], cur: &[ChannelReading]) -> Snapshot {
        let dt = dt.max(1e-9);
        let mut channels = Vec::with_capacity(self.channels.len());
        for (i, ch) in self.channels.iter().enumerate() {
            let (rb, rc) = delta_bytes(&prev[i].read, &cur[i].read, self.bytes_per_count);
            let (wb, wc) = match (&prev[i].write, &cur[i].write) {
                (Some(p), Some(c)) => {
                    let (b, c) = delta_bytes(p, c, self.bytes_per_count);
                    (Some(b), c)
                }
                _ => (None, rc),
            };
            let r = rb / dt / 1e6;
            let w = wb.map(|b| b / dt / 1e6);
            let total = r + w.unwrap_or(0.0);
            channels.push(ChannelRate {
                socket: ch.socket,
                channel: ch.umc,
                label: ch.label.clone(),
                read_mbs: if self.split { Some(r) } else { None },
                write_mbs: if self.split { w } else { None },
                total_mbs: total,
                util_pct: self.peak_mbs.map(|p| 100.0 * total / p),
                coverage: rc.min(wc),
            });
        }
        let mut sockets: Vec<SocketRate> = Vec::new();
        for c in &channels {
            match sockets.iter_mut().find(|s| s.socket == c.socket) {
                Some(s) => {
                    s.read_mbs = add(s.read_mbs, c.read_mbs);
                    s.write_mbs = add(s.write_mbs, c.write_mbs);
                    s.total_mbs += c.total_mbs;
                }
                None => sockets.push(SocketRate {
                    socket: c.socket,
                    read_mbs: c.read_mbs,
                    write_mbs: c.write_mbs,
                    total_mbs: c.total_mbs,
                }),
            }
        }
        let sum = |f: fn(&SocketRate) -> Option<f64>| -> Option<f64> {
            sockets.iter().map(f).sum::<Option<f64>>()
        };
        Snapshot {
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0),
            interval_s: dt,
            split_rw: self.split,
            system_read_mbs: sum(|s| s.read_mbs),
            system_write_mbs: sum(|s| s.write_mbs),
            system_total_mbs: sockets.iter().map(|s| s.total_mbs).fold(0.0, |a, b| a + b),
            channels,
            sockets,
        }
    }
}

fn add(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x + y),
        _ => None,
    }
}
