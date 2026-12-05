# amd-pcm documentation

All amd-pcm documentation lives in this folder: user guides, hardware findings, one illustrated
document per problem met while building and validating amd-pcm, and the HTML plans and validation
reports in [`reports/`](reports/). Every Markdown document uses the same file-name convention and the
same header (see [Conventions](#conventions)).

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

## Guides and findings

| # | Document | Type | Area |
|---|----------|------|------|
| [20](20-amd-pcm-iio-guide.md) | amd-pcm-iio guide: CPU↔GPU and CPU↔NIC bandwidth, sources, fusion, options, accuracy | guide | amd-pcm-iio |
| [21](21-sensor-server-guide.md) | amd-pcm-sensor-server guide: options, endpoints, Prometheus metrics, deployment | guide | sensor-server |
| [22](22-zen3-hardware-findings.md) | Zen 3 hardware findings (Phase 0): channel map, umask sweep, accuracy | findings | amd-pcm-memory |
| [23](23-cloud-platform-test-log.md) | Cloud platform test log: Vast.ai containers and VMs | findings | platform |

## Problems

Each problem document follows the same shape: **TL;DR → Symptom → Root cause** (with a diagram)
**→ Fix** (with the real code) **→ Evidence** (charts and the numbers behind them) **→ How to check it
yourself → Related**.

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

## Reports

HTML plans and validation reports, oldest first. They are dated snapshots: paths and numbers inside
them are as they were on that day.

| Date | Report |
|------|--------|
| 2026-11-26 | [Memory bandwidth plan](reports/2026-11-26-memory-plan.html) |
| 2026-11-26 | [amd-pcm-memory v0.1 delivery report](reports/2026-11-26-memory-delivery-report.html) |
| 2026-11-26 | [Sensor server validation report](reports/2026-11-26-sensor-server-report.html) |
| 2026-11-26 | [Cloud platform test report](reports/2026-11-26-cloud-platform-test-report.html) |
| 2026-12-05 | [CPU↔GPU / CPU↔NIC bandwidth plan](reports/2026-12-05-io-bandwidth-plan.html) |
| 2026-12-05 | [amd-pcm-iio delivery report](reports/2026-12-05-iio-delivery-report.html) |
| 2026-12-05 | [Problem docs and README visuals report](reports/2026-12-05-problem-docs-report.html) |

## Conventions

**File names**

- Markdown: `NN-kebab-case-title.md`, two-digit number, lowercase words joined by hyphens. Numbers
  are permanent IDs in order of creation: a new document takes the next free number and nothing is
  renumbered. The `**Type:**` field, not the number, says whether it is a problem, guide or findings.
- Reports: `reports/YYYY-MM-DD-kebab-case-subject-{plan|report}.html`, dated by first commit.
- Charts and captures: `assets/NN-kebab-case.svg` for the document with that number,
  `assets/readme-*.svg|png` for the top-level README.
- `README.md` is the only exception (it is this index).

**Document header**, identical in every Markdown document:

```markdown
# NN · Title

**Type:** problem | guide | findings · **Status:** … · **Area:** … · **Affects:** …

## TL;DR
```

Every document ends with a `## Related` section linking documents, reports and code.
`scripts/tools/check_docs.py` checks all of this, plus links and asset names, in CI.

**Content**

- **h2d / CPU→device** means the device reads host memory (GPU upload, NIC transmit); **d2h /
  device→CPU** means the device writes host memory.
- Charts are SVG files in [`assets/`](assets/) with a white background, so they read in both GitHub
  themes. Hover a bar for its exact value.
- Commit hashes refer to [github.com/baonq-me/amd-pcm](https://github.com/baonq-me/amd-pcm).
