//! HTTP(S) layer of amd-pcm-sensor-server, modelled on Intel's pcm-sensor-server:
//!   GET /                 live HTML dashboard (JSON if Accept: application/json,
//!                         Prometheus if Accept: text/plain)
//!   GET /metrics          Prometheus text exposition (last interval)
//!   GET /persecond        JSON metrics for the last interval
//!   GET /persecond/<N>    JSON metrics averaged over the last N seconds
//!   GET /inventory        JSON description of what is measured
//!   GET /dashboard        Grafana dashboard JSON (Prometheus datasource)
//!   GET /healthz          "ok"
use crate::collector::{Calc, Metrics, RawTick};
use std::collections::VecDeque;
use std::fmt::Write;
use std::sync::{Arc, RwLock};
use std::time::Duration;

pub struct History {
    pub ticks: VecDeque<RawTick>,
    pub cap: usize,
}

impl History {
    pub fn new(cap: usize) -> Self {
        Self {
            ticks: VecDeque::with_capacity(cap + 1),
            cap: cap.max(2),
        }
    }
    pub fn push(&mut self, t: RawTick) {
        self.ticks.push_back(t);
        while self.ticks.len() > self.cap {
            self.ticks.pop_front();
        }
    }
    /// Pair (older, newest) whose distance is closest to `secs` (at least one interval).
    pub fn window(&self, secs: f64) -> Option<(&RawTick, &RawTick)> {
        let last = self.ticks.back()?;
        if self.ticks.len() < 2 {
            return None;
        }
        let want = last.at.checked_sub(Duration::from_secs_f64(secs.max(0.0)));
        let older = match want {
            Some(w) => self
                .ticks
                .iter()
                .take(self.ticks.len() - 1)
                .min_by_key(|t| if t.at > w { t.at - w } else { w - t.at })?,
            None => self.ticks.front()?,
        };
        Some((older, last))
    }
}

pub struct Shared {
    pub hist: RwLock<History>,
    pub calc: Calc,
    pub interval: f64,
}

pub enum Body {
    Json(String),
    Text(String),
    Html(String),
    NotFound(String),
    Unavailable(String),
}

pub fn route(shared: &Arc<Shared>, url: &str, accept: &str) -> Body {
    let path = url.split('?').next().unwrap_or("/").trim_end_matches('/');
    let path = if path.is_empty() { "/" } else { path };
    let metrics = |secs: f64| -> Option<Metrics> {
        let h = shared.hist.read().ok()?;
        let (a, b) = h.window(secs)?;
        Some(shared.calc.compute(a, b))
    };
    let warming = || Body::Unavailable("warming up: no complete interval yet\n".into());
    match path {
        "/" if accept.contains("application/json") => metrics(shared.interval)
            .map(|m| Body::Json(to_json(&m)))
            .unwrap_or_else(warming),
        "/" if accept.contains("text/plain") => metrics(shared.interval)
            .map(|m| Body::Text(prometheus(&m)))
            .unwrap_or_else(warming),
        "/" => Body::Html(crate::server_page::PAGE.to_string()),
        "/metrics" => metrics(shared.interval)
            .map(|m| Body::Text(prometheus(&m)))
            .unwrap_or_else(warming),
        "/persecond" => metrics(shared.interval)
            .map(|m| Body::Json(to_json(&m)))
            .unwrap_or_else(warming),
        "/inventory" => {
            Body::Json(serde_json::to_string_pretty(&shared.calc.inv).unwrap_or_default())
        }
        "/dashboard" | "/dashboard/prometheus" => Body::Json(grafana_dashboard()),
        "/healthz" => Body::Text("ok\n".into()),
        p if p.starts_with("/persecond/") => match p["/persecond/".len()..].parse::<f64>() {
            Ok(n) if n > 0.0 => {
                let max = shared
                    .hist
                    .read()
                    .map(|h| h.cap as f64 * shared.interval)
                    .unwrap_or(0.0);
                if n > max + 1e-9 {
                    return Body::NotFound(format!(
                        "window {n}s exceeds history ({max:.0}s); raise --history\n"
                    ));
                }
                metrics(n)
                    .map(|m| Body::Json(to_json(&m)))
                    .unwrap_or_else(warming)
            }
            _ => Body::NotFound("usage: /persecond/<seconds>\n".into()),
        },
        _ => Body::NotFound(
            "not found — try /, /metrics, /persecond, /persecond/N, /inventory, /dashboard\n"
                .into(),
        ),
    }
}

pub fn to_json(m: &Metrics) -> String {
    serde_json::to_string(m).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Prometheus exposition. Gauges are per-second rates over the last interval.
pub fn prometheus(m: &Metrics) -> String {
    let mut o = String::new();
    let fam = |o: &mut String, name: &str, help: &str| {
        let _ = writeln!(
            o,
            "# HELP amd_pcm_{name} {help}\n# TYPE amd_pcm_{name} gauge"
        );
    };
    fam(
        &mut o,
        "interval_seconds",
        "Length of the measurement interval.",
    );
    let _ = writeln!(o, "amd_pcm_interval_seconds {:.6}", m.interval_s);

    if let Some(mem) = &m.memory {
        fam(
            &mut o,
            "dram_channel_bytes_per_second",
            "DRAM traffic per memory channel.",
        );
        for c in &mem.channels {
            let l = format!(
                "socket=\"{}\",channel=\"{}\",slot=\"{}\"",
                c.socket,
                c.channel,
                esc(&c.label.clone().unwrap_or_default())
            );
            match (c.read_mbs, c.write_mbs) {
                (Some(r), Some(w)) => {
                    let _ = writeln!(
                        o,
                        "amd_pcm_dram_channel_bytes_per_second{{{l},dir=\"read\"}} {:.0}",
                        r * 1e6
                    );
                    let _ = writeln!(
                        o,
                        "amd_pcm_dram_channel_bytes_per_second{{{l},dir=\"write\"}} {:.0}",
                        w * 1e6
                    );
                }
                _ => {
                    let _ = writeln!(
                        o,
                        "amd_pcm_dram_channel_bytes_per_second{{{l},dir=\"total\"}} {:.0}",
                        c.total_mbs * 1e6
                    );
                }
            }
        }
        fam(
            &mut o,
            "dram_channel_utilization_ratio",
            "Channel traffic / theoretical peak.",
        );
        for c in &mem.channels {
            if let Some(u) = c.util_pct {
                let _ = writeln!(
                    o,
                    "amd_pcm_dram_channel_utilization_ratio{{socket=\"{}\",channel=\"{}\"}} {:.5}",
                    c.socket,
                    c.channel,
                    u / 100.0
                );
            }
        }
    }
    fam(
        &mut o,
        "socket_dram_bytes_per_second",
        "DRAM traffic per socket.",
    );
    for s in &m.sockets {
        let sk = s.socket.unwrap_or(0);
        if let (Some(r), Some(w)) = (s.dram_read_mbs, s.dram_write_mbs) {
            let _ = writeln!(
                o,
                "amd_pcm_socket_dram_bytes_per_second{{socket=\"{sk}\",dir=\"read\"}} {:.0}",
                r * 1e6
            );
            let _ = writeln!(
                o,
                "amd_pcm_socket_dram_bytes_per_second{{socket=\"{sk}\",dir=\"write\"}} {:.0}",
                w * 1e6
            );
        }
        let _ = writeln!(
            o,
            "amd_pcm_socket_dram_bytes_per_second{{socket=\"{sk}\",dir=\"total\"}} {:.0}",
            s.dram_total_mbs * 1e6
        );
    }
    fam(
        &mut o,
        "socket_package_watts",
        "RAPL package power per socket.",
    );
    for s in &m.sockets {
        if let Some(w) = s.package_watts {
            let _ = writeln!(
                o,
                "amd_pcm_socket_package_watts{{socket=\"{}\"}} {:.3}",
                s.socket.unwrap_or(0),
                w
            );
        }
    }
    fam(
        &mut o,
        "socket_cores_watts",
        "Sum of RAPL core power per socket.",
    );
    for s in &m.sockets {
        if let Some(w) = s.cores_watts {
            let _ = writeln!(
                o,
                "amd_pcm_socket_cores_watts{{socket=\"{}\"}} {:.3}",
                s.socket.unwrap_or(0),
                w
            );
        }
    }
    fam(&mut o, "socket_ipc", "Instructions per cycle per socket.");
    for s in &m.sockets {
        let _ = writeln!(
            o,
            "amd_pcm_socket_ipc{{socket=\"{}\"}} {:.4}",
            s.socket.unwrap_or(0),
            s.ipc
        );
    }
    fam(
        &mut o,
        "socket_instructions_per_second",
        "Retired instructions per second per socket.",
    );
    for s in &m.sockets {
        let _ = writeln!(
            o,
            "amd_pcm_socket_instructions_per_second{{socket=\"{}\"}} {:.0}",
            s.socket.unwrap_or(0),
            s.instructions_per_s
        );
    }
    fam(&mut o, "core_power_watts", "RAPL power per physical core.");
    for c in &m.core_energy {
        let _ = writeln!(
            o,
            "amd_pcm_core_power_watts{{socket=\"{}\",core=\"{}\"}} {:.3}",
            c.socket, c.core, c.watts
        );
    }
    fam(
        &mut o,
        "thread_ipc",
        "Instructions per cycle per logical CPU.",
    );
    for c in &m.cores {
        let _ = writeln!(
            o,
            "amd_pcm_thread_ipc{{socket=\"{}\",core=\"{}\",cpu=\"{}\"}} {:.4}",
            c.socket, c.core, c.cpu, c.ipc
        );
    }
    fam(
        &mut o,
        "thread_effective_ghz",
        "Unhalted cycles per wall second (GHz) per logical CPU.",
    );
    for c in &m.cores {
        let _ = writeln!(
            o,
            "amd_pcm_thread_effective_ghz{{socket=\"{}\",core=\"{}\",cpu=\"{}\"}} {:.4}",
            c.socket, c.core, c.cpu, c.effective_ghz
        );
    }
    fam(
        &mut o,
        "l3_accesses_per_second",
        "L3 lookups per second per CCX.",
    );
    for x in &m.ccx {
        let _ = writeln!(
            o,
            "amd_pcm_l3_accesses_per_second{{socket=\"{}\",ccx=\"{}\"}} {:.0}",
            x.socket, x.ccx, x.l3_accesses_per_s
        );
    }
    fam(
        &mut o,
        "l3_misses_per_second",
        "L3 misses per second per CCX.",
    );
    for x in &m.ccx {
        let _ = writeln!(
            o,
            "amd_pcm_l3_misses_per_second{{socket=\"{}\",ccx=\"{}\"}} {:.0}",
            x.socket, x.ccx, x.l3_misses_per_s
        );
    }
    if let Some(io) = &m.io {
        prom_io(&mut o, io);
    }
    fam(&mut o, "l3_hit_ratio", "L3 hit ratio per CCX.");
    for x in &m.ccx {
        if let Some(h) = x.l3_hit_ratio {
            let _ = writeln!(
                o,
                "amd_pcm_l3_hit_ratio{{socket=\"{}\",ccx=\"{}\"}} {:.5}",
                x.socket, x.ccx, h
            );
        }
    }
    o
}

fn prom_io(o: &mut String, io: &crate::io::IoSnapshot) {
    let fam = |o: &mut String, name: &str, help: &str| {
        let _ = writeln!(
            o,
            "# HELP amd_pcm_{name} {help}\n# TYPE amd_pcm_{name} gauge"
        );
    };
    let lbl = |d: &crate::io::IoDeviceRate| {
        format!(
            "bdf=\"{}\",kind=\"{}\",name=\"{}\",rc=\"{}\"",
            d.bdf,
            d.kind.label().to_lowercase(),
            esc(&d.name),
            d.root
        )
    };
    fam(
        o,
        "pcie_bytes_per_second",
        "PCIe DMA traffic per device; dir=h2d is CPU-to-device (device reads host memory), d2h is device-to-CPU, total when the direction is unknown.",
    );
    for d in &io.devices {
        let l = lbl(d);
        match (d.h2d_mbs, d.d2h_mbs) {
            (Some(h), Some(w)) => {
                let _ = writeln!(
                    o,
                    "amd_pcm_pcie_bytes_per_second{{{l},dir=\"h2d\"}} {:.0}",
                    h * 1e6
                );
                let _ = writeln!(
                    o,
                    "amd_pcm_pcie_bytes_per_second{{{l},dir=\"d2h\"}} {:.0}",
                    w * 1e6
                );
            }
            _ => {
                let _ = writeln!(
                    o,
                    "amd_pcm_pcie_bytes_per_second{{{l},dir=\"total\"}} {:.0}",
                    d.total_mbs * 1e6
                );
            }
        }
    }
    fam(
        o,
        "pcie_link_utilization_ratio",
        "Busier direction / link (or port) capacity per device.",
    );
    for d in &io.devices {
        if let Some(u) = d.util_pct {
            let _ = writeln!(
                o,
                "amd_pcm_pcie_link_utilization_ratio{{{}}} {:.5}",
                lbl(d),
                u / 100.0
            );
        }
    }
    fam(
        o,
        "pcie_link_capacity_bytes_per_second",
        "Payload capacity per direction (PCIe gen x width, or NIC port speed).",
    );
    for d in &io.devices {
        if let Some(c) = d.capacity_mbs {
            let _ = writeln!(
                o,
                "amd_pcm_pcie_link_capacity_bytes_per_second{{{}}} {:.0}",
                lbl(d),
                c * 1e6
            );
        }
    }
    fam(
        o,
        "pcie_iommu_requests_per_second",
        "Translated DMA requests per device (AMD IOMMU PMU).",
    );
    for d in &io.devices {
        if let Some(r) = d.iommu_requests_per_s {
            let _ = writeln!(
                o,
                "amd_pcm_pcie_iommu_requests_per_second{{{}}} {:.0}",
                lbl(d),
                r
            );
        }
    }
    fam(
        o,
        "pcie_device_bytes_per_second",
        "Raw device-side counters (NVML rx/tx, netdev tx/rx, amdgpu) as h2d/d2h.",
    );
    for d in &io.devices {
        if let (Some(h), Some(w)) = (d.device_h2d_raw_mbs, d.device_d2h_raw_mbs) {
            let l = lbl(d);
            let _ = writeln!(
                o,
                "amd_pcm_pcie_device_bytes_per_second{{{l},dir=\"h2d\"}} {:.0}",
                h * 1e6
            );
            let _ = writeln!(
                o,
                "amd_pcm_pcie_device_bytes_per_second{{{l},dir=\"d2h\"}} {:.0}",
                w * 1e6
            );
        }
    }
    fam(
        o,
        "pcie_source_disagreement",
        "1 when IOMMU and device-side counters disagree.",
    );
    for d in &io.devices {
        let _ = writeln!(
            o,
            "amd_pcm_pcie_source_disagreement{{{}}} {}",
            lbl(d),
            d.disagree as u8
        );
    }
    fam(
        o,
        "root_complex_iommu_requests_per_second",
        "All translated DMA requests per IOMMU / root complex (incl. unlisted devices).",
    );
    for r in &io.roots {
        if let Some(q) = r.iommu_requests_per_s {
            let _ = writeln!(
                o,
                "amd_pcm_root_complex_iommu_requests_per_second{{rc=\"{}\"}} {:.0}",
                r.root, q
            );
        }
    }
    fam(o, "io_bytes_per_second", "CPU-GPU and CPU-NIC totals.");
    for (k, t) in [("gpu", &io.gpu), ("nic", &io.nic)] {
        let _ = writeln!(
            o,
            "amd_pcm_io_bytes_per_second{{class=\"{k}\",dir=\"h2d\"}} {:.0}",
            t.h2d_mbs * 1e6
        );
        let _ = writeln!(
            o,
            "amd_pcm_io_bytes_per_second{{class=\"{k}\",dir=\"d2h\"}} {:.0}",
            t.d2h_mbs * 1e6
        );
    }
}

/// Grafana dashboard (import via Dashboards → Import, pick a Prometheus datasource).
pub fn grafana_dashboard() -> String {
    let panel = |id: u32, title: &str, expr: &str, legend: &str, unit: &str, x: u32, y: u32| {
        serde_json::json!({
            "id": id, "type": "timeseries", "title": title,
            "datasource": {"type": "prometheus", "uid": "${DS_PROMETHEUS}"},
            "gridPos": {"h": 8, "w": 12, "x": x, "y": y},
            "fieldConfig": {"defaults": {"unit": unit}, "overrides": []},
            "targets": [{"expr": expr, "legendFormat": legend, "refId": "A"}]
        })
    };
    let d = serde_json::json!({
        "__inputs": [{"name": "DS_PROMETHEUS", "label": "Prometheus", "type": "datasource", "pluginId": "prometheus"}],
        "title": "amd-pcm sensor server",
        "uid": "amd-pcm",
        "schemaVersion": 39,
        "refresh": "5s",
        "time": {"from": "now-15m", "to": "now"},
        "panels": [
            panel(1, "DRAM bandwidth per channel", "amd_pcm_dram_channel_bytes_per_second", "S{{socket}} Ch{{channel}} {{slot}} {{dir}}", "Bps", 0, 0),
            panel(2, "DRAM bandwidth per socket", "amd_pcm_socket_dram_bytes_per_second", "S{{socket}} {{dir}}", "Bps", 12, 0),
            panel(3, "Package power", "amd_pcm_socket_package_watts", "S{{socket}} package", "watt", 0, 8),
            panel(4, "Core power", "amd_pcm_core_power_watts", "S{{socket}} core {{core}}", "watt", 12, 8),
            panel(5, "IPC per socket", "amd_pcm_socket_ipc", "S{{socket}}", "none", 0, 16),
            panel(6, "Effective GHz per CPU", "amd_pcm_thread_effective_ghz", "cpu {{cpu}}", "none", 12, 16),
            panel(7, "L3 hit ratio per CCX", "amd_pcm_l3_hit_ratio", "S{{socket}} CCX {{ccx}}", "percentunit", 0, 24),
            panel(8, "DRAM channel utilisation", "amd_pcm_dram_channel_utilization_ratio", "S{{socket}} Ch{{channel}}", "percentunit", 12, 24),
            panel(9, "CPU↔GPU bandwidth per GPU", "amd_pcm_pcie_bytes_per_second{kind=~\"gpu|acc\"}", "{{name}} {{bdf}} {{dir}}", "Bps", 0, 32),
            panel(10, "CPU↔NIC bandwidth per NIC", "amd_pcm_pcie_bytes_per_second{kind=\"nic\"}", "{{name}} {{bdf}} {{dir}}", "Bps", 12, 32),
            panel(11, "PCIe link utilisation", "amd_pcm_pcie_link_utilization_ratio", "{{name}} {{bdf}}", "percentunit", 0, 40),
            panel(12, "IO totals", "amd_pcm_io_bytes_per_second", "{{class}} {{dir}}", "Bps", 12, 40)
        ]
    });
    serde_json::to_string_pretty(&d).unwrap_or_default()
}
