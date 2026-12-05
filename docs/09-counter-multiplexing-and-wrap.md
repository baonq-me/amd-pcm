# 09 · Counter multiplexing and counter wrap

**Type:** problem · **Status:** fixed in `c1282d3` (sampler) and `4214513` (MSR backend) · **Area:** sampler / backend / amd-pcm-memory · **Affects:** Zen 2/3 `amd_df` and MSR backends whenever more events than counters are open

## TL;DR
The Zen 3 Data Fabric has only 4 counters, but a READ/WRITE split on 4 channels needs 8 events. The kernel time-multiplexes them, so each counter runs about half the time and raw deltas come out at about half the real traffic. The sampler now scales every delta by `time_enabled / time_running`, reports the fraction as `coverage`, and offers `-total` (4 events, no multiplexing). Counter wrap is handled with `wrapping_sub` on the 64-bit perf value, and the MSR backend masks the 48-bit hardware counters itself.

## Symptom
With the default split on the Threadripper PRO 5965WX (4 populated channels), every DF counter runs for about 50 % of each interval. `-json` reports the per-channel coverage:

```
$ sudo ./target/release/amd-pcm-memory 1 -i=2 -json      # per channel (umc, coverage)
[(0, 0.498), (3, 0.5), (5, 0.501), (6, 0.499)]
[(0, 0.5), (3, 0.498), (5, 0.499), (6, 0.501)]
$ sudo ./target/release/amd-pcm-memory 1 -i=2 -total -json
[(0, 1.0), (3, 1.0), (5, 1.0), (6, 1.0)]
[(0, 1.0), (3, 1.0), (5, 1.0), (6, 1.0)]
```

Without scaling, a 57 GB/s read load would show up as roughly 29 GB/s.

A second risk: the DF hardware counters are 48 bits wide. A naive `cur - prev` would panic in a debug build, or produce a huge value in release, if a counter ever wrapped between two samples.

## Root cause
`perf_event_open` lets you open more events than the PMU has counters. The kernel rotates the events onto the hardware and keeps `time_enabled` (how long the event was enabled) and `time_running` (how long it was really on a counter). The raw `value` only covers the running time.

```mermaid
sequenceDiagram
    participant K as Kernel amd_df PMU (4 counters)
    participant G1 as Events R0 W0 R3 W3
    participant G2 as Events R5 W5 R6 W6
    participant S as Sampler
    K->>G1: on hardware (slice 1)
    K->>G2: on hardware (slice 2)
    K->>G1: on hardware (slice 3)
    K->>G2: on hardware (slice 4)
    S->>K: read() = value, time_enabled, time_running
    Note over S: running is about half of enabled,<br/>so value is about half the real count
    S->>S: bytes = dvalue x (denabled / drunning) x 64
```

The raw MSR backend has no kernel to do this, so it has to rotate the events itself.

## Fix
`src/sampler.rs` scales each delta, handles a counter that never ran, and tolerates a wrapped 64-bit value:

```rust
/// Bytes counted between two readings, scaled for multiplexing; also returns coverage.
pub fn delta_bytes(prev: &Reading, cur: &Reading, bytes_per_count: f64) -> (f64, f64) {
    let dv = cur.value.wrapping_sub(prev.value) as f64;
    let de = cur.enabled.saturating_sub(prev.enabled) as f64;
    let dr = cur.running.saturating_sub(prev.running) as f64;
    if dr <= 0.0 || de <= 0.0 {
        return (0.0, 0.0);
    }
    (dv * (de / dr) * bytes_per_count, (dr / de).min(1.0))
}
```

- **Coverage** is shown in the console header when it drops below 100 % (`src/render/console.rs`: `(counters multiplexed: 50% sampling, values scaled)`) and is exported per channel in JSON.
- **`-total`** (`src/cli.rs`: "count combined R+W only (fewer counters, no multiplexing)") opens one `0x38` counter per channel, so 4 channels fit on 4 counters and coverage is 100 %.
- **Wrap, perf path:** the kernel's `amd_uncore` driver extends the 48-bit hardware counter into a 64-bit running count. `wrapping_sub` keeps the delta correct even when that 64-bit value wraps (covered by `counter_wraparound` in `tests/sampler.rs`).
- **Wrap, MSR path:** `src/backend/msr.rs` (`DF_PERF_CTL[i] = 0xC0010240 + 2i`, `DF_PERF_CTR[i] = 0xC0010241 + 2i`, 4 counters) programs groups of up to 4 events for 4 ms slices. It zeroes each counter before a slice, masks the read with `CTR_MASK = (1 << 48) - 1`, and accumulates into a 64-bit value with `wrapping_add`. It also keeps `enabled` / `running` nanoseconds itself, so the same `delta_bytes` scaling applies:

```rust
let dt = t0.elapsed().as_nanos() as u64;
if let Ok(mut acc) = s.acc.lock() {
    for r in acc.iter_mut() {
        r.enabled += dt;
    }
    for (k, &e) in grp.iter().enumerate() {
        acc[e].value = acc[e].value.wrapping_add(vals[k]);
        acc[e].running += dt;
    }
}
```

At the DDR4-3200 channel peak of 25 600 MB/s (400 M counts/s), a 48-bit counter needs 2^48 / 4·10^8 ≈ 703 700 s (about 8.1 days) to wrap, so a 4 ms slice can never wrap.

Cost: about 0.01 s of CPU over 20 s at a 1 s interval (≈ 0.05 %), with 2.9 MB RSS.

## Evidence
![Coverage per channel: about 50 % with the split, 100 % with -total](assets/09-multiplex-coverage.svg)

| channel | coverage, default split (8 events) | coverage, `-total` (4 events) |
|---|---:|---:|
| UMC 0 | 49.9 % | 100 % |
| UMC 3 | 49.9 % | 100 % |
| UMC 5 | 50.0 % | 100 % |
| UMC 6 | 50.0 % | 100 % |

Means of two 1 s samples on the 5965WX. With scaling in place, the multiplexed split mode matched the benchmarks within +0.7 % / −2.2 % / −3.0 % (read / write / copy, see [12](12-accuracy-window-misalignment.md)).

Unit tests that pin the math (`tests/sampler.rs`):

| test | input | expected |
|---|---|---|
| `multiplex_scaling_and_coverage` | 100 counts, enabled +2000, running +1000 | 100 × 2 × 64 B, coverage 0.5 |
| same | counter never ran (running +0) | (0, 0), not NaN |
| `counter_wraparound` | `u64::MAX - 9` → `10` | 20 counts |

## How to check it yourself
```bash
cargo test --test sampler
# coverage per channel, split vs total
sudo ./target/release/amd-pcm-memory 1 -i=2 -json | \
  python3 -c 'import sys,json;[print([(c["channel"],round(c["coverage"],3)) for c in json.loads(l)["channels"]]) for l in sys.stdin if l.strip()]'
sudo ./target/release/amd-pcm-memory 1 -i=2 -total -json | \
  python3 -c 'import sys,json;[print([(c["channel"],round(c["coverage"],3)) for c in json.loads(l)["channels"]]) for l in sys.stdin if l.strip()]'
# the console header shows "(counters multiplexed: 50% sampling, values scaled)" in split mode
sudo ./target/release/amd-pcm-memory 1 -i=1
# MSR backend (userspace rotation), needs root and the msr module
sudo modprobe msr && sudo ./target/release/amd-pcm-memory 1 -i=2 -backend=msr
```

## Related
- [`src/sampler.rs`](../src/sampler.rs), [`src/backend/msr.rs`](../src/backend/msr.rs), [`src/backend/df.rs`](../src/backend/df.rs), [`src/render/console.rs`](../src/render/console.rs), [`tests/sampler.rs`](../tests/sampler.rs)
- Commits: `c1282d3` (sampler with multiplex scaling and wrap handling), `4214513` (backends), `c5ef6fd` (`-total` option)
- [docs/22-zen3-hardware-findings.md](22-zen3-hardware-findings.md)
- [08 · Zen 3 DF read/write split](08-zen3-df-read-write-split.md), [12 · Accuracy window misalignment](12-accuracy-window-misalignment.md)
