//! Compact view: one line per channel with read/write bars and a total-bandwidth sparkline.
use super::Header;
use crate::sampler::Snapshot;
use std::collections::{HashMap, VecDeque};

const SPARK: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const HIST: usize = 30;

pub struct BarView {
    hist: HashMap<(usize, usize), VecDeque<f64>>,
    peak: Option<f64>,
}

fn bar(v: f64, max: f64, width: usize) -> String {
    let fill = if max > 0.0 {
        ((v / max) * width as f64).round().clamp(0.0, width as f64) as usize
    } else {
        0
    };
    format!("{}{}", "█".repeat(fill), "░".repeat(width - fill))
}

impl BarView {
    pub fn new(peak_mbs: Option<f64>) -> Self {
        Self {
            hist: HashMap::new(),
            peak: peak_mbs,
        }
    }

    pub fn render(&mut self, h: &Header, s: &Snapshot) -> String {
        let max = self
            .peak
            .unwrap_or_else(|| s.channels.iter().map(|c| c.total_mbs).fold(1.0, f64::max));
        let mut out = format!(
            "\n amd-pcm-memory {} — {} · {} · scale = {:.0} MB/s per channel\n\n",
            env!("CARGO_PKG_VERSION"),
            h.cpu,
            h.mem,
            max
        );
        for c in &s.channels {
            let hist = self.hist.entry((c.socket, c.channel)).or_default();
            hist.push_back(c.total_mbs);
            while hist.len() > HIST {
                hist.pop_front();
            }
            let spark: String = hist
                .iter()
                .map(|v| SPARK[((v / max) * 7.0).round().clamp(0.0, 7.0) as usize])
                .collect();
            let name = format!(
                "S{} Ch{}{}",
                c.socket,
                c.channel,
                c.label
                    .as_ref()
                    .map(|l| format!(" [{l}]"))
                    .unwrap_or_default()
            );
            match (c.read_mbs, c.write_mbs) {
                (Some(r), Some(w)) => out.push_str(&format!(
                    " {:<11} R {} {:>8.0}  W {} {:>8.0}  {:>5.1}%  {}\n",
                    name,
                    bar(r, max, 16),
                    r,
                    bar(w, max, 16),
                    w,
                    c.util_pct.unwrap_or(0.0),
                    spark
                )),
                _ => out.push_str(&format!(
                    " {:<11} T {} {:>8.0}  {:>5.1}%  {}\n",
                    name,
                    bar(c.total_mbs, max, 34),
                    c.total_mbs,
                    c.util_pct.unwrap_or(0.0),
                    spark
                )),
            }
        }
        out.push_str(&format!(
            "\n System  R {:>10.0}  W {:>10.0}  Total {:>10.0} MB/s\n",
            s.system_read_mbs.unwrap_or(f64::NAN),
            s.system_write_mbs.unwrap_or(f64::NAN),
            s.system_total_mbs
        ));
        out
    }
}
