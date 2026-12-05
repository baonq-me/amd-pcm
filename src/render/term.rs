//! Small terminal glyph helpers shared by the visual console views: ⅛-cell bars, gauges,
//! sparklines and ANSI colour, each with an ASCII / no-colour fallback.
use std::io::IsTerminal;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub color: bool,
    pub unicode: bool,
}

pub const BLUE: &str = "38;5;75";
pub const ORANGE: &str = "38;5;208";
pub const GREEN: &str = "32";
pub const YELLOW: &str = "33";
pub const RED: &str = "1;31";
pub const DIM: &str = "38;5;244";
pub const BOLD: &str = "1";

impl Style {
    pub fn plain() -> Self {
        Self {
            color: false,
            unicode: true,
        }
    }
    /// Colour only on a TTY without NO_COLOR; Unicode unless the locale is not UTF-8.
    pub fn detect(no_color: bool, ascii: bool) -> Self {
        let tty = std::io::stdout().is_terminal();
        let env_nc = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let loc = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
            .unwrap_or_default()
            .to_ascii_uppercase();
        let utf8 = loc.is_empty() || loc.contains("UTF-8") || loc.contains("UTF8");
        Self {
            color: tty && !env_nc && !no_color,
            unicode: utf8 && !ascii,
        }
    }
    pub fn paint(&self, code: &str, s: &str) -> String {
        if self.color && !s.is_empty() {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    pub fn vline(&self) -> &'static str {
        if self.unicode {
            "│"
        } else {
            "|"
        }
    }
    pub fn hline(&self, n: usize) -> String {
        (if self.unicode { "─" } else { "-" }).repeat(n)
    }
}

const EIGHTHS: [&str; 9] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];

fn clamp01(f: f64) -> f64 {
    if f.is_finite() {
        f.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Bar growing to the right, left-aligned, exactly `cells` wide.
pub fn bar_right(frac: f64, cells: usize, st: &Style) -> String {
    let u = clamp01(frac) * cells as f64;
    let (s, used) = if st.unicode {
        let mut full = u.floor() as usize;
        let mut rem = ((u - full as f64) * 8.0).round() as usize;
        if rem == 8 {
            full += 1;
            rem = 0;
        }
        let full = full.min(cells);
        let mut s = "█".repeat(full);
        let mut used = full;
        if rem > 0 && full < cells {
            s.push_str(EIGHTHS[rem]);
            used += 1;
        }
        (s, used)
    } else {
        let n = (u.round() as usize).min(cells);
        ("#".repeat(n), n)
    };
    format!("{s}{}", " ".repeat(cells - used))
}

/// Bar growing to the left, right-aligned (half-cell resolution: no left-partial glyphs).
pub fn bar_left(frac: f64, cells: usize, st: &Style) -> String {
    let halves = (clamp01(frac) * cells as f64 * 2.0).round() as usize;
    let full = (halves / 2).min(cells);
    let half = halves % 2 == 1 && full < cells;
    let (blk, hb) = if st.unicode {
        ("█", "▐")
    } else {
        ("#", "#")
    };
    let used = full + half as usize;
    format!(
        "{}{}{}",
        " ".repeat(cells - used),
        if half { hb } else { "" },
        blk.repeat(full)
    )
}

pub fn util_color(pct: f64) -> &'static str {
    if pct < 60.0 {
        GREEN
    } else if pct <= 85.0 {
        YELLOW
    } else {
        RED
    }
}

/// 5-cell gauge + percent, e.g. "███▉░  77%" (10 columns) or "[###.] 77%" in ASCII.
pub fn gauge(pct: Option<f64>, st: &Style) -> String {
    let Some(p) = pct else {
        return format!("{:>10}", "n/a");
    };
    let c = util_color(p);
    let pct_s = format!("{:>4}", format!("{:.0}%", p.min(999.0)));
    if st.unicode {
        let b = bar_right(p / 100.0, 5, st).replace(' ', "░");
        format!("{} {}", st.paint(c, &b), st.paint(c, &pct_s))
    } else {
        let n = ((p / 100.0).clamp(0.0, 1.0) * 4.0).round() as usize;
        let b = format!("{}{}", "#".repeat(n), ".".repeat(4 - n));
        format!("{}{}", st.paint(c, &format!("[{b}]")), st.paint(c, &pct_s))
    }
}

/// Sparkline of values already normalised to 0..1.
pub fn spark(vals: &[f64], st: &Style) -> String {
    const U: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    const A: [char; 5] = ['_', '.', '-', '=', '#'];
    vals.iter()
        .map(|v| {
            let v = clamp01(*v);
            if st.unicode {
                U[((v * 7.999) as usize).min(7)]
            } else {
                A[((v * 4.999) as usize).min(4)]
            }
        })
        .collect()
}

/// Display width in terminal columns (all glyphs used here are single-width).
pub fn width(s: &str) -> usize {
    let mut w = 0;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            if c == 'm' {
                esc = false;
            }
            continue;
        }
        if c == '\x1b' {
            esc = true;
            continue;
        }
        w += 1;
    }
    w
}

pub fn pad_right(s: &str, w: usize) -> String {
    let n = width(s);
    if n >= w {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(w - n))
    }
}

pub fn truncate(s: &str, w: usize) -> String {
    if s.chars().count() <= w {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(w.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const U: Style = Style {
        color: false,
        unicode: true,
    };
    const A: Style = Style {
        color: false,
        unicode: false,
    };

    #[test]
    fn bars_have_fixed_width() {
        for f in [0.0, 0.01, 0.33, 0.5, 0.77, 0.999, 1.0, 2.0, f64::NAN] {
            assert_eq!(width(&bar_right(f, 12, &U)), 12, "{f}");
            assert_eq!(width(&bar_left(f, 12, &U)), 12, "{f}");
            assert_eq!(width(&bar_right(f, 6, &A)), 6, "{f}");
            assert_eq!(width(&bar_left(f, 6, &A)), 6, "{f}");
        }
        assert_eq!(bar_right(0.5, 4, &U), "██  ");
        assert_eq!(bar_left(0.5, 4, &U), "  ██");
        assert_eq!(bar_right(1.0 / 32.0, 4, &U), "▏   ");
        assert_eq!(bar_left(0.125, 4, &U), "   ▐");
        assert_eq!(bar_right(0.5, 4, &A), "##  ");
    }

    #[test]
    fn gauge_and_colour() {
        assert_eq!(width(&gauge(Some(77.0), &U)), 10);
        assert_eq!(width(&gauge(Some(77.0), &A)), 10);
        assert_eq!(width(&gauge(None, &U)), 10);
        assert_eq!(util_color(10.0), GREEN);
        assert_eq!(util_color(70.0), YELLOW);
        assert_eq!(util_color(90.0), RED);
        let c = Style {
            color: true,
            unicode: true,
        };
        let g = gauge(Some(90.0), &c);
        assert!(g.contains("\x1b[1;31m"));
        assert_eq!(width(&g), 10);
    }

    #[test]
    fn sparkline() {
        assert_eq!(spark(&[0.0, 0.5, 1.0], &U), "▁▄█");
        assert_eq!(spark(&[0.0, 0.5, 1.0], &A), "_-#");
    }
}
