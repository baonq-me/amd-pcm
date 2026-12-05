# AMD Performance Counter Monitor (amd-pcm)

amd-pcm is a set of command-line tools and a metrics server for **AMD Zen** processors, modelled on
[Intel PCM](https://github.com/intel/pcm). It reads the Data Fabric, UMC, L3, RAPL and core performance
counters through the Linux `perf_event_open` interface (or raw MSRs as a fallback), and per-device
PCIe DMA traffic through the AMD IOMMU PMU. It is written in Rust, ships as static binaries, and
needs no out-of-tree kernel modules.

![amd-pcm-iio: CPU↔GPU and CPU↔NIC bandwidth per device, real capture](docs/assets/readme-amd-pcm-iio.svg)

<sub>Real capture from a Threadripper PRO 5965WX with 5 NVIDIA GPUs: four A3000s copying (down, down,
both ways, up) and a Wi-Fi download. Every image on this page is real tool output, recorded with
`script` and converted by [`scripts/tools/ansi2svg.py`](scripts/tools/ansi2svg.py).</sub>

| Tool | Intel PCM equivalent | What it shows |
|------|----------------------|---------------|
| [`amd-pcm-memory`](#amd-pcm-memory) | `pcm-memory` | DRAM read/write bandwidth **per memory channel**, per socket and system-wide |
| [`amd-pcm-iio`](#amd-pcm-iio) | `pcm-iio` | CPU↔GPU and CPU↔NIC PCIe bandwidth **per device and direction**, grouped by root complex |
| [`amd-pcm-sensor-server`](#amd-pcm-sensor-server) | `pcm-sensor-server` | HTTP(S) endpoint with Prometheus/JSON metrics, a Grafana dashboard and a live web UI |

```mermaid
flowchart LR
  subgraph HW["AMD Zen hardware"]
    DF["Data Fabric / UMC<br/>DRAM channels"]
    IOMMU["IOMMU units<br/>one per root complex"]
    CORE["Cores, L3, RAPL"]
  end
  subgraph SRC["Linux interfaces"]
    PERF["perf_event_open<br/>amd_df · amd_umc · amd_l3<br/>amd_iommu_N · power"]
    MSR["/dev/cpu/*/msr<br/>(fallback)"]
    DEV["NVML · amdgpu pcie_bw<br/>netdev · RDMA counters"]
  end
  DF --> PERF
  DF --> MSR
  IOMMU --> PERF
  CORE --> PERF
  PERF --> MEM["amd-pcm-memory"]
  MSR --> MEM
  PERF --> IIO["amd-pcm-iio"]
  DEV --> IIO
  PERF --> SRV["amd-pcm-sensor-server"]
  DEV --> SRV
  MEM --> OUT1["console · bar · CSV · JSON · Prometheus"]
  IIO --> OUT2["visual console · CSV · JSON"]
  SRV --> OUT3["/metrics · /persecond · web UI · Grafana"]
```

## amd-pcm-memory

Per-channel DRAM bandwidth in the familiar pcm-memory layout. On Zen 3 reads and writes are split
(DF umask `0x20` / `0x18`); channels are labelled with their DIMM slot letters from SMBIOS.

<table>
<tr>
<td width="46%" valign="top">

![amd-pcm-memory during a copy load](docs/assets/readme-amd-pcm-memory.svg)

</td>
<td valign="top">

![amd-pcm-memory -bar during a read load](docs/assets/readme-amd-pcm-memory-bar.svg)

`-bar` is a compact view: read and write bars scaled to the channel's theoretical peak
(DDR4-3200 = 25.6 GB/s), utilisation, and a sparkline per channel.

![amd-pcm-memory -io while two GPUs copy](docs/assets/readme-amd-pcm-memory-io.svg)

`-io` adds CPU↔GPU and CPU↔NIC totals under the table. This capture also shows the
[Zen 3 caveat](docs/01-amd-pcm-memory.md#p05): GPU reads of host memory (14.8 GB/s)
land in the DF *write* count.

</td>
</tr>
</table>

```
amd-pcm-memory [delay] [-csv[=file]] [-json] [-bar] [-all] [-i=N] [-total] [-nutil]
               [-backend=df|umc|msr] [-map=0:A,3:C] [-serve=127.0.0.1:9101] [-topo] [-io] [-- cmd args]
```

![amd-pcm-memory accuracy](docs/assets/readme-accuracy-memory.svg)

## amd-pcm-iio

PCIe bandwidth between the CPU and every GPU, accelerator and NIC, in both directions. Rows are
grouped by root complex; the centre bar grows **left for CPU→device** (blue: the device reads host
memory, e.g. GPU upload or NIC transmit) and **right for device→CPU** (orange), scaled to the link or
port capacity. The link gauge turns green / yellow / red at 60 % and 85 %, and the sparkline shows the
last 60 s.

```mermaid
flowchart LR
  A["AMD IOMMU PMU<br/>DMA requests per device<br/>(exact volume, no direction)"] --> F{"fusion"}
  B["NVML / amdgpu / netdev<br/>bytes per direction<br/>(direction share)"] --> F
  F --> H["CPU→device MB/s"]
  F --> D["device→CPU MB/s"]
  F --> X["! when the sources disagree"]
```

<table>
<tr>
<td width="50%" valign="top">

![amd-pcm-iio in a 90-column terminal](docs/assets/readme-amd-pcm-iio-narrow.svg)

Narrower terminals drop the sparkline, then shrink the bars, then fall back to numbers only.
`NO_COLOR`, `-nocolor` and `-ascii` are honoured.

</td>
<td valign="top">

![amd-pcm-iio run summary](docs/assets/readme-amd-pcm-iio-summary.svg)

`-- cmd` monitors while a command runs, then prints the run average and peak per device.

![amd-pcm-iio -topo](docs/assets/readme-amd-pcm-iio-topo.svg)

`-topo` lists what was discovered (no root needed). Capacity uses the best link the device and its
slot can both do: idle GPUs drop to Gen1, as 01:00.0 and 61:00.0 show here.

</td>
</tr>
</table>

```
sudo amd-pcm-iio [delay] [-gpu|-nic] [-dev=41:00.0,...] [-active] [-sort=bw] [-csv[=file]] [-json]
                 [-nvml=auto|fast|exact] [-bpr=read:128,write:64] [-noiommu|-nonvml|-nonetdev|-noamdgpu]
                 [-nocolor] [-ascii] [-width=N] [-topo] [-- cmd args]
```

![amd-pcm-iio accuracy](docs/assets/readme-accuracy-iio.svg)

The IOMMU must be enabled, and its PMU needs root or `CAP_PERFMON`. GPU↔GPU P2P traffic is not
visible. Overhead is 0.2–2 % of one core. See the [amd-pcm-iio guide](docs/02-amd-pcm-iio.md) for the full details.

## amd-pcm-sensor-server

```
sudo amd-pcm-sensor-server            # http://0.0.0.0:9738/
amd-pcm-sensor-server -s --cert c.pem --key k.pem -l 127.0.0.1 -p 9738 -d
```

<table>
<tr>
<td width="48%" valign="top">

![amd-pcm-sensor-server live dashboard](docs/assets/readme-sensor-dashboard.png)

</td>
<td valign="top">

The built-in dashboard at `/`, captured under load: DRAM history and per-channel bars, package and
per-core power, L3 hit ratio per CCX, the PCIe card per device, and effective GHz per logical CPU.

![Prometheus metrics](docs/assets/readme-sensor-metrics.svg)

| Endpoint | Content |
|----------|---------|
| `/` | live HTML dashboard (`Accept: application/json` gives JSON, `text/plain` gives Prometheus) |
| `/metrics` | Prometheus text format, last interval |
| `/persecond`, `/persecond/N` | JSON for the last interval / averaged over the last N seconds |
| `/inventory` | detected CPUs, channels, CCXs, energy domains, PCIe devices and warnings |
| `/dashboard` | Grafana dashboard JSON (Prometheus datasource, 12 panels) |

</td>
</tr>
</table>

Disable PCIe metrics with `--no-io`. See the [sensor server guide](docs/03-amd-pcm-sensor-server.md) for the metric
list and the [amd-pcm-iio guide](docs/02-amd-pcm-iio.md#sensor-server) for the PCIe metrics. Deployment examples (systemd,
pm2, Caddy for HTTPS, Prometheus + Grafana) are in [`scripts/`](scripts/README.md).

## Support matrix

| Generation | Memory counters | Read/Write split | PCIe per device | Status |
|-----------|-----------------|------------------|-----------------|--------|
| Zen 2 (Fam 17h) | `amd_df` / MSR | combined only | IOMMU PMU | implemented, not validated on hardware |
| **Zen 3 (Fam 19h)** | `amd_df` / MSR | **yes** (umask 0x20 / 0x18) | **IOMMU PMU + NVML/netdev** | **validated** (Threadripper PRO 5965WX) |
| Zen 4 / Zen 5 | `amd_umc_*` (Linux 6.7+) | yes (CAS rd/wr) | IOMMU PMU | implemented, not validated on hardware |

Power (RAPL `power`, `power_core`), IPC (core PMU) and L3 (`amd_l3`) metrics work on any Zen with
`amd_uncore` loaded. Cloud machines could not be used for Zen 2/4/5 validation because they block
the counters: see [P18](docs/04-build-permissions-and-platforms.md#p18).

## Problems found and how they were solved

Each of the 19 problems met while building and validating amd-pcm is written up, with diagrams and
charts, in the guide for its area (see the [docs index](docs/README.md)): symptom, root cause, fix,
evidence and how to check it yourself. Highlights:

| | Problem | Outcome |
|---|---------|---------|
| [P01](docs/02-amd-pcm-iio.md#p01) | The kernel's IOMMU PMU double counts when read periodically | worked around (stop → read → restart) |
| [P03](docs/02-amd-pcm-iio.md#p03) | NVML direction data is noisy or wraps 7× a second | hybrid sampler: ≤2.5 % error at ~2 % CPU |
| [P05](docs/01-amd-pcm-memory.md#p05) | Zen 3 DF counters book DMA reads as writes | documented, open |
| [P08](docs/01-amd-pcm-memory.md#p08) | Splitting DRAM reads from writes on Zen 3 | umask sweep: 0x20 / 0x18 |
| [P14](docs/03-amd-pcm-sensor-server.md#p14) | `--daemon` hung: fork kept no HTTP thread | bind after `daemon()` |

## Building

```
cargo build --release          # target/release/amd-pcm-memory, amd-pcm-iio, amd-pcm-sensor-server
cargo test                     # unit and integration tests (no hardware needed)
cargo deb                      # Debian package, includes the systemd unit (needs cargo-deb)
docker build -t amd-pcm .      # container running the sensor server
```

## Permissions

Run as root, or grant capabilities once:

```
sudo setcap cap_perfmon,cap_dac_read_search+ep /usr/bin/amd-pcm-memory
sudo setcap cap_perfmon+ep /usr/bin/amd-pcm-iio
sudo setcap cap_perfmon,cap_dac_read_search+ep /usr/bin/amd-pcm-sensor-server
```

`cap_dac_read_search` is only needed to read SMBIOS DIMM data (speed and channel letters). The MSR
backend needs real root. File capabilities are ignored on `nosuid` mounts. See
[P17](docs/04-build-permissions-and-platforms.md#p17).

## Repository layout

| Directory | Contents |
|-----------|----------|
| `src/` | library (`pmu`, `topology`, `backend/`, `pcie`, `io/`, `sampler`, `collector`, `render/`, `server`) and the tool sources `amd-pcm-memory.rs`, `amd-pcm-iio.rs`, `amd-pcm-sensor-server.rs` |
| `tests/` | integration tests with mock counters and a synthetic sysfs tree |
| `examples/` | `membench` calibration load, `spike_df` DF umask sweep, `gpu_copy.cu` PCIe load generator, `iommu_probe` raw IOMMU PMU reader |
| `scripts/` | systemd, pm2, Caddy (HTTPS), Grafana/Prometheus configs, `validation/iio_validate.py`, `tools/ansi2svg.py` (terminal captures), `tools/check_docs.py` (docs conventions) |
| `docs/` | four guides, one per area, each with its problems and fixes: [amd-pcm-memory](docs/01-amd-pcm-memory.md), [amd-pcm-iio](docs/02-amd-pcm-iio.md), [sensor server](docs/03-amd-pcm-sensor-server.md), [build, permissions and platforms](docs/04-build-permissions-and-platforms.md); plans and reports in [`docs/reports/`](docs/reports/) |

## License

BSD 3-Clause, see [LICENSE](LICENSE).
