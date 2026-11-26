//! Prometheus text exposition + a tiny HTTP server thread for `-serve=ADDR`.
use crate::sampler::Snapshot;
use std::fmt::Write;
use std::sync::{Arc, Mutex};

pub fn exposition(s: &Snapshot) -> String {
    let mut o = String::new();
    let _ = writeln!(
        o,
        "# HELP amd_pcm_channel_bytes_per_second DRAM bandwidth per memory channel."
    );
    let _ = writeln!(o, "# TYPE amd_pcm_channel_bytes_per_second gauge");
    for c in &s.channels {
        let lbl = format!(
            "socket=\"{}\",channel=\"{}\",label=\"{}\"",
            c.socket,
            c.channel,
            c.label.clone().unwrap_or_default()
        );
        match (c.read_mbs, c.write_mbs) {
            (Some(r), Some(w)) => {
                let _ = writeln!(
                    o,
                    "amd_pcm_channel_bytes_per_second{{{lbl},dir=\"read\"}} {:.0}",
                    r * 1e6
                );
                let _ = writeln!(
                    o,
                    "amd_pcm_channel_bytes_per_second{{{lbl},dir=\"write\"}} {:.0}",
                    w * 1e6
                );
            }
            _ => {
                let _ = writeln!(
                    o,
                    "amd_pcm_channel_bytes_per_second{{{lbl},dir=\"total\"}} {:.0}",
                    c.total_mbs * 1e6
                );
            }
        }
        if let Some(u) = c.util_pct {
            let _ = writeln!(
                o,
                "amd_pcm_channel_utilization_ratio{{{lbl}}} {:.4}",
                u / 100.0
            );
        }
    }
    let _ = writeln!(
        o,
        "# HELP amd_pcm_system_bytes_per_second Total DRAM bandwidth."
    );
    let _ = writeln!(o, "# TYPE amd_pcm_system_bytes_per_second gauge");
    if let (Some(r), Some(w)) = (s.system_read_mbs, s.system_write_mbs) {
        let _ = writeln!(
            o,
            "amd_pcm_system_bytes_per_second{{dir=\"read\"}} {:.0}",
            r * 1e6
        );
        let _ = writeln!(
            o,
            "amd_pcm_system_bytes_per_second{{dir=\"write\"}} {:.0}",
            w * 1e6
        );
    }
    let _ = writeln!(
        o,
        "amd_pcm_system_bytes_per_second{{dir=\"total\"}} {:.0}",
        s.system_total_mbs * 1e6
    );
    o
}

pub fn serve(addr: &str, latest: Arc<Mutex<String>>) -> anyhow::Result<()> {
    let server = tiny_http::Server::http(addr).map_err(|e| anyhow::anyhow!("bind {addr}: {e}"))?;
    std::thread::spawn(move || {
        for req in server.incoming_requests() {
            let (code, body, ctype) = if req.url() == "/metrics" {
                (
                    200,
                    latest.lock().map(|s| s.clone()).unwrap_or_default(),
                    "text/plain; version=0.0.4",
                )
            } else {
                (
                    200,
                    "amd-pcm exporter — see /metrics\n".to_string(),
                    "text/plain",
                )
            };
            let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], ctype.as_bytes()).unwrap();
            let _ = req.respond(
                tiny_http::Response::from_string(body)
                    .with_status_code(code)
                    .with_header(h),
            );
        }
    });
    Ok(())
}
