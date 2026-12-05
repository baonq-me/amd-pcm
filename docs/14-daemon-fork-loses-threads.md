# 14 · `--daemon` lost the HTTP accept thread in fork()

**Type:** problem · **Status:** fixed in `c311d02` (before the sensor server was first committed) · **Area:** sensor-server · **Affects:** `amd-pcm-sensor-server -d` / `--daemon`

## TL;DR

With `-d`, the sensor server detached and kept listening on its port, but no request ever got an answer. `tiny_http::Server::http()` starts its accept thread as soon as it binds. `libc::daemon()` then forks, and only the calling thread exists in the child. The daemon was left with a listening socket and no thread to accept connections. The server now checks the port with a plain `std::net::TcpListener`, detaches, and only then creates the real `tiny_http` server, opens the counters and spawns its threads.

## Symptom

The process detached and the port showed as `LISTEN`, but clients hung until their own timeout. The same failure, reproduced with a small test program using the same `tiny_http` 0.12 and `libc::daemon()` (bind first, then daemon):

```
== before: pid 611228, threads in process: 1, listening: 1
$ curl -sS --max-time 3 http://127.0.0.1:18731/
curl: (28) Operation timed out after 3001 milliseconds with 0 bytes received
```

The detached process had **one** thread. That thread was blocked in `server.recv()`, waiting for a connection that only the missing accept thread could deliver. Without `-d` the server worked, because no fork happened.

## Root cause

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

## Fix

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

## Evidence

![Threads that survive daemon() before and after the fix](assets/14-daemon-threads.svg)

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

## How to check it yourself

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

## Related

- [`src/amd-pcm-sensor-server.rs`](../src/amd-pcm-sensor-server.rs), `run()`
- Commit `c311d02` (sensor-server: add amd-pcm-sensor-server with Prometheus, JSON and live dashboard)
- [`docs/21-sensor-server-guide.md`](21-sensor-server-guide.md), options and deployment
- [`scripts/systemd/amd-pcm-sensor-server.service`](../scripts/systemd/amd-pcm-sensor-server.service)
- `fork(2)`: "The child process is created with a single thread—the one that called fork()."
