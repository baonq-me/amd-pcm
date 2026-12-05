//! amd-pcm-iio — CPU↔GPU and CPU↔NIC PCIe bandwidth per device (pcm-iio style).
use amd_pcm::backend::{self, BackendKind, BackendOptions};
use amd_pcm::io::{IoMonitor, IoOptions, IoSnapshot};
use amd_pcm::pcie::{self, IommuMode};
use amd_pcm::render::iio::{self, IioHeader, IioView};
use amd_pcm::render::term::Style;
use amd_pcm::sampler::Sampler;
use amd_pcm::topology::Topology;
use anyhow::{bail, Context, Result};
use crossterm::{cursor, terminal, ExecutableCommand};
use std::fs::File;
use std::io::{IsTerminal, Write};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const USAGE: &str = "\
amd-pcm-iio — CPU↔GPU and CPU↔NIC PCIe bandwidth per device for AMD Zen (pcm-iio style)

Usage: amd-pcm-iio [delay] [options] [-- command args...]

  delay               refresh interval in seconds (default 1.0, min 0.1)
  -csv[=file]         CSV output to stdout or file
  -json               one JSON object per interval
  -gpu | -nic         show only GPUs/accelerators, or only network adapters
  -dev=41:00.0,...    only these PCI functions
  -active             hide idle devices
  -sort=bw            order by bandwidth instead of by root complex
  -all                also list BMC display adapters (ASPEED, Matrox)
  -nocolor | -ascii   no ANSI colour / ASCII-only glyphs (also NO_COLOR, non-UTF-8 locale)
  -width=N            override the terminal width used for the layout
  -bpr=read:128,write:64   bytes per IOMMU request (default measured on Zen 3)
  -nvml=auto|fast|exact   NVML sampling: auto (default: field counters only for
                      bidirectional GPUs), fast (lowest overhead), exact (always counters)
  -noiommu -nonvml -nonetdev -noamdgpu -nodram   disable a source
  -i=N                stop after N samples
  -silent             no console output (use with -csv=file)
  -topo               print discovered PCIe devices and exit
  -h, -help           this help;  -v, -version  version
  -- cmd args         monitor while cmd runs, then print the run average and peaks

Sources: IOMMU = AMD IOMMU PMU (CPU side, per device, needs root or CAP_PERFMON);
NVML = NVIDIA driver library; amdgpu = pcie_bw; netdev = kernel NIC byte counters.";

#[derive(Debug, Default)]
struct Args {
    delay: f64,
    csv: Option<Option<String>>,
    json: bool,
    gpu: bool,
    nic: bool,
    devs: Vec<String>,
    active: bool,
    sort_bw: bool,
    all: bool,
    nocolor: bool,
    ascii: bool,
    width: Option<usize>,
    bpr: Option<(f64, f64)>,
    nvml_mode: amd_pcm::io::nvml::NvmlMode,
    noiommu: bool,
    nonvml: bool,
    nonetdev: bool,
    noamdgpu: bool,
    nodram: bool,
    iterations: Option<u64>,
    silent: bool,
    topo: bool,
    help: bool,
    version: bool,
    cmd: Vec<String>,
}

fn parse_bpr(v: &str) -> Result<(f64, f64)> {
    let (mut r, mut w) = (
        amd_pcm::io::DEFAULT_BYTES_PER_READ,
        amd_pcm::io::DEFAULT_BYTES_PER_WRITE,
    );
    for kv in v.split(',') {
        match kv.split_once(':') {
            Some(("read", x)) => r = x.parse()?,
            Some(("write", x)) => w = x.parse()?,
            _ => bail!("-bpr expects read:N,write:N"),
        }
    }
    Ok((r, w))
}

fn parse<I: IntoIterator<Item = String>>(it: I) -> Result<Args> {
    let mut a = Args {
        delay: 1.0,
        ..Default::default()
    };
    let mut it = it.into_iter();
    while let Some(arg) = it.next() {
        if arg == "--" {
            a.cmd = it.collect();
            break;
        }
        if !arg.starts_with('-') {
            a.delay = arg.parse().with_context(|| format!("bad delay '{arg}'"))?;
            continue;
        }
        let t = arg.trim_start_matches('-');
        let (k, v) = match t.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (t, None),
        };
        match (k, v) {
            ("csv", v) => a.csv = Some(v.map(str::to_string)),
            ("json", None) => a.json = true,
            ("gpu", None) => a.gpu = true,
            ("nic", None) => a.nic = true,
            ("dev", Some(v)) => a.devs = v.split(',').map(str::to_string).collect(),
            ("active", None) => a.active = true,
            ("sort", Some("bw")) => a.sort_bw = true,
            ("sort", Some("topo")) => a.sort_bw = false,
            ("all", None) => a.all = true,
            ("nocolor", None) => a.nocolor = true,
            ("ascii", None) => a.ascii = true,
            ("width", Some(v)) => a.width = Some(v.parse()?),
            ("bpr", Some(v)) => a.bpr = Some(parse_bpr(v)?),
            ("nvml", Some(v)) => {
                use amd_pcm::io::nvml::NvmlMode;
                a.nvml_mode = match v {
                    "auto" => NvmlMode::Auto,
                    "fast" => NvmlMode::Fast,
                    "exact" => NvmlMode::Exact,
                    _ => bail!("-nvml expects auto, fast or exact"),
                }
            }
            ("noiommu", None) => a.noiommu = true,
            ("nonvml", None) => a.nonvml = true,
            ("nonetdev", None) => a.nonetdev = true,
            ("noamdgpu", None) => a.noamdgpu = true,
            ("nodram", None) => a.nodram = true,
            ("i", Some(v)) => a.iterations = Some(v.parse()?),
            ("silent", None) => a.silent = true,
            ("topo", None) => a.topo = true,
            ("h" | "help", None) => a.help = true,
            ("v" | "version", None) => a.version = true,
            _ => bail!("unknown option '{arg}' (see -h)"),
        }
    }
    if a.delay < 0.1 {
        bail!("delay must be >= 0.1 s");
    }
    Ok(a)
}

fn main() {
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    if let Err(e) = run() {
        eprintln!("amd-pcm-iio: {e:#}");
        std::process::exit(1);
    }
}

fn print_topo() {
    let devs = pcie::discover();
    println!(
        "{:<13} {:<4} {:<26} {:<8} {:<6} {:<10} {:<8} {:<7} {:<10} {:<5} netdev/rdma",
        "BDF", "kind", "name", "root", "iommu", "mode", "link", "max", "capacity", "numa"
    );
    for d in devs {
        println!(
            "{:<13} {:<4} {:<26} {:<8} {:<6} {:<10} {:<8} {:<7} {:<10} {:<5} {}",
            d.bdf,
            d.kind.label(),
            d.name.chars().take(26).collect::<String>(),
            d.root,
            d.iommu.map(|i| format!("ivhd{i}")).unwrap_or("-".into()),
            match d.iommu_mode {
                IommuMode::Translated => "translated",
                IommuMode::Identity => "identity",
                IommuMode::None => "none",
            },
            d.link.map(|l| l.short()).unwrap_or("-".into()),
            d.max_link.map(|l| l.short()).unwrap_or("-".into()),
            d.capacity_bps()
                .map(|c| format!("{:.1} GB/s", c / 1e9))
                .unwrap_or("-".into()),
            d.numa.map(|n| n.to_string()).unwrap_or("-".into()),
            [d.netdevs.clone(), d.rdma.clone()].concat().join(",")
        );
    }
}

struct Dram {
    be: Box<dyn backend::CounterBackend>,
    sampler: Sampler,
}

impl Dram {
    fn open(topo: &Topology) -> Option<Self> {
        let be = backend::create(
            topo,
            &BackendOptions {
                kind: BackendKind::Auto,
                all_channels: false,
                total_only: false,
                label_map: vec![],
            },
        )
        .ok()?;
        let sampler = Sampler::new(
            be.channels().to_vec(),
            be.split_rw(),
            be.bytes_per_count(),
            None,
        );
        Some(Self { be, sampler })
    }
    fn tick(&mut self) -> Option<(f64, f64)> {
        let r = self.be.read().ok()?;
        let s = self.sampler.push(Instant::now(), r)?;
        Some((
            s.system_read_mbs.unwrap_or(s.system_total_mbs),
            s.system_write_mbs.unwrap_or(0.0),
        ))
    }
}

fn run() -> Result<()> {
    let args = parse(std::env::args().skip(1))?;
    if args.help {
        println!("{USAGE}");
        return Ok(());
    }
    if args.version {
        println!("amd-pcm-iio {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.topo {
        print_topo();
        return Ok(());
    }
    let topo = Topology::detect();
    if !topo.cpu.is_amd() {
        bail!(
            "this is a {} CPU — amd-pcm supports AMD Zen only (use Intel PCM's pcm-iio on Intel)",
            topo.cpu.vendor
        );
    }
    let (br, bw) = args.bpr.unwrap_or((
        amd_pcm::io::DEFAULT_BYTES_PER_READ,
        amd_pcm::io::DEFAULT_BYTES_PER_WRITE,
    ));
    let opts = IoOptions {
        iommu: !args.noiommu,
        nvml: !args.nonvml,
        netdev: !args.nonetdev,
        amdgpu: !args.noamdgpu,
        gpus: args.gpu || !args.nic,
        nics: args.nic || !args.gpu,
        devices: args.devs.clone(),
        include_bmc: args.all,
        bytes_per_read: br,
        bytes_per_write: bw,
        nvml_mode: args.nvml_mode,
    };
    let mon = IoMonitor::new(&opts)?;
    for w in &mon.inv.warnings {
        eprintln!("amd-pcm-iio: warning: {w}");
    }
    if mon.inv.devices.is_empty() {
        bail!("nothing to monitor");
    }
    let calc = mon.calc();
    let mut dram = if args.nodram { None } else { Dram::open(&topo) };

    let stop = Arc::new(AtomicBool::new(false));
    {
        let s = stop.clone();
        ctrlc::set_handler(move || s.store(true, Ordering::SeqCst))
            .context("install SIGINT handler")?;
    }
    let mut csv_out: Option<Box<dyn Write>> = match &args.csv {
        Some(Some(p)) => Some(Box::new(
            File::create(p).with_context(|| format!("create {p}"))?,
        )),
        Some(None) => Some(Box::new(std::io::stdout())),
        None => None,
    };
    let console_on = !args.silent && !args.json && !matches!(args.csv, Some(None));
    let tty = std::io::stdout().is_terminal();
    let width = args
        .width
        .or_else(|| {
            tty.then(|| terminal::size().ok().map(|(w, _)| w as usize))
                .flatten()
        })
        .unwrap_or(120);
    let mut view = IioView::new(Style::detect(args.nocolor, args.ascii), width);
    view.active_only = args.active;
    view.sort_bw = args.sort_bw;
    let hdr = IioHeader {
        cpu: topo.cpu.brand.clone(),
        interval: args.delay,
    };

    let mut child: Option<Child> = if args.cmd.is_empty() {
        None
    } else {
        Some(
            Command::new(&args.cmd[0])
                .args(&args.cmd[1..])
                .spawn()
                .with_context(|| format!("spawn {}", args.cmd[0]))?,
        )
    };

    let first = mon.read()?;
    if let Some(d) = dram.as_mut() {
        d.tick();
    }
    let mut prev = first.clone();
    let mut peaks: Vec<f64> = vec![0.0; mon.inv.devices.len()];
    let mut n = 0u64;
    let mut csv_header_done = false;
    let interval = Duration::from_secs_f64(args.delay);
    if console_on && tty {
        std::io::stdout().execute(terminal::Clear(terminal::ClearType::All))?;
    }
    loop {
        let t0 = Instant::now();
        let mut child_done = false;
        while t0.elapsed() < interval && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20).min(interval));
            if let Some(c) = child.as_mut() {
                if c.try_wait()?.is_some() {
                    child_done = true;
                    break;
                }
            }
        }
        let cur = mon.read()?;
        let dram_now = dram.as_mut().and_then(|d| d.tick());
        let snap = calc.compute(&prev, &cur);
        prev = cur;
        n += 1;
        for (p, d) in peaks.iter_mut().zip(&snap.devices) {
            *p = p.max(d.total_mbs);
        }
        view.observe(&snap);
        if console_on {
            let text = view.render(&hdr, &snap, dram_now);
            let mut so = std::io::stdout();
            if tty {
                so.execute(cursor::MoveTo(0, 0))?;
                so.execute(terminal::Clear(terminal::ClearType::FromCursorDown))?;
            }
            so.write_all(text.as_bytes())?;
            so.flush()?;
        }
        if args.json {
            println!("{}", serde_json::to_string(&snap)?);
        }
        if let Some(w) = csv_out.as_mut() {
            if !csv_header_done {
                writeln!(w, "{}", iio::csv_header(&snap))?;
                csv_header_done = true;
            }
            writeln!(w, "{}", iio::csv_row(&snap))?;
            w.flush()?;
        }
        if stop.load(Ordering::SeqCst) || child_done || args.iterations.is_some_and(|i| n >= i) {
            break;
        }
    }
    if (child.is_some() || stop.load(Ordering::SeqCst)) && console_on {
        let avg = calc.compute(&first, &prev);
        print_summary(&avg, &peaks, &view.style);
    }
    if let Some(mut c) = child {
        let st = c.wait()?;
        std::process::exit(st.code().unwrap_or(1));
    }
    Ok(())
}

fn print_summary(avg: &IoSnapshot, peaks: &[f64], st: &Style) {
    use amd_pcm::render::term::{self, BLUE, BOLD, DIM, ORANGE};
    println!(
        "\n{}",
        st.paint(
            BOLD,
            &format!("==== Average over {:.2} s ====", avg.interval_s)
        )
    );
    let max_peak = peaks.iter().cloned().fold(1e-9, f64::max);
    for (d, p) in avg.devices.iter().zip(peaks) {
        let f = |v: Option<f64>| {
            v.map(|x| format!("{x:>9.1}"))
                .unwrap_or(format!("{:>9}", "—"))
        };
        println!(
            "  {:<4}{:<20} {}  {}  avg {:>9.1}  peak {:>9.1} {}",
            d.kind_label(),
            term::truncate(&d.name, 19),
            st.paint(BLUE, &format!("→{}", f(d.h2d_mbs))),
            st.paint(ORANGE, &format!("←{}", f(d.d2h_mbs))),
            d.total_mbs,
            p,
            st.paint(DIM, &term::bar_right(p / max_peak, 16, st))
        );
    }
    println!(
        "  {}  → {:.1}  ← {:.1}  = {:.1} MB/s",
        st.paint(BOLD, "CPU↔GPU"),
        avg.gpu.h2d_mbs,
        avg.gpu.d2h_mbs,
        avg.gpu.total_mbs
    );
    println!(
        "  {}  → {:.1}  ← {:.1}  = {:.1} MB/s",
        st.paint(BOLD, "CPU↔NIC"),
        avg.nic.h2d_mbs,
        avg.nic.d2h_mbs,
        avg.nic.total_mbs
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(v: &[&str]) -> Result<Args> {
        parse(v.iter().map(|s| s.to_string()))
    }
    #[test]
    fn cli() {
        let a = p(&[
            "0.5",
            "-gpu",
            "-dev=41:00.0,42:00.0",
            "-bpr=read:256",
            "-csv=x.csv",
            "--",
            "sleep",
            "1",
        ])
        .unwrap();
        assert_eq!(a.delay, 0.5);
        assert!(a.gpu && !a.nic);
        assert_eq!(a.devs, vec!["41:00.0", "42:00.0"]);
        assert_eq!(a.bpr, Some((256.0, 64.0)));
        assert_eq!(a.csv, Some(Some("x.csv".into())));
        assert_eq!(a.cmd, vec!["sleep", "1"]);
        assert!(p(&["-bogus"]).is_err());
        assert!(p(&["0.01"]).is_err());
    }
}
