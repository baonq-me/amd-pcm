# Problems found while building amd-pcm

Every problem met while building and validating amd-pcm has its own document. Each one follows the
same shape: **TL;DR → Symptom → Root cause** (with a diagram) **→ Fix** (with the real code) **→
Evidence** (charts and the numbers behind them) **→ How to check it yourself → Related**.

All measurements come from the development host (AMD Ryzen Threadripper PRO 5965WX, Zen 3, DDR4-3200
× 4 channels, 5 NVIDIA GPUs, Linux 7.0) unless a document says otherwise.

```mermaid
flowchart LR
  subgraph IO["amd-pcm-iio: PCIe per device"]
    P01["01 IOMMU PMU double count"]
    P02["02 IOMMU has no direction"]
    P03["03 NVML direction sampling"]
    P04["04 idle GPU link downtraining"]
    P06["06 bytes per IOMMU request"]
    P07["07 validating NIC bandwidth"]
  end
  subgraph MEM["amd-pcm-memory: DRAM per channel"]
    P05["05 DF books DMA reads as writes"]
    P08["08 Zen 3 read/write split"]
    P09["09 multiplexing and wrap"]
    P10["10 DIMM slot labels"]
    P11["11 Zen generation detection"]
    P12["12 accuracy window"]
    P13["13 uneven channel traffic"]
  end
  subgraph OPS["server, CLI, platform"]
    P14["14 daemon fork loses threads"]
    P15["15 negative zero"]
    P16["16 SIGPIPE panic"]
    P17["17 permissions"]
    P18["18 cloud machines block counters"]
    P19["19 static binary build"]
  end
  P02 --> P03
  P02 --> P06
  P08 --> P05
  P01 --> P06
  P09 --> P12
  P17 --> P18
  P15 --> P18
```

## Index

| # | Problem | Status | Area |
|---|---------|--------|------|
| [01](01-iommu-pmu-double-count.md) | The kernel's IOMMU PMU counts double when read periodically | ✅ fixed (stop → read → restart) | io |
| [02](02-iommu-counts-have-no-direction.md) | IOMMU request counts have no direction | ✅ fixed (fusion with NVML / netdev) | io |
| [03](03-nvml-direction-sampling.md) | NVML direction data: noisy samples vs. 32-bit counters that wrap | ✅ fixed (hybrid `auto` sampler) | io / NVML |
| [04](04-idle-gpu-link-downtraining.md) | Idle GPUs downtrain their PCIe link to Gen1 | ✅ fixed (capacity from max links) | pcie |
| [05](05-zen3-df-books-dma-reads-as-writes.md) | Zen 3 Data Fabric books DMA reads as writes | ⚠️ open (documented) | memory |
| [06](06-bytes-per-iommu-request.md) | How many bytes one IOMMU request carries | ✅ measured (128 / 64 B, `-bpr`) | io |
| [07](07-validating-nic-bandwidth.md) | Validating NIC bandwidth with only a Wi-Fi link | ✅ fixed (byte totals under `-- cmd`) | validation |
| [08](08-zen3-df-read-write-split.md) | Splitting DRAM reads from writes with undocumented umask bits | ✅ fixed (0x20 / 0x18) | backend |
| [09](09-counter-multiplexing-and-wrap.md) | 8 events on 4 counters, and 48-bit counter wrap | ✅ fixed (scaling, `-total`) | sampler |
| [10](10-dimm-slot-labels.md) | Mapping DF channel indices to DIMM slot letters | ✅ fixed (EDAC + SMBIOS, `-map`) | topology |
| [11](11-zen-generation-detection.md) | CPUID family counted twice: wrong Zen generation | ✅ fixed | topology |
| [12](12-accuracy-window-misalignment.md) | Accuracy skewed by a misaligned sampling window | ✅ fixed (plateau detection) | validation |
| [13](13-uneven-channel-traffic.md) | Uneven per-channel traffic under sequential loads | ℹ️ not a bug (page placement) | memory |
| [14](14-daemon-fork-loses-threads.md) | `--daemon` lost the HTTP accept thread in `fork()` | ✅ fixed (bind after `daemon()`) | sensor-server |
| [15](15-negative-zero-in-output.md) | `-0.0` in JSON and Prometheus output | ✅ fixed (`fold(0.0)`) | collector |
| [16](16-sigpipe-panic.md) | Panic when piped into `head` | ✅ fixed (default SIGPIPE) | CLI |
| [17](17-permissions-and-capabilities.md) | Which privilege each feature needs; `setcap` ignored on nosuid | ✅ documented | permissions |
| [18](18-cloud-test-machines-block-counters.md) | Rented cloud machines block the counters | ⚠️ open (needs bare metal) | platform |
| [19](19-static-binary-build.md) | Static binaries without rustup or musl | 🔧 workaround (glibc static-pie) | build |

## Conventions

- **h2d / CPU→device** means the device reads host memory (GPU upload, NIC transmit); **d2h /
  device→CPU** means the device writes host memory.
- Charts are SVG files in [`assets/`](assets/) with a white background, so they read in both GitHub
  themes. Hover a bar for its exact value.
- Commit hashes refer to [github.com/baonq-me/amd-pcm](https://github.com/baonq-me/amd-pcm).
- The longer guides sit next to these documents: [IIO.md](IIO.md) (amd-pcm-iio),
  [SENSOR_SERVER.md](SENSOR_SERVER.md), [PHASE0_FINDINGS.md](PHASE0_FINDINGS.md) (Zen 3 hardware
  findings) and [PLATFORM_TESTS.md](PLATFORM_TESTS.md). Plans and validation reports (HTML) are in
  [`reports/`](reports/).
