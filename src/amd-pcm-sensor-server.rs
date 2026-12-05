//! amd-pcm-sensor-server — HTTP(S) metrics server for AMD Zen, modelled on Intel's pcm-sensor-server.
use amd_pcm::backend::{BackendKind, BackendOptions};
use amd_pcm::collector::Collector;
use amd_pcm::server::{route, Body, History, Shared};
use amd_pcm::topology::Topology;
use anyhow::{bail, Context, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

const USAGE: &str = "\
amd-pcm-sensor-server — AMD Zen performance-counter metrics over HTTP(S) (pcm-sensor-server style)

Usage: amd-pcm-sensor-server [options]

  -p, --port N          TCP port (default 9738, same as pcm-sensor-server)
  -l, --listen ADDR     bind address (default 0.0.0.0)
  -i, --interval SEC    sampling interval (default 1.0)
      --history SEC     seconds of history kept for /persecond/N (default 300)
  -s, --https           serve HTTPS (needs --cert and --key, PEM files)
      --cert FILE       TLS certificate chain (PEM)
      --key FILE        TLS private key (PEM)
  -d, --daemon          detach and run in the background
  -D, --debug           log every request to stderr
      --backend B       memory backend: auto|df|umc|msr
      --all             include empty memory channels
      --total           memory: combined R+W only (no counter multiplexing)
      --map 0:A,3:C     memory channel label overrides
      --no-io           do not measure CPU↔GPU / CPU↔NIC PCIe bandwidth
      --io-bpr read:128,write:64   bytes per IOMMU request
  -h, --help            this help

Endpoints: /  /metrics  /persecond  /persecond/N  /inventory  /dashboard  /healthz
Needs root or CAP_PERFMON (+CAP_DAC_READ_SEARCH for DIMM info).";

struct Opts {
    port: u16,
    listen: String,
    interval: f64,
    history: f64,
    https: bool,
    cert: Option<String>,
    key: Option<String>,
    daemon: bool,
    debug: bool,
    mem: BackendOptions,
    io: Option<amd_pcm::io::IoOptions>,
}

fn parse() -> Result<Opts> {
    let mut o = Opts {
        port: 9738,
        listen: "0.0.0.0".into(),
        interval: 1.0,
        history: 300.0,
        https: false,
        cert: None,
        key: None,
        daemon: false,
        debug: false,
        mem: BackendOptions {
            kind: BackendKind::Auto,
            all_channels: false,
            total_only: false,
            label_map: vec![],
        },
        io: Some(amd_pcm::io::IoOptions::default()),
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    // accept "--opt value" and "--opt=value"
    let next = |i: &mut usize, inline: Option<&str>, name: &str| -> Result<String> {
        if let Some(v) = inline {
            return Ok(v.to_string());
        }
        *i += 1;
        args.get(*i)
            .cloned()
            .with_context(|| format!("{name} needs a value"))
    };
    while i < args.len() {
        let a = args[i].clone();
        let (k, inline) = match a.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v)),
            None => (a.clone(), None),
        };
        match k.trim_start_matches('-') {
            "p" | "port" => o.port = next(&mut i, inline, "--port")?.parse()?,
            "l" | "listen" => o.listen = next(&mut i, inline, "--listen")?,
            "i" | "interval" => o.interval = next(&mut i, inline, "--interval")?.parse()?,
            "history" => o.history = next(&mut i, inline, "--history")?.parse()?,
            "s" | "https" => o.https = true,
            "cert" => o.cert = Some(next(&mut i, inline, "--cert")?),
            "key" => o.key = Some(next(&mut i, inline, "--key")?),
            "d" | "daemon" => o.daemon = true,
            "D" | "debug" => o.debug = true,
            "all" => o.mem.all_channels = true,
            "total" => o.mem.total_only = true,
            "backend" => {
                o.mem.kind = match next(&mut i, inline, "--backend")?.as_str() {
                    "auto" => BackendKind::Auto,
                    "df" => BackendKind::Df,
                    "umc" => BackendKind::Umc,
                    "msr" => BackendKind::Msr,
                    b => bail!("unknown backend {b}"),
                }
            }
            "map" => {
                for p in next(&mut i, inline, "--map")?.split(',') {
                    let (u, l) = p.split_once(':').context("bad --map entry")?;
                    o.mem.label_map.push((u.parse()?, l.to_string()));
                }
            }
            "no-io" => o.io = None,
            "io-bpr" => {
                let v = next(&mut i, inline, "--io-bpr")?;
                let io = o.io.get_or_insert_with(Default::default);
                for kv in v.split(',') {
                    match kv.split_once(':') {
                        Some(("read", x)) => io.bytes_per_read = x.parse()?,
                        Some(("write", x)) => io.bytes_per_write = x.parse()?,
                        _ => bail!("--io-bpr expects read:N,write:N"),
                    }
                }
            }
            "h" | "help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "V" | "version" => {
                println!("amd-pcm-sensor-server {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ => bail!("unknown option {a}\n\n{USAGE}"),
        }
        i += 1;
    }
    if o.interval.is_nan() || o.interval < 0.1 {
        bail!("--interval must be >= 0.1");
    }
    if o.https && (o.cert.is_none() || o.key.is_none()) {
        bail!("--https needs --cert and --key");
    }
    Ok(o)
}

fn main() {
    if let Err(e) = run() {
        eprintln!("amd-pcm-sensor-server: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let o = parse()?;
    let topo = Topology::detect();
    if !topo.cpu.is_amd() {
        bail!(
            "{} CPU detected — this server supports AMD Zen only (use Intel's pcm-sensor-server)",
            topo.cpu.vendor
        );
    }
    let addr = format!("{}:{}", o.listen, o.port);
    // Validate the port and TLS files while stderr is still attached ...
    drop(std::net::TcpListener::bind(&addr).with_context(|| format!("bind {addr}"))?);
    let tls = if o.https {
        Some(tiny_http::SslConfig {
            certificate: std::fs::read(o.cert.as_ref().unwrap()).context("read --cert")?,
            private_key: std::fs::read(o.key.as_ref().unwrap()).context("read --key")?,
        })
    } else {
        None
    };
    // ... then detach. tiny_http spawns its accept thread on bind, and fork() keeps only the
    // calling thread, so the real bind (and every other thread) must happen after daemon().
    if o.daemon && unsafe { libc::daemon(0, 0) } != 0 {
        bail!("daemon(): {}", std::io::Error::last_os_error());
    }
    let server = match tls {
        Some(cfg) => tiny_http::Server::https(&addr, cfg)
            .map_err(|e| anyhow::anyhow!("bind https {addr}: {e}"))?,
        None => tiny_http::Server::http(&addr).map_err(|e| anyhow::anyhow!("bind {addr}: {e}"))?,
    };
    // Counters are opened after daemon() so they belong to the surviving process.
    let mut col = Collector::with_io(&topo, &o.mem, o.io.as_ref())?;
    for w in &col.inv.warnings {
        eprintln!("amd-pcm-sensor-server: warning: {w}");
    }
    let cap = ((o.history / o.interval).ceil() as usize + 1).max(3);
    let mut hist = History::new(cap);
    hist.push(col.read()?);
    let shared = Arc::new(Shared {
        hist: RwLock::new(hist),
        calc: col.calc(),
        interval: o.interval,
    });
    let scheme = if o.https { "https" } else { "http" };
    eprintln!(
        "amd-pcm-sensor-server {}: {} · {} channels · {} CPUs · {} CCX · {} PCIe devices · serving {scheme}://{addr}/",
        env!("CARGO_PKG_VERSION"),
        col.inv.cpu_model,
        col.inv.channels.len(),
        col.inv.cpus.len(),
        col.inv.ccx.len(),
        col.inv.io.as_ref().map(|i| i.devices.len()).unwrap_or(0)
    );

    let stop = Arc::new(AtomicBool::new(false));
    {
        let s = stop.clone();
        ctrlc::set_handler(move || s.store(true, Ordering::SeqCst)).context("signal handler")?;
    }
    // Sampler thread.
    {
        let shared = shared.clone();
        let stop = stop.clone();
        let interval = Duration::from_secs_f64(o.interval);
        std::thread::spawn(move || {
            let mut next = Instant::now() + interval;
            while !stop.load(Ordering::Relaxed) {
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                }
                next += interval;
                match col.read() {
                    Ok(t) => {
                        if let Ok(mut h) = shared.hist.write() {
                            h.push(t)
                        }
                    }
                    Err(e) => eprintln!("amd-pcm-sensor-server: read error: {e:#}"),
                }
            }
        });
    }
    // HTTP workers.
    let server = Arc::new(server);
    let mut workers = Vec::new();
    for _ in 0..4 {
        let server = server.clone();
        let shared = shared.clone();
        let debug = o.debug;
        workers.push(std::thread::spawn(move || {
            while let Ok(req) = server.recv() {
                let accept = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Accept"))
                    .map(|h| h.value.as_str().to_string())
                    .unwrap_or_default();
                let t0 = Instant::now();
                let (code, ctype, body) = match route(&shared, req.url(), &accept) {
                    Body::Json(b) => (200, "application/json", b),
                    Body::Text(b) => (200, "text/plain; version=0.0.4; charset=utf-8", b),
                    Body::Html(b) => (200, "text/html; charset=utf-8", b),
                    Body::NotFound(b) => (404, "text/plain; charset=utf-8", b),
                    Body::Unavailable(b) => (503, "text/plain; charset=utf-8", b),
                };
                if debug {
                    eprintln!(
                        "{} {} -> {} ({} B, {:.2} ms)",
                        req.method(),
                        req.url(),
                        code,
                        body.len(),
                        t0.elapsed().as_secs_f64() * 1e3
                    );
                }
                let resp = tiny_http::Response::from_string(body)
                    .with_status_code(code)
                    .with_header(
                        tiny_http::Header::from_bytes(&b"Content-Type"[..], ctype.as_bytes())
                            .unwrap(),
                    )
                    .with_header(
                        tiny_http::Header::from_bytes(
                            &b"Access-Control-Allow-Origin"[..],
                            &b"*"[..],
                        )
                        .unwrap(),
                    )
                    .with_header(
                        tiny_http::Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..])
                            .unwrap(),
                    );
                let _ = req.respond(resp);
            }
        }));
    }
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(100));
    }
    server.unblock();
    eprintln!("amd-pcm-sensor-server: stopped");
    Ok(())
}
