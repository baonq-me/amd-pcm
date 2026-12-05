# 02 · IOMMU counts have no direction

**Type:** problem · **Status:** fixed in `012789b` (fusion with device-side counters) · **Area:** io / amd-pcm-iio · **Affects:** the H2D/D2H split of every device; IOMMU-only devices

## TL;DR

The AMD IOMMU PMU counts address translations per requester ID, but one event covers device reads and device writes together, and a translation is not a fixed number of bytes. From the IOMMU alone you cannot tell 24 GB/s of uploads from 12 GB/s of downloads. amd-pcm takes the direction from a device-side source (NVML, netdev, amdgpu, RDMA) and uses the IOMMU count to fix the volume or to cross-check it. Devices with no device-side source show a 64–128 B/request range and no direction.

## Symptom

With only the IOMMU event, a GPU's count looked the same for very different traffic:

| Traffic on 0000:01:00.0 (benchmark) | Payload | IOMMU requests/s | Implied by 128 B | Implied by 64 B |
|---|---:|---:|---:|---:|
| H2D only | 24,738 MB/s | ≈193 M | 24.7 GB/s | 12.4 GB/s |
| D2H only | 26,103 MB/s | ≈408 M | 52.3 GB/s | 26.1 GB/s |
| 50/50 bidirectional | 26,530 MB/s | ≈310 M | 39.7 GB/s | 19.9 GB/s |

(Request rates computed from the measured bytes per request in `target/iio_validation.json`: 128.1, 63.9 and 85.5 B.) A fixed bytes-per-request factor is wrong by up to 2× unless the direction is known.

## Root cause

The `amd_iommu_N` PMU event used is `mem_trans_total` (`csource=0x05`), filtered with `devid = bus<<8 | devfn` and `devid_mask = 0xffff`. It counts translations for the requester ID, with no read/write qualifier. On the Zen 3 test host a device read (H2D) moves 128 B per translation and a device write (D2H) 64 B ([06](06-bytes-per-iommu-request.md)), so the count alone is ambiguous.

The fix is to combine sources, choosing a rule per device:

```mermaid
flowchart TD
    A["Device in this interval"] --> B{"IOMMU count C available?"}
    B -- no --> N1{"device-side bytes?"}
    N1 -- yes --> N2["h2d, d2h = device bytes (NVML corrected for read-request overhead)"]
    N1 -- no --> N3["0, no data"]
    B -- yes --> D{"device-side source?"}
    D -- "NVML (NVIDIA)" --> E{"NVML saw traffic?"}
    E -- yes --> F["share s = h2d / (h2d + d2h) from NVML; solve T*s/128 + T*(1-s)/64 = C"]
    F --> F2["h2d = T*s, d2h = T*(1-s); flag if T and NVML total differ by more than 35 % and 50 MB/s"]
    E -- no --> G["range C*64 to C*128, direction unknown; flag if C*64 is over 50 MB/s"]
    D -- "netdev / amdgpu / RDMA" --> H["h2d, d2h = device bytes; IOMMU is a cross-check"]
    H --> H2["flag if device bytes exceed C*128 by 15 % + 50 MB/s, or C*64 is over 4x device bytes + 100 MB/s"]
    D -- none --> I["range C*64 to C*128, midpoint as total, direction shown as a dash"]
```

Why NVML only supplies the share: NVML's throughput samples were 0.9–1.5× the real payload under contention, but rx and tx are sampled in the same window, so their ratio is stable. The IOMMU count is exact (after [01](01-iommu-pmu-double-count.md)), so it fixes the total.

## Fix

`fuse()` in `src/io/mod.rs` implements the tree above. The NVML branch:

```rust
// src/io/mod.rs
(Some(c), Some((rx, tx)), Some(DevSource::Nvml)) => {
    let (hn, dn) = nvml_estimate(rx, tx);
    if hn + dn <= 0.0 {
        // NVML saw nothing: direction unknown; flag if the IOMMU saw real traffic
        return FuseOut {
            h2d: None,
            d2h: None,
            total: c * (br + bw) / 2.0,
            range: Some((c * bw, c * br)),
            disagree: c * bw > DISAGREE_ABS_BPS,
        };
    }
    let s = hn / (hn + dn);
    let t = c / (s / br + (1.0 - s) / bw);
    FuseOut {
        h2d: Some(t * s),
        d2h: Some(t * (1.0 - s)),
        total: t,
        range: None,
        disagree: differs(t, hn + dn, DISAGREE_REL_NVML),
    }
}
```

Thresholds (`src/io/mod.rs`): `DISAGREE_REL = 0.15`, `DISAGREE_ABS_BPS = 50e6`, `DISAGREE_REL_NVML = 0.35` (NVML throughput is a 20 ms sampled window, so it gets more slack). The console marks a flagged device with a red `!`; JSON and Prometheus carry `disagree` / `amd_pcm_pcie_source_disagreement`. An IOMMU-only device is printed as `—` in both direction columns and `≈lo–hi total` in the middle.

## Evidence

Bidirectional copies are the hard case for fusion, because both the share and the volume matter. Each GPU was run alone with `gpu_copy <n> bidir`; the chart shows the error of each fused direction against the benchmark.

![Per-direction error of the fused split, single GPU bidirectional: within ±2.5 % on all five GPUs](assets/02-fusion-bidir-error.svg)

| GPU | Benchmark H2D / D2H (MB/s) | Tool H2D / D2H (MB/s) | H2D error | D2H error | B/request | Flagged |
|---|---:|---:|---:|---:|---:|---|
| 01:00.0 RTX A3000 | 13,265 / 13,265 | 12,947 / 13,392 | −2.40 % | +0.96 % | 85.5 | no |
| 41:00.0 RTX 4090 | 13,279 / 13,279 | 13,446 / 13,202 | +1.25 % | −0.58 % | 85.3 | no |
| 42:00.0 RTX A3000 | 13,029 / 13,029 | 13,253 / 12,935 | +1.72 % | −0.72 % | 85.3 | no |
| 61:00.0 RTX A3000 | 13,988 / 13,988 | 14,224 / 13,888 | +1.69 % | −0.71 % | 85.3 | no |
| 62:00.0 RTX A3000 | 13,961 / 13,961 | 14,208 / 13,868 | +1.77 % | −0.66 % | 85.2 | no |

Across all 48 GPU device-directions in the validation run (single, same root complex, all five, mixed) the worst error was 2.47 %, the largest leak into an unused direction was 0.0 MB/s, and no interval was flagged. For the NIC, netdev bytes were used directly and the IOMMU cross-check raised 0 flags ([07](07-validating-nic-bandwidth.md)).

## How to check it yourself

```sh
cargo test --lib io::                     # fuse() unit tests: pure h2d/d2h, bidir, noisy NVML, IOMMU-only range
sudo ./target/release/amd-pcm-iio -gpu    # sources column shows I+N (IOMMU + NVML)
sudo ./target/release/amd-pcm-iio -gpu -nonvml   # same devices, IOMMU only: "≈lo–hi total", no direction
CUDA_DEVICE_ORDER=PCI_BUS_ID ./target/gpu_copy 1 bidir 15 &   # then compare with the tool
sudo scripts/validation/iio_validate.py   # full comparison, writes target/iio_validation.json
```

In `-json` output, `device_h2d_raw_mbs` / `device_d2h_raw_mbs` are the device-side values before fusion and `iommu_requests_per_s` is `C`.

## Related

* `src/io/mod.rs` (`fuse`, `nvml_estimate`, thresholds), `src/io/iommu.rs`, `src/io/nvml.rs`, `src/io/netdev.rs`, `src/io/amdgpu.rs`, `src/render/iio.rs`
* Commits `012789b` (fusion), `1c5f41e` (amd-pcm-iio), `e88a5d4` (validation harness)
* [docs/20-amd-pcm-iio-guide.md § Fusion](20-amd-pcm-iio-guide.md#fusion)
* [03 · NVML direction sampling](03-nvml-direction-sampling.md), [06 · Bytes per IOMMU request](06-bytes-per-iommu-request.md), [01 · IOMMU PMU double count](01-iommu-pmu-double-count.md)
