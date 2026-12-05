# 16 · Panic "failed printing to stdout: Broken pipe" when piped into `head`

**Type:** problem · **Status:** fixed in `c5ef6fd` (amd-pcm-memory) and `1c5f41e` (amd-pcm-iio), both from their first commit · **Area:** amd-pcm-memory, amd-pcm-iio · **Affects:** any use of the CLI tools in a shell pipeline that closes early (`| head`, `| grep -m1`, `| less` then `q`)

## TL;DR

`amd-pcm-memory ... | head` ended with a Rust panic message and exit status 101 instead of stopping quietly. Rust programs start with `SIGPIPE` ignored, so writing to a closed pipe returns `EPIPE`, and `println!` turns that error into a panic. Both CLI tools now restore the default `SIGPIPE` action at the start of `main`. The kernel then ends the process quietly when the reader goes away, as it does for `cat` or `yes`.

## Symptom

While developing `amd-pcm-memory`, piping its periodic output into `head` printed a panic after the wanted lines. The same behaviour, reproduced with a minimal Rust program built by the same rustc 1.93.1:

```
$ cat pipe.rs
fn main() { for i in 0..100000 { println!("line {i}"); } }
$ rustc -O pipe.rs && ./pipe | head -2; echo "exit statuses: ${PIPESTATUS[@]}"
line 0
line 1

thread 'main' (603741) panicked at library/std/src/io/stdio.rs:1165:9:
failed printing to stdout: Broken pipe (os error 32)
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
exit statuses: 101 0
```

The data was correct. The problem was the noise on stderr and the exit status 101: under `set -o pipefail` a script sees a failure, and logs collect a panic message for something that is normal pipe behaviour.

## Root cause

```mermaid
sequenceDiagram
    participant T as "amd-pcm-memory"
    participant K as "kernel pipe"
    participant H as "head -2"
    T->>K: write lines 1-2
    K->>H: lines 1-2
    H->>H: prints 2 lines, exits
    T->>K: write next sample
    alt SIGPIPE ignored (Rust default)
        K-->>T: write() fails with EPIPE
        T->>T: println! panics: "failed printing to stdout"
        T-->>T: exit 101, message on stderr
    else SIGPIPE default (SIG_DFL, the fix)
        K-->>T: SIGPIPE
        T-->>T: terminated by signal 13, exit status 141, no message
    end
```

The Rust runtime sets `SIGPIPE` to `SIG_IGN` before `main` runs. This suits network servers: a client that disconnects should produce an error on that socket, not kill the whole process. A filter-style CLI wants the opposite. `print!`/`println!` treat every write error as fatal and panic. That includes `EPIPE`.

## Fix

`src/amd-pcm-memory.rs`:

```rust
fn main() {
    // behave like a normal CLI when piped into `head` etc.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    if let Err(e) = run() {
        eprintln!("amd-pcm-memory: {e:#}");
        std::process::exit(1);
    }
}
```

`src/amd-pcm-iio.rs` has the same line as the first statement of `main` (line 153).

`amd-pcm-sensor-server` does **not** reset `SIGPIPE`, and should not. It writes to stdout only for `--help` and `--version`. Its HTTP responses go to sockets, where an `EPIPE` from a disconnecting client must stay a per-request error. The `-serve` Prometheus exporter in `amd-pcm-memory` is safe even with `SIG_DFL`: on Linux, Rust's `TcpStream` writes with `send(..., MSG_NOSIGNAL)`, so a client that closes early produces `Broken pipe (os error 32)` on that stream and no signal. A test program with `SIG_DFL` set, writing 1 MiB blocks to a client that had already closed, printed `write error: Broken pipe (os error 32)` and then `still alive`.

## Evidence

![Exit status of the writer when head closes the pipe](assets/16-sigpipe-outcomes.svg)

After the fix, on the dev host (2026-12-05):

```
$ ./target/release/amd-pcm-iio -topo | head -2; echo "exit statuses: ${PIPESTATUS[@]}"
BDF           kind name                       root     iommu  mode       link     max     capacity   numa  netdev/rdma
0000:01:00.0  GPU  RTX A3000 Mobile           0000:00  ivhd3  translated G1x16    G4x16   31.5 GB/s  -
exit statuses: 0 0

$ ./target/release/amd-pcm-iio -i=3 -nocolor 2>/dev/null | head -2 >/dev/null; echo "exit statuses: ${PIPESTATUS[@]}"
exit statuses: 141 0

$ yes | head -1 >/dev/null; echo "exit statuses: ${PIPESTATUS[@]}"
exit statuses: 141 0
```

| Writer | `SIGPIPE` action | stderr | Exit status |
|---|---|---|---|
| Plain Rust program, `\| head -2` | ignored (Rust default) | panic message | 101 |
| `amd-pcm-iio -i=3 \| head -2` | `SIG_DFL` | nothing | 141 (= 128 + SIGPIPE) |
| `amd-pcm-iio -topo \| head -2` | `SIG_DFL` | nothing | 0 (all output written before `head` exited) |
| `yes \| head -1` (reference) | default | nothing | 141 |

The `"before"` row uses a stand-alone program because both tools have had the fix since their first commit. The panic was seen during development and never shipped.

## How to check it yourself

```sh
cargo build --release
./target/release/amd-pcm-iio -topo | head -2; echo "${PIPESTATUS[@]}"            # 0 0, no panic
./target/release/amd-pcm-iio -i=3 -nocolor 2>/dev/null | head -2; echo "${PIPESTATUS[@]}"   # 141 0
sudo ./target/release/amd-pcm-memory 1 -i=5 | head -3; echo "${PIPESTATUS[@]}"   # 141 0 (needs counters)

# Which binaries reset SIGPIPE
grep -n 'SIGPIPE' src/*.rs
```

## Related

- [`src/amd-pcm-memory.rs`](../src/amd-pcm-memory.rs), `main()`
- [`src/amd-pcm-iio.rs`](../src/amd-pcm-iio.rs), `main()`
- Commits `c5ef6fd` (pcm-memory: add amd-pcm-memory command line tool) and `1c5f41e` (iio: add amd-pcm-iio for CPU-GPU and CPU-NIC bandwidth per device)
- [14 · `--daemon` lost the HTTP accept thread](14-daemon-fork-loses-threads.md), another process-level detail of the sensor server
- `signal(7)`, `pipe(7)`: writing to a pipe with no reader raises `SIGPIPE`, or fails with `EPIPE` if the signal is ignored
