# 03 · Sampling NVML for the direction split

**Type:** problem · **Status:** fixed in `012789b` (`-nvml=auto`, default) · **Area:** io / NVML · **Affects:** H2D/D2H split of NVIDIA GPUs, CPU overhead of amd-pcm-iio and the sensor server

## TL;DR

NVIDIA GPUs get their direction share from NVML ([02](02-iommu-counts-have-no-direction.md)), and NVML offers two PCIe sources: a cheap but noisy throughput sample, and exact byte counters that are only 32 bits wide and wrap every ~0.15 s. Four sampling designs were measured with all five GPUs copying in both directions. The shipped hybrid, `auto`, uses throughput samples at 2 Hz and switches a GPU to the byte counters only while its traffic is really bidirectional. Its worst per-direction error was 2.47 % at about 2.0 % of one core.

## Symptom

The first design that was fast enough to be accurate cost too much CPU, and the first cheap one was badly wrong under contention:

| Design | Worst per-direction error | CPU (% of one core) |
|---|---:|---:|
| 1 · throughput API sampled at 20 Hz | ~14 % | 3.84 % |
| 2 · throughput API at 2 Hz, polled only when the IOMMU sees traffic | ~62 % | ~1.95 % |
| 3 · field counters 197/198 at a fixed ~15 Hz | ≤ 3 % | 9.92 % |
| 4 · `auto`: throughput at 2 Hz, field counters only while bidirectional | 2.47 % | ~2.0 % |

In design 2, one GPU was reported at 1693 MB/s in a direction where the benchmark moved 4485 MB/s.

## Root cause

Each source has one flaw:

* **Throughput** (`nvmlDeviceGetPcieThroughput`, counters 0 = TX, 1 = RX) reports KB/s over a ~20 ms window. Under multi-GPU contention its absolute values were 0.9–1.5× the payload. rx and tx come from the same window, so the share is usable, but a 20 ms window every 500 ms misses most of the traffic and the share of a bidirectional, bursty copy drifts. It is also expensive: an rx+tx pair costs ~3 ms of CPU (a single call measured 1.57 ms of CPU and 41.7 ms of wall time from Python).
* **Field counters** (`NVML_FI_DEV_PCIE_COUNT_TX_BYTES` = 197, `..._RX_BYTES` = 198) are exact cumulative bytes, ~0.7 ms per read, but 32-bit. At Gen4 x16 they wrap every ~0.15 s, so they must be read faster than one wrap per poll, all the time, which is what made design 3 cost 9.92 %.

For one-way traffic the throughput share is good enough: the minor direction falls under the snap threshold and goes to zero, and the IOMMU count fixes the volume. Only bidirectional traffic needs the exact counters. `auto` exploits that:

```mermaid
flowchart LR
    I["GPU idle (IOMMU under 100,000 requests per sample)"] -->|"IOMMU sees traffic"| T["throughput samples every 500 ms"]
    T -->|"IOMMU idle"| I
    T -->|"minor direction over 10 %"| F["field counters 197/198, period = wrap / (2.5 x rate), clamped"]
    F -->|"minor direction under 4 % for 2 s"| T
    F -->|"IOMMU idle"| I
```

Field poll period: `2^32 / (2.5 × max(observed rate, 4 GB/s))`, clamped between a link-capacity bound and 500 ms. The bound is `0.5 × 2^32 / (1.25 × capacity)`, about 55 ms for a 31.5 GB/s Gen4 x16 link. At 24 GB/s the period is ~72 ms; at the 4 GB/s floor it is ~430 ms.

## Fix

The decision lives in the NVML sampling thread, `sample_loop()` in `src/io/nvml.rs`:

```rust
// src/io/nvml.rs
const THROUGHPUT_EVERY: Duration = Duration::from_millis(500);
const BIDIR_ON: f64 = 0.10;
const BIDIR_OFF: f64 = 0.04;
const BIDIR_HOLD: Duration = Duration::from_secs(2);
const RATE_HEADROOM: f64 = 2.5;
const RATE_FLOOR: f64 = 4e9;

fn field_period(rate: f64, fastest: Duration) -> Duration {
    Duration::from_secs_f64(WRAP / (RATE_HEADROOM * rate.max(RATE_FLOOR)))
        .clamp(fastest, THROUGHPUT_EVERY)
}
```

```rust
// src/io/nvml.rs, throughput branch of sample_loop()
let (rx, tx) = api.read_throughput(h);
adds[k] = (rx * dt, tx * dt);
if mode == NvmlMode::Auto && g.fields_ok && minor_share(rx, tx) > BIDIR_ON {
    g.on_fields = true;
    g.oneway_since = None;
    g.last_raw = api.read_fields(h);
    g.rate = rx.max(tx);
    g.next = now + field_period(g.rate, g.field_every);
}
```

Field-counter calibration, applied to both sources by `nvml_estimate()` in `src/io/mod.rs`:

* Pure H2D: rx = 1.07–1.08× payload, and tx = 0.09–0.12× rx (the read requests the GPU sends).
* Pure D2H: tx = 1.07–1.11× payload.
* So `d2h = tx − 0.11 × rx` (`NVML_TX_READ_OVERHEAD`), and a direction with less than 6 % of the traffic snaps to zero (`NVML_MINOR_SNAP`). The ~8 % TLP overhead cancels in the share.

`-nvml=fast` never uses field counters, `-nvml=exact` always does, `-nvml=auto` is the default. GPUs the IOMMU shows as idle are not polled at all.

## Evidence

Same load for all four designs: all five GPUs running `gpu_copy <n> bidir` at the same time. Two separate charts, one per metric.

![Worst per-direction error per NVML design: 14 %, 62 %, 3 %, 2.47 %](assets/03-worst-error-per-design.svg)

![CPU cost per NVML design: 3.84 %, 1.95 %, 9.92 %, 2.0 % of one core](assets/03-cpu-per-design.svg)

| Design | Sampling | Worst error | CPU | Note |
|---|---|---:|---:|---|
| 1 | throughput, 20 Hz | ~14 % | 3.84 % | ~3 ms CPU per rx+tx pair × 5 GPUs × 20 Hz |
| 2 | throughput, 2 Hz, IOMMU-gated | ~62 % | ~1.95 % | 1693 vs 4485 MB/s on one GPU |
| 3 | field counters, fixed ~15 Hz | ≤ 3 % | 9.92 % | always polling for wraps |
| 4 | `auto` | 2.47 % | ~2.0 % | shipped default |

Shipped `auto`, per GPU, from the "all 5 GPUs bidirectional" scenario in `target/iio_validation.json`:

| GPU | Benchmark per direction (MB/s) | Tool H2D / D2H (MB/s) | H2D error | D2H error |
|---|---:|---:|---:|---:|
| 01:00.0 | 5,209 | 5,080 / 5,267 | −2.47 % | +1.11 % |
| 41:00.0 | 3,296 | 3,250 / 3,324 | −1.41 % | +0.86 % |
| 42:00.0 | 3,197 | 3,244 / 3,171 | +1.48 % | −0.81 % |
| 61:00.0 | 4,655 | 4,741 / 4,615 | +1.85 % | −0.86 % |
| 62:00.0 | 4,522 | 4,586 / 4,485 | +1.41 % | −0.82 % |

Overhead from docs/20-amd-pcm-iio-guide.md for the shipped modes on the same load: `auto` 2.0 %, `exact` 1.8 %, `fast` 2.8 % of one core.

Known limits: `auto` needs about 2 s after start, or after a GPU turns bidirectional, before the split is exact; the first samples can be 10–20 % off (the total is still right). A rate jump of more than 2.5× within one field poll can miss a wrap for that interval.

## How to check it yourself

```sh
nvcc -O2 -o target/gpu_copy examples/gpu_copy.cu
for i in 0 1 2 3 4; do CUDA_DEVICE_ORDER=PCI_BUS_ID ./target/gpu_copy $i bidir 30 & done

sudo ./target/release/amd-pcm-iio -gpu -nvml=auto  -csv=auto.csv  -silent -i=20
sudo ./target/release/amd-pcm-iio -gpu -nvml=fast  -csv=fast.csv  -silent -i=20
sudo ./target/release/amd-pcm-iio -gpu -nvml=exact -csv=exact.csv -silent -i=20
# compare the per-GPU H2D/D2H columns with the rates gpu_copy prints;
# CPU cost: /usr/bin/time -v on the same commands (user + sys over wall time)

sudo scripts/validation/iio_validate.py     # automated comparison incl. "all 5 GPUs bidir"
```

## Related

* `src/io/nvml.rs` (`sample_loop`, `field_period`, `minor_share`, constants), `src/io/mod.rs` (`nvml_estimate`, `NVML_TX_READ_OVERHEAD`, `NVML_MINOR_SNAP`), `src/amd-pcm-iio.rs` (`-nvml=`)
* Commits `012789b` (NVML source), `1c5f41e` (amd-pcm-iio flags), `e88a5d4` (validation harness)
* [docs/20-amd-pcm-iio-guide.md § Fusion](20-amd-pcm-iio-guide.md#fusion), [docs/20-amd-pcm-iio-guide.md § Overhead](20-amd-pcm-iio-guide.md#overhead)
* [02 · IOMMU counts have no direction](02-iommu-counts-have-no-direction.md), [04 · Idle GPU link downtraining](04-idle-gpu-link-downtraining.md) (capacity used for the poll bound)
