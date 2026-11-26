//! pcm-memory compatible box layout: sockets in pairs, per-channel reads/writes, node and system totals.
use super::Header;
use crate::sampler::{ChannelRate, Snapshot};

const DASH: &str = "|---------------------------------------|";

fn cell(s: &str) -> String {
    format!("|-- {:<33} --|", s)
}
fn blank() -> String {
    format!("|{:39}|", "")
}

fn chan_lines(c: &ChannelRate, show_util: bool) -> Vec<String> {
    let mut v = Vec::new();
    match (c.read_mbs, c.write_mbs) {
        (Some(r), Some(w)) => {
            v.push(cell(&format!(
                "Mem Ch {:>2}: Reads (MB/s): {:>8.2}",
                c.channel, r
            )));
            v.push(cell(&format!("           Writes(MB/s): {:>8.2}", w)));
        }
        _ => v.push(cell(&format!(
            "Mem Ch {:>2}: Total (MB/s): {:>8.2}",
            c.channel, c.total_mbs
        ))),
    }
    if show_util {
        if let Some(u) = c.util_pct {
            v.push(cell(&format!("           Util  (%)   : {:>8.2}", u)));
        }
    }
    v
}

fn socket_column(snap: &Snapshot, socket: usize, show_util: bool) -> Vec<String> {
    let mut v = vec![
        DASH.to_string(),
        cell(&format!("           Socket {:>2}", socket)),
        DASH.to_string(),
    ];
    v.push(cell("    Memory Channel Monitoring"));
    v.push(DASH.to_string());
    for c in snap.channels.iter().filter(|c| c.socket == socket) {
        v.extend(chan_lines(c, show_util));
    }
    if let Some(s) = snap.sockets.iter().find(|s| s.socket == socket) {
        if let (Some(r), Some(w)) = (s.read_mbs, s.write_mbs) {
            v.push(cell(&format!(
                "NODE {} Mem Read (MB/s) : {:>8.2}",
                socket, r
            )));
            v.push(cell(&format!(
                "NODE {} Mem Write(MB/s) : {:>8.2}",
                socket, w
            )));
        }
        v.push(cell(&format!(
            "NODE {} Memory (MB/s)   : {:>8.2}",
            socket, s.total_mbs
        )));
    }
    v.push(DASH.to_string());
    v
}

pub fn render(h: &Header, snap: &Snapshot, show_util: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "\n amd-pcm-memory {} — {} ({})\n",
        env!("CARGO_PKG_VERSION"),
        h.cpu,
        h.gen
    ));
    out.push_str(&format!(
        " Interval {:.3} s · {} · {} · backend: {}\n",
        snap.interval_s, h.mem, h.populated, h.backend
    ));
    if !h.channel_map.is_empty() {
        out.push_str(&format!(" Channel map: {}\n", h.channel_map));
    }
    let low_cov = snap.channels.iter().map(|c| c.coverage).fold(1.0, f64::min);
    if low_cov < 0.999 {
        out.push_str(&format!(
            " (counters multiplexed: {:.0}% sampling, values scaled)\n",
            low_cov * 100.0
        ));
    }
    out.push('\n');
    let sockets: Vec<usize> = snap.sockets.iter().map(|s| s.socket).collect();
    for pair in sockets.chunks(2) {
        let left = socket_column(snap, pair[0], show_util);
        let right = pair.get(1).map(|s| socket_column(snap, *s, show_util));
        let n = left.len().max(right.as_ref().map_or(0, |r| r.len()));
        for i in 0..n {
            let l = left.get(i).cloned().unwrap_or_else(blank);
            match &right {
                Some(r) => out.push_str(&format!(
                    "{}{}\n",
                    l,
                    r.get(i).cloned().unwrap_or_else(blank)
                )),
                None => out.push_str(&format!("{}\n", l)),
            }
        }
    }
    let wide = sockets.len() > 1;
    let sys = |wide_label: &str, narrow_label: &str, v: f64| -> String {
        if wide {
            format!("|-- {:>44}: {:>14.2}{:14} --|\n", wide_label, v, "")
        } else {
            cell(&format!("{:<23}: {:>8.2}", narrow_label, v)) + "\n"
        }
    };
    out.push_str(&if wide {
        format!("{DASH}{DASH}\n")
    } else {
        format!("{DASH}\n")
    });
    if let (Some(r), Some(w)) = (snap.system_read_mbs, snap.system_write_mbs) {
        out.push_str(&sys(
            "System DRAM Read Throughput(MB/s)",
            "System Read  (MB/s)",
            r,
        ));
        out.push_str(&sys(
            "System DRAM Write Throughput(MB/s)",
            "System Write (MB/s)",
            w,
        ));
    }
    out.push_str(&sys(
        "System DRAM Memory Throughput(MB/s)",
        "System Memory(MB/s)",
        snap.system_total_mbs,
    ));
    out.push_str(&if wide {
        format!("{DASH}{DASH}\n")
    } else {
        format!("{DASH}\n")
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampler::SocketRate;

    pub fn sample_snapshot(sockets: usize) -> Snapshot {
        let mut channels = Vec::new();
        let mut srates = Vec::new();
        for s in 0..sockets {
            for ch in [0, 3, 5, 6] {
                channels.push(ChannelRate {
                    socket: s,
                    channel: ch,
                    label: None,
                    read_mbs: Some(9214.37),
                    write_mbs: Some(3105.82),
                    total_mbs: 12320.19,
                    util_pct: Some(48.13),
                    coverage: 1.0,
                });
            }
            srates.push(SocketRate {
                socket: s,
                read_mbs: Some(36857.48),
                write_mbs: Some(12423.28),
                total_mbs: 49280.76,
            });
        }
        Snapshot {
            timestamp: 0.0,
            interval_s: 1.0,
            split_rw: true,
            channels,
            sockets: srates,
            system_read_mbs: Some(36857.48 * sockets as f64),
            system_write_mbs: Some(12423.28 * sockets as f64),
            system_total_mbs: 49280.76 * sockets as f64,
        }
    }

    #[test]
    fn every_box_line_has_pcm_width() {
        for n in [1, 2, 3] {
            let s = render(&Header::default(), &sample_snapshot(n), true);
            for line in s.lines().filter(|l| l.starts_with('|')) {
                let w = line.chars().count();
                assert!(w == 41 || w == 82, "bad width {w}: {line}");
            }
        }
    }

    #[test]
    fn has_pcm_labels() {
        let s = render(&Header::default(), &sample_snapshot(1), true);
        assert!(
            s.contains("|-- Mem Ch  0: Reads (MB/s):  9214.37 --|"),
            "{s}"
        );
        assert!(s.contains("NODE 0 Mem Read (MB/s) : 36857.48"));
    }
}
