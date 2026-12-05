# 03 · amd-pcm-sensor-server: metrics over HTTP(S)

**Type:** guide · **Status:** current (`8f3c673`, PCIe metrics in `3664d20`) · **Area:** sensor-server · **Affects:** Prometheus/Grafana users, the built-in web dashboard

## TL;DR

An HTTP(S) server that samples AMD performance counters every `--interval` seconds (default 1 s) and
keeps `--history` seconds (default 300) of raw counter values. Any window up to that length can be
served as per-second rates, the same model as Intel's `pcm-sensor-server`.

## Contents

- Guide: [options](#options), [endpoints](#endpoints), [Prometheus metrics](#prometheus-metrics),
  [JSON](#json-persecond), [deployment](#deployment)
- Problems and fixes
- [P14 · `--daemon` lost the HTTP accept thread in fork()](#p14)
- [P15 · `-0.0` in JSON and Prometheus output when no counter can be opened](#p15)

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

## Problems and fixes

<a id="p14"></a>
### P14 · `--daemon` lost the HTTP accept thread in fork()

**Status:** fixed in `c311d02` (before the sensor server was first committed) · **Area:** sensor-server · **Affects:** `amd-pcm-sensor-server -d` / `--daemon`

#### TL;DR

With `-d`, the sensor server detached and kept listening on its port, but no request ever got an answer. `tiny_http::Server::http()` starts its accept thread as soon as it binds. `libc::daemon()` then forks, and only the calling thread exists in the child. The daemon was left with a listening socket and no thread to accept connections. The server now checks the port with a plain `std::net::TcpListener`, detaches, and only then creates the real `tiny_http` server, opens the counters and spawns its threads.

#### Symptom

The process detached and the port showed as `LISTEN`, but clients hung until their own timeout. The same failure, reproduced with a small test program using the same `tiny_http` 0.12 and `libc::daemon()` (bind first, then daemon):

```
== before: pid 611228, threads in process: 1, listening: 1
$ curl -sS --max-time 3 http://127.0.0.1:18731/
curl: (28) Operation timed out after 3001 milliseconds with 0 bytes received
```

The detached process had **one** thread. That thread was blocked in `server.recv()`, waiting for a connection that only the missing accept thread could deliver. Without `-d` the server worked, because no fork happened.

#### Root cause

`fork(2)` duplicates the calling thread only. Any other thread in the parent, together with whatever it was doing, does not exist in the child. `daemon(3)` forks, and the parent exits. In `tiny_http` 0.12, `Server::http()` binds the socket and spawns the thread that calls `accept()`. A server built before `daemon()` therefore has its listening socket in the child (file descriptors are inherited) but not its accept loop.

```mermaid
sequenceDiagram
    participant P as "parent: main thread"
    participant A as "parent: tiny_http accept thread"
    participant C as "child (daemon): main thread"
    participant K as "client"
    Note over P,C: Before (bind, then daemon)
    P->>A: Server::http() binds and spawns accept thread
    P->>C: daemon() forks, parent exits
    Note over A: not copied into the child
    K->>C: TCP connect (kernel queues it on the inherited socket)
    C-->>C: server.recv() waits forever
    K-->>K: timeout after 3 s
```

```mermaid
sequenceDiagram
    participant P as "parent: main thread"
    participant C as "child (daemon): main thread"
    participant A as "child: tiny_http accept thread"
    participant W as "child: sampler + 4 HTTP workers"
    participant K as "client"
    Note over P,C: After (check, daemon, then bind)
    P->>P: TcpListener::bind(addr), drop it (errors still reach stderr)
    P->>P: read --cert / --key
    P->>C: daemon() forks, parent exits
    C->>A: Server::http() / https() binds and spawns accept thread
    C->>C: Collector::with_io() opens the counters
    C->>W: spawn sampler and 4 worker threads
    K->>A: GET /healthz
    A->>W: queued request
    W-->>K: 200 ok
```

There is a second reason for this order. `daemon(0, 0)` points stdin, stdout and stderr at `/dev/null`. A busy port or an unreadable key file reported after the fork would be silently lost. The pre-bind check and the TLS file reads happen first, so those errors still reach the terminal.

#### Fix

`src/amd-pcm-sensor-server.rs`, `run()`:

```rust
let addr = format!("{}:{}", o.listen, o.port);
// Validate the port and TLS files while stderr is still attached ...
drop(std::net::TcpListener::bind(&addr).with_context(|| format!("bind {addr}"))?);
let tls = if o.https { /* read --cert and --key into tiny_http::SslConfig */ } else { None };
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
```

The sampler thread, the four HTTP worker threads and the Ctrl-C handler are all created after this point, so they live in the surviving process. Opening the perf counters after the fork also means the file descriptors belong to the process that reads them.

The pre-bind check leaves a short window: another process could take the port between `drop()` and the real bind. In that case the real bind fails after detaching and the error is not visible. This is accepted. The check exists to catch the common mistake (port already in use) where someone can see it.

#### Evidence

![Threads that survive daemon() before and after the fix](assets/p14-daemon-threads.svg)

| Run | Order | Threads in detached process | `curl` result |
|---|---|---:|---|
| Test program | bind → `daemon()` | 1 | timed out after 3001 ms, 0 bytes |
| Test program | check → `daemon()` → bind | 6 | `ok` |
| `sudo amd-pcm-sensor-server -d -l 127.0.0.1 -p 19738` (HEAD) | check → `daemon()` → bind | 14 | `/healthz` → `ok`, HTTP 200 in 0.6 ms |

Transcript of the real server on the Zen 3 dev host (2026-12-05):

```
$ sudo ./target/release/amd-pcm-sensor-server -d -l 127.0.0.1 -p 19738; echo "launcher returned: exit $?"
launcher returned: exit 0
$ ps -o pid,ppid,nlwp,user,cmd -p $(pgrep -f -x './target/release/amd-pcm-sensor-server -d -l 127.0.0.1 -p 19738')
    PID    PPID NLWP USER     CMD
 613506       1   14 root     ./target/release/amd-pcm-sensor-server -d -l 127.0.0.1 -p 19738
$ curl -sS -w ' (HTTP %{http_code}, %{time_total}s)\n' http://127.0.0.1:19738/healthz
ok
 (HTTP 200, 0.000599s)
```

`PPID 1` confirms the process detached. By name (`/proc/PID/task/*/comm`), the 14 threads are 11 unnamed ones (main loop, `tiny_http` threads, the sampler and the 4 HTTP workers among them), `ctrl-c` (the signal handler thread), `nvml-pcie` (the NVML sampling thread) and one thread started inside the NVIDIA driver library.

#### How to check it yourself

```sh
cargo build --release
sudo ./target/release/amd-pcm-sensor-server -d -l 127.0.0.1 -p 19738
pid=$(pgrep -f -x './target/release/amd-pcm-sensor-server -d -l 127.0.0.1 -p 19738')
ps -o pid,ppid,nlwp,cmd -p "$pid"          # PPID 1, more than one thread
curl -sS --max-time 3 http://127.0.0.1:19738/healthz    # prints ok
sudo kill "$pid"

# The pre-bind check still reports errors on the terminal:
python3 -m http.server --bind 127.0.0.1 19739 & sleep 1
sudo ./target/release/amd-pcm-sensor-server -d -l 127.0.0.1 -p 19739; echo "exit $?"
# amd-pcm-sensor-server: bind 127.0.0.1:19739: Address already in use (os error 98)
# exit 1
kill %1
```

Under systemd or pm2, do not pass `-d`. Both supervisors expect the process to stay in the foreground (`scripts/systemd/amd-pcm-sensor-server.service` runs it without `-d`).

#### Related

- [`src/amd-pcm-sensor-server.rs`](../src/amd-pcm-sensor-server.rs), `run()`
- Commit `c311d02` (sensor-server: add amd-pcm-sensor-server with Prometheus, JSON and live dashboard)
- [`docs/21-sensor-server-guide.md`](03-amd-pcm-sensor-server.md), options and deployment
- [`scripts/systemd/amd-pcm-sensor-server.service`](../scripts/systemd/amd-pcm-sensor-server.service)
- `fork(2)`: "The child process is created with a single thread—the one that called fork()."

<a id="p15"></a>
### P15 · `-0.0` in JSON and Prometheus output when no counter can be opened

**Status:** fixed in `30b3732` · **Area:** collector / sampler / sensor-server · **Affects:** `/persecond`, `/metrics` and `amd-pcm-memory` totals on hosts where every PMU is blocked or absent

#### TL;DR

On a host where no counter could be opened (the Vast.ai containers, `perf_event_paranoid=4`), the sensor server reported instructions and cycles per second as `-0.0` in JSON and `-0` in Prometheus. Rust's `impl Sum for f64` starts from negative zero, so summing an empty iterator returns `-0.0`. With at least one element, `-0.0 + x` gives `x`, which is why no working host ever showed it. The totals now use `fold(0.0, |a, b| a + b)`, and a regression test checks for a positive zero.

#### Symptom

Found during the cloud tests ([18](04-build-permissions-and-platforms.md#p18)). The output below is from the regression test run against the code just before the fix (`30b3732^`), with an inventory that has no channels, no CPUs, no energy domains and no CCX. That is what the collector sees when every PMU is blocked:

```
JSON: {"timestamp":1.0,"interval_s":1.0,"system":{"socket":null,"package_watts":null,"cores_watts":null,
       "dram_read_mbs":null,"dram_write_mbs":null,"dram_total_mbs":0.0,"instructions_per_s":-0.0,
       "cycles_per_s":-0.0,"ipc":0.0},"sockets":[{"socket":0,...,"instructions_per_s":-0.0,"cycles_per_s":-0.0,"ipc":0.0}],
       "memory":null,"cores":[],"core_energy":[],"ccx":[]}
PROM: amd_pcm_socket_ipc{socket="0"} 0.0000
      amd_pcm_socket_instructions_per_second{socket="0"} -0
```

```
---- empty_inventory_reports_positive_zero stdout ----
thread 'empty_inventory_reports_positive_zero' panicked at tests/sensor_server.rs:224:9:
got -0.0
test result: FAILED. 0 passed; 1 failed
```

`-0.0 == 0.0` is true in IEEE 754, so Prometheus queries and Grafana panels still work. But the value looks like a bug to anyone reading the JSON, and string comparisons in scripts can fail on it.

#### Root cause

`core::iter::Sum` for `f64` is implemented as a fold that starts from `-0.0`. Negative zero is the additive identity that keeps the sign right in every case: `-0.0 + -0.0 = -0.0`, and `-0.0 + x = x` for every other `x`. The consequence is that the sum of nothing is `-0.0`:

```
$ cat nz.rs
fn main() {
    let v: Vec<f64> = vec![];
    let s: f64 = v.iter().sum();
    let f: f64 = v.iter().fold(0.0, |a, b| a + b);
    println!("sum  of empty = {:?}  (is_sign_negative = {})", s, s.is_sign_negative());
    println!("fold of empty = {:?}  (is_sign_negative = {})", f, f.is_sign_negative());
    println!("serde-style Display: {} / {}", s, f);
}
$ rustc -O nz.rs && ./nz
sum  of empty = -0.0  (is_sign_negative = true)
fold of empty = 0.0  (is_sign_negative = false)
serde-style Display: -0 / 0
```

(rustc 1.93.1.) `serde_json` writes the value as `-0.0`, and `format!("{:.0}", v)` in the Prometheus writer prints `-0`.

```mermaid
flowchart LR
    A["host blocks every PMU<br/>(paranoid=4, no amd_uncore)"] --> B["Collector inventory:<br/>no CPUs, no channels"]
    B --> C["cores.iter().filter(socket).map(ips)"]
    C --> D{"any item?"}
    D -- "yes (normal host)" --> E["-0.0 + x = x<br/>correct"]
    D -- "no" --> F[".sum() returns its start value -0.0"]
    F --> G["serde_json: -0.0<br/>Prometheus {:.0}: -0"]
    C --> H[".fold(0.0, add) instead"]
    H --> I["0.0 when empty"]
```

`dram_total_mbs` shows `0.0` in the output above even before the fix. The socket's DRAM total comes from `unwrap_or(0.0)`, so the system sum had one element (`-0.0 + 0.0 = 0.0`). The same sum over an inventory with no sockets would still have printed `-0.0`, so it was changed as well.

#### Fix

Every plain `f64` total that can run over an empty list now starts from `+0.0`. `src/collector.rs`, `Calc::compute()`:

```rust
let ins: f64 = cores
    .iter()
    .filter(|c| c.socket == s)
    .map(|c| c.instructions_per_s)
    .fold(0.0, |a, b| a + b);
...
dram_total_mbs: sockets
    .iter()
    .map(|s| s.dram_total_mbs)
    .fold(0.0, |a, b| a + b),
```

`src/sampler.rs`, the `amd-pcm-memory` system total:

```rust
system_total_mbs: sockets.iter().map(|s| s.total_mbs).fold(0.0, |a, b| a + b),
```

Two `.sum()` calls remain in `collector.rs` (`package_watts`, `cores_watts`). They are guarded by `(!pkg_w.is_empty()).then(...)`, so they never run on an empty list, and an empty list gives `null` instead. The IO totals added later in `src/io/mod.rs` use the same `fold(0.0, ...)` form.

Regression test `tests/sensor_server.rs`, `empty_inventory_reports_positive_zero`:

```rust
let m = calc.compute(&empty(0), &empty(1));
for v in [
    m.system.instructions_per_s,
    m.system.cycles_per_s,
    m.system.dram_total_mbs,
] {
    assert!(v == 0.0 && v.is_sign_positive(), "got {v:?}");
}
assert!(!amd_pcm::server::to_json(&m).contains("-0.0"));
```

#### Evidence

![Iterator::sum starts from -0.0, fold(0.0) from +0.0](assets/p15-negative-zero-sum.svg)

| Field (empty inventory) | Before `30b3732` | After `30b3732` |
|---|---|---|
| JSON `system.instructions_per_s` | `-0.0` | `0.0` |
| JSON `system.cycles_per_s` | `-0.0` | `0.0` |
| JSON `sockets[0].instructions_per_s` | `-0.0` | `0.0` |
| Prometheus `amd_pcm_socket_instructions_per_second{socket="0"}` | `-0` | `0` |
| `empty_inventory_reports_positive_zero` | FAILED (`got -0.0`) | ok |

Both columns come from running the same test file, with JSON and Prometheus printing added, against source trees exported with `git archive 30b3732^` and `git archive 30b3732`.

#### How to check it yourself

```sh
# The language behaviour
printf 'fn main(){let v:Vec<f64>=vec![];println!("{:?} {:?}",v.iter().sum::<f64>(),v.iter().fold(0.0,|a,b|a+b));}' > /tmp/nz.rs
rustc -o /tmp/nz /tmp/nz.rs && /tmp/nz          # -0.0 0.0

# The regression test on HEAD
cargo test --test sensor_server empty_inventory_reports_positive_zero

# The test against the old code (fails with "got -0.0")
mkdir /tmp/old && git archive 30b3732^ | tar -x -C /tmp/old
git show 30b3732:tests/sensor_server.rs > /tmp/old/tests/sensor_server.rs
(cd /tmp/old && cargo test --test sensor_server empty_inventory)

# Scan for new unguarded f64 sums
grep -rn '\.sum()' src/ | grep -v is_empty
```

#### Related

- [`src/collector.rs`](../src/collector.rs), `Calc::compute()`
- [`src/sampler.rs`](../src/sampler.rs), `system_total_mbs`
- [`tests/sensor_server.rs`](../tests/sensor_server.rs), `empty_inventory_reports_positive_zero`
- Commit `30b3732` (collector: report positive zero when no counters are available)
- [18 · Cloud test machines block counters](04-build-permissions-and-platforms.md#p18), where it was found
- [`docs/23-cloud-platform-test-log.md`](04-build-permissions-and-platforms.md#cloud-platform-test-log), "Bugs found and fixed"

## Related

- [20 · amd-pcm-iio guide](02-amd-pcm-iio.md) for the PCIe metric families and their fusion
- Problems: [14](#p14) `--daemon` lost the HTTP thread,
  [15](#p15) `-0.0` in output, [17](04-build-permissions-and-platforms.md#p17)
  permissions and capabilities
- Validation report: [reports/2026-11-26-sensor-server-report.html](reports/2026-11-26-sensor-server-report.html)
- Code: `src/amd-pcm-sensor-server.rs`, `src/server.rs`, `src/server_page.rs`, `src/collector.rs`;
  deployment files in `scripts/` (systemd, pm2, Caddy, Grafana/Prometheus)
