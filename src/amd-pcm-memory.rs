use amd_pcm::backend::{self, BackendOptions};
use amd_pcm::cli::{self, USAGE};
use amd_pcm::render::{bar::BarView, console, csv, json, prom, Header};
use amd_pcm::sampler::{Sampler, Snapshot};
use amd_pcm::topology::Topology;
use anyhow::{bail, Context, Result};
use crossterm::{cursor, terminal, ExecutableCommand};
use std::fs::File;
use std::io::{IsTerminal, Write};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn main() {
    // behave like a normal CLI when piped into `head` etc.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    if let Err(e) = run() {
        eprintln!("amd-pcm-memory: {e:#}");
        std::process::exit(1);
    }
}

fn header(topo: &Topology, b: &dyn backend::CounterBackend) -> Header {
    let pop = topo.dimms.iter().filter(|d| d.populated()).count();
    let mem = match (topo.mem_type(), topo.mts()) {
        (Some(t), Some(m)) => format!("{t}-{m}"),
        _ => "DIMM info unavailable (run as root for DMI)".into(),
    };
    let chans = b.channels();
    let map: Vec<String> = chans
        .iter()
        .filter_map(|c| {
            c.label
                .as_ref()
                .map(|l| format!("S{} Ch{}={}", c.socket, c.umc, l))
        })
        .collect();
    Header {
        cpu: topo.cpu.brand.clone(),
        gen: format!(
            "{}, family {:#x} model {:#x}",
            topo.cpu.gen.label(),
            topo.cpu.family,
            topo.cpu.model
        ),
        backend: b.name(),
        mem,
        populated: if pop > 0 {
            format!("{} channels monitored, {} DIMMs", chans.len(), pop)
        } else {
            format!("{} channels monitored", chans.len())
        },
        channel_map: map.join("  "),
    }
}

fn print_topology(topo: &Topology) {
    let c = &topo.cpu;
    println!("CPU      : {} ({})", c.brand, c.vendor);
    println!(
        "Family   : {:#x}  Model: {:#x}  Stepping: {}  => {}",
        c.family,
        c.model,
        c.stepping,
        c.gen.label()
    );
    println!("Sockets  : {:?}", topo.sockets);
    println!("EDAC     : {:?}", topo.edac_channels);
    println!(
        "Memory   : {:?} @ {:?} MT/s, peak/channel {:?} MB/s",
        topo.mem_type(),
        topo.mts(),
        topo.channel_peak_mbs()
    );
    for d in &topo.dimms {
        println!(
            "  DIMM   : {:<14} {:<10} {:>6} MB  {:>5} MT/s  {}",
            d.bank_locator,
            d.locator,
            d.size_mb,
            d.configured_mts,
            if d.populated() { "populated" } else { "empty" }
        );
    }
    println!("Labels   : {:?}", topo.channel_labels());
    println!(
        "PMUs     : amd_df={} amd_umc={:?}",
        std::path::Path::new("/sys/bus/event_source/devices/amd_df").exists(),
        amd_pcm::pmu::list_pmus("amd_umc_")
    );
}

fn run() -> Result<()> {
    let args = cli::parse(std::env::args().skip(1))?;
    if args.help {
        println!("{USAGE}");
        return Ok(());
    }
    if args.version {
        println!("amd-pcm-memory {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let topo = Topology::detect();
    if !topo.cpu.is_amd() {
        bail!("this is a {} CPU — amd-pcm supports AMD Zen only (use Intel PCM's pcm-memory on Intel)", topo.cpu.vendor);
    }
    if args.topo {
        print_topology(&topo);
        return Ok(());
    }
    let opts = BackendOptions {
        kind: args.backend,
        all_channels: args.all,
        total_only: args.total_only,
        label_map: args.label_map.clone(),
    };
    let mut be = backend::create(&topo, &opts)?;
    let hdr = header(&topo, be.as_ref());
    let mut sampler = Sampler::new(
        be.channels().to_vec(),
        be.split_rw(),
        be.bytes_per_count(),
        topo.channel_peak_mbs(),
    );

    let stop = Arc::new(AtomicBool::new(false));
    {
        let s = stop.clone();
        ctrlc::set_handler(move || s.store(true, Ordering::SeqCst))
            .context("install SIGINT handler")?;
    }
    let prom_latest = Arc::new(Mutex::new(String::new()));
    if let Some(addr) = &args.serve {
        prom::serve(addr, prom_latest.clone())?;
        eprintln!("amd-pcm-memory: serving Prometheus metrics on http://{addr}/metrics");
    }
    let mut csv_out: Option<Box<dyn Write>> = match &args.csv {
        Some(Some(path)) => Some(Box::new(
            File::create(path).with_context(|| format!("create {path}"))?,
        )),
        Some(None) => Some(Box::new(std::io::stdout())),
        None => None,
    };
    let console_on =
        !args.silent && args.serve.is_none() && !args.json && !matches!(args.csv, Some(None));
    let tty = std::io::stdout().is_terminal();
    let mut barview = BarView::new(topo.channel_peak_mbs());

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

    let mut io = if args.io {
        match amd_pcm::io::IoMonitor::new(&amd_pcm::io::IoOptions::default()) {
            Ok(m) => {
                let t = m.read()?;
                Some((m.calc(), m, t))
            }
            Err(e) => {
                eprintln!("amd-pcm-memory: -io disabled: {e:#}");
                None
            }
        }
    } else {
        None
    };
    let io_style = amd_pcm::render::term::Style::detect(false, false);
    sampler.push(Instant::now(), be.read()?);
    let mut n = 0u64;
    let mut csv_header_done = false;
    let interval = Duration::from_secs_f64(args.delay);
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
        let Some(snap) = sampler.push(Instant::now(), be.read()?) else {
            continue;
        };
        n += 1;
        let io_text = match io.as_mut() {
            Some((calc, mon, prev)) => {
                let cur = mon.read()?;
                let snap = calc.compute(prev, &cur);
                *prev = cur;
                Some(amd_pcm::render::iio::memory_block(&snap, &io_style))
            }
            None => None,
        };
        emit(
            &snap,
            &args,
            &hdr,
            console_on,
            tty,
            &mut barview,
            &mut csv_out,
            &mut csv_header_done,
            &prom_latest,
            io_text.as_deref(),
        )?;
        if stop.load(Ordering::SeqCst) || child_done || args.iterations.is_some_and(|i| n >= i) {
            break;
        }
    }
    if child.is_some() || stop.load(Ordering::SeqCst) {
        if let (Some(avg), true) = (sampler.overall(), console_on) {
            println!("\n==== Average over {:.2} s ====", avg.interval_s);
            print!("{}", console::render(&hdr, &avg, args.show_util));
        }
    }
    if let Some(mut c) = child {
        let st = c.wait()?;
        std::process::exit(st.code().unwrap_or(1));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit(
    snap: &Snapshot,
    args: &cli::Args,
    hdr: &Header,
    console_on: bool,
    tty: bool,
    barview: &mut BarView,
    csv_out: &mut Option<Box<dyn Write>>,
    csv_header_done: &mut bool,
    prom_latest: &Arc<Mutex<String>>,
    io_text: Option<&str>,
) -> Result<()> {
    if console_on {
        let text = if args.bar {
            barview.render(hdr, snap)
        } else {
            console::render(hdr, snap, args.show_util)
        };
        let mut so = std::io::stdout();
        if tty {
            so.execute(cursor::MoveTo(0, 0))?;
            so.execute(terminal::Clear(terminal::ClearType::All))?;
        }
        so.write_all(text.as_bytes())?;
        if let Some(t) = io_text {
            so.write_all(t.as_bytes())?;
        }
        so.flush()?;
    }
    if args.json {
        println!("{}", json::line(snap));
    }
    if let Some(w) = csv_out.as_mut() {
        if !*csv_header_done {
            writeln!(w, "{}", csv::header(snap))?;
            *csv_header_done = true;
        }
        writeln!(w, "{}", csv::row(snap))?;
        w.flush()?;
    }
    if args.serve.is_some() {
        if let Ok(mut l) = prom_latest.lock() {
            *l = prom::exposition(snap);
        }
    }
    Ok(())
}
