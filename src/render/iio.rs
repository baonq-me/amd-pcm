//! amd-pcm-iio console view: one row per device grouped by root complex, a two-way bar
//! (CPU→Dev grows left, Dev→CPU grows right), a link gauge and a 60 s sparkline.
use super::term::{self, Style, BLUE, BOLD, DIM, ORANGE, RED, YELLOW};
use crate::io::{IoDeviceRate, IoSnapshot};
use std::collections::{HashMap, VecDeque};
use std::fmt::Write;

pub struct IioHeader {
    pub cpu: String,
    pub interval: f64,
}

/// Column budget per layout tier.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tier {
    Full,    // bars 12 + sparkline   (108 cols)
    NoSpark, // bars 12               (94)
    Small,   // bars 6                (82)
    NoBars,  // numbers only          (58)
    Compact, // one short line each
}

const SPARK_CELLS: usize = 12;
const SPARK_SECONDS: f64 = 60.0;
const NAME_W: usize = 21;

pub struct IioView {
    pub style: Style,
    pub width: usize,
    pub active_only: bool,
    pub sort_bw: bool,
    hist: HashMap<String, VecDeque<f64>>,
    peak_gpu: f64,
    peak_nic: f64,
}

impl IioView {
    pub fn new(style: Style, width: usize) -> Self {
        Self {
            style,
            width,
            active_only: false,
            sort_bw: false,
            hist: HashMap::new(),
            peak_gpu: 0.0,
            peak_nic: 0.0,
        }
    }

    fn tier(&self) -> Tier {
        match self.width {
            w if w >= 108 => Tier::Full,
            w if w >= 94 => Tier::NoSpark,
            w if w >= 82 => Tier::Small,
            w if w >= 58 => Tier::NoBars,
            _ => Tier::Compact,
        }
    }

    fn bar_cells(&self) -> usize {
        match self.tier() {
            Tier::Full | Tier::NoSpark => 12,
            Tier::Small => 6,
            _ => 0,
        }
    }

    /// Record one interval into the sparkline history (call once per snapshot).
    pub fn observe(&mut self, s: &IoSnapshot) {
        let keep = ((SPARK_SECONDS / s.interval_s.max(0.05)).ceil() as usize).max(SPARK_CELLS);
        for d in &s.devices {
            let h = self.hist.entry(d.bdf.clone()).or_default();
            h.push_back(d.total_mbs);
            while h.len() > keep {
                h.pop_front();
            }
        }
        self.peak_gpu = self.peak_gpu.max(s.gpu.total_mbs);
        self.peak_nic = self.peak_nic.max(s.nic.total_mbs);
    }

    fn sparkline(&self, d: &IoDeviceRate, interval: f64) -> String {
        let h = self.hist.get(&d.bdf);
        let per = ((SPARK_SECONDS / SPARK_CELLS as f64) / interval.max(0.05))
            .round()
            .max(1.0) as usize;
        let scale = d
            .capacity_mbs
            .unwrap_or_else(|| {
                h.map(|h| h.iter().cloned().fold(0.0, f64::max))
                    .unwrap_or(0.0)
            })
            .max(1e-9);
        let mut vals = vec![0.0; SPARK_CELLS];
        if let Some(h) = h {
            let v: Vec<f64> = h.iter().cloned().collect();
            for (k, slot) in vals.iter_mut().rev().enumerate() {
                let end = v.len().saturating_sub(k * per);
                let start = end.saturating_sub(per);
                if end > start {
                    let avg = v[start..end].iter().sum::<f64>() / (end - start) as f64;
                    // bidirectional total can exceed one direction's capacity
                    *slot = avg / scale;
                }
            }
        }
        term::spark(&vals, &self.style)
    }

    fn header_line(&self, hdr: &IioHeader, s: &IoSnapshot) -> String {
        let st = &self.style;
        let dot = st.paint(DIM, " · ");
        let srcs = if s.sources.is_empty() {
            st.paint(RED, "none")
        } else {
            s.sources
                .iter()
                .map(|x| st.paint(term::GREEN, x))
                .collect::<Vec<_>>()
                .join("+")
        };
        let left = format!(
            " {}{dot}{}{dot}interval {:.2} s{dot}sources {srcs}",
            st.paint(BOLD, "amd-pcm-iio"),
            hdr.cpu,
            hdr.interval
        );
        let clock = clock_hms(s.timestamp);
        let pad = self
            .width
            .saturating_sub(term::width(&left) + clock.len() + 1)
            .max(1);
        format!("{left}{}{}", " ".repeat(pad), st.paint(DIM, &clock))
    }

    fn column_header(&self) -> String {
        let st = &self.style;
        let cells = self.bar_cells();
        let mut h = format!("  {:<NAME_W$}{:<9}{:>9}", "Device", "BDF", "CPU→Dev");
        if cells > 0 {
            let (l, r) = if st.unicode {
                ("◀", "▶")
            } else {
                ("<", ">")
            };
            let _ = write!(
                h,
                " {l}{}{}{}{r}",
                st.hline(cells - 1),
                st.vline(),
                st.hline(cells - 1)
            );
        }
        let _ = write!(h, " {:>9}  {:<10}", "Dev→CPU", "Link");
        if self.tier() == Tier::Full {
            let _ = write!(h, "  {:<12}", "last 60 s");
        }
        st.paint(BOLD, h.trim_end())
    }

    fn device_row(&self, d: &IoDeviceRate, tree: &str, interval: f64) -> String {
        let st = &self.style;
        // idle: nothing measured, or only a small IOMMU trickle of unknown direction (idle
        // GPUs issue ~10k requests/s, below the level at which NVML is polled)
        let idle = d.total_mbs < 0.05
            || (d.h2d_mbs.is_none() && d.total_range_mbs.is_some_and(|(_, hi)| hi < 16.0));
        let name = term::truncate(&format!("{tree} {} {}", d.kind_label(), d.name), NAME_W - 1);
        let name = format!("{name:<NAME_W$}");
        let bdf = format!("{:<9}", d.bdf.get(5..).unwrap_or(&d.bdf));
        let num = |v: Option<f64>| match v {
            Some(x) => format!("{x:>9.1}"),
            None => format!("{:>9}", "—"),
        };
        let cells = self.bar_cells();
        let cap = d.capacity_mbs.unwrap_or(0.0);
        let frac = |v: Option<f64>| {
            if cap > 0.0 {
                v.unwrap_or(0.0) / cap
            } else {
                0.0
            }
        };
        let bars = if cells == 0 {
            String::new()
        } else if !idle && d.h2d_mbs.is_none() && d.total_mbs > 0.0 {
            // direction unknown (IOMMU only): show the estimated range in the bar area
            let txt = match d.total_range_mbs {
                Some((lo, hi)) => format!("≈{lo:.0}–{hi:.0} total"),
                None => format!("≈{:.0} total", d.total_mbs),
            };
            let w = cells * 2 + 1;
            format!(
                " {}",
                st.paint(DIM, &format!("{:^w$}", term::truncate(&txt, w)))
            )
        } else if idle {
            format!(
                " {}{}{}",
                " ".repeat(cells),
                st.paint(DIM, st.vline()),
                " ".repeat(cells)
            )
        } else {
            format!(
                " {}{}{}",
                st.paint(BLUE, &term::bar_left(frac(d.h2d_mbs), cells, st)),
                st.paint(DIM, st.vline()),
                st.paint(ORANGE, &term::bar_right(frac(d.d2h_mbs), cells, st))
            )
        };
        let gauge = if idle {
            let plain = Style {
                color: false,
                ..*st
            };
            st.paint(DIM, &term::gauge(Some(0.0), &plain))
        } else {
            term::gauge(d.util_pct, st)
        };
        let gauge = term::pad_right(&gauge, 10);
        let flag = if d.disagree {
            st.paint(RED, "!")
        } else {
            " ".into()
        };
        let src = st.paint(DIM, &d.sources);
        let spark = if self.tier() == Tier::Full {
            let s = self.sparkline(d, interval);
            let c = if idle {
                DIM
            } else if d.d2h_mbs.unwrap_or(0.0) > d.h2d_mbs.unwrap_or(0.0) {
                ORANGE
            } else {
                BLUE
            };
            format!("  {} ", st.paint(c, &s))
        } else {
            "  ".into()
        };
        if idle {
            format!(
                "  {}{}{}{}{}{}{flag}{src}",
                st.paint(DIM, &format!("{name}{bdf}{}", num(d.h2d_mbs))),
                bars,
                st.paint(DIM, &format!(" {}", num(d.d2h_mbs))),
                "  ",
                gauge,
                spark
            )
        } else {
            format!(
                "  {name}{}{}{} {}  {gauge}{spark}{flag}{src}",
                st.paint(DIM, &bdf),
                st.paint(BLUE, &num(d.h2d_mbs)),
                bars,
                st.paint(ORANGE, &num(d.d2h_mbs)),
            )
        }
    }

    fn compact_row(&self, d: &IoDeviceRate) -> String {
        let f = |v: Option<f64>| v.map(|x| format!("{x:.0}")).unwrap_or_else(|| "—".into());
        let flag = if d.disagree { " !" } else { "" };
        format!(
            "  {} {} {} →{} ←{} {}{flag}",
            d.kind_label(),
            term::truncate(&d.name, 14),
            d.bdf.get(5..).unwrap_or(&d.bdf),
            f(d.h2d_mbs),
            f(d.d2h_mbs),
            d.util_pct.map(|p| format!("{p:.0}%")).unwrap_or_default()
        )
    }

    /// Render one frame. `dram` = (read MB/s, write MB/s) when the memory backend is open.
    pub fn render(&self, hdr: &IioHeader, s: &IoSnapshot, dram: Option<(f64, f64)>) -> String {
        let st = &self.style;
        let mut o = String::new();
        let w = self.width.min(160);
        let rule_w = match self.tier() {
            Tier::Full => 108,
            Tier::NoSpark => 94,
            Tier::Small => 82,
            Tier::NoBars => 58,
            Tier::Compact => w,
        }
        .min(w);
        let rule = st.paint(DIM, &st.hline(rule_w));
        let _ = writeln!(o, "{}", self.header_line(hdr, s));
        let _ = writeln!(o, "{rule}");
        if self.tier() != Tier::Compact {
            let _ = writeln!(o, "{}", self.column_header());
            let _ = writeln!(o, "{rule}");
        }
        let shown: Vec<&IoDeviceRate> = s
            .devices
            .iter()
            .filter(|d| !self.active_only || d.total_mbs >= 0.05)
            .collect();
        if self.sort_bw {
            let mut v = shown.clone();
            v.sort_by(|a, b| b.total_mbs.total_cmp(&a.total_mbs));
            for d in v {
                let _ = writeln!(o, "{}", self.row(d, "·", s.interval_s));
            }
        } else {
            for r in &s.roots {
                let mine: Vec<&&IoDeviceRate> = shown.iter().filter(|d| d.root == r.root).collect();
                if mine.is_empty() {
                    continue;
                }
                let mut line = format!("  RC {}", r.root);
                if let Some(i) = r.iommu {
                    let _ = write!(line, " · amd_iommu_{i}");
                }
                if let Some(n) = mine.iter().find_map(|d| d.numa) {
                    let _ = write!(line, " · NUMA {n}");
                }
                if let Some(oth) = r.other_requests_per_s {
                    // unlisted devices (NVMe, USB, SATA…) at the 64–128 B/request midpoint
                    let mbs = oth * 96.0 / 1e6;
                    if mbs >= 1.0 {
                        let _ = write!(line, " · other DMA ≈{mbs:.0} MB/s");
                    }
                }
                let _ = writeln!(o, "{}", st.paint(DIM, &line));
                for (k, d) in mine.iter().enumerate() {
                    let last = k + 1 == mine.len();
                    let tree = match (st.unicode, last) {
                        (true, true) => "└",
                        (true, false) => "├",
                        (false, true) => "`-",
                        (false, false) => "|-",
                    };
                    let _ = writeln!(o, "{}", self.row(d, tree, s.interval_s));
                }
            }
        }
        let _ = writeln!(o, "{rule}");
        let tot = |label: &str, t: &crate::io::IoTotals, peak: f64| {
            format!(
                "  {}{}  {}  = {}     {}{:.1}",
                st.paint(BOLD, &format!("{label:<9}")),
                st.paint(BLUE, &format!("→ {:>9.1}", t.h2d_mbs)),
                st.paint(ORANGE, &format!("← {:>9.1}", t.d2h_mbs)),
                st.paint(BOLD, &format!("{:>9.1} MB/s", t.total_mbs)),
                st.paint(DIM, "peak this run "),
                peak
            )
        };
        let has = |nic: bool| {
            s.devices
                .iter()
                .any(|d| (d.kind == crate::pcie::DevKind::Nic) == nic)
        };
        if has(false) {
            let _ = writeln!(o, "{}", tot("CPU↔GPU", &s.gpu, self.peak_gpu));
        }
        if has(true) {
            let _ = writeln!(o, "{}", tot("CPU↔NIC", &s.nic, self.peak_nic));
        }
        if let Some((r, wr)) = dram {
            let io = s.gpu.total_mbs + s.nic.total_mbs;
            let dram_t = r + wr;
            let mut line = format!(
                "  {}read {r:>9.1}  write {wr:>9.1}",
                st.paint(BOLD, &format!("{:<9}", "DRAM"))
            );
            if dram_t > 1.0 && self.bar_cells() > 0 {
                let share = (io / dram_t).min(1.0);
                let _ = write!(
                    line,
                    "{}{} {}",
                    st.paint(DIM, "   IO share of DRAM traffic "),
                    st.paint(YELLOW, &term::bar_right(share, 20, st)),
                    st.paint(YELLOW, &format!("{:.0}%", share * 100.0))
                );
            }
            let _ = writeln!(o, "{line}");
        }
        let _ = writeln!(o, "{rule}");
        if self.tier() != Tier::Compact {
            let blk = if st.unicode { "█" } else { "#" };
            let _ = writeln!(
                o,
                "  {}{}{}{}",
                st.paint(BLUE, &format!("{blk} CPU→Dev")),
                st.paint(DIM, " (device reads host memory)   "),
                st.paint(ORANGE, &format!("{blk} Dev→CPU")),
                st.paint(DIM, " (device writes)   bars scale to link/port capacity")
            );
            let _ = writeln!(
                o,
                "  {}{}{}{}{}{}{}{}",
                st.paint(DIM, "link "),
                st.paint(term::GREEN, "<60%"),
                st.paint(DIM, " · "),
                st.paint(YELLOW, "60–85%"),
                st.paint(DIM, " · "),
                st.paint(RED, ">85%"),
                st.paint(RED, "   !"),
                st.paint(
                    DIM,
                    " IOMMU and device disagree   I IOMMU · N NVML · A amdgpu · D netdev"
                )
            );
        }
        o
    }

    fn row(&self, d: &IoDeviceRate, tree: &str, interval: f64) -> String {
        match self.tier() {
            Tier::Compact => self.compact_row(d),
            _ => self.device_row(d, tree, interval),
        }
    }
}

impl IoDeviceRate {
    pub fn kind_label(&self) -> &'static str {
        self.kind.label()
    }
}

fn clock_hms(ts: f64) -> String {
    let t = ts as i64 as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// CSV: one header row, then one row per interval.
pub fn csv_header(s: &IoSnapshot) -> String {
    let mut h = String::from("Timestamp,Interval(s)");
    for d in &s.devices {
        let b = d.bdf.get(5..).unwrap_or(&d.bdf);
        let _ = write!(
            h,
            ",{b} {k} H2D(MB/s),{b} {k} D2H(MB/s),{b} {k} Total(MB/s),{b} {k} IOMMU req/s",
            k = d.kind_label()
        );
    }
    h.push_str(
        ",GPU H2D(MB/s),GPU D2H(MB/s),GPU Total(MB/s),NIC H2D(MB/s),NIC D2H(MB/s),NIC Total(MB/s)",
    );
    h
}

pub fn csv_row(s: &IoSnapshot) -> String {
    let f = |v: Option<f64>| v.map(|x| format!("{x:.2}")).unwrap_or_default();
    let mut r = format!("{:.3},{:.3}", s.timestamp, s.interval_s);
    for d in &s.devices {
        let _ = write!(
            r,
            ",{},{},{:.2},{}",
            f(d.h2d_mbs),
            f(d.d2h_mbs),
            d.total_mbs,
            d.iommu_requests_per_s
                .map(|x| format!("{x:.0}"))
                .unwrap_or_default()
        );
    }
    let _ = write!(
        r,
        ",{:.2},{:.2},{:.2},{:.2},{:.2},{:.2}",
        s.gpu.h2d_mbs,
        s.gpu.d2h_mbs,
        s.gpu.total_mbs,
        s.nic.h2d_mbs,
        s.nic.d2h_mbs,
        s.nic.total_mbs
    );
    r
}

/// Compact block appended under amd-pcm-memory's DRAM table (`-io`).
pub fn memory_block(s: &IoSnapshot, st: &Style) -> String {
    let mut o = String::new();
    let blk = |label: &str, t: &crate::io::IoTotals| {
        format!(
            "  {}{}  {}  = {}",
            st.paint(BOLD, &format!("{label:<9}")),
            st.paint(BLUE, &format!("→ {:>9.1}", t.h2d_mbs)),
            st.paint(ORANGE, &format!("← {:>9.1}", t.d2h_mbs)),
            st.paint(BOLD, &format!("{:>9.1} MB/s", t.total_mbs)),
        )
    };
    let _ = writeln!(o, "{}", blk("CPU↔GPU", &s.gpu));
    let _ = writeln!(o, "{}", blk("CPU↔NIC", &s.nic));
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{IoRootRate, IoTotals};
    use crate::pcie::DevKind;

    fn dev(bdf: &str, kind: DevKind, h: Option<f64>, d: Option<f64>, cap: f64) -> IoDeviceRate {
        let total = h.unwrap_or(0.0) + d.unwrap_or(0.0);
        IoDeviceRate {
            bdf: bdf.into(),
            kind,
            name: "RTX 4090".into(),
            root: "0000:40".into(),
            iommu: Some(1),
            numa: None,
            link: "G4x16".into(),
            capacity_mbs: Some(cap),
            h2d_mbs: h,
            d2h_mbs: d,
            total_mbs: total,
            total_range_mbs: None,
            util_pct: Some(h.unwrap_or(0.0).max(d.unwrap_or(0.0)) / cap * 100.0),
            iommu_requests_per_s: Some(1.0),
            device_h2d_raw_mbs: None,
            device_d2h_raw_mbs: None,
            sources: "I+N".into(),
            disagree: false,
        }
    }

    fn snap() -> IoSnapshot {
        IoSnapshot {
            timestamp: 0.0,
            interval_s: 1.0,
            sources: vec!["IOMMU".into(), "NVML".into()],
            devices: vec![
                dev(
                    "0000:41:00.0",
                    DevKind::Gpu,
                    Some(24390.2),
                    Some(12.4),
                    31508.0,
                ),
                dev("0000:42:00.0", DevKind::Gpu, Some(0.0), Some(0.0), 31508.0),
            ],
            roots: vec![IoRootRate {
                root: "0000:40".into(),
                iommu: Some(1),
                h2d_mbs: 24390.2,
                d2h_mbs: 12.4,
                total_mbs: 24402.6,
                iommu_requests_per_s: Some(2.0),
                other_requests_per_s: Some(0.0),
            }],
            gpu: IoTotals {
                h2d_mbs: 24390.2,
                d2h_mbs: 12.4,
                total_mbs: 24402.6,
            },
            nic: IoTotals::default(),
        }
    }

    #[test]
    fn rows_align_in_every_tier() {
        for (w, uni) in [
            (120, true),
            (100, true),
            (85, true),
            (70, true),
            (40, true),
            (120, false),
        ] {
            let st = Style {
                color: false,
                unicode: uni,
            };
            let mut v = IioView::new(st, w);
            let s = snap();
            v.observe(&s);
            let out = v.render(
                &IioHeader {
                    cpu: "CPU".into(),
                    interval: 1.0,
                },
                &s,
                None,
            );
            let rows: Vec<&str> = out.lines().filter(|l| l.contains(":00.0")).collect();
            assert_eq!(rows.len(), 2, "{out}");
            if w >= 58 {
                // the two rows (busy + idle) must have identical column layout
                let a = term::width(rows[0].trim_end());
                let b = term::width(rows[1].trim_end());
                assert_eq!(a, b, "w={w}\n{out}");
            }
        }
    }

    #[test]
    fn colour_does_not_change_layout() {
        let s = snap();
        let mut plain = IioView::new(
            Style {
                color: false,
                unicode: true,
            },
            120,
        );
        let mut col = IioView::new(
            Style {
                color: true,
                unicode: true,
            },
            120,
        );
        plain.observe(&s);
        col.observe(&s);
        let h = IioHeader {
            cpu: "CPU".into(),
            interval: 1.0,
        };
        let a = plain.render(&h, &s, Some((30000.0, 28000.0)));
        let b = col.render(&h, &s, Some((30000.0, 28000.0)));
        assert!(b.contains("\x1b["));
        let strip = |t: &str| t.lines().map(term::width).collect::<Vec<_>>();
        assert_eq!(strip(&a), strip(&b));
    }

    #[test]
    fn background_trickle_renders_as_idle() {
        let mut s = snap();
        let d = &mut s.devices[1];
        d.h2d_mbs = None;
        d.d2h_mbs = None;
        d.total_mbs = 0.96;
        d.total_range_mbs = Some((0.64, 1.28));
        let v = IioView::new(
            Style {
                color: false,
                unicode: true,
            },
            120,
        );
        let out = v.render(
            &IioHeader {
                cpu: "CPU".into(),
                interval: 1.0,
            },
            &s,
            None,
        );
        let row = out.lines().find(|l| l.contains("42:00.0")).unwrap();
        assert!(!row.contains("total"), "{row}");
        // a real unknown-direction load still shows its range
        let d = &mut s.devices[1];
        d.total_mbs = 960.0;
        d.total_range_mbs = Some((640.0, 1280.0));
        let out = v.render(
            &IioHeader {
                cpu: "CPU".into(),
                interval: 1.0,
            },
            &s,
            None,
        );
        let row = out.lines().find(|l| l.contains("42:00.0")).unwrap();
        assert!(row.contains("≈640–1280 total"), "{row}");
    }

    #[test]
    fn csv_columns_match() {
        let s = snap();
        let h = csv_header(&s).split(',').count();
        let r = csv_row(&s).split(',').count();
        assert_eq!(h, r);
    }
}
