# 06 · Bytes per IOMMU request

**Type:** problem · **Status:** fixed in `012789b` (measured defaults), override added in `1c5f41e` / `3664d20` · **Area:** io / IOMMU · **Affects:** GPU volume from the IOMMU, IOMMU-only ranges, NIC cross-checks; platforms other than Zen 3 + NVIDIA

## TL;DR

The IOMMU PMU counts translations, not bytes, so turning a count into bandwidth needs a bytes-per-request factor. On the Zen 3 test host it is a clean 128 B when a GPU reads host memory and 64 B when it writes host memory, and a 50/50 mix gives the predicted 85.3 B. amd-pcm uses 128/64 as defaults and lets the user override them with `-bpr=read:N,write:N`. The values were measured only on Zen 3 with NVIDIA GPUs.

## Symptom

Early estimates used a single factor and were off by up to 2× depending on direction ([02](02-iommu-counts-have-no-direction.md)). Dividing the benchmark payload by the IOMMU `mem_trans_total` count per run gave two distinct populations:

| Traffic | Runs (final validation) | Measured B/request | Measured during development |
|---|---:|---|---|
| H2D (device reads host memory) | 13 | 127.3–128.2, mean 127.75 | 125.9–128.5 |
| D2H (device writes host memory) | 13 | 63.7–64.2, mean 64.03 | 63.7–64.8 |
| bidirectional 50/50 | 11 | 85.2–85.5, mean 85.31 | ~85 |
| NIC (Wi-Fi AX200), download / upload | 2 | 53.3 / 78.7 (wire bytes) | 53–79 |

## Root cause

The IOMMU counts one event per translation it performs for the device. On this host each translated device read moved 128 B and each translated device write 64 B, for every GPU model and load tested. That is consistent with reads and writes reaching the IOMMU in 128 B and 64 B units; the exact cause (request sizes on the link or the IOMMU's own granularity) was not determined. For a mix with H2D share `s`, the bytes per request is the harmonic blend:

`B(s) = 1 / (s/128 + (1 − s)/64)`, so `B(0.5) = 85.33 B`.

The measured 85.2–85.5 B for 50/50 copies matches that within 0.2 %, which confirms that the two directions are counted independently with these factors. NIC DMA is different: descriptor reads and write-backs, small packets and headers add translations that carry few payload bytes, so the average falls to 53–79 B and is not a stable factor.

```mermaid
flowchart LR
    C["IOMMU count C (translations per s)"] --> Q{"direction share s known?"}
    Q -- "yes (NVML)" --> V["T = C / (s/128 + (1-s)/64)"]
    Q -- "no (IOMMU only)" --> R["range C*64 to C*128, midpoint C*96"]
    Q -- "device bytes (netdev, amdgpu)" --> X["cross-check: device bytes must stay under C*128 + 15 %"]
    B["-bpr=read:N,write:N"] -.-> V
    B -.-> R
    B -.-> X
```

## Fix

Defaults in `src/io/mod.rs`, overridable from the command line of both binaries:

```rust
// src/io/mod.rs
/// Bytes moved per IOMMU translation, measured on Zen 3 with RTX 4090 / A3000:
/// 128 B per device read request, 64 B per device write.
pub const DEFAULT_BYTES_PER_READ: f64 = 128.0;
pub const DEFAULT_BYTES_PER_WRITE: f64 = 64.0;
```

```rust
// src/amd-pcm-iio.rs
fn parse_bpr(v: &str) -> Result<(f64, f64)> {
    let (mut r, mut w) = (
        amd_pcm::io::DEFAULT_BYTES_PER_READ,
        amd_pcm::io::DEFAULT_BYTES_PER_WRITE,
    );
    for kv in v.split(',') {
        match kv.split_once(':') {
            Some(("read", x)) => r = x.parse()?,
            Some(("write", x)) => w = x.parse()?,
            _ => bail!("-bpr expects read:N,write:N"),
        }
    }
    Ok((r, w))
}
```

* `amd-pcm-iio -bpr=read:128,write:64`
* `amd-pcm-sensor-server --io-bpr read:128,write:64`
* Unlisted devices on a root complex (`other DMA`) are estimated at 96 B/request, the midpoint.

## Evidence

One GPU at a time, each direction, from `target/iio_validation.json`:

![Measured bytes per IOMMU request for five GPUs: about 128 for H2D, 64 for D2H and 85.3 for 50/50 bidirectional](assets/06-bytes-per-request.svg)

| GPU | H2D (B/req) | D2H (B/req) | bidir 50/50 (B/req) |
|---|---:|---:|---:|
| 01:00.0 RTX A3000 | 128.1 | 63.9 | 85.5 |
| 41:00.0 RTX 4090 | 128.0 | 64.1 | 85.3 |
| 42:00.0 RTX A3000 | 128.2 | 64.1 | 85.3 |
| 61:00.0 RTX A3000 | 128.1 | 63.9 | 85.3 |
| 62:00.0 RTX A3000 | 128.0 | 64.0 | 85.2 |
| model | 128 | 64 | 85.33 |

Under contention the factors hold: all five GPUs at once gave 127.4–127.5 B (H2D), 64.1–64.2 B (D2H) and 85.2–85.4 B (bidir); two GPUs on one root complex gave 127.3 and 63.7 B. With these defaults the one-way GPU volume error was at most 0.55 % across 26 device-directions.

| NIC run (25:00.0) | Wire bytes | IOMMU requests | B/request |
|---|---:|---:|---:|
| download (rx) | 416.6 MB | 7,818,217 | 53.3 |
| upload (tx) | 301.6 MB | 3,833,037 | 78.7 |

## How to check it yourself

```sh
nvcc -O2 -o target/gpu_copy examples/gpu_copy.cu
CUDA_DEVICE_ORDER=PCI_BUS_ID ./target/gpu_copy 1 h2d 15 &      # prints h2d_GBps=... at the end
sudo ./target/release/amd-pcm-iio -json -dev=41:00.0 -i=10 | grep '^{' \
  | jq '.devices[0] | {req: .iommu_requests_per_s, h2d: .h2d_mbs}'
# bytes per request = benchmark bytes/s / iommu_requests_per_s

sudo scripts/validation/iio_validate.py    # "bytes_per_request" for every GPU row

# on another platform, if the factors differ:
sudo ./target/release/amd-pcm-iio -bpr=read:N,write:M
```

**Untested:** Zen 4 and Zen 5, AMD Instinct / Radeon GPUs, and other NVIDIA generations. Measure before trusting the defaults there.

## Related

* `src/io/mod.rs` (`DEFAULT_BYTES_PER_READ/WRITE`, `fuse`), `src/amd-pcm-iio.rs` (`-bpr`), `src/amd-pcm-sensor-server.rs` (`--io-bpr`), `scripts/validation/iio_validate.py`
* Commits `012789b` (defaults), `1c5f41e` (`-bpr`), `3664d20` (`--io-bpr`), `e88a5d4` (harness)
* [docs/20-amd-pcm-iio-guide.md § Bytes per request](20-amd-pcm-iio-guide.md#bytes-per-request)
* [02 · IOMMU counts have no direction](02-iommu-counts-have-no-direction.md), [07 · Validating NIC bandwidth](07-validating-nic-bandwidth.md)
