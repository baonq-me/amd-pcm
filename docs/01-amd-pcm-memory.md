# 01 · amd-pcm-memory: DRAM bandwidth per channel

**Type:** guide · **Status:** current, validated on Zen 3 · **Area:** amd-pcm-memory / backend / topology · **Affects:** `amd-pcm-memory`, the sensor server's DRAM metrics

## TL;DR

`amd-pcm-memory` reports DRAM read and write bandwidth per memory channel, per socket and system-wide,
in the pcm-memory layout. On Zen 2/3 it reads the Data Fabric through the `amd_df` PMU (or raw MSRs),
on Zen 4/5 the `amd_umc_*` PMUs. This document holds the Zen 3 hardware findings the backend is built
on and every problem met while building it.

## Contents

- [Zen 3 hardware findings](#zen3-hardware-findings)
- Problems and fixes
- [P08 · Zen 3 DF read/write split from undocumented umask bits](#p08)
- [P09 · Counter multiplexing and counter wrap](#p09)
- [P10 · Mapping DF channel indices to DIMM slot labels](#p10)
- [P11 · Zen generation detection: double-counted CPUID family](#p11)
- [P12 · Accuracy validation skewed by a misaligned sampling window](#p12)
- [P13 · Uneven per-channel traffic under sequential loads](#p13)
- [P05 · Zen 3 Data Fabric books DMA reads as writes](#p05)

<a id="zen3-hardware-findings"></a>
## Zen 3 hardware findings

**Status:** recorded 2026-11-26 (`8f3c673`) · **Area:** backend / topology / amd-pcm-memory · **Affects:** the Zen 3 `amd_df` backend: channel map, read/write umasks, accuracy

Measurements on an AMD Ryzen Threadripper PRO 5965WX (Zen 3, family 19h model 08h) that the memory
backend is built on: DF channel index equals UMC index (populated 0, 3, 5, 6 = slots A, C, E, G),
DF umask `0x20` counts reads and `0x18` writes, and amd-pcm-memory is within +0.7 % / −2.2 % / −3.0 %
of read / write / copy benchmarks at about 0.05 % CPU.

### Test setup

Kernel 7.0, `amd_uncore` loaded, `amd_df` PMU type 19, cpumask `0`, 4 DF counters.

### Channel map

* EDAC (`/sys/devices/system/edac/mc/mc0/rank*/dimm_location`) reports populated UMCs **0, 3, 5, 6**.
* `amd_df` `dram_channel_data_controller_N` events produce traffic only for N = 0, 3, 5, 6, so **DF index = UMC index**.
* DMI bank locators for the populated slots are CHANNEL **A, C, E, G**. amd-pcm pairs them up in sorted order
  (0→A, 3→C, 5→E, 6→G). This is a heuristic; use `-map=` to override it.

### Read/write split (event 0x07 + N<<6)

| umask | read-only load | NT-write load | copy load |
|------:|---------------:|--------------:|----------:|
| 0x38  | 16 758 MB/s    | 16 125 MB/s   | 17 039 MB/s |
| 0x20  | 16 628         | 118           | 10 306 |
| 0x08  | 102            | 15 979        | 6 694 |
| 0x10  | 29             | 29            | 39 |
| 0x01/02/04/40 | 0      | ≤2            | ≤8 |

So reads = `0x20` and writes = `0x08|0x10` = `0x18`, and the two add up to `0x38`.

### Accuracy (all channels, 1 s samples, 8 events multiplexed on 4 counters)

| load | benchmark (self-reported) | amd-pcm | error |
|------|---------------------------|---------|-------|
| read (AVX2 loads)  | 57 449 MB/s | R 57 865 / W 568 | +0.7 % |
| write (NT stores)  | 48 439 MB/s | R 626 / W 47 364 | −2.2 % |
| copy (load + NT)   | 61 025 MB/s | R 29 453 / W 29 715 | −3.0 % |

Overhead: about 0.01 s of CPU over 20 s at a 1 s interval (≈0.05 %), with 2.9 MB RSS.

### Observation

Under sequential read or write loads, traffic is uneven across channels (≈5/11/20/18 GB/s). Under copy it
is close to balanced. The per-channel sum always matches the benchmark, so this reflects real physical
page/interleave placement rather than a counting error.

## Problems and fixes

<a id="p08"></a>
### P08 · Zen 3 DF read/write split from undocumented umask bits

**Status:** fixed in `4214513` (umask constants in `79efdbe`) · **Area:** backend / amd-pcm-memory · **Affects:** Zen 3 (`amd_df` and MSR backends); Zen 2 stays total-only

#### TL;DR

On Zen 2/3 the Linux `amd_df` PMU only exposes one combined event per memory channel, so a pcm-memory style READ / WRITE split is not available out of the box. A umask sweep under read-only, write-only and copy loads on a Zen 3 Threadripper PRO 5965WX showed that umask `0x20` counts reads, `0x08 | 0x10 = 0x18` counts writes, and the two add up to the combined `0x38`. amd-pcm-memory now opens two counters per channel on Zen 3 and reports reads and writes separately. Each count is 64 bytes.

#### Symptom

The kernel's perf aliases for Zen 2/3 (`dram_channel_data_controller_N`) use event `0x07 | (N << 6)` with umask `0x38` and count all DRAM requests on channel N. On the first version of the tool every channel showed only a total. Intel `pcm-memory` shows READ and WRITE columns per channel, so the main output column could not be filled in.

The `amd_df` sysfs format on this host is:

```
$ cat /sys/bus/event_source/devices/amd_df/format/{event,umask}
config:0-7,32-35,59-60
config:8-15
```

The umask is a full 8-bit field, but no document says which bits mean what.

#### Root cause

The DF event counts 64-byte requests that reach the channel's data controller, and its umask selects the request type. AMD does not publish what the individual bits mean for this event, and the upstream perf JSON only uses `0x38`. With no known read/write bits, the backend could only count the total.

```mermaid
flowchart LR
    L["membench load<br/>r / w / c"] --> DF["Data Fabric<br/>channel N"]
    DF --> E["event 0x07 | N<<6"]
    E --> U38["umask 0x38<br/>(perf alias)"]
    E --> U20["umask 0x20<br/>?"]
    E --> U08["umask 0x08<br/>?"]
    E --> U10["umask 0x10<br/>?"]
    E --> Uo["umask 0x01/02/04/40<br/>?"]
    U38 --> T["only a total<br/>before the sweep"]
```

#### Fix

`examples/spike_df.rs` programs one channel with eight single-bit umasks (two groups of four, so there is no multiplexing) while `examples/membench.rs` runs a read-only, a non-temporal write-only or a copy load. The result became fixed constants, and the split is enabled only for the generation it was validated on.

`src/events.rs`:

```rust
pub const DF_UMASK_TOTAL: u64 = 0x38;
pub const DF_UMASK_READ: u64 = 0x20;
pub const DF_UMASK_WRITE: u64 = 0x18;
pub const BYTES_PER_COUNT: f64 = 64.0;

pub fn df_channel_event(ch: usize) -> u64 {
    0x07 | ((ch as u64) << 6)
}

/// Whether the DF read/write umask split has been validated for this generation.
pub fn df_rw_split_supported(gen: ZenGen) -> bool {
    matches!(gen, ZenGen::Zen3)
}
```

`src/backend/df.rs` then opens a read counter and a write counter per channel when the split is allowed:

```rust
let split = !opts.total_only && df_rw_split_supported(topo.cpu.gen);
...
let r = PerfCounter::open(pmu.type_id,
    pmu.config(&[("event", ev), ("umask", DF_UMASK_READ)])?, cpu)?;
let w = PerfCounter::open(pmu.type_id,
    pmu.config(&[("event", ev), ("umask", DF_UMASK_WRITE)])?, cpu)?;
```

Behaviour per generation:

| Generation | Backend | Split |
|---|---|---|
| Zen 2 (family 0x17) | `amd_df` / MSR, umask `0x38` | total only (bits not validated) |
| Zen 3 (family 0x19) | `amd_df` / MSR, umask `0x20` and `0x18` | yes |
| Zen 4 / Zen 5 | `amd_umc_*`, event `0x0a`, `rdwrmask` 1 = read, 2 = write | yes (documented by the PMU) |

The MSR backend (`src/backend/msr.rs`) uses the same constants through `df_ctl_value()`.

**Caveat:** on Zen 3 the DF books device DMA reads of host memory under the write umask. The total is still correct, but GPU/NIC reads show up as writes. See [05 · Zen 3 DF books DMA reads as writes](#p05).

#### Evidence

![DF umask sweep: 0x20 tracks reads, 0x18 tracks writes](assets/p08-df-umask-sweep.svg)

Umask sweep on one channel, 1 s per umask (from [docs/22-zen3-hardware-findings.md](#zen3-hardware-findings)), MB/s:

| umask | read-only load | NT-write load | copy load |
|------:|---------------:|--------------:|----------:|
| 0x38 (total) | 16 758 | 16 125 | 17 039 |
| 0x20 | **16 628** | 118 | 10 306 |
| 0x08 | 102 | **15 979** | 6 694 |
| 0x10 | 29 | 29 | 39 |
| 0x01 / 0x02 / 0x04 / 0x40 | 0 | ≤ 2 | ≤ 8 |
| 0x20 + 0x18 | 16 759 | 16 126 | 17 039 |

`0x20 + 0x08 + 0x10` matches `0x38` within 1 MB/s for all three loads, so no request type is lost or counted twice. `0x10` is a small residual that only appears together with writes, so it is folded into the write mask (it looks like partial writes, but that is not proven).

End-to-end accuracy of the split across all four channels (see [12](#p12)):

| load | benchmark | amd-pcm READ | amd-pcm WRITE | error |
|---|---:|---:|---:|---:|
| read (AVX2 loads) | 57 449 MB/s | 57 865 | 568 | +0.7 % |
| write (NT stores) | 48 439 MB/s | 626 | 47 364 | −2.2 % |
| copy (load + NT store) | 61 025 MB/s | 29 453 | 29 715 | −3.0 % |

#### How to check it yourself

```bash
cargo build --release --examples
# terminal 1: a load (r = read, w = NT write, c = copy), 20 s, 8 GiB
./target/release/examples/membench r 20 8
# terminal 2: sweep the umask bits on channel 5 (any populated channel works)
sudo ./target/release/examples/spike_df 5 1
# full tool: READ and WRITE columns on Zen 3, combined with -total
sudo ./target/release/amd-pcm-memory 1 -i=5
sudo ./target/release/amd-pcm-memory 1 -i=5 -total
```
Under `membench r` the `umask=0x20` line should carry almost all of the `0x38` traffic; under `membench w` the `0x08` line should.

#### Related

- [`src/events.rs`](../src/events.rs), [`src/backend/df.rs`](../src/backend/df.rs), [`src/backend/msr.rs`](../src/backend/msr.rs), [`src/backend/umc.rs`](../src/backend/umc.rs)
- [`examples/spike_df.rs`](../examples/spike_df.rs), [`examples/membench.rs`](../examples/membench.rs) (added in `0f6d954`)
- [docs/22-zen3-hardware-findings.md](#zen3-hardware-findings) (`8f3c673`)
- Commits: `79efdbe` (event constants), `4214513` (backends)
- [05 · Zen 3 DF books DMA reads as writes](#p05), [09 · Counter multiplexing and wrap](#p09), [12 · Accuracy window misalignment](#p12)

<a id="p09"></a>
### P09 · Counter multiplexing and counter wrap

**Status:** fixed in `c1282d3` (sampler) and `4214513` (MSR backend) · **Area:** sampler / backend / amd-pcm-memory · **Affects:** Zen 2/3 `amd_df` and MSR backends whenever more events than counters are open

#### TL;DR

The Zen 3 Data Fabric has only 4 counters, but a READ/WRITE split on 4 channels needs 8 events. The kernel time-multiplexes them, so each counter runs about half the time and raw deltas come out at about half the real traffic. The sampler now scales every delta by `time_enabled / time_running`, reports the fraction as `coverage`, and offers `-total` (4 events, no multiplexing). Counter wrap is handled with `wrapping_sub` on the 64-bit perf value, and the MSR backend masks the 48-bit hardware counters itself.

#### Symptom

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

#### Root cause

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

#### Fix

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

#### Evidence

![Coverage per channel: about 50 % with the split, 100 % with -total](assets/p09-multiplex-coverage.svg)

| channel | coverage, default split (8 events) | coverage, `-total` (4 events) |
|---|---:|---:|
| UMC 0 | 49.9 % | 100 % |
| UMC 3 | 49.9 % | 100 % |
| UMC 5 | 50.0 % | 100 % |
| UMC 6 | 50.0 % | 100 % |

Means of two 1 s samples on the 5965WX. With scaling in place, the multiplexed split mode matched the benchmarks within +0.7 % / −2.2 % / −3.0 % (read / write / copy, see [12](#p12)).

Unit tests that pin the math (`tests/sampler.rs`):

| test | input | expected |
|---|---|---|
| `multiplex_scaling_and_coverage` | 100 counts, enabled +2000, running +1000 | 100 × 2 × 64 B, coverage 0.5 |
| same | counter never ran (running +0) | (0, 0), not NaN |
| `counter_wraparound` | `u64::MAX - 9` → `10` | 20 counts |

#### How to check it yourself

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

#### Related

- [`src/sampler.rs`](../src/sampler.rs), [`src/backend/msr.rs`](../src/backend/msr.rs), [`src/backend/df.rs`](../src/backend/df.rs), [`src/render/console.rs`](../src/render/console.rs), [`tests/sampler.rs`](../tests/sampler.rs)
- Commits: `c1282d3` (sampler with multiplex scaling and wrap handling), `4214513` (backends), `c5ef6fd` (`-total` option)
- [docs/22-zen3-hardware-findings.md](#zen3-hardware-findings)
- [08 · Zen 3 DF read/write split](#p08), [12 · Accuracy window misalignment](#p12)

<a id="p10"></a>
### P10 · Mapping DF channel indices to DIMM slot labels

**Status:** fixed in `79efdbe` (topology, SMBIOS parser and test) and `4214513` (label lookup) · **Area:** topology / dmi / amd-pcm-memory · **Affects:** every backend; labels need root or `CAP_DAC_READ_SEARCH`

#### TL;DR

pcm-memory labels channels the way the board does. On AMD, three sources each use a different name for the same channel: the DF event index, the EDAC UMC number and the SMBIOS bank locator ("P0 CHANNEL A"). On the 5965WX, EDAC reports UMCs 0, 3, 5, 6, the DF counts traffic only on indices 0, 3, 5, 6 (so DF index = UMC index), and SMBIOS lists populated slots A, C, E, G. amd-pcm-memory pairs them in sorted order (0→A, 3→C, 5→E, 6→G). This is a heuristic, and `-map=0:A,3:C` overrides it. Writing the parser test also exposed a test bug in how 32 GB DIMM sizes are encoded.

#### Symptom

Without labels the output reads "Channel 0, 3, 5, 6". Nothing tells the user that these are the A/C/E/G slots printed on the motherboard. A DIMM that runs hot, or sits on a channel with uneven traffic ([13](#p13)), cannot be found that way. The raw sources on the dev host:

```
/sys/devices/system/edac/mc/mc0/rank0:  csrow 0 channel 0  size=16384
/sys/devices/system/edac/mc/mc0/rank3:  csrow 0 channel 3  size=16384
/sys/devices/system/edac/mc/mc0/rank5:  csrow 0 channel 5  size=16384
/sys/devices/system/edac/mc/mc0/rank6:  csrow 0 channel 6  size=16384
   (+ csrow 1 on the same four channels)

$ sudo dmidecode -t 17 | grep -E 'Size|Bank Locator'
  Size: 32 GB              Bank Locator: P0 CHANNEL A
  Size: No Module Installed  Bank Locator: P0 CHANNEL B
  Size: 32 GB              Bank Locator: P0 CHANNEL C
  ...                      (D, F, H empty; E, G 32 GB)
```

`/sys/firmware/dmi/entries/17-*/raw` is mode `0400 root`, so a non-root run sees `Labels : {}`.

Separately, the first version of the `parses_populated_dimm` test built a 32 GB DIMM as size word `0x8000`. Under SMBIOS, bit 15 of that word means "the value is in KB". The parser correctly read it as 0 MB, and the test failed.

#### Root cause

No single interface gives "DF counter N = board slot X":

```mermaid
flowchart LR
    DF["amd_df event<br/>0x07 | N<<6<br/>N = 0..7"] -->|"traffic only on<br/>0,3,5,6"| U["UMC index"]
    E["EDAC dimm_location<br/>'csrow c channel Y'"] -->|"Y = 0,3,5,6"| U
    S["SMBIOS type 17<br/>bank locator"] -->|"populated:<br/>A, C, E, G"| L["slot letter"]
    U -.->|"no firmware link;<br/>pair sorted lists"| L
    M["-map=0:A,3:C"] -->|"overrides"| L
```

- The DF and EDAC indices agree: the DF event for an unpopulated index counts zero (see Evidence).
- SMBIOS knows slot letters and sizes but not UMC numbers. The firmware does not publish the UMC-to-letter link. On this board, populated UMCs 0/3/5/6 are not the first four letters, so the letter cannot be computed as `'A' + umc`.
- SMBIOS size word at offset 0x0C: `0x7FFF` means "see the 32-bit extended size at 0x1C", and bit 15 set means KB granularity. 32 768 MB = `0x8000` cannot be stored directly, so firmware writes `0x7FFF` plus the extended field. The real raw entry on this host has `ff 7f` at 0x0C and `00 80 00 00` (32 768) at 0x1C.

#### Fix

`src/topology.rs` zips the sorted populated UMCs with the sorted letters of populated slots on the same socket, but only when the counts agree:

```rust
pub fn channel_labels(&self) -> BTreeMap<(usize, usize), String> {
    let mut out = BTreeMap::new();
    for (sock, umcs) in &self.edac_channels {
        let mut letters: Vec<char> = self
            .dimms
            .iter()
            .filter(|d| d.populated() && d.socket() == *sock)
            .filter_map(|d| d.channel_letter())
            .collect();
        letters.sort();
        letters.dedup();
        if letters.len() == umcs.len() {
            for (u, l) in umcs.iter().zip(letters) {
                out.insert((*sock, *u), l.to_string());
            }
        }
    }
    out
}
```

`src/backend/mod.rs` gives the user map priority (`label_for`: "user map > DMI/EDAC heuristic > none"). `src/dmi.rs` decodes the size word:

```rust
let size_mb = match size_raw {
    0 | 0xFFFF => 0,
    0x7FFF if fmt.len() >= 0x20 => {
        u32::from_le_bytes([fmt[0x1C], fmt[0x1D], fmt[0x1E], fmt[0x1F]]) as u64 & 0x7FFF_FFFF
    }
    v if v & 0x8000 != 0 => ((v & 0x7FFF) as u64) / 1024, // KB granularity
    v => v as u64,
};
```

The test now encodes a 32 GB DIMM the way firmware does (`build(0x7FFF, ...)` writes `32768u32` into 0x1C..0x20).

If EDAC is unavailable, the DF backend finds active channels with a 200 ms traffic probe (`probe_active`) and reports that in the backend name. In that case it does not invent labels.

#### Evidence

![Traffic per DF channel index: only 0, 3, 5, 6 count](assets/p10-df-channel-traffic.svg)

`amd-pcm-memory 1 -i=3 -all -total -json` on the dev host (background load from other processes), total MB/s:

| DF index | sample 1 | sample 2 | sample 3 | mean | EDAC UMC | SMBIOS slot (heuristic) |
|---:|---:|---:|---:|---:|---|---|
| 0 | 7 069 | 4 792 | 2 300 | 4 720 | populated | A, 32 GB |
| 1 | 0 | 0 | 0 | 0 | — | (B empty) |
| 2 | 0 | 0 | 0 | 0 | — | — |
| 3 | 2 392 | 1 590 | 7 710 | 3 897 | populated | C, 32 GB |
| 4 | 0 | 0 | 0 | 0 | — | — |
| 5 | 2 785 | 930 | 1 725 | 1 813 | populated | E, 32 GB |
| 6 | 3 205 | 1 670 | 1 217 | 2 031 | populated | G, 32 GB |
| 7 | 0 | 0 | 0 | 0 | — | — |

Resulting `-topo` line as root: `Labels : {(0, 0): "A", (0, 3): "C", (0, 5): "E", (0, 6): "G"}`. As a normal user: `Labels : {}`.

What is proven and what is assumed:

| claim | basis |
|---|---|
| DF index = UMC index | proven: zero traffic on every index EDAC calls empty |
| UMC set = {0, 3, 5, 6}, slot set = {A, C, E, G} | proven: EDAC and SMBIOS |
| 0→A, 3→C, 5→E, 6→G | **heuristic**: order-preserving pairing, not confirmed by pulling DIMMs |

#### How to check it yourself

```bash
# EDAC view (no root)
for f in /sys/devices/system/edac/mc/mc*/rank*; do echo "$f: $(cat $f/dimm_location) size=$(cat $f/size)"; done
# SMBIOS view (root)
sudo dmidecode -t 17 | grep -E 'Size:|Bank Locator'
sudo xxd -s 0x0c -l 2 /sys/firmware/dmi/entries/17-0/raw   # ff7f => extended size
sudo xxd -s 0x1c -l 4 /sys/firmware/dmi/entries/17-0/raw   # 00800000 => 32768 MB
# which DF indices carry traffic
sudo ./target/release/amd-pcm-memory 1 -i=3 -all -total
# resulting labels, and an override
sudo ./target/release/amd-pcm-memory -topo
sudo ./target/release/amd-pcm-memory 1 -i=1 -map=0:A,3:C,5:E,6:G
cargo test --lib dmi
```

#### Related

- [`src/topology.rs`](../src/topology.rs) (`channel_labels`, `read_edac`), [`src/dmi.rs`](../src/dmi.rs) (`parse_type17`, tests), [`src/backend/mod.rs`](../src/backend/mod.rs) (`label_for`), [`src/backend/df.rs`](../src/backend/df.rs) (`probe_active`), [`src/cli.rs`](../src/cli.rs) (`-map=`)
- Commits: `79efdbe` (topology, EDAC, SMBIOS), `4214513` (label lookup in backends), `c5ef6fd` (`-map` option)
- [docs/22-zen3-hardware-findings.md](#zen3-hardware-findings) ("Channel map")
- [11 · Zen generation detection](#p11), [13 · Uneven channel traffic](#p13)

<a id="p11"></a>
### P11 · Zen generation detection: double-counted CPUID family

**Status:** fixed in `79efdbe` · **Area:** topology / backend selection · **Affects:** every tool. A wrong generation picks the wrong backend and event encoding.

#### TL;DR

amd-pcm chooses its counter backend and event encoding from the Zen generation, which it derives from the CPUID family and model. The first decoder added the extended family on top of `raw_cpuid`'s `family_id()`, which already includes it. Every Zen part then decoded as family 0x23 or 0x25 and matched no generation. The detector now uses `family_id()` / `model_id()` directly and maps them with an explicit table. It was verified on three real CPUs: 5965WX → Zen 3, Ryzen 5 7600 → Zen 4, Ryzen 9 9950X → Zen 5.

#### Symptom

The generation came out as `unknown` on a Zen 3 host, although `/proc/cpuinfo` says `cpu family : 25` (0x19). With an unknown generation, `df_rw_split_supported()` is false, so the READ/WRITE split ([08](#p08)) was silently turned off. A Zen 4/5 host would also not have been routed to the `amd_umc` backend.

After the fix, on the dev host:

```
$ ./target/release/amd-pcm-memory -topo
CPU      : AMD Ryzen Threadripper PRO 5965WX 24-Cores (AuthenticAMD)
Family   : 0x19  Model: 0x8  Stepping: 2  => Zen 3
```

#### Root cause

CPUID leaf 1 holds a 4-bit base family and an 8-bit extended family. On AMD, when the base family is 0xF, the real family is `base + extended`. `raw_cpuid` 11.6 already does this inside `FeatureInfo::family_id()`:

```rust
// raw-cpuid-11.6.0/src/lib.rs
let just_use_base = (self.vendor == Vendor::Amd && base_family_id < 0xf) || ...;
if just_use_base { base_family_id } else { base_family_id + extended_family_id }
```

The original decoder treated `family_id()` as the base family and added `extended_family_id()` again:

```mermaid
flowchart LR
    C["CPUID leaf 1<br/>base 0xF, ext 0xA"] --> F["family_id()<br/>= 0xF + 0xA = 0x19"]
    F --> B["old code: + extended_family_id()<br/>0x19 + 0xA = 0x23"]
    B --> X["no match arm<br/>ZenGen::Unknown"]
    F --> G["fixed: use family_id() as is<br/>0x19"]
    G --> T["from_family_model(0x19, model)"]
    T --> Z3["Zen 3"]
    T --> Z4["Zen 4"]
```

| CPU | base | ext | correct family | double-counted |
|---|---:|---:|---:|---:|
| Zen 2 (EPYC 7452) | 0xF | 0x8 | 0x17 | 0x1F |
| Zen 3 / Zen 4 | 0xF | 0xA | 0x19 | 0x23 |
| Zen 5 | 0xF | 0xB | 0x1A | 0x25 |

#### Fix

`src/topology.rs` uses the crate's composed values directly:

```rust
let (family, model, stepping) = id
    .get_feature_info()
    .map(|f| {
        (
            f.family_id() as u32,
            f.model_id() as u32,
            f.stepping_id() as u32,
        )
    })
    .unwrap_or((0, 0, 0));
let gen = ZenGen::from_family_model(family, model);
```

and maps family/model with an explicit table:

```rust
pub fn from_family_model(family: u32, model: u32) -> Self {
    match family {
        0x17 => match model {
            0x00..=0x2F => ZenGen::Zen1,
            _ => ZenGen::Zen2,
        },
        0x19 => match model {
            0x10..=0x1F | 0x60..=0x7F | 0xA0..=0xAF => ZenGen::Zen4,
            _ => ZenGen::Zen3,
        },
        0x1A => ZenGen::Zen5,
        _ => ZenGen::Unknown,
    }
}
```

| family | models | generation | DRAM backend (`backend::create`, auto) | R/W split |
|---|---|---|---|---|
| 0x17 | 0x00–0x2F | Zen 1 | `amd_df` | total only |
| 0x17 | 0x30–0xFF | Zen 2 | `amd_df` (or `-backend=msr`) | total only |
| 0x19 | everything not listed for Zen 4 (e.g. 0x00–0x0F, 0x20–0x5F) | Zen 3 | `amd_df` (or `-backend=msr`) | yes (umask 0x20 / 0x18) |
| 0x19 | 0x10–0x1F, 0x60–0x7F, 0xA0–0xAF | Zen 4 | `amd_umc_*`, error with a `modprobe amd_uncore` hint if missing | yes (`rdwrmask`) |
| 0x1A | any | Zen 5 | `amd_umc_*`, same | yes (`rdwrmask`) |

The unit test `topology::tests::gens` pins the 5965WX (0x19/0x08 → Zen 3), Genoa (0x19/0x11 → Zen 4), Raphael (0x19/0x61 → Zen 4), Rome (0x17/0x31 → Zen 2) and 0x1A/0x02 → Zen 5.

#### Evidence

![Old vs fixed family decode on three CPUs](assets/p11-family-decode.svg)

| CPU | where | family / model detected | generation | old decode |
|---|---|---|---|---|
| Threadripper PRO 5965WX | dev host, bare metal | 0x19 / 0x08 | Zen 3 ✓ | 0x23 → unknown |
| Ryzen 5 7600 | rented cloud container | 0x19 / 0x61 | Zen 4 ✓ | 0x23 → unknown |
| Ryzen 9 9950X | rented cloud container | 0x1a / 0x44 | Zen 5 ✓ | 0x25 → unknown |
| EPYC 7452 | rented cloud container | not run (package install stalled) | — | — |

Cloud results are from [docs/23-cloud-platform-test-log.md](04-build-permissions-and-platforms.md#cloud-platform-test-log). Detection was checked there, but no DRAM counters could be opened in those containers (`perf_event_paranoid=4`, no `amd_uncore`). The Zen 2, Zen 4 and Zen 5 backends themselves are still unvalidated on hardware.

#### How to check it yourself

```bash
grep -E '^(cpu family|model)\s*:' /proc/cpuinfo | head -2                           # decimal family/model
./target/release/amd-pcm-memory -topo | head -2                                      # hex family/model => generation
cargo test --lib topology::tests::gens
```
`cpu family : 25` and `model : 8` in `/proc/cpuinfo` should match `Family : 0x19  Model: 0x8` in `-topo`.

#### Related

- [`src/topology.rs`](../src/topology.rs) (`CpuInfo::detect`, `ZenGen::from_family_model`), [`src/backend/mod.rs`](../src/backend/mod.rs) (`create`), [`src/events.rs`](../src/events.rs) (`df_rw_split_supported`)
- Commits: `79efdbe` (topology and generation detection), `b431b65` / `d186ac0` (cloud test log)
- [docs/23-cloud-platform-test-log.md](04-build-permissions-and-platforms.md#cloud-platform-test-log)
- [08 · Zen 3 DF read/write split](#p08), [10 · DIMM slot labels](#p10)

<a id="p12"></a>
### P12 · Accuracy validation skewed by a misaligned sampling window

**Status:** fixed in the validation method (plateau detection); results recorded in `8f3c673` · **Area:** validation / amd-pcm-memory · **Affects:** any comparison of amd-pcm samples against a benchmark's self-reported average

#### TL;DR

To validate amd-pcm-memory, its samples were compared with the bandwidth that `examples/membench` reports for itself. Averaging every tool sample in a fixed window mixed in the benchmark's start-up and teardown, when DRAM is nearly idle or busy with page faults. That pulled the tool's average far below the benchmark, even though the counters were right. The comparison now keeps only plateau samples (≥ 80 % of the run's peak). With that, amd-pcm is within +0.7 % (read), −2.2 % (write) and −3.0 % (copy).

#### Symptom

The tool and the benchmark measure different time spans:

- `membench` starts its clock **after** it has allocated and touched its buffers (`vec![1u8; n]` for both source and destination), and stops it when the timed loop ends.
- The tool samples a fixed window that starts before the benchmark and ends after it.

A rerun on the dev host (`membench r 6 4`, tool at 0.5 s intervals, started 1.5 s earlier) shows the effect. The benchmark reported 48 650 MB/s. The mean of all 20 tool samples was 29 876 MB/s (−38.6 %), and the 11 plateau samples averaged 49 569 MB/s (+1.9 %). In that run, start-up took about 3.5 s: the 1.5 s lead plus page-faulting 8 GiB at 7–10 GB/s. With the larger default load in the Phase 0 runs, start-up and teardown added about 1 s to the window.

#### Root cause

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

#### Fix

Before comparing, keep only the samples taken while the load was at full speed. A sample belongs to the plateau when its system total is at least 80 % of the highest sample in the run. The plateau mean is then compared with the benchmark's figure, using the matching direction (READ for a read load, WRITE for a write load, READ + WRITE for copy). The filter used on the rerun:

```python
T = [d["system_total_mbs"] for d in samples]       # amd-pcm-memory -json lines
peak = max(T)
plateau = [t for t in T if t >= 0.8 * peak]
error = sum(plateau) / len(plateau) / bench_mbs - 1
```

The tool itself did not change. A plain `amd-pcm-memory ... -- cmd` run still reports the average over the whole command, which is what a profiling user wants.

#### Evidence

![One read run: fixed-window mean vs plateau mean](assets/p12-window-vs-plateau.svg)

Rerun on the 5965WX, 0.5 s samples, system total in MB/s:

| t (s) | 0.5 | 1.0 | 1.5 | 2.0 | 2.5 | 3.0 | 3.5 | 4.0 | 4.5 | 5.0 | 5.5–10.0 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| total | 1 353 | 955 | 1 178 | 6 864 | 6 807 | 7 034 | 9 431 | 8 404 | 10 243 | **45 222** | **48 697 – 52 359** |

| method | samples | mean | vs benchmark 48 650 MB/s |
|---|---:|---:|---:|
| fixed window, all samples | 20 | 29 876 MB/s | −38.6 % |
| plateau (≥ 80 % of peak 52 359 = 41 887) | 11 | 49 569 MB/s | +1.9 % |

The same rerun with an NT-write load (`membench w 6 4`): benchmark 38 589 MB/s, fixed window 25 328 MB/s (−34.4 %), plateau 38 975 MB/s (+1.0 %). Both reruns were short and the host was not idle (about 1 GB/s background), so they illustrate the effect rather than replace the Phase 0 numbers below.

![Accuracy after plateau detection](assets/p12-accuracy-after-plateau.svg)

Phase 0 validation with plateau detection (all channels, 1 s samples, 8 events multiplexed on 4 counters):

| load | benchmark (self-reported) | amd-pcm READ / WRITE | compared value | error |
|---|---:|---|---:|---:|
| read (AVX2 loads) | 57 449 MB/s | 57 865 / 568 | 57 865 (R) | +0.7 % |
| write (NT stores) | 48 439 MB/s | 626 / 47 364 | 47 364 (W) | −2.2 % |
| copy (load + NT store) | 61 025 MB/s | 29 453 / 29 715 | 59 168 (R + W) | −3.0 % |

#### How to check it yourself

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

#### Related

- [`examples/membench.rs`](../examples/membench.rs) (`0f6d954`), [`src/sampler.rs`](../src/sampler.rs) (`Sampler::overall`)
- [docs/22-zen3-hardware-findings.md](#zen3-hardware-findings) (`8f3c673`), [`scripts/validation/iio_validate.py`](../scripts/validation/iio_validate.py) (the amd-pcm-iio harness, which uses the same idea: a warm-up skip and a steady window)
- [08 · Zen 3 DF read/write split](#p08), [09 · Counter multiplexing and wrap](#p09), [13 · Uneven channel traffic](#p13)

<a id="p13"></a>
### P13 · Uneven per-channel traffic under sequential loads

**Status:** not a bug (explained) · **Area:** amd-pcm-memory output / validation · **Affects:** how per-channel numbers should be read on any host

#### TL;DR

Under a sequential read or write load on the 5965WX, the four channels carried very different traffic: about 5 / 11 / 20 / 18 GB/s on UMC 0 / 3 / 5 / 6 in the Phase 0 run. Under copy they were close to balanced. It looked like a per-channel counting error, but the per-channel sum always matched the benchmark, and a rerun put the heavy traffic on different channels. The split follows where the benchmark's physical pages land in the channel interleave. The counters are correct.

#### Symptom

Phase 0 notes for a sequential load: UMC 0 ≈ 5 GB/s, UMC 3 ≈ 11 GB/s, UMC 5 ≈ 20 GB/s, UMC 6 ≈ 18 GB/s. That is a 4× spread between the lightest and heaviest channel on four identical 32 GB DDR4-3200 DIMMs. With fine-grained channel interleaving, a single sequential stream would be expected to spread close to 25 % per channel.

A rerun on the same host (`membench r 6 4` and `membench w 6 4`, plateau samples only, see [12](#p12)) was just as uneven, but in a different order:

- read: 15.5 / 20.4 / 10.2 / 3.5 GB/s
- NT write: 18.0 / 10.4 / 6.5 / 4.1 GB/s

#### Root cause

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

#### Fix

None needed in the tool. amd-pcm-memory reports what each channel really carried. The finding is recorded in [docs/22-zen3-hardware-findings.md](#zen3-hardware-findings):

> Under sequential read or write loads, traffic is uneven across channels (≈5/11/20/18 GB/s). Under copy it is close to balanced. The per-channel sum always matches the benchmark, so this reflects real physical page/interleave placement rather than a counting error.

When validating, compare the **system** total with a benchmark, not individual channels. The per-channel view is useful for exactly this kind of finding: an imbalance that a system-wide number hides.

#### Evidence

![Per-channel traffic: uneven, and different between runs](assets/p13-per-channel-split.svg)

| run | UMC 0 (A) | UMC 3 (C) | UMC 5 (E) | UMC 6 (G) | channel sum | benchmark | sum vs benchmark |
|---|---:|---:|---:|---:|---:|---:|---:|
| Phase 0 sequential load (rounded, GB/s) | ≈ 5 | ≈ 11 | ≈ 20 | ≈ 18 | ≈ 54 | 57.4 (read) / 48.4 (write) | matched (per notes) |
| rerun, read, plateau mean | 15.5 | 20.4 | 10.2 | 3.5 | 49.6 | 48.65 | +1.9 % |
| rerun, NT write, plateau mean | 18.0 | 10.4 | 6.5 | 4.1 | 39.0 | 38.59 | +1.0 % |
| Phase 0 copy | close to balanced (values not recorded) | | | | 59.2 | 61.0 | −3.0 % |

Notes: the Phase 0 notes keep only rounded per-channel values and do not say which of the two sequential loads they came from. The reruns used 4 GiB buffers for 6 s on a host that was not idle (about 1 GB/s background). Channel letters come from the sorted-order heuristic in [10](#p10).

#### How to check it yourself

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

#### Related

- [docs/22-zen3-hardware-findings.md](#zen3-hardware-findings) ("Observation", `8f3c673`)
- [`src/sampler.rs`](../src/sampler.rs) (per-channel and socket sums), [`examples/membench.rs`](../examples/membench.rs)
- [10 · DIMM slot labels](#p10), [12 · Accuracy window misalignment](#p12), [08 · Zen 3 DF read/write split](#p08)

<a id="p05"></a>
### P05 · Zen 3 Data Fabric books DMA reads as writes

**Status:** open (documented, not fixed) · **Area:** memory / amd_df backend · **Affects:** `amd-pcm-memory` read/write columns, the sensor server's DRAM read/write metrics, the `DRAM` line of `amd-pcm-iio`, whenever heavy DMA runs

#### TL;DR

On Zen 3, amd-pcm splits DRAM traffic into reads and writes with two Data Fabric umasks, `0x20` for reads and `0x18` for writes. That split was calibrated with CPU loads and is right for them. Device DMA does not follow it: while a GPU reads host memory at 25 GB/s, the DF counters report 0.12 GB/s of reads and 25.6 GB/s of writes. The total is correct, but almost all DMA traffic lands in the write column regardless of its direction.

#### Symptom

`amd-pcm-memory -json` sampled during pinned-memory GPU copies on the validation host (`target/iio_validation.json`, key `dram`):

| GPU copy (GPU 41:00.0) | Benchmark H2D / D2H | Expected DRAM read / write | DF read | DF write | DF total |
|---|---:|---:|---:|---:|---:|
| H2D (GPU reads host memory) | 25,382 / 0 MB/s | 25,382 / 0 | 125 | 25,608 | 25,733 |
| D2H (GPU writes host memory) | 0 / 26,136 MB/s | 0 / 26,136 | 265 | 26,410 | 26,675 |
| bidirectional | 13,216 / 13,216 MB/s | 13,216 / 13,216 | 166 | 26,776 | 26,942 |

The total tracks the benchmark within 1.4–2.1 % (the rest is normal background traffic). The D2H row looks right only because D2H really is a write. The H2D row is inverted, and the bidirectional row puts both halves in the write column.

#### Root cause

The DF event `DramChannelDataController<N>` (`0x07 | N<<6`) counts 64-byte requests at each memory channel. Its umask bits were mapped in phase 0 with CPU-only loads (docs/22-zen3-hardware-findings.md):

| umask | read-only CPU load | NT-write CPU load | copy load |
|---:|---:|---:|---:|
| 0x38 (all) | 16,758 MB/s | 16,125 | 17,039 |
| 0x20 | 16,628 | 118 | 10,306 |
| 0x08 | 102 | 15,979 | 6,694 |
| 0x10 | 29 | 29 | 39 |

So `0x20` = reads and `0x08|0x10` = `0x18` = writes, for requests that come from the cores. Requests that arrive from the IO hub on behalf of a PCIe device were never part of that calibration. The measurement shows they are counted under the bits that `0x18` covers whether the device reads or writes. The mapping came from an empirical umask sweep (`examples/spike_df.rs`, commit `0f6d954`), not from a documented bit definition, so the meaning of each bit for IO requests is not known.

```mermaid
flowchart LR
    C["CPU cores"] -->|"reads"| U20["umask 0x20, counted as read"]
    C -->|"writes"| U18["umask 0x18, counted as write"]
    G["GPU via IOMMU and IO hub"] -->|"H2D: device reads DRAM"| U18
    G -->|"D2H: device writes DRAM"| U18
    U20 --> R["amd-pcm-memory read column"]
    U18 --> W["amd-pcm-memory write column"]
    R --> T["total = read + write, correct"]
    W --> T
```

#### Fix

Not fixed. The read/write split is still the calibrated CPU mapping:

```rust
// src/events.rs
//!   umask 0x38 = all requests; on Zen 3 we verified (see docs/phase0.md):
//!     0x20 = reads, 0x08 = writes, 0x10 = small residual (partial writes) => writes = 0x18
pub const DF_UMASK_TOTAL: u64 = 0x38;
pub const DF_UMASK_READ: u64 = 0x20;
pub const DF_UMASK_WRITE: u64 = 0x18;
```

What is done today: the limitation is documented in docs/20-amd-pcm-iio-guide.md (Limitations) and the validation harness records the DF split during DMA on every run, so a change in behaviour shows up. Possible directions, none implemented:

* subtract the IOMMU-derived H2D bytes from the DF write column and add them to the read column (needs the IOMMU source running alongside the memory backend);
* find a umask bit or a separate DF event that separates IO reads from IO writes;
* on Zen 4/5 the UMC backend counts CAS commands (`rdwrmask` 1 = read, 2 = write) at the memory controller, which should not have this problem, but it has not been tested with DMA.

#### Evidence

![DF read/write split during GPU DMA: H2D expected 25.4 GB/s read but DF shows 0.1 read and 25.6 write; D2H 26.1 write vs DF 26.4 write; bidir expected 13.2/13.2 vs DF 0.2/26.8](assets/p05-df-split-during-dma.svg)

| Mode | Expected read (GB/s) | DF read (GB/s) | Expected write (GB/s) | DF write (GB/s) |
|---|---:|---:|---:|---:|
| H2D | 25.38 | 0.125 | 0.00 | 25.61 |
| D2H | 0.00 | 0.265 | 26.14 | 26.41 |
| bidir | 13.22 | 0.166 | 13.22 | 26.78 |

For comparison, the same counters on CPU loads (docs/22-zen3-hardware-findings.md): AVX2 read load 57,449 MB/s → read 57,865 / write 568; NT-store load 48,439 MB/s → read 626 / write 47,364. The split is right for the cores.

#### How to check it yourself

```sh
nvcc -O2 -o target/gpu_copy examples/gpu_copy.cu
CUDA_DEVICE_ORDER=PCI_BUS_ID ./target/gpu_copy 1 h2d 15 &
sleep 3; sudo ./target/release/amd-pcm-memory -json -i=5 | grep '^{' | jq '{r: .system_read_mbs, w: .system_write_mbs}'
# H2D: expect read near 0 and write near the copy rate (the bug)

sudo ./target/release/amd-pcm-iio -gpu        # the DRAM line at the bottom shows the same split
sudo scripts/validation/iio_validate.py       # writes the "dram" rows to target/iio_validation.json
```

#### Related

* `src/events.rs` (`DF_UMASK_READ`, `DF_UMASK_WRITE`), `src/backend/df.rs` (amd_df backend), `src/render/iio.rs` (DRAM line), `scripts/validation/iio_validate.py` (`dram_scenario`)
* Commits `4214513` (amd_df backend), `0f6d954` (DF umask sweep), `e88a5d4` (harness records DF during DMA), `10ac36f` (documented in docs/20-amd-pcm-iio-guide.md)
* [docs/22-zen3-hardware-findings.md](#zen3-hardware-findings), [docs/20-amd-pcm-iio-guide.md § Limitations](02-amd-pcm-iio.md#limitations)
* [06 · Bytes per IOMMU request](02-amd-pcm-iio.md#p06) (the IOMMU volume a correction could use)
* [08 · Zen 3 DF read/write split from undocumented umask bits](#p08) (how the CPU-load calibration was done)

## Related

- [02 · amd-pcm-iio](02-amd-pcm-iio.md), whose `-io` block appears under the DRAM table
- [04 · Build, permissions and platforms](04-build-permissions-and-platforms.md): capabilities, static
  builds and why Zen 2/4/5 are not yet validated
- Reports: [memory plan](reports/2026-11-26-memory-plan.html),
  [v0.1 delivery report](reports/2026-11-26-memory-delivery-report.html)
- Code: `src/amd-pcm-memory.rs`, `src/backend/`, `src/events.rs`, `src/sampler.rs`, `src/topology.rs`,
  `src/dmi.rs`; loads: `examples/membench.rs`, `examples/spike_df.rs`
