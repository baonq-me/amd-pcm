//! pcm-style command line: single-dash long options (`-csv=file`), positional delay, `-- cmd`.
use crate::backend::BackendKind;
use anyhow::{bail, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub delay: f64,
    pub csv: Option<Option<String>>,
    pub json: bool,
    pub all: bool,
    pub bar: bool,
    pub iterations: Option<u64>,
    pub backend: BackendKind,
    pub serve: Option<String>,
    pub label_map: Vec<(usize, String)>,
    pub total_only: bool,
    pub show_util: bool,
    pub io: bool,
    pub topo: bool,
    pub silent: bool,
    pub cmd: Vec<String>,
    pub help: bool,
    pub version: bool,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            delay: 1.0,
            csv: None,
            json: false,
            all: false,
            bar: false,
            iterations: None,
            backend: BackendKind::Auto,
            serve: None,
            label_map: vec![],
            total_only: false,
            show_util: true,
            io: false,
            topo: false,
            silent: false,
            cmd: vec![],
            help: false,
            version: false,
        }
    }
}

pub const USAGE: &str = "\
amd-pcm-memory — per-channel DRAM bandwidth monitor for AMD Zen CPUs (pcm-memory style)

Usage: amd-pcm-memory [delay] [options] [-- command args...]

  delay               refresh interval in seconds (default 1.0, min 0.05)
  -csv[=file]         CSV output (pcm-memory column order) to stdout or file
  -json               one JSON object per interval
  -all                also show channels without DIMMs
  -bar                compact bar/sparkline view
  -i=N                stop after N samples
  -backend=df|umc|msr force counter backend (default: auto by Zen generation)
  -total              count combined R+W only (fewer counters, no multiplexing)
  -nutil              hide the utilisation row
  -io                 add CPU↔GPU / CPU↔NIC PCIe totals under the table (see amd-pcm-iio)
  -map=0:A,3:C,...    override channel labels
  -serve=ADDR         Prometheus exporter on ADDR (e.g. 127.0.0.1:9101), no console output
  -silent             no console output (use with -csv=file / -serve)
  -topo               print detected topology and exit
  -h, -help           this help;  -v, -version  version
  -- cmd args         monitor while cmd runs, then print the run average

Needs root, CAP_PERFMON, or perf_event_paranoid <= 0.";

fn split_kv(a: &str) -> (&str, Option<&str>) {
    let a = a.trim_start_matches('-');
    match a.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (a, None),
    }
}

pub fn parse<I: IntoIterator<Item = String>>(it: I) -> Result<Args> {
    let mut a = Args::default();
    let mut it = it.into_iter();
    while let Some(arg) = it.next() {
        if arg == "--" {
            a.cmd = it.by_ref().collect();
            break;
        }
        if !arg.starts_with('-') {
            a.delay = arg
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid delay '{arg}'"))?;
            continue;
        }
        let (k, v) = split_kv(&arg);
        match (k, v) {
            ("csv", v) => a.csv = Some(v.map(String::from)),
            ("json", None) => a.json = true,
            ("all", None) => a.all = true,
            ("bar", None) => a.bar = true,
            ("total", None) => a.total_only = true,
            ("nutil", None) => a.show_util = false,
            ("io", None) => a.io = true,
            ("topo", None) => a.topo = true,
            ("silent", None) => a.silent = true,
            ("i", Some(n)) => a.iterations = Some(n.parse()?),
            ("serve", Some(addr)) => a.serve = Some(addr.to_string()),
            ("backend", Some(b)) => {
                a.backend = match b {
                    "df" => BackendKind::Df,
                    "umc" => BackendKind::Umc,
                    "msr" => BackendKind::Msr,
                    "auto" => BackendKind::Auto,
                    _ => bail!("unknown backend '{b}'"),
                }
            }
            ("map", Some(m)) => {
                for p in m.split(',') {
                    let (u, l) = p
                        .split_once(':')
                        .ok_or_else(|| anyhow::anyhow!("bad -map entry '{p}'"))?;
                    a.label_map.push((u.parse()?, l.to_string()));
                }
            }
            ("h" | "help", None) => a.help = true,
            ("v" | "version", None) => a.version = true,
            _ => bail!("unknown option '{arg}'\n\n{USAGE}"),
        }
    }
    if a.delay.is_nan() || a.delay < 0.05 {
        bail!("delay must be >= 0.05 s");
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(v: &[&str]) -> Result<Args> {
        parse(v.iter().map(|s| s.to_string()))
    }
    #[test]
    fn pcm_style() {
        let a = p(&["0.5", "-csv=out.csv", "-i=10", "--all", "-map=0:A,3:C"]).unwrap();
        assert_eq!(a.delay, 0.5);
        assert_eq!(a.csv, Some(Some("out.csv".into())));
        assert_eq!(a.iterations, Some(10));
        assert!(a.all);
        assert_eq!(a.label_map, vec![(0, "A".into()), (3, "C".into())]);
    }
    #[test]
    fn cmd_after_dashdash() {
        let a = p(&["-backend=msr", "--", "stress", "-m", "1"]).unwrap();
        assert_eq!(a.backend, BackendKind::Msr);
        assert_eq!(a.cmd, vec!["stress", "-m", "1"]);
    }
    #[test]
    fn rejects_bad() {
        assert!(p(&["0.001"]).is_err());
        assert!(p(&["-nope"]).is_err());
    }
}
