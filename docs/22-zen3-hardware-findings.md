# 22 · Zen 3 hardware findings (Phase 0)

**Type:** findings · **Status:** recorded 2026-11-26 (`8f3c673`) · **Area:** backend / topology / amd-pcm-memory · **Affects:** the Zen 3 `amd_df` backend: channel map, read/write umasks, accuracy

## TL;DR

Measurements on an AMD Ryzen Threadripper PRO 5965WX (Zen 3, family 19h model 08h) that the memory
backend is built on: DF channel index equals UMC index (populated 0, 3, 5, 6 = slots A, C, E, G),
DF umask `0x20` counts reads and `0x18` writes, and amd-pcm-memory is within +0.7 % / −2.2 % / −3.0 %
of read / write / copy benchmarks at about 0.05 % CPU.

## Test setup

Kernel 7.0, `amd_uncore` loaded, `amd_df` PMU type 19, cpumask `0`, 4 DF counters.

## Channel map
* EDAC (`/sys/devices/system/edac/mc/mc0/rank*/dimm_location`) reports populated UMCs **0, 3, 5, 6**.
* `amd_df` `dram_channel_data_controller_N` events produce traffic only for N = 0, 3, 5, 6, so **DF index = UMC index**.
* DMI bank locators for the populated slots are CHANNEL **A, C, E, G**. amd-pcm pairs them up in sorted order
  (0→A, 3→C, 5→E, 6→G). This is a heuristic; use `-map=` to override it.

## Read/write split (event 0x07 + N<<6)
| umask | read-only load | NT-write load | copy load |
|------:|---------------:|--------------:|----------:|
| 0x38  | 16 758 MB/s    | 16 125 MB/s   | 17 039 MB/s |
| 0x20  | 16 628         | 118           | 10 306 |
| 0x08  | 102            | 15 979        | 6 694 |
| 0x10  | 29             | 29            | 39 |
| 0x01/02/04/40 | 0      | ≤2            | ≤8 |

So reads = `0x20` and writes = `0x08|0x10` = `0x18`, and the two add up to `0x38`.

## Accuracy (all channels, 1 s samples, 8 events multiplexed on 4 counters)
| load | benchmark (self-reported) | amd-pcm | error |
|------|---------------------------|---------|-------|
| read (AVX2 loads)  | 57 449 MB/s | R 57 865 / W 568 | +0.7 % |
| write (NT stores)  | 48 439 MB/s | R 626 / W 47 364 | −2.2 % |
| copy (load + NT)   | 61 025 MB/s | R 29 453 / W 29 715 | −3.0 % |

Overhead: about 0.01 s of CPU over 20 s at a 1 s interval (≈0.05 %), with 2.9 MB RSS.

## Observation
Under sequential read or write loads, traffic is uneven across channels (≈5/11/20/18 GB/s). Under copy it
is close to balanced. The per-channel sum always matches the benchmark, so this reflects real physical
page/interleave placement rather than a counting error.


## Related

- Problems derived from these findings: [08](08-zen3-df-read-write-split.md) read/write split,
  [09](09-counter-multiplexing-and-wrap.md) multiplexing and wrap, [10](10-dimm-slot-labels.md) DIMM
  slot labels, [12](12-accuracy-window-misalignment.md) accuracy window, [13](13-uneven-channel-traffic.md)
  uneven channel traffic, [05](05-zen3-df-books-dma-reads-as-writes.md) DMA reads booked as writes
- Plan and delivery report: [reports/2026-11-26-memory-plan.html](reports/2026-11-26-memory-plan.html),
  [reports/2026-11-26-memory-delivery-report.html](reports/2026-11-26-memory-delivery-report.html)
- Tools used: `examples/spike_df.rs` (umask sweep), `examples/membench.rs` (calibration load)
