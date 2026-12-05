# 12 · Accuracy validation skewed by a misaligned sampling window

**Type:** problem · **Status:** fixed in the validation method (plateau detection); results recorded in `8f3c673` · **Area:** validation / amd-pcm-memory · **Affects:** any comparison of amd-pcm samples against a benchmark's self-reported average

## TL;DR
To validate amd-pcm-memory, its samples were compared with the bandwidth that `examples/membench` reports for itself. Averaging every tool sample in a fixed window mixed in the benchmark's start-up and teardown, when DRAM is nearly idle or busy with page faults. That pulled the tool's average far below the benchmark, even though the counters were right. The comparison now keeps only plateau samples (≥ 80 % of the run's peak). With that, amd-pcm is within +0.7 % (read), −2.2 % (write) and −3.0 % (copy).

## Symptom
The tool and the benchmark measure different time spans:

- `membench` starts its clock **after** it has allocated and touched its buffers (`vec![1u8; n]` for both source and destination), and stops it when the timed loop ends.
- The tool samples a fixed window that starts before the benchmark and ends after it.

A rerun on the dev host (`membench r 6 4`, tool at 0.5 s intervals, started 1.5 s earlier) shows the effect. The benchmark reported 48 650 MB/s. The mean of all 20 tool samples was 29 876 MB/s (−38.6 %), and the 11 plateau samples averaged 49 569 MB/s (+1.9 %). In that run, start-up took about 3.5 s: the 1.5 s lead plus page-faulting 8 GiB at 7–10 GB/s. With the larger default load in the Phase 0 runs, start-up and teardown added about 1 s to the window.

## Root cause
The two averages had different denominators. The counters were not at fault:

```mermaid
sequenceDiagram
    participant T as amd-pcm-memory (fixed window)
    participant B as membench
    participant D as DRAM
    T->>T: start sampling
    B->>D: allocate and fault in buffers (low, uneven traffic)
    Note over B: clock starts
    B->>D: timed loop at full bandwidth
    Note over B: clock stops, prints MB/s
    B->>D: free buffers, exit (idle)
    T->>T: stop sampling, average all samples
    Note over T,B: tool average includes start-up and teardown,<br/>benchmark average covers only the timed loop
```

## Fix
Before comparing, keep only the samples taken while the load was at full speed. A sample belongs to the plateau when its system total is at least 80 % of the highest sample in the run. The plateau mean is then compared with the benchmark's figure, using the matching direction (READ for a read load, WRITE for a write load, READ + WRITE for copy). The filter used on the rerun:

```python
T = [d["system_total_mbs"] for d in samples]       # amd-pcm-memory -json lines
peak = max(T)
plateau = [t for t in T if t >= 0.8 * peak]
error = sum(plateau) / len(plateau) / bench_mbs - 1
```

The tool itself did not change. A plain `amd-pcm-memory ... -- cmd` run still reports the average over the whole command, which is what a profiling user wants.

## Evidence
![One read run: fixed-window mean vs plateau mean](assets/12-window-vs-plateau.svg)

Rerun on the 5965WX, 0.5 s samples, system total in MB/s:

| t (s) | 0.5 | 1.0 | 1.5 | 2.0 | 2.5 | 3.0 | 3.5 | 4.0 | 4.5 | 5.0 | 5.5–10.0 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| total | 1 353 | 955 | 1 178 | 6 864 | 6 807 | 7 034 | 9 431 | 8 404 | 10 243 | **45 222** | **48 697 – 52 359** |

| method | samples | mean | vs benchmark 48 650 MB/s |
|---|---:|---:|---:|
| fixed window, all samples | 20 | 29 876 MB/s | −38.6 % |
| plateau (≥ 80 % of peak 52 359 = 41 887) | 11 | 49 569 MB/s | +1.9 % |

The same rerun with an NT-write load (`membench w 6 4`): benchmark 38 589 MB/s, fixed window 25 328 MB/s (−34.4 %), plateau 38 975 MB/s (+1.0 %). Both reruns were short and the host was not idle (about 1 GB/s background), so they illustrate the effect rather than replace the Phase 0 numbers below.

![Accuracy after plateau detection](assets/12-accuracy-after-plateau.svg)

Phase 0 validation with plateau detection (all channels, 1 s samples, 8 events multiplexed on 4 counters):

| load | benchmark (self-reported) | amd-pcm READ / WRITE | compared value | error |
|---|---:|---|---:|---:|
| read (AVX2 loads) | 57 449 MB/s | 57 865 / 568 | 57 865 (R) | +0.7 % |
| write (NT stores) | 48 439 MB/s | 626 / 47 364 | 47 364 (W) | −2.2 % |
| copy (load + NT store) | 61 025 MB/s | 29 453 / 29 715 | 59 168 (R + W) | −3.0 % |

## How to check it yourself
```bash
cargo build --release --examples
sudo ./target/release/amd-pcm-memory 0.5 -i=20 -json > r.json &
sleep 1.5; ./target/release/examples/membench r 6 4; wait
python3 - <<'EOF'
import json
T = [json.loads(l)["system_total_mbs"] for l in open("r.json") if l.strip()]
p = [t for t in T if t >= 0.8 * max(T)]
print(f"fixed window {sum(T)/len(T):.0f} MB/s, plateau {sum(p)/len(p):.0f} MB/s ({len(p)} samples)")
EOF
```
Compare both numbers with the `r: NNNNN MB/s` line that membench prints on stderr.

## Related
- [`examples/membench.rs`](../examples/membench.rs) (`0f6d954`), [`src/sampler.rs`](../src/sampler.rs) (`Sampler::overall`)
- [docs/22-zen3-hardware-findings.md](22-zen3-hardware-findings.md) (`8f3c673`), [`scripts/validation/iio_validate.py`](../scripts/validation/iio_validate.py) (the amd-pcm-iio harness, which uses the same idea: a warm-up skip and a steady window)
- [08 · Zen 3 DF read/write split](08-zen3-df-read-write-split.md), [09 · Counter multiplexing and wrap](09-counter-multiplexing-and-wrap.md), [13 · Uneven channel traffic](13-uneven-channel-traffic.md)
