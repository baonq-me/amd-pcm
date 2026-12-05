# 13 · Uneven per-channel traffic under sequential loads

**Type:** problem · **Status:** not a bug (explained) · **Area:** amd-pcm-memory output / validation · **Affects:** how per-channel numbers should be read on any host

## TL;DR
Under a sequential read or write load on the 5965WX, the four channels carried very different traffic: about 5 / 11 / 20 / 18 GB/s on UMC 0 / 3 / 5 / 6 in the Phase 0 run. Under copy they were close to balanced. It looked like a per-channel counting error, but the per-channel sum always matched the benchmark, and a rerun put the heavy traffic on different channels. The split follows where the benchmark's physical pages land in the channel interleave. The counters are correct.

## Symptom
Phase 0 notes for a sequential load: UMC 0 ≈ 5 GB/s, UMC 3 ≈ 11 GB/s, UMC 5 ≈ 20 GB/s, UMC 6 ≈ 18 GB/s. That is a 4× spread between the lightest and heaviest channel on four identical 32 GB DDR4-3200 DIMMs. With fine-grained channel interleaving, a single sequential stream would be expected to spread close to 25 % per channel.

A rerun on the same host (`membench r 6 4` and `membench w 6 4`, plateau samples only, see [12](12-accuracy-window-misalignment.md)) was just as uneven, but in a different order:

- read: 15.5 / 20.4 / 10.2 / 3.5 GB/s
- NT write: 18.0 / 10.4 / 6.5 / 4.1 GB/s

## Root cause
Two possible explanations were checked:

```mermaid
flowchart TD
    O["Uneven per-channel traffic"] --> A{"Does the per-channel<br/>sum match the benchmark?"}
    A -->|"no"| E["counting error:<br/>wrong event, umask or scaling"]
    A -->|"yes, within -3.0 % to +1.9 %"| B{"Is the pattern stable<br/>across runs?"}
    B -->|"yes, same channels"| H["fixed channel/label bug<br/>(possible, check mapping)"]
    B -->|"no, the heavy channel moves"| P["physical placement:<br/>which pages the run got<br/>and how they interleave"]
```

- **Counting error?** No. Every channel uses the same event and umask, and the system total (the sum over channels) matched the benchmark: +0.7 % / −2.2 % / −3.0 % in Phase 0 and +1.9 % / +1.0 % in the reruns. Undercounting one channel would show up as a low total.
- **Fixed mapping bug?** No. The heavy channel moved: UMC 5 was busiest in Phase 0, UMC 3 in the read rerun, UMC 0 in the write rerun.
- **Placement.** The benchmark gets whatever physical pages the kernel hands out when it faults in its buffers. Which channel serves an address depends on the memory controller's address interleave. With 4 of 8 channels populated and most memory in use as page cache (110 GB on this host during the rerun), a given run's buffers can sit unevenly across channels. A copy load touches two separate buffers (source and destination), which averages out the placement and gives a more even split.

## Fix
None needed in the tool. amd-pcm-memory reports what each channel really carried. The finding is recorded in [docs/22-zen3-hardware-findings.md](22-zen3-hardware-findings.md):

> Under sequential read or write loads, traffic is uneven across channels (≈5/11/20/18 GB/s). Under copy it is close to balanced. The per-channel sum always matches the benchmark, so this reflects real physical page/interleave placement rather than a counting error.

When validating, compare the **system** total with a benchmark, not individual channels. The per-channel view is useful for exactly this kind of finding: an imbalance that a system-wide number hides.

## Evidence
![Per-channel traffic: uneven, and different between runs](assets/13-per-channel-split.svg)

| run | UMC 0 (A) | UMC 3 (C) | UMC 5 (E) | UMC 6 (G) | channel sum | benchmark | sum vs benchmark |
|---|---:|---:|---:|---:|---:|---:|---:|
| Phase 0 sequential load (rounded, GB/s) | ≈ 5 | ≈ 11 | ≈ 20 | ≈ 18 | ≈ 54 | 57.4 (read) / 48.4 (write) | matched (per notes) |
| rerun, read, plateau mean | 15.5 | 20.4 | 10.2 | 3.5 | 49.6 | 48.65 | +1.9 % |
| rerun, NT write, plateau mean | 18.0 | 10.4 | 6.5 | 4.1 | 39.0 | 38.59 | +1.0 % |
| Phase 0 copy | close to balanced (values not recorded) | | | | 59.2 | 61.0 | −3.0 % |

Notes: the Phase 0 notes keep only rounded per-channel values and do not say which of the two sequential loads they came from. The reruns used 4 GiB buffers for 6 s on a host that was not idle (about 1 GB/s background). Channel letters come from the sorted-order heuristic in [10](10-dimm-slot-labels.md).

## How to check it yourself
```bash
cargo build --release --examples
sudo ./target/release/amd-pcm-memory 0.5 -i=20 -json > r.json &
sleep 1.5; ./target/release/examples/membench r 6 4; wait
python3 - <<'EOF'
import json
S = [json.loads(l) for l in open("r.json") if l.strip()]
peak = max(s["system_total_mbs"] for s in S)
P = [s for s in S if s["system_total_mbs"] >= 0.8 * peak]
for i, c in enumerate(P[0]["channels"]):
    print(f"UMC {c['channel']} ({c['label']}): {sum(p['channels'][i]['total_mbs'] for p in P)/len(P):.0f} MB/s")
print(f"sum: {sum(p['system_total_mbs'] for p in P)/len(P):.0f} MB/s")
EOF
```
Run it two or three times. The channel split changes from run to run, while the sum stays close to the `r: NNNNN MB/s` that membench prints.

## Related
- [docs/22-zen3-hardware-findings.md](22-zen3-hardware-findings.md) ("Observation", `8f3c673`)
- [`src/sampler.rs`](../src/sampler.rs) (per-channel and socket sums), [`examples/membench.rs`](../examples/membench.rs)
- [10 · DIMM slot labels](10-dimm-slot-labels.md), [12 · Accuracy window misalignment](12-accuracy-window-misalignment.md), [08 · Zen 3 DF read/write split](08-zen3-df-read-write-split.md)
