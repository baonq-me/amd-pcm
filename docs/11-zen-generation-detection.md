# 11 · Zen generation detection: double-counted CPUID family

**Type:** problem · **Status:** fixed in `79efdbe` · **Area:** topology / backend selection · **Affects:** every tool. A wrong generation picks the wrong backend and event encoding.

## TL;DR
amd-pcm chooses its counter backend and event encoding from the Zen generation, which it derives from the CPUID family and model. The first decoder added the extended family on top of `raw_cpuid`'s `family_id()`, which already includes it. Every Zen part then decoded as family 0x23 or 0x25 and matched no generation. The detector now uses `family_id()` / `model_id()` directly and maps them with an explicit table. It was verified on three real CPUs: 5965WX → Zen 3, Ryzen 5 7600 → Zen 4, Ryzen 9 9950X → Zen 5.

## Symptom
The generation came out as `unknown` on a Zen 3 host, although `/proc/cpuinfo` says `cpu family : 25` (0x19). With an unknown generation, `df_rw_split_supported()` is false, so the READ/WRITE split ([08](08-zen3-df-read-write-split.md)) was silently turned off. A Zen 4/5 host would also not have been routed to the `amd_umc` backend.

After the fix, on the dev host:

```
$ ./target/release/amd-pcm-memory -topo
CPU      : AMD Ryzen Threadripper PRO 5965WX 24-Cores (AuthenticAMD)
Family   : 0x19  Model: 0x8  Stepping: 2  => Zen 3
```

## Root cause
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

## Fix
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

## Evidence
![Old vs fixed family decode on three CPUs](assets/11-family-decode.svg)

| CPU | where | family / model detected | generation | old decode |
|---|---|---|---|---|
| Threadripper PRO 5965WX | dev host, bare metal | 0x19 / 0x08 | Zen 3 ✓ | 0x23 → unknown |
| Ryzen 5 7600 | rented cloud container | 0x19 / 0x61 | Zen 4 ✓ | 0x23 → unknown |
| Ryzen 9 9950X | rented cloud container | 0x1a / 0x44 | Zen 5 ✓ | 0x25 → unknown |
| EPYC 7452 | rented cloud container | not run (package install stalled) | — | — |

Cloud results are from [docs/23-cloud-platform-test-log.md](23-cloud-platform-test-log.md). Detection was checked there, but no DRAM counters could be opened in those containers (`perf_event_paranoid=4`, no `amd_uncore`). The Zen 2, Zen 4 and Zen 5 backends themselves are still unvalidated on hardware.

## How to check it yourself
```bash
grep -E '^(cpu family|model)\s*:' /proc/cpuinfo | head -2                           # decimal family/model
./target/release/amd-pcm-memory -topo | head -2                                      # hex family/model => generation
cargo test --lib topology::tests::gens
```
`cpu family : 25` and `model : 8` in `/proc/cpuinfo` should match `Family : 0x19  Model: 0x8` in `-topo`.

## Related
- [`src/topology.rs`](../src/topology.rs) (`CpuInfo::detect`, `ZenGen::from_family_model`), [`src/backend/mod.rs`](../src/backend/mod.rs) (`create`), [`src/events.rs`](../src/events.rs) (`df_rw_split_supported`)
- Commits: `79efdbe` (topology and generation detection), `b431b65` / `d186ac0` (cloud test log)
- [docs/23-cloud-platform-test-log.md](23-cloud-platform-test-log.md)
- [08 · Zen 3 DF read/write split](08-zen3-df-read-write-split.md), [10 · DIMM slot labels](10-dimm-slot-labels.md)
