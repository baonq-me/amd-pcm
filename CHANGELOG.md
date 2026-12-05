# Changelog

## Unreleased
* Documentation lives in `docs/` as four guides (amd-pcm-memory, amd-pcm-iio, sensor server, build/permissions/platforms), each with its problems and fixes (P01–P19), plus dated HTML plans and reports in `docs/reports/`. `scripts/tools/check_docs.py` enforces the layout, links and anchors in CI.
* `amd-pcm-iio`: new tool for CPU↔GPU and CPU↔NIC PCIe bandwidth per device and direction, grouped
  by root complex (pcm-iio style). It has a two-way bar console with a link gauge and a 60 s
  sparkline, width tiers down to a compact layout, NO_COLOR/ASCII fallbacks, CSV/JSON output,
  `-topo`, and a `-- cmd` run summary. See [docs/02-amd-pcm-iio.md](docs/02-amd-pcm-iio.md).
* PCIe discovery (`pcie`): GPUs, accelerators and NICs from sysfs with root complex, IOMMU unit and
  mode, NUMA node, current and max link, netdev/RDMA names. Capacity is
  min(device max link, upstream port max link) or the NIC port speed.
* IO sources (`io/`): AMD IOMMU PMU (`mem_trans_total` filtered by requester ID, plus a per-unit
  total), NVML loaded at runtime (throughput samples at 2 Hz, switching to exact unwrapped PCIe byte field counters for bidirectional GPUs; only GPUs the IOMMU shows as active are polled; `-nvml=auto|fast|exact`), amdgpu `pcie_bw`,
  netdev byte counters and RDMA port counters.
* Fusion: NVML supplies the H2D share and the IOMMU request count fixes the volume (128 B read /
  64 B write per request, measured on Zen 3, `-bpr` override). NIC and amdgpu bytes are
  cross-checked against the IOMMU. IOMMU-only devices show a 64–128 B/request range. A
  disagreement flag marks sources that do not agree.
* IOMMU PMU periodic-read workaround: the kernel's `perf_iommu_read()` adds the full hardware count
  on every read. amd-pcm stops, reads and restarts the events each sample so intervals are not
  double counted.
* `amd-pcm-sensor-server`: PCIe metrics (`amd_pcm_pcie_*`, `amd_pcm_root_complex_iommu_requests_per_second`,
  `amd_pcm_io_bytes_per_second`), an `io` section in `/persecond` and `/inventory`, Grafana panels
  9–12, a "CPU↔GPU and CPU↔NIC" card on the live dashboard, and `--no-io` / `--io-bpr`.
* `amd-pcm-memory -io`: CPU↔GPU and CPU↔NIC totals under the DRAM table.
* `examples/gpu_copy.cu` (pinned-memory H2D/D2H/bidirectional PCIe load generator) and
  `examples/iommu_probe.rs` (raw IOMMU PMU event reader).
* `scripts/validation/iio_validate.py`: accuracy validation of amd-pcm-iio against GPU and NIC
  loads, plus how the DF counters see DMA.
* Known: on Zen 3 the DF read/write split classifies device DMA reads as writes (the total is
  correct).

## 0.1.0 — 2026-11-26
* `amd-pcm-memory`: per-channel DRAM read/write bandwidth in the pcm-memory layout; CSV/JSON/bar
  output, Prometheus `-serve`, `-- cmd` profiling. Backends: `amd_df` (Zen 2/3), `amd_umc` (Zen 4/5),
  raw MSR fallback.
* `amd-pcm-sensor-server`: HTTP(S) server on port 9738 with `/metrics`, `/persecond[/N]`,
  `/inventory`, `/dashboard` and a live HTML dashboard. Metrics: DRAM per channel, RAPL package and
  core power, per-CPU IPC and effective GHz, per-CCX L3 hit ratio.
* Validated on a Threadripper PRO 5965WX (Zen 3). Memory bandwidth is within 3.5 % of a STREAM-like
  benchmark, and power, instructions and cycles are within 2 % of `perf stat`.
