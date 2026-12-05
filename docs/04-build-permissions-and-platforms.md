# 04 · Build, permissions and platforms

**Type:** guide · **Status:** current; Zen 2/4/5 validation open · **Area:** build / permissions / CLI / platform support · **Affects:** every binary and every non-root or non-Zen-3 deployment

## TL;DR

How to build static binaries without rustup or musl, which privilege each feature needs (and why
`setcap` sometimes does nothing), how the CLIs behave in pipes, and why rented cloud machines could not
validate Zen 2/4/5: containers block the counters and the VMs were unreachable.

## Contents

- Problems and fixes
- [P16 · Panic "failed printing to stdout: Broken pipe" when piped into `head`](#p16)
- [P17 · Permissions: which privilege each feature needs, and why `setcap` sometimes does nothing](#p17)
- [P19 · Static binaries without rustup or musl: glibc static-pie, and what it costs](#p19)
- [P18 · Rented cloud machines could not validate Zen 2/4/5: counters blocked, VMs unreachable](#p18)
- [Cloud platform test log](#cloud-platform-test-log)

## Problems and fixes

<a id="p16"></a>
### P16 · Panic "failed printing to stdout: Broken pipe" when piped into `head`

**Status:** fixed in `c5ef6fd` (amd-pcm-memory) and `1c5f41e` (amd-pcm-iio), both from their first commit · **Area:** amd-pcm-memory, amd-pcm-iio · **Affects:** any use of the CLI tools in a shell pipeline that closes early (`| head`, `| grep -m1`, `| less` then `q`)

#### TL;DR

`amd-pcm-memory ... | head` ended with a Rust panic message and exit status 101 instead of stopping quietly. Rust programs start with `SIGPIPE` ignored, so writing to a closed pipe returns `EPIPE`, and `println!` turns that error into a panic. Both CLI tools now restore the default `SIGPIPE` action at the start of `main`. The kernel then ends the process quietly when the reader goes away, as it does for `cat` or `yes`.

#### Symptom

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

#### Root cause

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

#### Fix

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

#### Evidence

![Exit status of the writer when head closes the pipe](assets/p16-sigpipe-outcomes.svg)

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

#### How to check it yourself

```sh
cargo build --release
./target/release/amd-pcm-iio -topo | head -2; echo "${PIPESTATUS[@]}"            # 0 0, no panic
./target/release/amd-pcm-iio -i=3 -nocolor 2>/dev/null | head -2; echo "${PIPESTATUS[@]}"   # 141 0
sudo ./target/release/amd-pcm-memory 1 -i=5 | head -3; echo "${PIPESTATUS[@]}"   # 141 0 (needs counters)

# Which binaries reset SIGPIPE
grep -n 'SIGPIPE' src/*.rs
```

#### Related

- [`src/amd-pcm-memory.rs`](../src/amd-pcm-memory.rs), `main()`
- [`src/amd-pcm-iio.rs`](../src/amd-pcm-iio.rs), `main()`
- Commits `c5ef6fd` (pcm-memory: add amd-pcm-memory command line tool) and `1c5f41e` (iio: add amd-pcm-iio for CPU-GPU and CPU-NIC bandwidth per device)
- [14 · `--daemon` lost the HTTP accept thread](03-amd-pcm-sensor-server.md#p14), another process-level detail of the sensor server
- `signal(7)`, `pipe(7)`: writing to a pipe with no reader raises `SIGPIPE`, or fails with `EPIPE` if the signal is ignored

<a id="p17"></a>
### P17 · Permissions: which privilege each feature needs, and why `setcap` sometimes does nothing

**Status:** documented; permission hint fixed in `1889bb5` · **Area:** pmu, topology, all three binaries · **Affects:** every non-root run, systemd/pm2/Docker deployments

#### TL;DR

The uncore and core counters (memory bandwidth, L3, RAPL power, IPC, IOMMU) need root, `CAP_PERFMON`, or `kernel.perf_event_paranoid <= 0`, because amd-pcm opens them system-wide per CPU. DIMM speed and channel letters come from the raw SMBIOS table, which is readable only by root, so they need `CAP_DAC_READ_SEARCH`. The recommended setup is `sudo setcap cap_perfmon,cap_dac_read_search+ep <binary>`. That does nothing if the binary sits on a filesystem mounted `nosuid`, such as `/tmp` on the dev host. Topology (`-topo`), NVML and netdev counters need no privilege at all.

#### Symptom

Three confusing situations came up during development and the cloud tests.

1. **Unprivileged run.** Every counter fails with `EACCES`. `-topo` still works but leaves out the memory details:

   ```
   $ ./target/release/amd-pcm-memory -i=1
   amd-pcm-memory: perf_event_open(type=19, config=0x2007, cpu=0) failed: Permission denied (os error 13) — run as root,
   or `sudo setcap cap_perfmon+ep $(which amd-pcm-memory)`, or lower /proc/sys/kernel/perf_event_paranoid
   (inside a container the host must allow perf_event_open)

   $ ./target/release/amd-pcm-memory -topo
   Memory   : None @ None MT/s, peak/channel None MB/s
   Labels   : {}
   ```

   `amd-pcm-iio` keeps running but drops to NVML and netdev:

   ```
   amd-pcm-iio: warning: IOMMU counters: perf_event_open(type=15, config=0x10005, cpu=0) failed: Permission denied ...
    amd-pcm-iio · AMD Ryzen Threadripper PRO 5965WX 24-Cores · interval 1.00 s · sources NVML+netdev
   ```

2. **`setcap` applied, still `EACCES`.** The same binary with `cap_dac_read_search,cap_perfmon=ep` failed when run from `/tmp` and worked when run from the home directory:

   ```
   $ getcap /tmp/.../amd-pcm-memory target/captest/amd-pcm-memory
   /tmp/.../amd-pcm-memory        cap_dac_read_search,cap_perfmon=ep
   target/captest/amd-pcm-memory  cap_dac_read_search,cap_perfmon=ep
   $ findmnt -no TARGET,OPTIONS -T /tmp/...
   /tmp rw,nosuid,nodev,nr_inodes=1048576,inode64,usrquota
   $ /tmp/.../amd-pcm-memory -i=1
   amd-pcm-memory: perf_event_open(type=19, config=0x2007, cpu=0) failed: Permission denied (os error 13) ...
   $ target/captest/amd-pcm-memory 1 -i=1
   ...
   |-- System Memory(MB/s)    :  8836.10 --|
   ```

3. **Wrong binary in the hint.** Before `1889bb5`, the sensor server's error told users to run `setcap ... $(which amd-pcm-memory)`. Running that command left the server just as blocked.

#### Root cause

```mermaid
flowchart TD
    S["Can amd-pcm read counters here?"] --> P{"PMU listed in<br/>/sys/bus/event_source/devices?<br/>(amd_df or amd_umc_N, amd_l3, power, amd_iommu_N)"}
    P -- "no" --> X["Not on this machine.<br/>Load amd_uncore on the host kernel.<br/>KVM guests never get uncore PMUs."]
    P -- "yes" --> C{"Inside a container?"}
    C -- "yes" --> CC{"Container has CAP_PERFMON<br/>(--cap-add PERFMON or --privileged)?"}
    CC -- "no" --> B["Blocked by host policy.<br/>Only -topo, NVML, netdev work."]
    CC -- "yes" --> R
    C -- "no" --> R{"Running as root?"}
    R -- "yes" --> OK["All counters.<br/>MSR backend also available."]
    R -- "no" --> F{"Binary has file capability<br/>cap_perfmon (getcap)?"}
    F -- "yes" --> M{"Its filesystem mounted nosuid?<br/>(findmnt -no OPTIONS -T binary)"}
    M -- "no" --> OKC["perf counters work.<br/>DIMM info only with cap_dac_read_search.<br/>No MSR backend."]
    M -- "yes" --> I["Capabilities ignored by exec"] --> Q
    F -- "no" --> Q{"kernel.perf_event_paranoid <= 0?"}
    Q -- "yes" --> OKC
    Q -- "no" --> B
```

The reasons behind each branch:

- **System-wide events.** `PerfCounter::open_words()` in `src/pmu.rs` calls `perf_event_open(attr, pid = -1, cpu, -1, PERF_FLAG_FD_CLOEXEC)`. Uncore PMUs accept only `pid = -1`, which means "every task on this CPU". The kernel allows that only with `CAP_PERFMON` (or `CAP_SYS_ADMIN`) or `perf_event_paranoid <= 0`. The core-PMU IPC counters are opened the same way, so they need the same privilege. The AMD IOMMU PMU is system-wide only as well.
- **paranoid = 4 on Ubuntu.** The dev host (Ubuntu, kernel 7.0.0-44) and all Vast.ai hosts run with `perf_event_paranoid = 4`, a Debian/Ubuntu extension that blocks unprivileged `perf_event_open` entirely. `CAP_PERFMON` still works at level 4. Run 2 above is a binary with capabilities on this host.
- **SMBIOS.** DIMM speed and the channel letters (A/C/E/G) are parsed from `/sys/firmware/dmi/tables/DMI`, which is `-r-------- root root`. Reading it as non-root needs `CAP_DAC_READ_SEARCH`. Without it, topology still finds the channels through EDAC, but `Memory` and `Labels` are empty, so the DDR speed and the per-channel peak used for utilisation are unknown.
- **MSR backend.** `/dev/cpu/*/msr` needs real root (`CAP_SYS_RAWIO` plus access to the root-owned device node). File capabilities are not enough, so `--backend msr` is a root-only fallback.
- **nosuid.** On a filesystem mounted `nosuid`, `execve()` ignores set-user-ID bits and file capabilities. `getcap` still lists the capabilities, so nothing looks wrong. `/tmp` on the dev host is mounted `rw,nosuid,nodev`.
- **No privilege needed.** `-topo` and PCIe discovery read sysfs. NVML (`libnvidia-ml.so.1`) is the user-space NVIDIA library and works as any user. netdev byte counters come from `/sys/class/net/*/statistics`.

#### Fix

The code cannot grant privileges. What it can do is say exactly what is missing. Since `1889bb5`, `src/pmu.rs` names the binary that is actually running and mentions container policy:

```rust
if fd < 0 {
    let err = std::io::Error::last_os_error();
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "amd-pcm-memory".into());
    let hint = match err.raw_os_error() {
        Some(libc::EACCES) | Some(libc::EPERM) => format!(
            " — run as root, or `sudo setcap cap_perfmon+ep $(which {exe})`, or lower /proc/sys/kernel/perf_event_paranoid \
             (inside a container the host must allow perf_event_open)"
        ),
        Some(libc::ENOENT) | Some(libc::EINVAL) => " — event not supported by this PMU".into(),
        Some(libc::EBUSY) => " — counters busy (another profiler is using them)".into(),
        _ => String::new(),
    };
    bail!("perf_event_open(type={type_id}, config={config:#x}, cpu={cpu}) failed: {err}{hint}");
}
```

The deployment files grant the minimum set:

| Deployment | How privilege is granted |
|---|---|
| systemd (`scripts/systemd/amd-pcm-sensor-server.service`) | `DynamicUser=yes`, `AmbientCapabilities=CAP_PERFMON CAP_DAC_READ_SEARCH`, `CapabilityBoundingSet=` the same two, `NoNewPrivileges=yes` |
| pm2 / manual | `sudo setcap cap_perfmon,cap_dac_read_search+ep /usr/bin/amd-pcm-sensor-server` (README "Permissions") |
| Docker (`Dockerfile`) | `docker run --privileged`, or `--cap-add PERFMON` (comment in the Dockerfile) |
| `amd-pcm-iio` | `sudo setcap cap_perfmon+ep /usr/bin/amd-pcm-iio`. No SMBIOS access needed. |

Ambient capabilities in the systemd unit do not depend on the filesystem's mount flags, so the nosuid problem does not affect that path.

#### Evidence

![What each privilege level unlocks](assets/p17-privilege-matrix.svg)

Measured on the Zen 3 dev host on 2026-12-05 with `perf_event_paranoid = 4`:

| Binary location and privilege | `amd-pcm-memory -i=1` | `-topo` memory line |
|---|---|---|
| `target/release/`, no capabilities | `Permission denied (os error 13)` | `Memory : None @ None MT/s` |
| scratch dir on `/tmp` (nosuid), `cap_perfmon,cap_dac_read_search=ep` | `Permission denied (os error 13)` | not reached |
| `target/captest/` (home, no nosuid), same capabilities | `System Memory(MB/s) : 8836.10` | `Memory : Some("DDR4") @ Some(3200) MT/s`, 4 populated DIMMs, labels A/C/E/G |
| `sudo` | works (also used for all validation runs) | full |

`amd-pcm-iio -i=1` without any privilege ran to completion and showed NVML-sourced rates for all five GPUs and netdev rates for the three NICs. It only warned that the IOMMU counters could not be opened.

#### How to check it yourself

```sh
cat /proc/sys/kernel/perf_event_paranoid                 # 4 on Ubuntu by default
ls /sys/bus/event_source/devices/ | grep -E 'amd_(df|umc|l3|iommu)|^power'
ls -l /sys/firmware/dmi/tables/DMI                       # -r-------- root root

# Grant capabilities on a filesystem that honours them
sudo install -m 0755 target/release/amd-pcm-memory /usr/local/bin/
sudo setcap cap_perfmon,cap_dac_read_search+ep /usr/local/bin/amd-pcm-memory
getcap /usr/local/bin/amd-pcm-memory
findmnt -no OPTIONS -T /usr/local/bin/amd-pcm-memory     # must not contain nosuid
amd-pcm-memory -topo | grep -E 'Memory|DIMM'             # DDR speed and DIMMs listed
amd-pcm-memory 1 -i=1

# Show that nosuid drops the capabilities
findmnt -no OPTIONS /tmp
cp /usr/local/bin/amd-pcm-memory /tmp/ && sudo setcap cap_perfmon+ep /tmp/amd-pcm-memory
/tmp/amd-pcm-memory -i=1                                 # Permission denied if /tmp is nosuid

# Features that need nothing
./target/release/amd-pcm-iio -topo
./target/release/amd-pcm-iio -i=1 -nocolor               # sources NVML+netdev
```

#### Related

- [`src/pmu.rs`](../src/pmu.rs), `PerfCounter::open_words()` and the permission hint
- [`scripts/systemd/amd-pcm-sensor-server.service`](../scripts/systemd/amd-pcm-sensor-server.service), [`Dockerfile`](../Dockerfile), [README "Permissions"](../README.md#permissions)
- Commit `1889bb5` (pmu: name the running binary in permission hints)
- [18 · Cloud test machines block counters](#p18), where containers failed every branch of the flowchart
- [19 · Static binary build](#p19), which keeps the same capability model
- Kernel docs: `Documentation/admin-guide/perf-security.rst` (`CAP_PERFMON`, `perf_event_paranoid`)

<a id="p19"></a>
### P19 · Static binaries without rustup or musl: glibc static-pie, and what it costs

**Status:** workaround in use (glibc static-pie), not in CI or the README build steps · **Area:** build / release · **Affects:** the "ships as static binaries" claim in the README, binaries copied to other hosts

#### TL;DR

The README promises static binaries, but the build host had no rustup and no musl standard library. Only Ubuntu's packaged `cargo`/`rustc` 1.93.1 was installed, with the `x86_64-unknown-linux-gnu` std alone. Static binaries are therefore built against glibc as static-pie: `RUSTFLAGS='-C target-feature=+crt-static' cargo build --release --target x86_64-unknown-linux-gnu`. They run without `libc.so.6`, `libgcc_s.so.1` or `ld-linux` and are about 1.0–1.2 MB larger. Two glibc functions still load shared libraries at run time: `dlopen` (for NVML) and `getaddrinfo` (for host names given to `--listen`/`-serve`). On the build host both worked; on a host with a different glibc version they are not guaranteed.

#### Symptom

```
$ which rustup cargo rustc
/usr/bin/cargo
/usr/bin/rustc
$ cargo --version; rustc --version
cargo 1.93.1 (083ac5135 2025-12-15) (built from a source tarball)
rustc 1.93.1 (01f6ddf75 2026-02-11) (built from a source tarball)
$ dpkg -S /usr/lib/rust-1.93/bin/cargo
cargo-1.93: /usr/lib/rust-1.93/bin/cargo
$ ls $(rustc --print sysroot)/lib/rustlib/
etc  x86_64-unknown-linux-gnu
$ apt-cache search rust | grep -i musl
$
```

`rustc --print target-list` includes `x86_64-unknown-linux-musl`, but no std is installed for it, and the distribution offers no package for one. Without rustup (`rustup target add x86_64-unknown-linux-musl`), the usual route to a fully static Rust binary was not available. A default `cargo build --release` produces dynamically linked binaries:

```
$ ldd target/release/amd-pcm-iio
	linux-vdso.so.1
	libgcc_s.so.1 => /usr/lib/x86_64-linux-gnu/libgcc_s.so.1
	libc.so.6 => /usr/lib/x86_64-linux-gnu/libc.so.6
	/lib64/ld-linux-x86-64.so.2
```

#### Root cause

```mermaid
flowchart TD
    A["Need: static binaries (README)"] --> B{"rustup available?"}
    B -- "no (apt toolchain only)" --> C{"musl std installed?"}
    C -- "no package" --> D["glibc static-pie:<br/>-C target-feature=+crt-static<br/>--target x86_64-unknown-linux-gnu"]
    B -- "yes" --> M["x86_64-unknown-linux-musl<br/>(not possible on this host)"]
    D --> E["libc and libgcc linked in,<br/>no ld-linux needed"]
    D --> F["glibc still loads shared objects at run time"]
    F --> G["dlopen: libnvidia-ml.so.1<br/>(src/io/nvml.rs via libloading)"]
    F --> H["getaddrinfo: host names in --listen / -serve<br/>(std lookup_host, NSS modules)"]
    G --> I{"Run-time glibc = build glibc (2.43)?"}
    H --> I
    I -- "yes" --> J["works (verified on the build host)"]
    I -- "no" --> K["unsupported by glibc: may fail or crash"]
```

`--target x86_64-unknown-linux-gnu` must be given explicitly even though it is the host target. Without it, `RUSTFLAGS` also applies to build scripts and proc macros (`serde_derive`), and those cannot be linked statically. With an explicit target, cargo keeps host artifacts dynamic and writes the static binaries to `target/x86_64-unknown-linux-gnu/release/`.

glibc is not designed for full static linking. The GNU linker prints this warning for every binary:

```
warning: linker stderr: ...: in function `amd_pcm::io::IoMonitor::new':
  Using 'dlopen' in statically linked applications requires at runtime the shared libraries from the glibc version used for linking
warning: linker stderr: ...: in function `std::sys::net::connection::socket::lookup_host::{{closure}}':
  Using 'getaddrinfo' in statically linked applications requires at runtime the shared libraries from the glibc version used for linking
```

(Cargo hides these by default. Pass `-W linker-messages` in `RUSTFLAGS` to see them. `amd-pcm-iio` shows only the `dlopen` warning.)

- **`dlopen`**: `src/io/nvml.rs` loads NVML at run time with `libloading`: `Library::new("libnvidia-ml.so.1")`. The NVIDIA library is itself dynamically linked against `libc.so.6`, `libpthread`, `libdl`, `libm` and `librt`. So a static binary that loads it ends up with a second, dynamic glibc in the process. glibc supports this only when both copies are the same version.
- **`getaddrinfo`**: `std::net::ToSocketAddrs` first tries to parse the string as a numeric address and calls `getaddrinfo` only for names such as `localhost`. Name resolution goes through NSS modules (`libnss_files`, `libnss_dns`, `libnss_systemd`), which glibc loads with `dlopen`, so the same version rule applies.

#### Fix

No code change. The build command, with a separate target directory so it does not mix with the normal build:

```sh
RUSTFLAGS='-C target-feature=+crt-static' \
  cargo build --release --target x86_64-unknown-linux-gnu
# binaries: target/x86_64-unknown-linux-gnu/release/amd-pcm-{memory,iio,sensor-server}
```

The release profile in `Cargo.toml` already applies `lto = true`, `codegen-units = 1` and `strip = true`. The v0.1 binaries (2026-11-26) were built this way. `target/x86_64-unknown-linux-gnu/release/` on the dev host still holds `static-pie linked` copies of `amd-pcm-memory` and `amd-pcm-sensor-server` from that date.

How the other build paths do it:

| Path | Command | Linking |
|---|---|---|
| README "Building" | `cargo build --release` | dynamic glibc |
| `.github/workflows/ci.yml` | `cargo build --release` on `ubuntu-latest`, uploads `amd-pcm-memory` and `amd-pcm-sensor-server` | dynamic glibc (artifact does not include `amd-pcm-iio`) |
| `Dockerfile` | `cargo build --release --locked` in `rust:1.93-bookworm`, runs on `debian:bookworm-slim` | dynamic, build and run glibc match |
| `cargo deb` | packages `target/release/*` | dynamic, the package manager provides glibc |
| Hand-copied binaries | static-pie command above | static glibc |

Recommendations for anyone using the static binaries:

1. Give `--listen` / `-serve` a numeric address (`0.0.0.0`, `127.0.0.1`, `::`). That avoids `getaddrinfo` entirely.
2. On GPU hosts with a glibc version other than the one used for the build, use the distribution package or build on the target, or run `amd-pcm-iio -nonvml` (IOMMU and netdev only).
3. With rustup available, `x86_64-unknown-linux-musl` is the cleaner static target for the non-NVML parts. musl's `dlopen` in a static binary is a stub, though, so NVML would not load there at all.

#### Evidence

![Release binary size, dynamic vs static-pie](assets/p19-binary-size.svg)

Built on the dev host on 2026-12-05 (Ubuntu glibc 2.43-2ubuntu2.7) into `CARGO_TARGET_DIR=target/static`, 52 s for a clean build:

```
$ file target/static/x86_64-unknown-linux-gnu/release/amd-pcm-iio
... ELF 64-bit LSB pie executable, x86-64, version 1 (SYSV), static-pie linked, ... for GNU/Linux 3.2.0, stripped
$ ldd target/static/x86_64-unknown-linux-gnu/release/amd-pcm-iio
	statically linked
```

| Binary | Dynamic (bytes) | Static-pie (bytes) | Growth |
|---|---:|---:|---:|
| `amd-pcm-iio` | 959 344 | 1 996 328 | +1 036 984 |
| `amd-pcm-memory` | 2 261 928 | 3 438 216 | +1 176 288 |
| `amd-pcm-sensor-server` | 2 315 176 | 3 487 368 | +1 172 192 |

Run-time checks of the static build on the same host (same glibc as the build):

| Check | Result |
|---|---|
| `amd-pcm-iio -topo`, no root | lists all 8 PCIe devices, same as the dynamic build |
| `amd-pcm-iio -i=1 -nocolor`, no root | header says `sources NVML+netdev`; JSON shows `"sources":["NVML","netdev"]` and NVML names such as `"RTX A3000 Laptop GPU"`, so `dlopen("libnvidia-ml.so.1")` worked |
| `amd-pcm-iio -i=1 -nocolor -nonvml` | `sources netdev`: the NVML columns really came from NVML |
| `sudo amd-pcm-sensor-server -l localhost -p 19739` | `serving http://localhost:19739/`; `/healthz` → `ok`, HTTP 200, so `getaddrinfo("localhost")` worked through NSS |

**Not verified:** the static binaries on a host with a different glibc version (older or newer than 2.43), with or without an NVIDIA driver. glibc documents that combination as unsupported, so it must be tested on each target before relying on NVML or host names there.

#### How to check it yourself

```sh
CARGO_TARGET_DIR=target/static RUSTFLAGS='-C target-feature=+crt-static' \
  cargo build --release --target x86_64-unknown-linux-gnu
B=target/static/x86_64-unknown-linux-gnu/release
file $B/amd-pcm-iio; ldd $B/amd-pcm-iio                    # static-pie linked / statically linked
ls -l $B/amd-pcm-* target/release/amd-pcm-*                # size difference

$B/amd-pcm-iio -i=1 -nocolor 2>/dev/null | head -1          # "sources NVML+netdev" on a GPU host
$B/amd-pcm-iio -i=1 -json 2>/dev/null | grep -o '"sources":\[[^]]*\]' | head -1
ldd --version | head -1                                     # glibc on this host; compare with the build host

# See the glibc linker warnings
CARGO_TARGET_DIR=/tmp/static-warn RUSTFLAGS='-C target-feature=+crt-static -W linker-messages' \
  cargo build --release --target x86_64-unknown-linux-gnu --bin amd-pcm-iio 2>&1 | grep "statically linked"
```

#### Related

- [`Cargo.toml`](../Cargo.toml) `[profile.release]` and `[package.metadata.deb]`
- [`src/io/nvml.rs`](../src/io/nvml.rs), NVML loaded with `libloading`
- [README "Building"](../README.md#building), [`Dockerfile`](../Dockerfile), [`.github/workflows/ci.yml`](../.github/workflows/ci.yml)
- [17 · Permissions and capabilities](#p17): file capabilities work the same on static binaries (and are ignored on `nosuid` mounts)
- glibc FAQ / linker warning: static `dlopen`, `getaddrinfo`, `getpwnam` need the shared libraries of the same glibc release at run time

<a id="p18"></a>
### P18 · Rented cloud machines could not validate Zen 2/4/5: counters blocked, VMs unreachable

**Status:** open: needs bare metal with root, or a personal Vast.ai key for VMs (core counters only) · **Area:** validation / platform support · **Affects:** the Zen 2, Zen 4 and Zen 5 rows of the README support matrix ("implemented, not validated on hardware")

#### TL;DR

The goal was to validate amd-pcm on Zen 2, Zen 4 and Zen 5 using cheap Vast.ai machines (EPYC 7452, Ryzen 5 7600, Ryzen 9 9950X). In the Docker containers no counter could be opened: the hosts run `perf_event_paranoid=4`, the containers have no `CAP_PERFMON`, `/dev/cpu/*/msr` is absent, and the host kernels have not loaded `amd_uncore`, so `amd_df`, `amd_umc` and `amd_l3` do not exist at all. Generation detection worked (Zen 4 and Zen 5), and both tools failed with clear messages. The KVM VMs would have given root, but every one refused SSH because the account's API key was a team key. KVM exposes only the core PMU anyway. Six VMs and three containers cost about $0.24 in total. All of them are destroyed.

#### Symptom

**Containers** (2026-11-26, from [`docs/23-cloud-platform-test-log.md`](#cloud-platform-test-log)):

| CPU | Gen | Family / model detected | Kernel | `perf_event_paranoid` | `CAP_PERFMON` | PMUs visible in the container |
|---|---|---|---|---:|---|---|
| EPYC 7452 | Zen 2 | not run: package install stalled, access checked by hand | — | 4 | no | `cpu`, `power`, `ibs`, `msr` (no `amd_df`, no `amd_l3`) |
| Ryzen 5 7600 | Zen 4 | `0x19 / 0x61` → Zen 4 ✓ | 7.0.0-43 | 4 | no | `cpu`, `power`, `power_core` (no `amd_umc`) |
| Ryzen 9 9950X | Zen 5 | `0x1a / 0x44` → Zen 5 ✓ | 6.8.0-151 | 4 | no | `cpu`, `power` (no `amd_umc`) |

The tools stopped at the first `perf_event_open` with the permission hint from `src/pmu.rs` ([17](#p17)). A reference load from `examples/membench` ran fine (read / write / copy: 53.5 / 28.6 / 53.7 GB/s on the Zen 4 box, 50.0 / 31.7 / 47.8 GB/s on Zen 5). There was no amd-pcm reading to compare it with.

**VMs** (`vastai/kvm:ubuntu_terminal`): EPYC 7K62, Ryzen 9 7950X and Ryzen 9 9950X hosts. Two VMs were still booting after more than 6 minutes; they were destroyed and replaced, so six were rented in total. SSH was refused on all six. Registering a key through the API returned:

```
team_ssh_keys_not_supported
```

**File transfer** to the containers: `scp` failed because the images have no `sftp-server` (recent OpenSSH `scp` uses the SFTP protocol by default). The source tree was copied with `tar` over `ssh` instead.

#### Root cause

Three independent blocks, any one of which is enough to stop the validation:

```mermaid
flowchart TD
    G["Goal: run amd-pcm on Zen 2 / 4 / 5"] --> T{"Vast.ai instance type"}
    T -- "Docker container" --> C1["Host kernel: perf_event_paranoid = 4"]
    C1 --> C2["Container: no CAP_PERFMON / CAP_SYS_ADMIN"]
    C2 --> C3["perf_event_open: EACCES for core, power"]
    T -- "Docker container" --> C4["Host kernel: amd_uncore not loaded"]
    C4 --> C5["no amd_df / amd_umc / amd_l3 PMU at all"]
    T -- "Docker container" --> C6["/dev/cpu/*/msr absent"]
    C6 --> C7["MSR fallback impossible"]
    C3 --> R1["Result: detection only, 0 counters"]
    C5 --> R1
    C7 --> R1
    T -- "KVM VM" --> V1["SSH keys injected only from the personal key list at creation"]
    V1 --> V2["API key is a team key: team_ssh_keys_not_supported"]
    V2 --> V3["onstart / env key injection: no effect"]
    V3 --> R2["Result: no shell on any VM"]
    T -- "KVM VM" --> V4["KVM virtualises the core PMU only"]
    V4 --> R3["Even with SSH: IPC / GHz testable, memory bandwidth and L3 not"]
```

- **Container policy.** The host decides whether a container may use `perf_event_open`. With `paranoid=4` and no capability in the container, every counter is refused. The tool cannot work around this.
- **Missing driver.** `amd_df`, `amd_umc_N` and `amd_l3` are registered by the host kernel's `amd_uncore` driver. A container shares the host kernel, so if the host has not loaded the module, those PMUs do not exist inside any container on that host.
- **VM access.** Vast.ai VMs take SSH keys only from the account's personal key list when the VM is created. A team API key cannot add personal keys, and putting the key in the onstart script or the environment had no effect.
- **VM PMU.** KVM gives guests a virtual core PMU. It does not pass uncore PMUs (DF, UMC, L3) through to guests, so a VM can never validate memory bandwidth, which is the main feature.

#### Fix

Not fixed. Nothing in amd-pcm can unblock these environments. The test still produced two code fixes and one documentation change:

| Commit | Change |
|---|---|
| `30b3732` | Empty `f64` sums printed `-0.0` when every PMU was blocked ([15](03-amd-pcm-sensor-server.md#p15)) |
| `1889bb5` | The permission hint named `amd-pcm-memory` even in the sensor server. It now names the running binary and mentions container policy ([17](#p17)) |
| `b431b65`, `d186ac0` | `docs/23-cloud-platform-test-log.md` test log. Zen 2 detection marked as "not observed" because the probe never ran there |

What would close this issue, in order of value (from the test report):

1. **Bare metal with root** on any Zen 2/4/5 machine (a rented dedicated EPYC or Ryzen server), with `modprobe amd_uncore`. This validates every counter, including `amd_umc` on Zen 4/5.
2. **A personal Vast.ai API key**, or the test public key added to the personal account's SSH keys. This unlocks VMs, which can check core IPC, effective GHz and the start-up paths, but not memory bandwidth or L3.
3. A container is enough only on a host that loads `amd_uncore` and runs the container `--privileged` or with `--cap-add PERFMON`. None of the Vast.ai hosts tested did.

#### Evidence

![What each test environment exposes](assets/p18-environment-matrix.svg)

| Environment | Core PMU | `amd_df` / `amd_umc` | `amd_l3` | RAPL `power` | MSR | IOMMU PMU | SSH |
|---|---|---|---|---|---|---|---|
| Dev host, bare metal (5965WX, Zen 3) | yes | `amd_df` | yes | yes | yes (root) | `amd_iommu_0..3` | local |
| Vast Docker container (Zen 2/4/5) | visible, **blocked** | **absent** | **absent** | visible, **blocked** | **absent** | **absent** | yes |
| Vast KVM VM | not tested | not exposed by KVM | not exposed by KVM | not tested | not tested | not tested | **refused** |

Dev host PMU list, for comparison (`ls /sys/bus/event_source/devices/`, 2026-12-05):

```
amd_df  amd_iommu_0  amd_iommu_1  amd_iommu_2  amd_iommu_3  amd_l3  breakpoint  cpu  ibs_fetch  ibs_op
kprobe  msr  power  power_core  software  tracepoint  uprobe
```

Run summary from [`docs/reports/2026-11-26-cloud-platform-test-report.html`](reports/2026-11-26-cloud-platform-test-report.html):

| Item | Value |
|---|---|
| Machines rented | 3 containers + 6 VMs (2 VMs replaced after hung boots) |
| Zen generation detected | 2 of 2 probed (Zen 4 `0x19/0x61`, Zen 5 `0x1a/0x44`). Zen 2 not observed |
| Counters readable | 0 of 3 containers |
| VMs reachable over SSH | 0 of 6 |
| Cost | about $0.24 (credit $74.72 → $74.48) |
| Instances left running | 0 |

#### How to check it yourself

On any candidate machine, before spending time on a full run:

```sh
cat /proc/sys/kernel/perf_event_paranoid             # need <= 0, or CAP_PERFMON / root
ls /sys/bus/event_source/devices/                    # need amd_df (Zen 2/3) or amd_umc_N (Zen 4/5), amd_l3, power
grep -E 'CapEff|CapBnd' /proc/self/status            # decode with: capsh --decode=<hex>
ls /dev/cpu/0/msr 2>&1                               # MSR fallback (root + msr module)
lsmod | grep amd_uncore                              # on the host, not visible from a container
systemd-detect-virt                                  # "none" = bare metal, "kvm" = core PMU only, "docker" = host policy

# Copy the tree when scp fails for lack of sftp-server
tar czf - --exclude=target . | ssh -p PORT root@HOST 'mkdir -p amd-pcm && tar xzf - -C amd-pcm'
# or: scp -O (legacy SCP protocol) if the remote has scp but no sftp-server

./target/release/amd-pcm-memory -topo                # detection works without privilege
sudo ./target/release/amd-pcm-memory 1 -i=3          # the real test
```

#### Related

- [`docs/23-cloud-platform-test-log.md`](#cloud-platform-test-log), the cross-platform test log
- [`docs/reports/2026-11-26-cloud-platform-test-report.html`](reports/2026-11-26-cloud-platform-test-report.html), the full report
- Commits `b431b65`, `d186ac0`, `956de9b` (test log and report), `30b3732`, `1889bb5` (fixes found by the test)
- [15 · Negative zero in output](03-amd-pcm-sensor-server.md#p15), [17 · Permissions and capabilities](#p17)
- [README support matrix](../README.md#support-matrix)

<a id="cloud-platform-test-log"></a>
## Cloud platform test log

**Status:** recorded 2026-11-26 (`b431b65`, `d186ac0`) · **Area:** validation / platform support · **Affects:** Zen 2 / Zen 4 / Zen 5 validation

Rented Vast.ai machines (EPYC 7452, Ryzen 5 7600, Ryzen 9 9950X) could not validate the counters:
containers run with `perf_event_paranoid=4`, no `CAP_PERFMON` and no `amd_uncore`, and the KVM VMs were
unreachable with a team API key. Generation detection was correct where it ran (Zen 4, Zen 5), and the
tools failed with clear messages.

### Rented cloud machines (Vast.ai, 2026-11-26)

#### Docker container instances
| CPU | Gen | Family/Model detected | Kernel | perf_event_paranoid | CAP_PERFMON | Host PMUs visible |
|-----|-----|-----------------------|--------|---------------------|-------------|-------------------|
| EPYC 7452 | Zen 2 | not run (package install stalled; access checked by hand) | — | 4 | no | cpu, power, ibs, msr (no `amd_df`, no `amd_l3`) |
| Ryzen 5 7600 | Zen 4 | 0x19 / 0x61 → Zen 4 ✓ | 7.0.0-43 | 4 | no | cpu, power, power_core (no `amd_umc`) |
| Ryzen 9 9950X | Zen 5 | 0x1a / 0x44 → Zen 5 ✓ | 6.8.0-151 | 4 | no | cpu, power (no `amd_umc`) |

Result: generation detection was correct on both machines where the probe ran, and both tools fail cleanly with actionable
messages. **No counter can be opened inside these containers.** The hosts run with `perf_event_paranoid=4`,
the containers have no `CAP_PERFMON`/`CAP_SYS_ADMIN`, `/dev/cpu/*/msr` is absent, and the host kernels
have not loaded `amd_uncore` (no DF/UMC/L3 PMUs). This is a host-policy limit, not a tool bug.

Bugs found and fixed: empty float sums printed `-0.0`, and the permission hint named the wrong binary.

#### KVM VM instances
VMs (`vastai/kvm:ubuntu_terminal`) give full root and their own kernel, but SSH keys are injected only from
the account's personal key list at creation time. With a team API key no personal key can be added, so
the VMs were unreachable. KVM also virtualises only the core PMU, so DF/UMC/L3 uncore counters would not
be available in a VM anyway. Core IPC would be testable there; memory bandwidth would not.

#### What real Zen 2/4/5 validation needs
Bare metal, or a host where we control the kernel: `modprobe amd_uncore`, `perf_event_paranoid <= 0`
(or CAP_PERFMON), plus root for the MSR backend. A container is enough only if it runs `--privileged` or
with `--cap-add PERFMON` on such a host.

## Related

- [01 · amd-pcm-memory](01-amd-pcm-memory.md#p11) (Zen generation detection), [03 · sensor server](03-amd-pcm-sensor-server.md#p15)
  (`-0.0` seen in the cloud containers)
- Report: [cloud platform test report](reports/2026-11-26-cloud-platform-test-report.html)
- Build files: `Cargo.toml`, `Dockerfile`, `.github/workflows/ci.yml`, `scripts/systemd/`
