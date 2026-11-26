# Changelog

## 0.1.0 — 2026-11-26
* `amd-pcm-memory`: per-channel DRAM read/write bandwidth in the pcm-memory layout; CSV/JSON/bar
  output, Prometheus `-serve`, `-- cmd` profiling. Backends: `amd_df` (Zen 2/3), `amd_umc` (Zen 4/5),
  raw MSR fallback.
* `amd-pcm-sensor-server`: HTTP(S) server on port 9738 with `/metrics`, `/persecond[/N]`,
  `/inventory`, `/dashboard` and a live HTML dashboard. Metrics: DRAM per channel, RAPL package and
  core power, per-CPU IPC and effective GHz, per-CCX L3 hit ratio.
* Validated on a Threadripper PRO 5965WX (Zen 3). Memory bandwidth is within 3.5 % of a STREAM-like
  benchmark, and power, instructions and cycles are within 2 % of `perf stat`.
