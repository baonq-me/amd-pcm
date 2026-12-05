# 02 · amd-pcm-iio: CPU↔GPU and CPU↔NIC bandwidth

**Type:** guide · **Status:** current, validated on Zen 3 (`10ac36f`) · **Area:** amd-pcm-iio / io / pcie · **Affects:** `amd-pcm-iio`, `amd-pcm-memory -io`, the sensor server's PCIe metrics

## TL;DR

`amd-pcm-iio` shows PCIe DMA bandwidth between the CPU and each GPU, accelerator and network
adapter, split by direction, grouped by root complex. It is the AMD Zen counterpart of Intel PCM's
`pcm-iio`, but it reports per device and per direction rather than per IIO stack.

## Contents

- Guide: [quick start](#quick-start), [what it measures](#what-it-measures), [how it works](#how-it-works),
  [console](#console), [options](#options), [overhead](#overhead), [limitations](#limitations),
  [validation](#validation)
- Problems and fixes
- [P01 · IOMMU PMU counts double on periodic reads](#p01)
- [P02 · IOMMU counts have no direction](#p02)
- [P03 · Sampling NVML for the direction split](#p03)
- [P04 · Idle GPUs downtrain their PCIe link](#p04)
- [P06 · Bytes per IOMMU request](#p06)
- [P07 · Validating NIC bandwidth](#p07)

## Quick start

```
sudo amd-pcm-iio                 # 1 s refresh, every GPU and NIC
sudo amd-pcm-iio 0.5 -gpu -active
sudo amd-pcm-iio -csv=pcie.csv -silent
sudo amd-pcm-iio -- ./train.sh   # monitor while the command runs, then print averages and peaks
amd-pcm-iio -topo                # discovered devices, links and capacities (no root needed)
```

## What it measures

It measures DMA traffic between host memory and a PCIe function, as seen at the CPU's IOMMU and,
where available, by the device itself. Typical sources are `cudaMemcpy` uploads and downloads,
pinned-memory access from kernels, and NIC packet buffers.

It does not see:

* GPU↔GPU peer-to-peer traffic (P2P does not go through host memory),
* CPU MMIO stores into device BARs (they are not DMA and are not translated by the IOMMU),
* the traffic of devices that are not listed (NVMe, USB, SATA). Their DMA is still counted in the
  per-root-complex `other DMA` estimate.

### Direction convention

| Name | Meaning | GPU | NIC |
|------|---------|-----|-----|
| **h2d**, `CPU→Dev`, `→` | the device **reads** host memory | upload (`cudaMemcpyHostToDevice`) | **tx** (transmit) |
| **d2h**, `Dev→CPU`, `←` | the device **writes** host memory | download (`cudaMemcpyDeviceToHost`) | **rx** (receive) |

The same names are used in the console, CSV, JSON and Prometheus output.

## How it works

Three layers are combined per device in each interval.

| Layer | Source | Gives | Notes |
|-------|--------|-------|-------|
| **A**: CPU side | AMD IOMMU PMU `amd_iommu_N`, event `mem_trans_total`, filtered by requester ID (`devid = bus<<8 \| devfn`, `devid_mask = 0xffff`) | DMA requests per device | vendor neutral, but has no direction and counts requests rather than bytes |
| **B**: device side | NVML (NVIDIA), amdgpu `pcie_bw`, netdev `statistics/{tx,rx}_bytes`, RDMA `port_{xmit,rcv}_data` | bytes per direction | NVML is loaded at runtime (`libnvidia-ml.so.1`), so CUDA is not needed at build time |
| **C**: fabric | Data Fabric IO-master events | n/a | **not implemented** (reserved) |

The IOMMU PMU has one counting event per listed device plus one unfiltered event per IOMMU unit for
the root-complex total. Each unit has 8 counters. With more events than that, perf rotates them and
the counts are scaled by `time_running/time_enabled`.

RDMA counters are used only when a NIC function has no netdev (native InfiniBand). amdgpu
`pcie_bw` blocks for about 1 s per read, so a background thread reads it, and it assumes a full
payload per message (an upper bound).

### Fusion

| Device has | Result |
|------------|--------|
| IOMMU + NVML | NVML supplies only the **H2D share** `s`, and the IOMMU request count `C` fixes the volume: `T·s/128 + T·(1−s)/64 = C`, so h2d = `T·s`, d2h = `T·(1−s)` |
| IOMMU + amdgpu / netdev / RDMA | device bytes per direction; the IOMMU count is a cross-check |
| NVML / device only (IOMMU off or `-noiommu`) | device bytes per direction |
| IOMMU only | a total range of **64–128 B per request** (the midpoint is used for totals). Direction unknown, shown as `—` and `≈lo–hi total` |

NVML has two PCIe sources, and amd-pcm uses whichever gives a reliable *share* for the least CPU
(`-nvml=auto|fast|exact`):

* **Throughput samples** (`nvmlDeviceGetPcieThroughput`, KB/s over a ~20 ms window). Cheap, but
  noisy in absolute terms (0.9–1.5× under contention). For one-way traffic this does not matter: the
  minor direction snaps to zero and the IOMMU fixes the volume.
* **Field counters** (`NVML_FI_DEV_PCIE_COUNT_{TX,RX}_BYTES`). Exact cumulative bytes, but only
  32 bits wide, so they wrap every ~0.15 s at Gen4 x16. A background thread unwraps them, polling
  fast enough that the busier direction cannot pass one wrap even at 2.5× its last observed rate
  (floor 4 GB/s), and never slower than 500 ms or faster than the link-capacity bound (~55 ms at
  Gen4 x16).

`auto` (default) samples throughput at 2 Hz and switches a GPU to field counters while its traffic
is genuinely bidirectional (minor direction > 10 %), then back once it has been one-way (< 4 %) for
2 s. `exact` always uses field counters and `fast` never does. GPUs that the IOMMU shows as idle
(< 100 000 requests per sample) are not polled at all. Both NVML sources include ~8 % TLP overhead
in each direction, and TX also carries H2D read requests (≈0.09–0.12 B per H2D byte, 0.11 is
subtracted). That overhead cancels in the share. A direction carrying less than 6 % of the traffic
is treated as idle.

A red **`!`** marks a device whose two sources disagree:

* NVML: the fused total differs from NVML's total by more than 35 % and more than 50 MB/s, or the
  IOMMU saw real traffic that NVML did not.
* netdev / amdgpu: the device claims more bytes than the IOMMU could have moved at 128 B/request
  (+15 %), or the IOMMU saw far more traffic than the device reports.

### Bytes per request

Measured on Zen 3 (Threadripper PRO 5965WX) with an RTX 4090 and RTX A3000 GPUs: **128 B per device
read** (h2d) and **64 B per device write** (d2h) per IOMMU translation. Other platforms may differ.
Override with:

```
amd-pcm-iio -bpr=read:128,write:64
amd-pcm-sensor-server --io-bpr read:128,write:64
```

### Capacity

Bars, the link gauge and `util` scale to the payload capacity per direction:

* PCIe: `min(device max link, upstream port max link)` (generation × width after line encoding,
  e.g. 31.5 GB/s for Gen4 x16). The *current* link is not used because idle GPUs downtrain to Gen1
  and would look saturated as soon as they wake up.
* NICs: the port speed (the sum of ports for a multi-port function) when it is lower than the link.

`util` uses the busier direction, since PCIe is full duplex.

### IOMMU PMU periodic-read workaround

`perf_iommu_read()` in the kernel **adds** the whole 48-bit hardware count to the event on every
read (the driver assumes the counter always starts at zero). Reading an enabled event periodically
therefore double counts: interval *n* reports the count since enable, not since the last read.
amd-pcm works around this by **stopping, reading and restarting** the events for each sample. Stop
accumulates once, correctly, and start with reload zeroes the hardware counter. The gap is a few
microseconds per sample. `examples/iommu_probe.rs` reads one raw event once a second and can be
used to check the behaviour on a given kernel.

## Console

```
 amd-pcm-iio · AMD Ryzen Threadripper PRO 5965WX 24-Cores · interval 1.00 s · sources IOMMU+NVML+netdev        14:02:37
────────────────────────────────────────────────────────────────────────────────────────────────────────────
  Device               BDF        CPU→Dev ◀───────────│───────────▶   Dev→CPU  Link        last 60 s
────────────────────────────────────────────────────────────────────────────────────────────────────────────
  RC 0000:00 · amd_iommu_3
  └ GPU RTX A3000 Lap… 01:00.0        0.0             │                   0.0  ░░░░░   0%  ▁▁▁▁▁▁▁▁▁▁▁▁  I+N
  RC 0000:20 · amd_iommu_2 · other DMA ≈212 MB/s
  ├ NIC enp36s0f0      24:00.0       31.4            ▐│█████████        941.2  ███▊░  75%  ▁▁▁▁▁▃▆▆▆▆▆▆  I+D
  ├ NIC enp36s0f1      24:00.1        0.0             │                   0.0  ░░░░░   0%  ▁▁▁▁▁▁▁▁▁▁▁▁  I+D
  └ NIC wlp37s0        25:00.0        0.0             │                   0.0  ░░░░░   0%  ▁▁▁▁▁▁▁▁▁▁▁▁  I+D
  RC 0000:40 · amd_iommu_1
  ├ GPU GeForce RTX 4… 41:00.0    24390.2   ▐█████████│                  12.4  ███▉░  77%  ▁▁▁▆▆▆▆▆▆▆▆▆  I+N
  └ GPU RTX A3000 Lap… 42:00.0        0.0             │████▌          11873.5  █▉░░░  38%  ▁▁▁▁▁▁▃▃▃▃▃▃  I+N
  RC 0000:60 · amd_iommu_0
  ├ GPU RTX A3000 Lap… 61:00.0          —        ≈1–2 total                 —  ░░░░░   0%  ▁▁▁▁▁▁▁▁▁▁▁▁  I+N
  └ GPU RTX A3000 Lap… 62:00.0        0.0             │                   0.0  ░░░░░   0%  ▁▁▁▁▁▁▁▁▁▁▁▁  I+N
────────────────────────────────────────────────────────────────────────────────────────────────────────────
  CPU↔GPU  →   24390.2  ←   11885.9  =   36277.6 MB/s     peak this run 36412.8
  CPU↔NIC  →      31.4  ←     941.2  =     972.6 MB/s     peak this run 1004.9
  DRAM     read   13105.6  write   26880.4   IO share of DRAM traffic ██████████████████▋  93%
────────────────────────────────────────────────────────────────────────────────────────────────────────────
  █ CPU→Dev (device reads host memory)   █ Dev→CPU (device writes)   bars scale to link/port capacity
  link <60% · 60–85% · >85%   ! IOMMU and device disagree   I IOMMU · N NVML · A amdgpu · D netdev
```

* **Header**: CPU, interval, the sources that opened successfully, and the wall clock.
* **RC lines**: root complex (PCI domain:bus), its IOMMU PMU, its NUMA node when known, and
  `other DMA ≈N MB/s` for requests from devices not in the table (at 96 B/request).
* **Device rows**: blue CPU→Dev bar growing left, orange Dev→CPU bar growing right, both scaled to
  capacity. Then a link gauge (green < 60 %, yellow 60–85 %, red > 85 %), a 60 s sparkline, the
  disagreement flag and the sources (`I` IOMMU, `N` NVML, `A` amdgpu, `D` netdev/RDMA). Idle rows
  are dimmed.
* **`≈1–2 total`**: only the IOMMU count is known. Here the GPU shows background DMA below the
  NVML polling threshold, so the direction is unknown.
* **Totals**: CPU↔GPU (GPUs and accelerators) and CPU↔NIC, with the run peak. The DRAM line comes
  from the `amd-pcm-memory` backend (disable with `-nodram`) and shows the share of DRAM traffic
  caused by IO. On Zen 3, see the read/write caveat under [Limitations](#limitations).

`-sort=bw` drops the RC grouping and sorts all devices by bandwidth. `-active` hides idle devices.

### Width tiers and fallbacks

| Terminal width | Layout |
|----------------|--------|
| ≥ 108 columns | full: 12-cell bars each way + 60 s sparkline |
| 94–107 | no sparkline |
| 82–93 | 6-cell bars |
| 58–81 | numbers and gauge only |
| < 58 | compact: one short line per device (`GPU RTX 4090 41:00.0 →24390 ←12 77%`) |

* Colour is off when `NO_COLOR` is set, when stdout is not a TTY, or with `-nocolor`. The layout
  does not change.
* Unicode glyphs fall back to ASCII (`#`, `|`, `<`, `>`, `[###.]`) with `-ascii` or when the
  locale is not UTF-8.
* When stdout is not a TTY, the width defaults to 120 and frames are appended instead of redrawn.
  `-width=N` overrides the width in both cases.

## Options

```
amd-pcm-iio [delay] [options] [-- command args...]

  delay               refresh interval in seconds (default 1.0, min 0.1)
  -csv[=file]         CSV output to stdout or file
  -json               one JSON object per interval
  -gpu | -nic         show only GPUs/accelerators, or only network adapters
  -dev=41:00.0,...    only these PCI functions
  -active             hide idle devices
  -sort=bw            order by bandwidth instead of by root complex
  -all                also list BMC display adapters (ASPEED, Matrox)
  -nocolor | -ascii   no ANSI colour / ASCII-only glyphs (also NO_COLOR, non-UTF-8 locale)
  -width=N            override the terminal width used for the layout
  -bpr=read:128,write:64   bytes per IOMMU request (default measured on Zen 3)
  -nvml=auto|fast|exact   NVML sampling: auto (default: field counters only for
                      bidirectional GPUs), fast (lowest overhead), exact (always counters)
  -noiommu -nonvml -nonetdev -noamdgpu -nodram   disable a source
  -i=N                stop after N samples
  -silent             no console output (use with -csv=file)
  -topo               print discovered PCIe devices and exit
  -h, -help           this help;  -v, -version  version
  -- cmd args         monitor while cmd runs, then print the run average and peaks
```

## CSV and JSON

`-csv` writes a header row, then one row per interval. Per device the columns are
`<bdf> <kind> H2D(MB/s)`, `D2H(MB/s)`, `Total(MB/s)` and `IOMMU req/s`. Then come the GPU and NIC
totals. A direction that is unknown is left empty.

`-json` prints one object per interval:

```json
{ "timestamp": 1796479357.1, "interval_s": 1.0, "sources": ["IOMMU", "NVML", "netdev"],
  "devices": [ { "bdf": "0000:41:00.0", "kind": "gpu", "name": "GeForce RTX 4090", "root": "0000:40",
                 "iommu": 1, "numa": null, "link": "G4x16", "capacity_mbs": 31508.0,
                 "h2d_mbs": 24390.2, "d2h_mbs": 12.4, "total_mbs": 24402.6, "total_range_mbs": null,
                 "util_pct": 77.4, "iommu_requests_per_s": 190671000.0,
                 "device_h2d_raw_mbs": 23011.0, "device_d2h_raw_mbs": 2774.1,
                 "sources": "I+N", "disagree": false } ],
  "roots": [ { "root": "0000:40", "iommu": 1, "h2d_mbs": 24390.2, "d2h_mbs": 11885.9, "total_mbs": 36276.1,
               "iommu_requests_per_s": 377400000.0, "other_requests_per_s": 0.0 } ],
  "gpu": { "h2d_mbs": 24390.2, "d2h_mbs": 11885.9, "total_mbs": 36277.6 },
  "nic": { "h2d_mbs": 31.4, "d2h_mbs": 941.2, "total_mbs": 972.6 } }
```

`device_*_raw_mbs` are the device-side counters before fusion (NVML rx/tx, netdev tx/rx). `kind`
is `gpu`, `accel` or `nic`.

## `-- cmd` summary

With `-- cmd args`, the command runs while amd-pcm-iio samples. When it exits (or on Ctrl-C),
amd-pcm-iio prints the average over the whole run and the per-device peak, then exits with the
command's exit code:

```
==== Average over 12.04 s ====
  GPU GeForce RTX 4090     →  20325.1  ←     10.3  avg   20335.4  peak   24412.0 ████████████████
  GPU RTX A3000 Laptop G…  →      0.0  ←      0.0  avg       0.0  peak       0.4
  CPU↔GPU  → 20325.1  ← 10.3  = 20335.4 MB/s
  CPU↔NIC  → 0.0  ← 0.0  = 0.0 MB/s
```

## amd-pcm-memory `-io`

`amd-pcm-memory -io` adds the CPU↔GPU and CPU↔NIC totals under the DRAM table, using the same
sources with default options:

```
  CPU↔GPU  →   24390.2  ←      12.4  =   24402.6 MB/s
  CPU↔NIC  →      31.4  ←     941.2  =     972.6 MB/s
```

## Sensor server

`amd-pcm-sensor-server` measures PCIe bandwidth by default. Use `--no-io` to turn it off and
`--io-bpr read:N,write:N` to override bytes per request. The snapshot appears as `io` in
`/persecond` and `/inventory`, and the live HTML dashboard has a "CPU↔GPU and CPU↔NIC" card (bars
per device, ⚠ for disagreement).

Prometheus metrics. Device labels are `bdf`, `kind` (`gpu`/`acc`/`nic`), `name` and `rc`.

| Metric | Extra labels | Unit |
|--------|--------------|------|
| `amd_pcm_pcie_bytes_per_second` | dir=h2d/d2h, or `total` when the direction is unknown | B/s |
| `amd_pcm_pcie_link_utilization_ratio` | | 0–1, busier direction / capacity |
| `amd_pcm_pcie_link_capacity_bytes_per_second` | | B/s per direction |
| `amd_pcm_pcie_iommu_requests_per_second` | | requests/s |
| `amd_pcm_pcie_device_bytes_per_second` | dir=h2d/d2h | B/s, raw device-side counters |
| `amd_pcm_pcie_source_disagreement` | | 0/1 |
| `amd_pcm_root_complex_iommu_requests_per_second` | rc only | requests/s, including unlisted devices |
| `amd_pcm_io_bytes_per_second` | class=gpu/nic, dir=h2d/d2h | B/s |

Grafana dashboard (`/dashboard`, `scripts/grafana/amd-pcm-dashboard.json`), new panels:

| Panel | Query |
|-------|-------|
| 9: CPU↔GPU bandwidth per GPU | `amd_pcm_pcie_bytes_per_second{kind=~"gpu\|acc"}` |
| 10: CPU↔NIC bandwidth per NIC | `amd_pcm_pcie_bytes_per_second{kind="nic"}` |
| 11: PCIe link utilisation | `amd_pcm_pcie_link_utilization_ratio` |
| 12: IO totals | `amd_pcm_io_bytes_per_second` |

## Permissions and requirements

* **IOMMU PMU**: needs root or `CAP_PERFMON`
  (`sudo setcap cap_perfmon+ep /usr/bin/amd-pcm-iio`).
* **NVML, amdgpu `pcie_bw`, netdev and RDMA counters**: no privileges needed.
* The IOMMU must be **enabled** in translated mode (the default with `amd_iommu=on` / IOMMU enabled
  in firmware).
  * Passthrough (`iommu=pt`): identity-mapped devices are counted with `mem_pass_untrans`. This is
    **not validated** and a warning is printed.
  * IOMMU off: there is no `amd_iommu_N` PMU, so only device-side sources are used. NVIDIA GPUs,
    amdgpu and NICs keep their direction; other devices show nothing.
* `-topo` reads only sysfs and works as any user.

## Overhead

Measured on the Zen 3 validation host at a 1 s interval (CPU time over 20–30 s runs):

| Configuration | CPU (one core) |
|---------------|----------------|
| IOMMU + netdev, no NVML (`-nonvml`) | 0.13–0.17 % |
| all sources, GPUs idle | 0.5–0.8 % |
| all sources, 5 GPUs copying one way | 1.6 % |
| all sources, 5 GPUs copying both ways (`auto` → field counters) | 2.0 % |
| same, `-nvml=exact` | 1.8 % |
| same, `-nvml=fast` (throughput samples only, approximate split) | 2.8 % |

An NVML throughput rx+tx pair costs ~3 ms of CPU and a field-counter read ~0.7–1.4 ms, which is
why NVML is gated on IOMMU activity and polled no faster than the traffic needs. `-nonvml` removes
the cost entirely; GPUs then show the IOMMU-only range without a direction.

## Limitations

* **GPU↔GPU P2P** traffic is not seen, and **CPU MMIO stores** to device BARs are not counted.
* **The first ~2 s after start, and the first interval after a GPU turns bidirectional**, use the
  noisier throughput share in `auto` mode, so the split can be off by 10–20 % then (the total is
  still right). With `-nvml=fast` this applies all the time under multi-GPU contention.
* If a GPU's rate jumps by more than 2.5× within one field-counter poll (≤ 500 ms), a counter wrap
  can be missed and that interval's split is wrong. The total stays right.
* **NIC IOMMU requests include descriptors** and other non-payload DMA, so the IOMMU cross-check is
  loose. The reported NIC bytes come from netdev (payload + headers as counted by the driver).
* **Zen 4 / Zen 5 are untested.** Bytes per request and IOMMU PMU behaviour were measured on Zen 3
  only. Use `-bpr` if your platform differs.
* **amd-pcm-memory's DF read/write split on Zen 3 classifies DMA reads as writes.** During a pure GPU
  H2D copy at 24.7 GB/s, the DF counters showed read 0.35 GB/s and write 25.0 GB/s. The total is
  correct. This affects the `DRAM` line here, `amd-pcm-memory` and the sensor server's DRAM
  metrics whenever heavy DMA is running.
* amdgpu `pcie_bw` assumes every message carries a full payload, so it is an upper bound.

## Validation

Run `sudo scripts/validation/iio_validate.py` (see [scripts/README.md](../scripts/README.md)).
It compares each device and direction against the load generator's own rate (`examples/gpu_copy.cu`
for GPUs, curl for the NIC) and records how the DF counters see DMA.

| Scenario | Device-directions | Mean abs. error | Max abs. error |
|---|---:|---:|---:|
| Single GPU, one direction (5 GPUs × H2D, D2H) | 10 | 0.10 % | 0.22 % |
| Single GPU, bidirectional (5 GPUs) | 10 | 1.25 % | 2.40 % |
| Two GPUs on one root complex (H2D + D2H) | 2 | 0.54 % | 0.55 % |
| All 5 GPUs, one direction (H2D, then D2H) | 10 | 0.34 % | 0.47 % |
| All 5 GPUs, bidirectional | 10 | 1.31 % | 2.47 % |
| All 5 GPUs, mixed directions | 6 | 0.50 % | 1.91 % |
| NIC download (25:00.0, Wi-Fi), bytes over the transfer vs curl payload | 1 | +5.3 % | — |
| NIC upload (25:00.0, Wi-Fi), bytes over the transfer vs curl payload | 1 | +0.5 % | — |

Idle direction leak (largest MB/s reported for a direction the benchmark did not use): 0.0 MB/s. Measured bytes per IOMMU request for one-way GPU copies: 63.7–128.2 B (≈128 for device reads, ≈64 for device writes). Disagreement flags raised during GPU scenarios: 0.

DF counters during DMA (amd-pcm-memory, same host):

| GPU copy | Benchmark H2D / D2H (MB/s) | DF read (MB/s) | DF write (MB/s) |
|---|---:|---:|---:|
| h2d | 25382 / 0 | 125 | 25608 |
| d2h | 0 / 26136 | 265 | 26410 |
| bidir | 13216 / 13216 | 166 | 26776 |

Host: AMD Ryzen Threadripper PRO 5965WX 24-Cores, kernel 7.0.0-44-generic, GPUs: NVIDIA RTX A3000 Laptop GPU (01:00.0), NVIDIA GeForce RTX 4090 (41:00.0), NVIDIA RTX A3000 Laptop GPU (42:00.0), NVIDIA RTX A3000 Laptop GPU (61:00.0), NVIDIA RTX A3000 Laptop GPU (62:00.0). Overhead of the 30-sample run: 0.68 % of one core.

## Problems and fixes

<a id="p01"></a>
### P01 · IOMMU PMU counts double on periodic reads

**Status:** fixed in `012789b` · **Area:** io / amd-pcm-iio · **Affects:** every IOMMU-based rate (amd-pcm-iio, `amd-pcm-memory -io`, the sensor server's PCIe metrics)

#### TL;DR

The Linux AMD IOMMU perf driver adds the whole hardware count to the event every time the event is read. It assumes the counter starts at zero after each read, but nothing resets it. `perf stat` reads once at the end, so it gets the right answer. A monitor that reads every second gets the count since the event was enabled, so interval *n* reports roughly *n* times the real rate. amd-pcm now stops the events, reads them and starts them again for every sample.

#### Symptom

The first live run of `amd-pcm-iio` against a GPU copy benchmark reported exactly twice the real rate. The first displayed rate is the difference between the first two reads, which is where the 2× appears:

| Measurement | Benchmark / reference | amd-pcm-iio (before fix) |
|---|---:|---:|
| D2H copy rate | 24.24 GB/s (`gpu_copy`) | 48.26 GB/s |
| IOMMU requests per second | 379.6 M/s (`perf stat`) | 754 M/s |

The error grows with every further interval (3×, then 4×, and so on), as the probe below shows. Since `perf stat` gave the right count for the same event, the event encoding and the `devid` filter were not the problem.

#### Root cause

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

#### Fix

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

#### Evidence

`examples/iommu_probe.rs` opens one `mem_trans_total` event filtered to one GPU and prints the delta every second. With `RAW=1` it does plain reads; without it, it does disable → read → enable. Both runs were taken during a steady 24 GB/s D2H copy.

![IOMMU requests per 1 s interval: plain reads grow 381.7 M, 760.9 M, 1136.9 M while stop-read-start stays at 377.4 M, 379.2 M, 365.7 M](assets/p01-iommu-periodic-read.svg)

| Interval | Plain read (`RAW=1`) | Disable → read → enable |
|---:|---:|---:|
| 1 | 381,689,227 | 377,387,775 |
| 2 | 760,873,751 | 379,187,537 |
| 3 | 1,136,898,642 | 365,722,148 |

The plain-read deltas are 1×, 2× and 3× the true interval count. After the fix, the IOMMU volume for single-GPU copies agrees with the benchmark to within 0.22 % (see [06](#p06) and `target/iio_validation.json`).

#### How to check it yourself

Needs root (or `CAP_PERFMON`), an AMD IOMMU in translated mode and some DMA load. The `devid` is `bus<<8 | devfn`, for example `4100` for `0000:41:00.0`. `amd-pcm-iio -topo` lists the IOMMU unit (`ivhdN`) of each device.

```sh
cargo build --release --example iommu_probe
nvcc -O2 -o target/gpu_copy examples/gpu_copy.cu
CUDA_DEVICE_ORDER=PCI_BUS_ID ./target/gpu_copy 1 d2h 20 &      # GPU 1 = 0000:41:00.0

sudo RAW=1 ./target/release/examples/iommu_probe 1 4100 5      # plain reads: deltas grow
sudo       ./target/release/examples/iommu_probe 1 4100 5      # stop/read/start: deltas flat
```

If the plain-read deltas stay flat on your kernel, the driver has been fixed; amd-pcm gives the same answer either way.

#### Related

* `src/io/iommu.rs` (module comment and `read()`), `examples/iommu_probe.rs`, `src/pmu.rs` (`disable`/`enable`, added in `ba8223d`)
* Commit `012789b` (io: per-device PCIe bandwidth from IOMMU PMU, NVML, amdgpu and netdev counters)
* [docs/20-amd-pcm-iio-guide.md](#iommu-pmu-periodic-read-workaround)
* [02 · IOMMU counts have no direction](#p02), [06 · Bytes per IOMMU request](#p06)

<a id="p02"></a>
### P02 · IOMMU counts have no direction

**Status:** fixed in `012789b` (fusion with device-side counters) · **Area:** io / amd-pcm-iio · **Affects:** the H2D/D2H split of every device; IOMMU-only devices

#### TL;DR

The AMD IOMMU PMU counts address translations per requester ID, but one event covers device reads and device writes together, and a translation is not a fixed number of bytes. From the IOMMU alone you cannot tell 24 GB/s of uploads from 12 GB/s of downloads. amd-pcm takes the direction from a device-side source (NVML, netdev, amdgpu, RDMA) and uses the IOMMU count to fix the volume or to cross-check it. Devices with no device-side source show a 64–128 B/request range and no direction.

#### Symptom

With only the IOMMU event, a GPU's count looked the same for very different traffic:

| Traffic on 0000:01:00.0 (benchmark) | Payload | IOMMU requests/s | Implied by 128 B | Implied by 64 B |
|---|---:|---:|---:|---:|
| H2D only | 24,738 MB/s | ≈193 M | 24.7 GB/s | 12.4 GB/s |
| D2H only | 26,103 MB/s | ≈408 M | 52.3 GB/s | 26.1 GB/s |
| 50/50 bidirectional | 26,530 MB/s | ≈310 M | 39.7 GB/s | 19.9 GB/s |

(Request rates computed from the measured bytes per request in `target/iio_validation.json`: 128.1, 63.9 and 85.5 B.) A fixed bytes-per-request factor is wrong by up to 2× unless the direction is known.

#### Root cause

The `amd_iommu_N` PMU event used is `mem_trans_total` (`csource=0x05`), filtered with `devid = bus<<8 | devfn` and `devid_mask = 0xffff`. It counts translations for the requester ID, with no read/write qualifier. On the Zen 3 test host a device read (H2D) moves 128 B per translation and a device write (D2H) 64 B ([06](#p06)), so the count alone is ambiguous.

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

Why NVML only supplies the share: NVML's throughput samples were 0.9–1.5× the real payload under contention, but rx and tx are sampled in the same window, so their ratio is stable. The IOMMU count is exact (after [01](#p01)), so it fixes the total.

#### Fix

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

#### Evidence

Bidirectional copies are the hard case for fusion, because both the share and the volume matter. Each GPU was run alone with `gpu_copy <n> bidir`; the chart shows the error of each fused direction against the benchmark.

![Per-direction error of the fused split, single GPU bidirectional: within ±2.5 % on all five GPUs](assets/p02-fusion-bidir-error.svg)

| GPU | Benchmark H2D / D2H (MB/s) | Tool H2D / D2H (MB/s) | H2D error | D2H error | B/request | Flagged |
|---|---:|---:|---:|---:|---:|---|
| 01:00.0 RTX A3000 | 13,265 / 13,265 | 12,947 / 13,392 | −2.40 % | +0.96 % | 85.5 | no |
| 41:00.0 RTX 4090 | 13,279 / 13,279 | 13,446 / 13,202 | +1.25 % | −0.58 % | 85.3 | no |
| 42:00.0 RTX A3000 | 13,029 / 13,029 | 13,253 / 12,935 | +1.72 % | −0.72 % | 85.3 | no |
| 61:00.0 RTX A3000 | 13,988 / 13,988 | 14,224 / 13,888 | +1.69 % | −0.71 % | 85.3 | no |
| 62:00.0 RTX A3000 | 13,961 / 13,961 | 14,208 / 13,868 | +1.77 % | −0.66 % | 85.2 | no |

Across all 48 GPU device-directions in the validation run (single, same root complex, all five, mixed) the worst error was 2.47 %, the largest leak into an unused direction was 0.0 MB/s, and no interval was flagged. For the NIC, netdev bytes were used directly and the IOMMU cross-check raised 0 flags ([07](#p07)).

#### How to check it yourself

```sh
cargo test --lib io::                     # fuse() unit tests: pure h2d/d2h, bidir, noisy NVML, IOMMU-only range
sudo ./target/release/amd-pcm-iio -gpu    # sources column shows I+N (IOMMU + NVML)
sudo ./target/release/amd-pcm-iio -gpu -nonvml   # same devices, IOMMU only: "≈lo–hi total", no direction
CUDA_DEVICE_ORDER=PCI_BUS_ID ./target/gpu_copy 1 bidir 15 &   # then compare with the tool
sudo scripts/validation/iio_validate.py   # full comparison, writes target/iio_validation.json
```

In `-json` output, `device_h2d_raw_mbs` / `device_d2h_raw_mbs` are the device-side values before fusion and `iommu_requests_per_s` is `C`.

#### Related

* `src/io/mod.rs` (`fuse`, `nvml_estimate`, thresholds), `src/io/iommu.rs`, `src/io/nvml.rs`, `src/io/netdev.rs`, `src/io/amdgpu.rs`, `src/render/iio.rs`
* Commits `012789b` (fusion), `1c5f41e` (amd-pcm-iio), `e88a5d4` (validation harness)
* [docs/20-amd-pcm-iio-guide.md § Fusion](#fusion)
* [03 · NVML direction sampling](#p03), [06 · Bytes per IOMMU request](#p06), [01 · IOMMU PMU double count](#p01)

<a id="p03"></a>
### P03 · Sampling NVML for the direction split

**Status:** fixed in `012789b` (`-nvml=auto`, default) · **Area:** io / NVML · **Affects:** H2D/D2H split of NVIDIA GPUs, CPU overhead of amd-pcm-iio and the sensor server

#### TL;DR

NVIDIA GPUs get their direction share from NVML ([02](#p02)), and NVML offers two PCIe sources: a cheap but noisy throughput sample, and exact byte counters that are only 32 bits wide and wrap every ~0.15 s. Four sampling designs were measured with all five GPUs copying in both directions. The shipped hybrid, `auto`, uses throughput samples at 2 Hz and switches a GPU to the byte counters only while its traffic is really bidirectional. Its worst per-direction error was 2.47 % at about 2.0 % of one core.

#### Symptom

The first design that was fast enough to be accurate cost too much CPU, and the first cheap one was badly wrong under contention:

| Design | Worst per-direction error | CPU (% of one core) |
|---|---:|---:|
| 1 · throughput API sampled at 20 Hz | ~14 % | 3.84 % |
| 2 · throughput API at 2 Hz, polled only when the IOMMU sees traffic | ~62 % | ~1.95 % |
| 3 · field counters 197/198 at a fixed ~15 Hz | ≤ 3 % | 9.92 % |
| 4 · `auto`: throughput at 2 Hz, field counters only while bidirectional | 2.47 % | ~2.0 % |

In design 2, one GPU was reported at 1693 MB/s in a direction where the benchmark moved 4485 MB/s.

#### Root cause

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

#### Fix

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

#### Evidence

Same load for all four designs: all five GPUs running `gpu_copy <n> bidir` at the same time. Two separate charts, one per metric.

![Worst per-direction error per NVML design: 14 %, 62 %, 3 %, 2.47 %](assets/p03-worst-error-per-design.svg)

![CPU cost per NVML design: 3.84 %, 1.95 %, 9.92 %, 2.0 % of one core](assets/p03-cpu-per-design.svg)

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

#### How to check it yourself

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

#### Related

* `src/io/nvml.rs` (`sample_loop`, `field_period`, `minor_share`, constants), `src/io/mod.rs` (`nvml_estimate`, `NVML_TX_READ_OVERHEAD`, `NVML_MINOR_SNAP`), `src/amd-pcm-iio.rs` (`-nvml=`)
* Commits `012789b` (NVML source), `1c5f41e` (amd-pcm-iio flags), `e88a5d4` (validation harness)
* [docs/20-amd-pcm-iio-guide.md § Fusion](#fusion), [docs/20-amd-pcm-iio-guide.md § Overhead](#overhead)
* [02 · IOMMU counts have no direction](#p02), [04 · Idle GPU link downtraining](#p04) (capacity used for the poll bound)

<a id="p04"></a>
### P04 · Idle GPUs downtrain their PCIe link

**Status:** fixed in `4df8bd4` · **Area:** pcie / amd-pcm-iio · **Affects:** link capacity, bar scaling, `util` %, `amd_pcm_pcie_link_*` metrics

#### TL;DR

An idle NVIDIA GPU drops its PCIe link to Gen1 (2.5 GT/s) to save power and retrains to Gen4 when traffic starts. If capacity came from sysfs `current_link_speed`, an idle Gen4 x16 GPU would be rated at 4.0 GB/s instead of 31.5 GB/s, and utilisation would be wrong by up to 8× as soon as it woke up. amd-pcm takes capacity from the best link the device and its upstream port can both do, and caps NICs at their port speed.

#### Symptom

On the idle validation host, sysfs reports the current link far below the maximum for every GPU:

| Device | `current_link_speed` / width | `max_link_speed` / width | Capacity from current link | Capacity from max link |
|---|---|---|---:|---:|
| 01:00.0 RTX A3000 | 2.5 GT/s x16 (Gen1) | 16 GT/s x16 (Gen4) | 4.0 GB/s | 31.5 GB/s |
| 41:00.0 RTX 4090 | 5.0 GT/s x16 (Gen2) at the time of this run, 2.5 GT/s when fully idle | 16 GT/s x16 | 8.0 GB/s | 31.5 GB/s |
| 42:00.0 RTX A3000 | 2.5 GT/s x16 | 16 GT/s x16 | 4.0 GB/s | 31.5 GB/s |
| 61:00.0 RTX A3000 | 2.5 GT/s x16 | 16 GT/s x16 | 4.0 GB/s | 31.5 GB/s |
| 62:00.0 RTX A3000 | 2.5 GT/s x16 | 16 GT/s x16 | 4.0 GB/s | 31.5 GB/s |

A single-GPU H2D copy on these cards runs at about 24.7 GB/s. Against a 4.0 GB/s "capacity" that would be shown as 618 % utilisation; against 31.5 GB/s it is 78 %.

#### Root cause

Link power management lowers the negotiated link speed while the GPU is idle. `current_link_speed` is a snapshot of that negotiated state, so it changes with load. Capacity has to be a stable property of the slot, and a device can also sit in a slot (or behind a bridge) that is slower than the device itself.

```mermaid
flowchart TD
    A["sysfs device dir, e.g. 0000:41:00.0"] --> B["current_link_speed/width: 2.5 GT/s x16 when idle"]
    A --> C["max_link_speed/width: 16 GT/s x16"]
    A --> D["parent bridge 0000:40:01.1 max_link: 16 GT/s x16"]
    B -. "not used for capacity" .-> X["would give 4.0 GB/s"]
    C --> E["cap_link = min(device max, upstream port max)"]
    D --> E
    E --> F["Gen4 x16 = 16 GT/s x 16 x 128/130 / 8 = 31.5 GB/s per direction"]
    F --> G{"NIC with a port that has link?"}
    G -- yes --> H["capacity = min(link, sum of port speeds)"]
    G -- no --> I["capacity = link"]
```

Encoding: 8b/10b up to Gen2 (×0.8), 128b/130b from Gen3, ~242/256 for Gen6 FLIT. The capacity is per direction, since PCIe is full duplex; `util` uses the busier direction.

#### Fix

`src/pcie.rs` keeps the current link for display but computes capacity from `cap_link`, the per-field minimum of the device's and its parent bridge's maximum link:

```rust
// src/pcie.rs, discover_with()
link: link_at(&dir, "current"),
max_link: link_at(&dir, "max"),
cap_link: {
    let mine = link_at(&dir, "max");
    let up = real.parent().and_then(|p| link_at(p, "max"));
    match (mine, up) {
        (Some(a), Some(b)) => Some(Link {
            gts: a.gts.min(b.gts),
            width: a.width.min(b.width),
        }),
        (a, b) => a.or(b),
    }
},
```

```rust
// src/pcie.rs
pub fn capacity_bps(&self) -> Option<f64> {
    let link = self
        .cap_link
        .or(self.link)
        .map(|l| l.bytes_per_sec())
        .filter(|v| *v > 0.0);
    let port = self.port_speed_mbps.map(|m| m as f64 * 1e6 / 8.0);
    match (link, port) {
        (Some(l), Some(p)) => Some(l.min(p)),
        (a, b) => a.or(b),
    }
}
```

`port_speed_mbps` is the sum of `/sys/class/net/<if>/speed` over the function's netdevs that have link (speed > 0). The X550 ports have no cable (speed −1) and the Wi-Fi adapter does not report a speed, so both fall back to the link.

#### Evidence

`amd-pcm-iio -topo` on the idle host (no root needed). The `link` column is the current link, `max` the device maximum, `capacity` comes from `cap_link`:

```
BDF           kind name                       root     iommu  mode       link     max     capacity   numa  netdev/rdma
0000:01:00.0  GPU  RTX A3000 Mobile           0000:00  ivhd3  translated G1x16    G4x16   31.5 GB/s  -
0000:24:00.0  NIC  Ethernet Controller X550   0000:20  ivhd2  translated G3x4     G3x4    3.9 GB/s   -     enp36s0f0
0000:24:00.1  NIC  Ethernet Controller X550   0000:20  ivhd2  translated G3x4     G3x4    3.9 GB/s   -     enp36s0f1
0000:25:00.0  NIC  Wi-Fi 6 AX200              0000:20  ivhd2  translated G2x1     G2x1    0.5 GB/s   -     wlp37s0
0000:41:00.0  GPU  GeForce RTX 4090           0000:40  ivhd1  translated G2x16    G4x16   31.5 GB/s  -
0000:42:00.0  GPU  RTX A3000 Mobile           0000:40  ivhd1  translated G1x16    G4x16   31.5 GB/s  -
0000:61:00.0  GPU  RTX A3000 Mobile           0000:60  ivhd0  translated G1x16    G4x16   31.5 GB/s  -
0000:62:00.0  GPU  RTX A3000 Mobile           0000:60  ivhd0  translated G1x16    G4x16   31.5 GB/s  -
```

![Per-direction capacity from the idle current link (4.0 or 8.0 GB/s) vs from min(device max, port max) (31.5 GB/s) for the five GPUs; equal 0.5 GB/s for the Wi-Fi adapter](assets/p04-capacity-current-vs-max.svg)

| Device | Upstream port (max) | Current link | Capacity from current | `cap_link` | Capacity used |
|---|---|---|---:|---|---:|
| 01:00.0 | 00:03.1 (16 GT/s x16) | G1x16 | 4.0 GB/s | G4x16 | 31.5 GB/s |
| 41:00.0 | 40:01.1 (16 GT/s x16) | G2x16 | 8.0 GB/s | G4x16 | 31.5 GB/s |
| 42:00.0 | 40:03.1 (16 GT/s x16) | G1x16 | 4.0 GB/s | G4x16 | 31.5 GB/s |
| 61:00.0 | 60:01.1 (16 GT/s x16) | G1x16 | 4.0 GB/s | G4x16 | 31.5 GB/s |
| 62:00.0 | 60:03.1 (16 GT/s x16) | G1x16 | 4.0 GB/s | G4x16 | 31.5 GB/s |
| 25:00.0 Wi-Fi | 22:03.0 (16 GT/s x1) | G2x1 | 0.5 GB/s | G2x1 (device limit) | 0.5 GB/s |

#### How to check it yourself

```sh
./target/release/amd-pcm-iio -topo                           # no root needed
for d in /sys/bus/pci/devices/0000:{01,41,42,61,62}:00.0; do
  echo "$d $(cat $d/current_link_speed) x$(cat $d/current_link_width) / max $(cat $d/max_link_speed) x$(cat $d/max_link_width)"
  p=$(dirname $(readlink -f $d)); echo "  upstream $(basename $p): $(cat $p/max_link_speed) x$(cat $p/max_link_width)"
done
cargo test --lib pcie::tests::link_capacity                  # 31.508 GB/s for Gen4 x16
cargo test --test pcie_discovery                             # fake sysfs tree incl. cap_link
```

Start a copy (`CUDA_DEVICE_ORDER=PCI_BUS_ID ./target/gpu_copy 1 h2d 10 &`) and re-read `current_link_speed` for 41:00.0: it reads 16.0 GT/s while the GPU is busy.

#### Related

* `src/pcie.rs` (`Link::bytes_per_sec`, `cap_link`, `capacity_bps`, `capacity_label`), `src/render/iio.rs` (bars and link gauge), `tests/pcie_discovery.rs`
* Commits `4df8bd4` (pcie discovery with link capacity), `1c5f41e` (amd-pcm-iio `-topo`)
* [docs/20-amd-pcm-iio-guide.md § Capacity](#capacity)
* [03 · NVML direction sampling](#p03) (the field-counter poll bound uses this capacity), [07 · Validating NIC bandwidth](#p07)

<a id="p06"></a>
### P06 · Bytes per IOMMU request

**Status:** fixed in `012789b` (measured defaults), override added in `1c5f41e` / `3664d20` · **Area:** io / IOMMU · **Affects:** GPU volume from the IOMMU, IOMMU-only ranges, NIC cross-checks; platforms other than Zen 3 + NVIDIA

#### TL;DR

The IOMMU PMU counts translations, not bytes, so turning a count into bandwidth needs a bytes-per-request factor. On the Zen 3 test host it is a clean 128 B when a GPU reads host memory and 64 B when it writes host memory, and a 50/50 mix gives the predicted 85.3 B. amd-pcm uses 128/64 as defaults and lets the user override them with `-bpr=read:N,write:N`. The values were measured only on Zen 3 with NVIDIA GPUs.

#### Symptom

Early estimates used a single factor and were off by up to 2× depending on direction ([02](#p02)). Dividing the benchmark payload by the IOMMU `mem_trans_total` count per run gave two distinct populations:

| Traffic | Runs (final validation) | Measured B/request | Measured during development |
|---|---:|---|---|
| H2D (device reads host memory) | 13 | 127.3–128.2, mean 127.75 | 125.9–128.5 |
| D2H (device writes host memory) | 13 | 63.7–64.2, mean 64.03 | 63.7–64.8 |
| bidirectional 50/50 | 11 | 85.2–85.5, mean 85.31 | ~85 |
| NIC (Wi-Fi AX200), download / upload | 2 | 53.3 / 78.7 (wire bytes) | 53–79 |

#### Root cause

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

#### Fix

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

#### Evidence

One GPU at a time, each direction, from `target/iio_validation.json`:

![Measured bytes per IOMMU request for five GPUs: about 128 for H2D, 64 for D2H and 85.3 for 50/50 bidirectional](assets/p06-bytes-per-request.svg)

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

#### How to check it yourself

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

#### Related

* `src/io/mod.rs` (`DEFAULT_BYTES_PER_READ/WRITE`, `fuse`), `src/amd-pcm-iio.rs` (`-bpr`), `src/amd-pcm-sensor-server.rs` (`--io-bpr`), `scripts/validation/iio_validate.py`
* Commits `012789b` (defaults), `1c5f41e` (`-bpr`), `3664d20` (`--io-bpr`), `e88a5d4` (harness)
* [docs/20-amd-pcm-iio-guide.md § Bytes per request](#bytes-per-request)
* [02 · IOMMU counts have no direction](#p02), [07 · Validating NIC bandwidth](#p07)

<a id="p07"></a>
### P07 · Validating NIC bandwidth

**Status:** fixed in `e88a5d4` (validation method) · **Area:** scripts/validation, io / netdev · **Affects:** confidence in CPU↔NIC numbers; wired NICs and RDMA remain unvalidated

#### TL;DR

The only NIC with a link on the validation host is a Wi-Fi 6 AX200 on PCIe Gen2 x1. The first attempt compared curl's average rate with amd-pcm-iio's per-interval rates over windows that did not line up, and the bursty Wi-Fi traffic made them disagree by about 3×. The working method runs the transfer as a child of `amd-pcm-iio -- cmd` and compares bytes integrated over the whole run with the payload curl moved. Download came out 5.3 % above payload (TCP/IP headers) and upload 0.5 % above, with no disagreement flags.

#### Symptom

Attempt 1 failed in three ways:

| Problem | Observed |
|---|---|
| Upload endpoint rejected the test body | a 2 GB POST was refused after 0.2 s, so almost nothing was sent |
| First download URL (Cloudflare) | HTTP 403 |
| Rates over mismatched windows | curl average 10.3 MB/s vs amd-pcm-iio 3.6 MB/s |

The NIC inventory explains why only one adapter could be tested (`amd-pcm-iio -topo`):

| BDF | Device | Link | State |
|---|---|---|---|
| 24:00.0, 24:00.1 | Intel X550 10 GbE | G3x4 | no cable (speed −1) |
| 25:00.0 | Intel Wi-Fi 6 AX200 (`wlp37s0`) | G2x1, 0.5 GB/s | default route, tested |

#### Root cause

curl's average covers only the time data was flowing, from its own start to its own end. The tool's samples were taken over a fixed window that started and stopped at different times, and Wi-Fi throughput comes in bursts with idle gaps. Dividing different byte counts by different durations produced different "rates" even though both sources were counting the same packets.

```mermaid
sequenceDiagram
    participant S as validation script
    participant I as amd-pcm-iio -json 0.5
    participant C as child sh -c curl
    participant N as netdev wlp37s0 and IOMMU
    S->>I: start with -nic -dev=25:00.0
    I->>N: baseline counters
    I->>C: spawn child command
    loop every 0.5 s
        I->>N: read rx/tx bytes, IOMMU requests
        I-->>S: JSON line (rate x interval_s)
    end
    C-->>I: exit (payload size written to a file)
    I->>N: final sample
    I-->>S: exit with the child's exit code
    S->>S: sum(rate x interval_s) vs curl payload
```

Running the transfer as the child of the monitor makes both windows identical: sampling starts before the first byte and ends after the last. Comparing integrated bytes instead of average rates removes the dependence on burst timing.

#### Fix

`nic_scenario()` in `scripts/validation/iio_validate.py`:

```python
# scripts/validation/iio_validate.py
p = subprocess.run([IIO, "-json", "-nic", f"-dev={bdf}", "0.5", "--", "sh", "-c", xfer],
                   capture_output=True, text=True)
snaps = [json.loads(l) for l in p.stdout.splitlines() if l.startswith("{")]
payload = sum(float(x) for x in open(res).read().split())
key = "d2h_mbs" if direction == "rx" else "h2d_mbs"
tool_bytes = sum((d[key] or 0) * 1e6 * s["interval_s"] for s in snaps for d in s["devices"] if d["bdf"] == bdf)
reqs = sum((d["iommu_requests_per_s"] or 0) * s["interval_s"] for s in snaps for d in s["devices"] if d["bdf"] == bdf)
```

* Download: `curl --max-time 12` from `https://proof.ovh.net/files/10Gb.dat`, payload from `%{size_download}`.
* Upload: three 100 MB POSTs of `/dev/zero` to `https://speed.cloudflare.com/__up`, payload from `%{size_upload}` (small enough bodies to be accepted).
* NIC direction mapping: rx = device writes host memory = `d2h`, tx = device reads host memory = `h2d`.

#### Evidence

![Bytes over the whole transfer: download 395.6 MB payload vs 416.6 MB measured, upload 300.0 MB vs 301.6 MB](assets/p07-nic-integrated-bytes.svg)

| Run (25:00.0, Wi-Fi AX200) | Duration | curl payload | amd-pcm-iio bytes | Difference | Avg rate | IOMMU requests | Wire B/request | Flagged intervals |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| download (rx, d2h) | 12.0 s | 395.6 MB | 416.6 MB | +5.3 % | 34.7 MB/s | 7,818,217 | 53.3 | 0 |
| upload (tx, h2d) | 11.9 s | 300.0 MB | 301.6 MB | +0.5 % | 25.3 MB/s | 3,833,037 | 78.7 | 0 |

The tool counts netdev bytes, which include TCP/IP headers, so it is expected to read slightly above the HTTP payload. Download at +5.3 % is consistent with TCP/IP header overhead. Upload read only +0.5 % over payload; why the tx overhead is smaller was not investigated. The IOMMU cross-check (device bytes must fit under `C × 128 B` + 15 %) never fired; the low bytes per request reflects descriptor and header DMA ([06](#p06)).

#### How to check it yourself

```sh
BDF=$(basename $(readlink -f /sys/class/net/$(ip route show default | awk '{print $5; exit}')/device))
sudo ./target/release/amd-pcm-iio -json -nic -dev=$BDF 0.5 -- \
  sh -c "curl -s -o /dev/null --max-time 12 -w '%{size_download}' https://proof.ovh.net/files/10Gb.dat > payload.txt" \
  | grep '^{' > nic.jsonl
jq -s --arg b "$BDF" '[.[] | .interval_s as $t | .devices[] | select(.bdf == $b) | (.d2h_mbs // 0) * 1e6 * $t] | add' nic.jsonl
cat payload.txt    # curl payload in bytes; expect the jq sum a few % higher

sudo scripts/validation/iio_validate.py --nic-only    # both directions, results in the "nic" rows
```

**Untested:** the X550 10 GbE ports (no cable), any 25/100 GbE NIC, and RDMA / InfiniBand counters (`port_xmit_data`, `port_rcv_data`). Wi-Fi at ~35 MB/s does not exercise the higher-rate paths.

#### Related

* `scripts/validation/iio_validate.py` (`nic_scenario`), `src/io/netdev.rs`, `src/io/mod.rs` (`fuse`, NIC branch), `src/pcie.rs` (port speed capacity)
* Commits `e88a5d4` (validation harness), `012789b` (netdev source), `10ac36f` (validation results in docs/20-amd-pcm-iio-guide.md)
* [docs/20-amd-pcm-iio-guide.md § Validation](#validation)
* [12 · Accuracy window misalignment](01-amd-pcm-memory.md#p12) (the same window problem for amd-pcm-memory)
* [06 · Bytes per IOMMU request](#p06), [02 · IOMMU counts have no direction](#p02), [04 · Idle GPU link downtraining](#p04)

## Related

- Problems behind the design: [01](#p01) IOMMU PMU double count,
  [02](#p02) IOMMU counts have no direction,
  [03](#p03) NVML direction sampling, [04](#p04)
  idle GPU link downtraining, [06](#p06) bytes per IOMMU request,
  [07](#p07) validating NIC bandwidth
- Open caveat: [05](01-amd-pcm-memory.md#p05) Zen 3 DF books DMA reads as writes
- [21 · Sensor server guide](03-amd-pcm-sensor-server.md), [17 · Permissions](04-build-permissions-and-platforms.md#p17)
- Plan and delivery report: [reports/2026-12-05-io-bandwidth-plan.html](reports/2026-12-05-io-bandwidth-plan.html),
  [reports/2026-12-05-iio-delivery-report.html](reports/2026-12-05-iio-delivery-report.html)
- Code: `src/amd-pcm-iio.rs`, `src/io/`, `src/pcie.rs`, `src/render/iio.rs`; validation:
  `scripts/validation/iio_validate.py`
