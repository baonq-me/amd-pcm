# amd-pcm documentation

Four guides, one per area. Each guide explains how its part of amd-pcm works and then writes up every
problem met while building and validating it: **Symptom → Root cause** (with a diagram) **→ Fix**
(with the real code) **→ Evidence** (charts and the numbers behind them) **→ How to check it
yourself**.

| # | Guide | What's inside |
|---|-------|---------------|
| [01](01-amd-pcm-memory.md) | **amd-pcm-memory**: DRAM bandwidth per channel | Zen 3 hardware findings, P05 and P08–P13 |
| [02](02-amd-pcm-iio.md) | **amd-pcm-iio**: CPU↔GPU and CPU↔NIC bandwidth | full user guide, P01–P04, P06, P07 |
| [03](03-amd-pcm-sensor-server.md) | **amd-pcm-sensor-server**: metrics over HTTP(S) | options, endpoints, metrics, deployment, P14, P15 |
| [04](04-build-permissions-and-platforms.md) | **Build, permissions and platforms** | P16–P19, cloud platform test log |

All measurements come from the development host (AMD Ryzen Threadripper PRO 5965WX, Zen 3, DDR4-3200
× 4 channels, 5 NVIDIA GPUs, Linux 7.0) unless a section says otherwise.

## Problems

```mermaid
flowchart LR
  subgraph IO["02 · amd-pcm-iio"]
    P01["P01 IOMMU PMU double count"]
    P02["P02 IOMMU has no direction"]
    P03["P03 NVML direction sampling"]
    P04["P04 idle GPU link downtraining"]
    P06["P06 bytes per IOMMU request"]
    P07["P07 validating NIC bandwidth"]
  end
  subgraph MEM["01 · amd-pcm-memory"]
    P05["P05 DF books DMA reads as writes"]
    P08["P08 Zen 3 read/write split"]
    P09["P09 multiplexing and wrap"]
    P10["P10 DIMM slot labels"]
    P11["P11 Zen generation detection"]
    P12["P12 accuracy window"]
    P13["P13 uneven channel traffic"]
  end
  subgraph OPS["03 · sensor server / 04 · build and platforms"]
    P14["P14 daemon fork loses threads"]
    P15["P15 negative zero"]
    P16["P16 SIGPIPE panic"]
    P17["P17 permissions"]
    P18["P18 cloud machines block counters"]
    P19["P19 static binary build"]
  end
  P02 --> P03
  P02 --> P06
  P08 --> P05
  P01 --> P06
  P09 --> P12
  P17 --> P18
  P15 --> P18
```

| ID | Problem | Status | Guide |
|----|---------|--------|-------|
| [P01](02-amd-pcm-iio.md#p01) | IOMMU PMU counts double on periodic reads | ✅ fixed | amd-pcm-iio |
| [P02](02-amd-pcm-iio.md#p02) | IOMMU counts have no direction | ✅ fixed | amd-pcm-iio |
| [P03](02-amd-pcm-iio.md#p03) | Sampling NVML for the direction split | ✅ fixed | amd-pcm-iio |
| [P04](02-amd-pcm-iio.md#p04) | Idle GPUs downtrain their PCIe link | ✅ fixed | amd-pcm-iio |
| [P05](01-amd-pcm-memory.md#p05) | Zen 3 Data Fabric books DMA reads as writes | ⚠️ open | amd-pcm-memory |
| [P06](02-amd-pcm-iio.md#p06) | Bytes per IOMMU request | ✅ fixed | amd-pcm-iio |
| [P07](02-amd-pcm-iio.md#p07) | Validating NIC bandwidth | ✅ fixed | amd-pcm-iio |
| [P08](01-amd-pcm-memory.md#p08) | Zen 3 DF read/write split from undocumented umask bits | ✅ fixed | amd-pcm-memory |
| [P09](01-amd-pcm-memory.md#p09) | Counter multiplexing and counter wrap | ✅ fixed | amd-pcm-memory |
| [P10](01-amd-pcm-memory.md#p10) | Mapping DF channel indices to DIMM slot labels | ✅ fixed | amd-pcm-memory |
| [P11](01-amd-pcm-memory.md#p11) | Zen generation detection: double-counted CPUID family | ✅ fixed | amd-pcm-memory |
| [P12](01-amd-pcm-memory.md#p12) | Accuracy validation skewed by a misaligned sampling window | ✅ fixed | amd-pcm-memory |
| [P13](01-amd-pcm-memory.md#p13) | Uneven per-channel traffic under sequential loads | ℹ️ not a bug | amd-pcm-memory |
| [P14](03-amd-pcm-sensor-server.md#p14) | `--daemon` lost the HTTP accept thread in fork() | ✅ fixed | sensor server |
| [P15](03-amd-pcm-sensor-server.md#p15) | `-0.0` in JSON and Prometheus output when no counter can be opened | ✅ fixed | sensor server |
| [P16](04-build-permissions-and-platforms.md#p16) | Panic "failed printing to stdout: Broken pipe" when piped into `head` | ✅ fixed | build & platform |
| [P17](04-build-permissions-and-platforms.md#p17) | Permissions: which privilege each feature needs, and why `setcap` sometimes does nothing | ✅ documented | build & platform |
| [P18](04-build-permissions-and-platforms.md#p18) | Rented cloud machines could not validate Zen 2/4/5: counters blocked, VMs unreachable | ⚠️ open | build & platform |
| [P19](04-build-permissions-and-platforms.md#p19) | Static binaries without rustup or musl: glibc static-pie, and what it costs | 🔧 workaround | build & platform |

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

- **Files**: `NN-kebab-case.md` for guides, `reports/YYYY-MM-DD-subject-{plan|report}.html` for
  dated reports, `assets/pNN-*.svg` for a problem's charts and `assets/readme-*` for the top-level
  README's images. `README.md` (this index) is the only exception.
- **Guide header**: `# NN · Title`, then one `**Type:** · **Status:** · **Area:** · **Affects:**`
  line, then `## TL;DR`; every guide ends with `## Related`.
- **Problem sections** keep a permanent ID: `<a id="pNN"></a>` + `### PNN · Title`, a `**Status:**`
  line, then `#### TL;DR`, `Symptom`, `Root cause`, `Fix`, `Evidence`, `How to check it yourself`,
  `Related`. Link to a problem as `NN-guide.md#pNN`; new problems take the next free ID.
- `scripts/tools/check_docs.py` checks all of this, plus every link and asset name, in CI.
- **h2d / CPU→device** means the device reads host memory (GPU upload, NIC transmit); **d2h /
  device→CPU** means the device writes host memory. Charts have a white background so they read in
  both GitHub themes; hover a bar for its value.
