# AMD Performance Counter Monitor (amd-pcm)

amd-pcm is a set of command-line tools and a metrics server for **AMD Zen** processors, modelled on
[Intel PCM](https://github.com/intel/pcm). It reads the Data Fabric, UMC, L3, RAPL and core performance
counters through the Linux `perf_event_open` interface (or raw MSRs as a fallback), and per-device
PCIe DMA traffic through the AMD IOMMU PMU. It is written in Rust, ships as static binaries, and
needs no out-of-tree kernel modules.

| Tool | Intel PCM equivalent | What it shows |
|------|----------------------|---------------|
| `amd-pcm-memory` | `pcm-memory` | DRAM read/write bandwidth **per memory channel**, per socket and system-wide |
| `amd-pcm-iio` | `pcm-iio` | CPU↔GPU and CPU↔NIC PCIe bandwidth **per device and direction**, grouped by root complex |
| `amd-pcm-sensor-server` | `pcm-sensor-server` | HTTP(S) endpoint with Prometheus/JSON metrics, a Grafana dashboard and a live web UI |

## amd-pcm-memory

```
|---------------------------------------|
|--            Socket  0              --|
|---------------------------------------|
|--     Memory Channel Monitoring     --|
|---------------------------------------|
|-- Mem Ch  0: Reads (MB/s):  3038.96 --|
|--            Writes(MB/s): 11311.24 --|
|--            Util  (%)   :    56.06 --|
|-- Mem Ch  3: Reads (MB/s):  6372.98 --|
|--            Writes(MB/s): 10619.37 --|
...
|-- NODE 0 Mem Read (MB/s) : 29475.40 --|
|-- NODE 0 Mem Write(MB/s) : 29544.55 --|
|-- NODE 0 Memory (MB/s)   : 59019.95 --|
|---------------------------------------|
```

```
amd-pcm-memory [delay] [-csv[=file]] [-json] [-bar] [-all] [-i=N] [-total] [-nutil]
               [-backend=df|umc|msr] [-map=0:A,3:C] [-serve=127.0.0.1:9101] [-topo] [-io] [-- cmd args]
```

`-io` adds CPU↔GPU and CPU↔NIC PCIe totals under the table (see below).

## CPU↔GPU / CPU↔NIC bandwidth (amd-pcm-iio)

```
  RC 0000:40 · amd_iommu_1
  ├ GPU GeForce RTX 4… 41:00.0    24390.2   ▐█████████│                  12.4  ███▉░  77%  ▁▁▁▆▆▆▆▆▆▆▆▆  I+N
  └ GPU RTX A3000 Lap… 42:00.0        0.0             │████▌          11873.5  █▉░░░  38%  ▁▁▁▁▁▁▃▃▃▃▃▃  I+N
  ...
  CPU↔GPU  →   24390.2  ←   11885.9  =   36277.6 MB/s     peak this run 36412.8
  CPU↔NIC  →      31.4  ←     941.2  =     972.6 MB/s     peak this run 1004.9
```

```
sudo amd-pcm-iio [delay] [-gpu|-nic] [-dev=41:00.0,...] [-active] [-sort=bw] [-csv[=file]] [-json]
                 [-bpr=read:128,write:64] [-noiommu|-nonvml|-nonetdev|-noamdgpu] [-topo] [-- cmd args]
```

`→` is CPU→device (the device reads host memory: GPU upload, NIC transmit) and `←` is device→CPU.
DMA requests per device come from the AMD IOMMU PMU (`amd_iommu_N`, filtered by requester ID).
Direction comes from NVML, amdgpu `pcie_bw` or the NIC's netdev/RDMA counters. The IOMMU must be
enabled, and its PMU needs root or `CAP_PERFMON`. GPU↔GPU P2P traffic is not visible. See
[doc/IIO.md](doc/IIO.md) for how the sources are fused, accuracy, overhead and limitations.

## amd-pcm-sensor-server

```
sudo amd-pcm-sensor-server            # http://0.0.0.0:9738/
amd-pcm-sensor-server -s --cert c.pem --key k.pem -l 127.0.0.1 -p 9738 -d
```

| Endpoint | Content |
|----------|---------|
| `/` | live HTML dashboard (`Accept: application/json` gives JSON, `text/plain` gives Prometheus) |
| `/metrics` | Prometheus text format, last interval |
| `/persecond`, `/persecond/N` | JSON for the last interval / averaged over the last N seconds |
| `/inventory` | detected CPUs, channels, CCXs, energy domains and warnings |
| `/dashboard` | Grafana dashboard JSON (Prometheus datasource) |

The server also exports per-device PCIe bandwidth (`amd_pcm_pcie_bytes_per_second`,
`amd_pcm_pcie_link_utilization_ratio`, `amd_pcm_io_bytes_per_second`, ...) with matching Grafana
panels and a dashboard card. Disable it with `--no-io`. See
[doc/SENSOR_SERVER.md](doc/SENSOR_SERVER.md) for the metric list and [doc/IIO.md](doc/IIO.md#sensor-server)
for the PCIe metrics.

## Support matrix

| Generation | Memory counters | Read/Write split | Status |
|-----------|-----------------|------------------|--------|
| Zen 2 (Fam 17h) | `amd_df` / MSR | combined only | implemented, not validated on hardware |
| **Zen 3 (Fam 19h)** | `amd_df` / MSR | **yes** (umask 0x20 / 0x18) | **validated** (Threadripper PRO 5965WX) |
| Zen 4 / Zen 5 | `amd_umc_*` (Linux 6.7+) | yes (CAS rd/wr) | implemented, not validated on hardware |

Power (RAPL `power`, `power_core`), IPC (core PMU) and L3 (`amd_l3`) metrics work on any Zen with
`amd_uncore` loaded. `amd-pcm-iio` is validated on Zen 3 only.

**Known caveat (Zen 3):** the DF read/write split classifies device DMA reads of host memory as
writes. During a pure GPU upload at 24.7 GB/s, `amd-pcm-memory` showed read 0.35 GB/s and write
25.0 GB/s. The total is correct.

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
backend needs real root.

## Repository layout

| Directory | Contents |
|-----------|----------|
| `src/` | library (`pmu`, `topology`, `backend/`, `pcie`, `io/`, `sampler`, `collector`, `render/`, `server`) and the tool sources `amd-pcm-memory.rs`, `amd-pcm-iio.rs`, `amd-pcm-sensor-server.rs` |
| `tests/` | integration tests with mock counters |
| `examples/` | `membench` calibration load, `spike_df` DF umask sweep, `gpu_copy.cu` PCIe load generator, `iommu_probe` raw IOMMU PMU reader |
| `scripts/` | systemd, pm2, Caddy (HTTPS), Grafana/Prometheus configs, `validation/iio_validate.py` |
| `doc/` | sensor-server and amd-pcm-iio guides, hardware findings, plans and validation reports |

## Accuracy (Threadripper PRO 5965WX, DDR4-3200 × 4 channels)

| Load | Benchmark | amd-pcm-memory | Error |
|------|-----------|----------------|-------|
| read | 57 587 MB/s | 57 928 MB/s | +0.6 % |
| NT write | 48 699 MB/s | 48 037 MB/s | −1.4 % |
| copy | 60 691 MB/s | 58 584 MB/s | −3.5 % |

Sensor server vs `perf stat` over the same 10 s window: package power within 0.5 %, instructions
within 0.5 %, cycles within 1.6 %. See [doc/PHASE0_FINDINGS.md](doc/PHASE0_FINDINGS.md).

## License

BSD 3-Clause, see [LICENSE](LICENSE).
