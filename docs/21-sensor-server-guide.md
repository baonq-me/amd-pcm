# 21 · amd-pcm-sensor-server guide

**Type:** guide · **Status:** current (`8f3c673`, PCIe metrics in `3664d20`) · **Area:** sensor-server · **Affects:** Prometheus/Grafana users, the built-in web dashboard

## TL;DR

An HTTP(S) server that samples AMD performance counters every `--interval` seconds (default 1 s) and
keeps `--history` seconds (default 300) of raw counter values. Any window up to that length can be
served as per-second rates, the same model as Intel's `pcm-sensor-server`.

## Options
```
-p, --port N        TCP port (default 9738)
-l, --listen ADDR   bind address (default 0.0.0.0)
-i, --interval SEC  sampling interval (default 1.0)
    --history SEC   history for /persecond/N (default 300)
-s, --https         HTTPS; needs --cert and --key (PEM)
-d, --daemon        detach into the background
-D, --debug         log requests to stderr
    --backend B     memory backend auto|df|umc|msr;  --all  --total  --map 0:A,...
```

## Endpoints
| Path | Type | Notes |
|------|------|-------|
| `/` | HTML / JSON / Prometheus | content negotiated on `Accept` |
| `/metrics` | `text/plain; version=0.0.4` | Prometheus scrape target |
| `/persecond` | JSON | last interval |
| `/persecond/N` | JSON | average over the last N seconds (404 if N > history) |
| `/inventory` | JSON | CPUs, channels, CCXs, energy domains, warnings |
| `/dashboard` | JSON | Grafana dashboard, also in `scripts/grafana/` |
| `/healthz` | text | `ok` |

Before the first full interval has completed, the data endpoints return `503`.

## Prometheus metrics
| Metric | Labels | Unit |
|--------|--------|------|
| `amd_pcm_dram_channel_bytes_per_second` | socket, channel, slot, dir=read/write/total | B/s |
| `amd_pcm_dram_channel_utilization_ratio` | socket, channel | 0–1 |
| `amd_pcm_socket_dram_bytes_per_second` | socket, dir | B/s |
| `amd_pcm_socket_package_watts` | socket | W (RAPL energy-pkg) |
| `amd_pcm_socket_cores_watts` | socket | W (sum of RAPL energy-core) |
| `amd_pcm_core_power_watts` | socket, core | W |
| `amd_pcm_socket_ipc`, `amd_pcm_socket_instructions_per_second` | socket | |
| `amd_pcm_thread_ipc`, `amd_pcm_thread_effective_ghz` | socket, core, cpu | effective GHz = unhalted cycles / wall time |
| `amd_pcm_l3_accesses_per_second`, `amd_pcm_l3_misses_per_second`, `amd_pcm_l3_hit_ratio` | socket, ccx | |
| `amd_pcm_interval_seconds` | | s |

## JSON (`/persecond`)
```json
{ "timestamp": 1795709292.8, "interval_s": 1.0,
  "system":  { "socket": null, "package_watts": 127.7, "cores_watts": 47.5, "dram_read_mbs": 3860.0,
               "dram_write_mbs": 4133.4, "dram_total_mbs": 7993.3, "instructions_per_s": 4.49e10,
               "cycles_per_s": 2.02e10, "ipc": 2.22 },
  "sockets": [ { "socket": 0, ... } ],
  "memory":  { "channels": [ { "socket": 0, "channel": 0, "label": "A", "read_mbs": ..., "write_mbs": ...,
                               "util_pct": ..., "coverage": 0.5 } ], ... },
  "cores":   [ { "cpu": 0, "core": 0, "socket": 0, "ipc": 2.1, "effective_ghz": 3.9, ... } ],
  "core_energy": [ { "cpu": 0, "core": 0, "socket": 0, "watts": 3.8 } ],
  "ccx":     [ { "ccx": 0, "socket": 0, "l3_accesses_per_s": ..., "l3_misses_per_s": ..., "l3_hit_ratio": 0.72 } ] }
```

## Deployment
* systemd: `scripts/systemd/amd-pcm-sensor-server.service`, which runs as a dynamic user with
  `CAP_PERFMON` + `CAP_DAC_READ_SEARCH`.
* pm2: `pm2 start scripts/pm2/amd-pcm-sensor-server.pm2.json` (the binary needs the capabilities above).
* HTTPS: either use built-in TLS (`-s --cert --key`) or bind to 127.0.0.1 and put Caddy in front
  (`scripts/caddy/Caddyfile.sensor-server`).

Footprint: about 3 MB RSS, and under 0.1 % of one CPU at a 1 s interval.


## Related

- [20 · amd-pcm-iio guide](20-amd-pcm-iio-guide.md) for the PCIe metric families and their fusion
- Problems: [14](14-daemon-fork-loses-threads.md) `--daemon` lost the HTTP thread,
  [15](15-negative-zero-in-output.md) `-0.0` in output, [17](17-permissions-and-capabilities.md)
  permissions and capabilities
- Validation report: [reports/2026-11-26-sensor-server-report.html](reports/2026-11-26-sensor-server-report.html)
- Code: `src/amd-pcm-sensor-server.rs`, `src/server.rs`, `src/server_page.rs`, `src/collector.rs`;
  deployment files in `scripts/` (systemd, pm2, Caddy, Grafana/Prometheus)
