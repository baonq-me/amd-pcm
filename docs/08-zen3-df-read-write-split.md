# 08 · Zen 3 DF read/write split from undocumented umask bits

**Type:** problem · **Status:** fixed in `4214513` (umask constants in `79efdbe`) · **Area:** backend / amd-pcm-memory · **Affects:** Zen 3 (`amd_df` and MSR backends); Zen 2 stays total-only

## TL;DR
On Zen 2/3 the Linux `amd_df` PMU only exposes one combined event per memory channel, so a pcm-memory style READ / WRITE split is not available out of the box. A umask sweep under read-only, write-only and copy loads on a Zen 3 Threadripper PRO 5965WX showed that umask `0x20` counts reads, `0x08 | 0x10 = 0x18` counts writes, and the two add up to the combined `0x38`. amd-pcm-memory now opens two counters per channel on Zen 3 and reports reads and writes separately. Each count is 64 bytes.

## Symptom
The kernel's perf aliases for Zen 2/3 (`dram_channel_data_controller_N`) use event `0x07 | (N << 6)` with umask `0x38` and count all DRAM requests on channel N. On the first version of the tool every channel showed only a total. Intel `pcm-memory` shows READ and WRITE columns per channel, so the main output column could not be filled in.

The `amd_df` sysfs format on this host is:

```
$ cat /sys/bus/event_source/devices/amd_df/format/{event,umask}
config:0-7,32-35,59-60
config:8-15
```

The umask is a full 8-bit field, but no document says which bits mean what.

## Root cause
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

## Fix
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

**Caveat:** on Zen 3 the DF books device DMA reads of host memory under the write umask. The total is still correct, but GPU/NIC reads show up as writes. See [05 · Zen 3 DF books DMA reads as writes](05-zen3-df-books-dma-reads-as-writes.md).

## Evidence
![DF umask sweep: 0x20 tracks reads, 0x18 tracks writes](assets/08-df-umask-sweep.svg)

Umask sweep on one channel, 1 s per umask (from [docs/22-zen3-hardware-findings.md](22-zen3-hardware-findings.md)), MB/s:

| umask | read-only load | NT-write load | copy load |
|------:|---------------:|--------------:|----------:|
| 0x38 (total) | 16 758 | 16 125 | 17 039 |
| 0x20 | **16 628** | 118 | 10 306 |
| 0x08 | 102 | **15 979** | 6 694 |
| 0x10 | 29 | 29 | 39 |
| 0x01 / 0x02 / 0x04 / 0x40 | 0 | ≤ 2 | ≤ 8 |
| 0x20 + 0x18 | 16 759 | 16 126 | 17 039 |

`0x20 + 0x08 + 0x10` matches `0x38` within 1 MB/s for all three loads, so no request type is lost or counted twice. `0x10` is a small residual that only appears together with writes, so it is folded into the write mask (it looks like partial writes, but that is not proven).

End-to-end accuracy of the split across all four channels (see [12](12-accuracy-window-misalignment.md)):

| load | benchmark | amd-pcm READ | amd-pcm WRITE | error |
|---|---:|---:|---:|---:|
| read (AVX2 loads) | 57 449 MB/s | 57 865 | 568 | +0.7 % |
| write (NT stores) | 48 439 MB/s | 626 | 47 364 | −2.2 % |
| copy (load + NT store) | 61 025 MB/s | 29 453 | 29 715 | −3.0 % |

## How to check it yourself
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

## Related
- [`src/events.rs`](../src/events.rs), [`src/backend/df.rs`](../src/backend/df.rs), [`src/backend/msr.rs`](../src/backend/msr.rs), [`src/backend/umc.rs`](../src/backend/umc.rs)
- [`examples/spike_df.rs`](../examples/spike_df.rs), [`examples/membench.rs`](../examples/membench.rs) (added in `0f6d954`)
- [docs/22-zen3-hardware-findings.md](22-zen3-hardware-findings.md) (`8f3c673`)
- Commits: `79efdbe` (event constants), `4214513` (backends)
- [05 · Zen 3 DF books DMA reads as writes](05-zen3-df-books-dma-reads-as-writes.md), [09 · Counter multiplexing and wrap](09-counter-multiplexing-and-wrap.md), [12 · Accuracy window misalignment](12-accuracy-window-misalignment.md)
