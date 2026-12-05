# 05 · Zen 3 Data Fabric books DMA reads as writes

**Type:** problem · **Status:** open (documented, not fixed) · **Area:** memory / amd_df backend · **Affects:** `amd-pcm-memory` read/write columns, the sensor server's DRAM read/write metrics, the `DRAM` line of `amd-pcm-iio`, whenever heavy DMA runs

## TL;DR

On Zen 3, amd-pcm splits DRAM traffic into reads and writes with two Data Fabric umasks, `0x20` for reads and `0x18` for writes. That split was calibrated with CPU loads and is right for them. Device DMA does not follow it: while a GPU reads host memory at 25 GB/s, the DF counters report 0.12 GB/s of reads and 25.6 GB/s of writes. The total is correct, but almost all DMA traffic lands in the write column regardless of its direction.

## Symptom

`amd-pcm-memory -json` sampled during pinned-memory GPU copies on the validation host (`target/iio_validation.json`, key `dram`):

| GPU copy (GPU 41:00.0) | Benchmark H2D / D2H | Expected DRAM read / write | DF read | DF write | DF total |
|---|---:|---:|---:|---:|---:|
| H2D (GPU reads host memory) | 25,382 / 0 MB/s | 25,382 / 0 | 125 | 25,608 | 25,733 |
| D2H (GPU writes host memory) | 0 / 26,136 MB/s | 0 / 26,136 | 265 | 26,410 | 26,675 |
| bidirectional | 13,216 / 13,216 MB/s | 13,216 / 13,216 | 166 | 26,776 | 26,942 |

The total tracks the benchmark within 1.4–2.1 % (the rest is normal background traffic). The D2H row looks right only because D2H really is a write. The H2D row is inverted, and the bidirectional row puts both halves in the write column.

## Root cause

The DF event `DramChannelDataController<N>` (`0x07 | N<<6`) counts 64-byte requests at each memory channel. Its umask bits were mapped in phase 0 with CPU-only loads (docs/22-zen3-hardware-findings.md):

| umask | read-only CPU load | NT-write CPU load | copy load |
|---:|---:|---:|---:|
| 0x38 (all) | 16,758 MB/s | 16,125 | 17,039 |
| 0x20 | 16,628 | 118 | 10,306 |
| 0x08 | 102 | 15,979 | 6,694 |
| 0x10 | 29 | 29 | 39 |

So `0x20` = reads and `0x08|0x10` = `0x18` = writes, for requests that come from the cores. Requests that arrive from the IO hub on behalf of a PCIe device were never part of that calibration. The measurement shows they are counted under the bits that `0x18` covers whether the device reads or writes. The mapping came from an empirical umask sweep (`examples/spike_df.rs`, commit `0f6d954`), not from a documented bit definition, so the meaning of each bit for IO requests is not known.

```mermaid
flowchart LR
    C["CPU cores"] -->|"reads"| U20["umask 0x20, counted as read"]
    C -->|"writes"| U18["umask 0x18, counted as write"]
    G["GPU via IOMMU and IO hub"] -->|"H2D: device reads DRAM"| U18
    G -->|"D2H: device writes DRAM"| U18
    U20 --> R["amd-pcm-memory read column"]
    U18 --> W["amd-pcm-memory write column"]
    R --> T["total = read + write, correct"]
    W --> T
```

## Fix

Not fixed. The read/write split is still the calibrated CPU mapping:

```rust
// src/events.rs
//!   umask 0x38 = all requests; on Zen 3 we verified (see docs/phase0.md):
//!     0x20 = reads, 0x08 = writes, 0x10 = small residual (partial writes) => writes = 0x18
pub const DF_UMASK_TOTAL: u64 = 0x38;
pub const DF_UMASK_READ: u64 = 0x20;
pub const DF_UMASK_WRITE: u64 = 0x18;
```

What is done today: the limitation is documented in docs/20-amd-pcm-iio-guide.md (Limitations) and the validation harness records the DF split during DMA on every run, so a change in behaviour shows up. Possible directions, none implemented:

* subtract the IOMMU-derived H2D bytes from the DF write column and add them to the read column (needs the IOMMU source running alongside the memory backend);
* find a umask bit or a separate DF event that separates IO reads from IO writes;
* on Zen 4/5 the UMC backend counts CAS commands (`rdwrmask` 1 = read, 2 = write) at the memory controller, which should not have this problem, but it has not been tested with DMA.

## Evidence

![DF read/write split during GPU DMA: H2D expected 25.4 GB/s read but DF shows 0.1 read and 25.6 write; D2H 26.1 write vs DF 26.4 write; bidir expected 13.2/13.2 vs DF 0.2/26.8](assets/05-df-split-during-dma.svg)

| Mode | Expected read (GB/s) | DF read (GB/s) | Expected write (GB/s) | DF write (GB/s) |
|---|---:|---:|---:|---:|
| H2D | 25.38 | 0.125 | 0.00 | 25.61 |
| D2H | 0.00 | 0.265 | 26.14 | 26.41 |
| bidir | 13.22 | 0.166 | 13.22 | 26.78 |

For comparison, the same counters on CPU loads (docs/22-zen3-hardware-findings.md): AVX2 read load 57,449 MB/s → read 57,865 / write 568; NT-store load 48,439 MB/s → read 626 / write 47,364. The split is right for the cores.

## How to check it yourself

```sh
nvcc -O2 -o target/gpu_copy examples/gpu_copy.cu
CUDA_DEVICE_ORDER=PCI_BUS_ID ./target/gpu_copy 1 h2d 15 &
sleep 3; sudo ./target/release/amd-pcm-memory -json -i=5 | grep '^{' | jq '{r: .system_read_mbs, w: .system_write_mbs}'
# H2D: expect read near 0 and write near the copy rate (the bug)

sudo ./target/release/amd-pcm-iio -gpu        # the DRAM line at the bottom shows the same split
sudo scripts/validation/iio_validate.py       # writes the "dram" rows to target/iio_validation.json
```

## Related

* `src/events.rs` (`DF_UMASK_READ`, `DF_UMASK_WRITE`), `src/backend/df.rs` (amd_df backend), `src/render/iio.rs` (DRAM line), `scripts/validation/iio_validate.py` (`dram_scenario`)
* Commits `4214513` (amd_df backend), `0f6d954` (DF umask sweep), `e88a5d4` (harness records DF during DMA), `10ac36f` (documented in docs/20-amd-pcm-iio-guide.md)
* [docs/22-zen3-hardware-findings.md](22-zen3-hardware-findings.md), [docs/20-amd-pcm-iio-guide.md § Limitations](20-amd-pcm-iio-guide.md#limitations)
* [06 · Bytes per IOMMU request](06-bytes-per-iommu-request.md) (the IOMMU volume a correction could use)
* [08 · Zen 3 DF read/write split from undocumented umask bits](08-zen3-df-read-write-split.md) (how the CPU-load calibration was done)
