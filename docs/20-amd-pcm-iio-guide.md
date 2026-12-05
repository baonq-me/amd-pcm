# 20 · amd-pcm-iio guide

**Type:** guide · **Status:** current, validated on Zen 3 (`10ac36f`) · **Area:** amd-pcm-iio / io / pcie · **Affects:** `amd-pcm-iio`, `amd-pcm-memory -io`, the sensor server's PCIe metrics

## TL;DR

`amd-pcm-iio` shows PCIe DMA bandwidth between the CPU and each GPU, accelerator and network
adapter, split by direction, grouped by root complex. It is the AMD Zen counterpart of Intel PCM's
`pcm-iio`, but it reports per device and per direction rather than per IIO stack.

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


## Related

- Problems behind the design: [01](01-iommu-pmu-double-count.md) IOMMU PMU double count,
  [02](02-iommu-counts-have-no-direction.md) IOMMU counts have no direction,
  [03](03-nvml-direction-sampling.md) NVML direction sampling, [04](04-idle-gpu-link-downtraining.md)
  idle GPU link downtraining, [06](06-bytes-per-iommu-request.md) bytes per IOMMU request,
  [07](07-validating-nic-bandwidth.md) validating NIC bandwidth
- Open caveat: [05](05-zen3-df-books-dma-reads-as-writes.md) Zen 3 DF books DMA reads as writes
- [21 · Sensor server guide](21-sensor-server-guide.md), [17 · Permissions](17-permissions-and-capabilities.md)
- Plan and delivery report: [reports/2026-12-05-io-bandwidth-plan.html](reports/2026-12-05-io-bandwidth-plan.html),
  [reports/2026-12-05-iio-delivery-report.html](reports/2026-12-05-iio-delivery-report.html)
- Code: `src/amd-pcm-iio.rs`, `src/io/`, `src/pcie.rs`, `src/render/iio.rs`; validation:
  `scripts/validation/iio_validate.py`
