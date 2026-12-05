# 19 · Static binaries without rustup or musl: glibc static-pie, and what it costs

**Type:** problem · **Status:** workaround in use (glibc static-pie), not in CI or the README build steps · **Area:** build / release · **Affects:** the "ships as static binaries" claim in the README, binaries copied to other hosts

## TL;DR

The README promises static binaries, but the build host had no rustup and no musl standard library. Only Ubuntu's packaged `cargo`/`rustc` 1.93.1 was installed, with the `x86_64-unknown-linux-gnu` std alone. Static binaries are therefore built against glibc as static-pie: `RUSTFLAGS='-C target-feature=+crt-static' cargo build --release --target x86_64-unknown-linux-gnu`. They run without `libc.so.6`, `libgcc_s.so.1` or `ld-linux` and are about 1.0–1.2 MB larger. Two glibc functions still load shared libraries at run time: `dlopen` (for NVML) and `getaddrinfo` (for host names given to `--listen`/`-serve`). On the build host both worked; on a host with a different glibc version they are not guaranteed.

## Symptom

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

## Root cause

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

## Fix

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

## Evidence

![Release binary size, dynamic vs static-pie](assets/19-binary-size.svg)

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

## How to check it yourself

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

## Related

- [`Cargo.toml`](../Cargo.toml) `[profile.release]` and `[package.metadata.deb]`
- [`src/io/nvml.rs`](../src/io/nvml.rs), NVML loaded with `libloading`
- [README "Building"](../README.md#building), [`Dockerfile`](../Dockerfile), [`.github/workflows/ci.yml`](../.github/workflows/ci.yml)
- [17 · Permissions and capabilities](17-permissions-and-capabilities.md): file capabilities work the same on static binaries (and are ignored on `nosuid` mounts)
- glibc FAQ / linker warning: static `dlopen`, `getaddrinfo`, `getpwnam` need the shared libraries of the same glibc release at run time
