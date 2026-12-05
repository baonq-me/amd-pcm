# 01 · IOMMU PMU counts double on periodic reads

**Type:** problem · **Status:** fixed in `012789b` · **Area:** io / amd-pcm-iio · **Affects:** every IOMMU-based rate (amd-pcm-iio, `amd-pcm-memory -io`, the sensor server's PCIe metrics)

## TL;DR

The Linux AMD IOMMU perf driver adds the whole hardware count to the event every time the event is read. It assumes the counter starts at zero after each read, but nothing resets it. `perf stat` reads once at the end, so it gets the right answer. A monitor that reads every second gets the count since the event was enabled, so interval *n* reports roughly *n* times the real rate. amd-pcm now stops the events, reads them and starts them again for every sample.

## Symptom

The first live run of `amd-pcm-iio` against a GPU copy benchmark reported exactly twice the real rate. The first displayed rate is the difference between the first two reads, which is where the 2× appears:

| Measurement | Benchmark / reference | amd-pcm-iio (before fix) |
|---|---:|---:|
| D2H copy rate | 24.24 GB/s (`gpu_copy`) | 48.26 GB/s |
| IOMMU requests per second | 379.6 M/s (`perf stat`) | 754 M/s |

The error grows with every further interval (3×, then 4×, and so on), as the probe below shows. Since `perf stat` gave the right count for the same event, the event encoding and the `devid` filter were not the problem.

## Root cause

`perf_iommu_read()` in `arch/x86/events/amd/iommu.c` reads the 48-bit hardware counter and does `local64_add(count, &event->count)`. The comment in the driver says "the counter always starts with value zero". That holds after `start` with `PERF_EF_RELOAD`, which zeroes the hardware counter. A plain `read()` does not zero it. Each `read()` therefore adds the cumulative hardware value again.

```mermaid
sequenceDiagram
    participant T as amd-pcm-iio
    participant K as perf_iommu_read()
    participant H as IOMMU counter (48 bit)
    T->>K: enable (start + RELOAD)
    K->>H: write 0
    Note over H: 1 s of DMA, hw = 380 M
    T->>K: first read
    K->>H: read 380 M
    K-->>T: event.count += 380 M, now 380 M (delta 380 M, correct)
    Note over H: 1 s more, hw = 760 M (never reset)
    T->>K: second read
    K->>H: read 760 M
    K-->>T: event.count += 760 M, now 1140 M (delta 760 M, 2x)
    Note over T: delta of interval n = count since enable
```

`perf stat` reads each event once, after `disable`, so it adds the hardware value once and is correct. Only a reader that samples an enabled event more than once sees the problem.

## Fix

`IommuCounters::read()` in `src/io/iommu.rs` disables every IOMMU event, reads them all, then enables them again:

```rust
// src/io/iommu.rs
pub fn read(&self) -> anyhow::Result<(Vec<Option<Reading>>, Vec<Reading>)> {
    let all: Vec<&PerfCounter> = self.dev.iter().flatten().chain(self.unit.iter()).collect();
    for c in &all {
        c.disable()?;
    }
    let r = self.read_stopped();
    for c in &all {
        c.enable()?;
    }
    r
}
```

* `disable` calls the driver's `stop`, which folds the hardware count into `event->count` once, correctly.
* The `read` that follows returns that value without adding anything new, because the event is stopped.
* `enable` calls `start` with `PERF_EF_RELOAD`, which writes 0 to the hardware counter, so the driver's assumption holds again for the next interval.

DMA that happens in the few microseconds between `disable` and `enable` is not counted. At a 1 s interval that is far below the noise. The same sequence also stays correct if the kernel is fixed to accumulate deltas, because a stopped event is never double counted either way.

## Evidence

`examples/iommu_probe.rs` opens one `mem_trans_total` event filtered to one GPU and prints the delta every second. With `RAW=1` it does plain reads; without it, it does disable → read → enable. Both runs were taken during a steady 24 GB/s D2H copy.

![IOMMU requests per 1 s interval: plain reads grow 381.7 M, 760.9 M, 1136.9 M while stop-read-start stays at 377.4 M, 379.2 M, 365.7 M](assets/01-iommu-periodic-read.svg)

| Interval | Plain read (`RAW=1`) | Disable → read → enable |
|---:|---:|---:|
| 1 | 381,689,227 | 377,387,775 |
| 2 | 760,873,751 | 379,187,537 |
| 3 | 1,136,898,642 | 365,722,148 |

The plain-read deltas are 1×, 2× and 3× the true interval count. After the fix, the IOMMU volume for single-GPU copies agrees with the benchmark to within 0.22 % (see [06](06-bytes-per-iommu-request.md) and `target/iio_validation.json`).

## How to check it yourself

Needs root (or `CAP_PERFMON`), an AMD IOMMU in translated mode and some DMA load. The `devid` is `bus<<8 | devfn`, for example `4100` for `0000:41:00.0`. `amd-pcm-iio -topo` lists the IOMMU unit (`ivhdN`) of each device.

```sh
cargo build --release --example iommu_probe
nvcc -O2 -o target/gpu_copy examples/gpu_copy.cu
CUDA_DEVICE_ORDER=PCI_BUS_ID ./target/gpu_copy 1 d2h 20 &      # GPU 1 = 0000:41:00.0

sudo RAW=1 ./target/release/examples/iommu_probe 1 4100 5      # plain reads: deltas grow
sudo       ./target/release/examples/iommu_probe 1 4100 5      # stop/read/start: deltas flat
```

If the plain-read deltas stay flat on your kernel, the driver has been fixed; amd-pcm gives the same answer either way.

## Related

* `src/io/iommu.rs` (module comment and `read()`), `examples/iommu_probe.rs`, `src/pmu.rs` (`disable`/`enable`, added in `ba8223d`)
* Commit `012789b` (io: per-device PCIe bandwidth from IOMMU PMU, NVML, amdgpu and netdev counters)
* [docs/20-amd-pcm-iio-guide.md](20-amd-pcm-iio-guide.md#iommu-pmu-periodic-read-workaround)
* [02 · IOMMU counts have no direction](02-iommu-counts-have-no-direction.md), [06 · Bytes per IOMMU request](06-bytes-per-iommu-request.md)
