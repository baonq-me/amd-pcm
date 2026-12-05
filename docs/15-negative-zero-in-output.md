# 15 · `-0.0` in JSON and Prometheus output when no counter can be opened

**Type:** problem · **Status:** fixed in `30b3732` · **Area:** collector / sampler / sensor-server · **Affects:** `/persecond`, `/metrics` and `amd-pcm-memory` totals on hosts where every PMU is blocked or absent

## TL;DR

On a host where no counter could be opened (the Vast.ai containers, `perf_event_paranoid=4`), the sensor server reported instructions and cycles per second as `-0.0` in JSON and `-0` in Prometheus. Rust's `impl Sum for f64` starts from negative zero, so summing an empty iterator returns `-0.0`. With at least one element, `-0.0 + x` gives `x`, which is why no working host ever showed it. The totals now use `fold(0.0, |a, b| a + b)`, and a regression test checks for a positive zero.

## Symptom

Found during the cloud tests ([18](18-cloud-test-machines-block-counters.md)). The output below is from the regression test run against the code just before the fix (`30b3732^`), with an inventory that has no channels, no CPUs, no energy domains and no CCX. That is what the collector sees when every PMU is blocked:

```
JSON: {"timestamp":1.0,"interval_s":1.0,"system":{"socket":null,"package_watts":null,"cores_watts":null,
       "dram_read_mbs":null,"dram_write_mbs":null,"dram_total_mbs":0.0,"instructions_per_s":-0.0,
       "cycles_per_s":-0.0,"ipc":0.0},"sockets":[{"socket":0,...,"instructions_per_s":-0.0,"cycles_per_s":-0.0,"ipc":0.0}],
       "memory":null,"cores":[],"core_energy":[],"ccx":[]}
PROM: amd_pcm_socket_ipc{socket="0"} 0.0000
      amd_pcm_socket_instructions_per_second{socket="0"} -0
```

```
---- empty_inventory_reports_positive_zero stdout ----
thread 'empty_inventory_reports_positive_zero' panicked at tests/sensor_server.rs:224:9:
got -0.0
test result: FAILED. 0 passed; 1 failed
```

`-0.0 == 0.0` is true in IEEE 754, so Prometheus queries and Grafana panels still work. But the value looks like a bug to anyone reading the JSON, and string comparisons in scripts can fail on it.

## Root cause

`core::iter::Sum` for `f64` is implemented as a fold that starts from `-0.0`. Negative zero is the additive identity that keeps the sign right in every case: `-0.0 + -0.0 = -0.0`, and `-0.0 + x = x` for every other `x`. The consequence is that the sum of nothing is `-0.0`:

```
$ cat nz.rs
fn main() {
    let v: Vec<f64> = vec![];
    let s: f64 = v.iter().sum();
    let f: f64 = v.iter().fold(0.0, |a, b| a + b);
    println!("sum  of empty = {:?}  (is_sign_negative = {})", s, s.is_sign_negative());
    println!("fold of empty = {:?}  (is_sign_negative = {})", f, f.is_sign_negative());
    println!("serde-style Display: {} / {}", s, f);
}
$ rustc -O nz.rs && ./nz
sum  of empty = -0.0  (is_sign_negative = true)
fold of empty = 0.0  (is_sign_negative = false)
serde-style Display: -0 / 0
```

(rustc 1.93.1.) `serde_json` writes the value as `-0.0`, and `format!("{:.0}", v)` in the Prometheus writer prints `-0`.

```mermaid
flowchart LR
    A["host blocks every PMU<br/>(paranoid=4, no amd_uncore)"] --> B["Collector inventory:<br/>no CPUs, no channels"]
    B --> C["cores.iter().filter(socket).map(ips)"]
    C --> D{"any item?"}
    D -- "yes (normal host)" --> E["-0.0 + x = x<br/>correct"]
    D -- "no" --> F[".sum() returns its start value -0.0"]
    F --> G["serde_json: -0.0<br/>Prometheus {:.0}: -0"]
    C --> H[".fold(0.0, add) instead"]
    H --> I["0.0 when empty"]
```

`dram_total_mbs` shows `0.0` in the output above even before the fix. The socket's DRAM total comes from `unwrap_or(0.0)`, so the system sum had one element (`-0.0 + 0.0 = 0.0`). The same sum over an inventory with no sockets would still have printed `-0.0`, so it was changed as well.

## Fix

Every plain `f64` total that can run over an empty list now starts from `+0.0`. `src/collector.rs`, `Calc::compute()`:

```rust
let ins: f64 = cores
    .iter()
    .filter(|c| c.socket == s)
    .map(|c| c.instructions_per_s)
    .fold(0.0, |a, b| a + b);
...
dram_total_mbs: sockets
    .iter()
    .map(|s| s.dram_total_mbs)
    .fold(0.0, |a, b| a + b),
```

`src/sampler.rs`, the `amd-pcm-memory` system total:

```rust
system_total_mbs: sockets.iter().map(|s| s.total_mbs).fold(0.0, |a, b| a + b),
```

Two `.sum()` calls remain in `collector.rs` (`package_watts`, `cores_watts`). They are guarded by `(!pkg_w.is_empty()).then(...)`, so they never run on an empty list, and an empty list gives `null` instead. The IO totals added later in `src/io/mod.rs` use the same `fold(0.0, ...)` form.

Regression test `tests/sensor_server.rs`, `empty_inventory_reports_positive_zero`:

```rust
let m = calc.compute(&empty(0), &empty(1));
for v in [
    m.system.instructions_per_s,
    m.system.cycles_per_s,
    m.system.dram_total_mbs,
] {
    assert!(v == 0.0 && v.is_sign_positive(), "got {v:?}");
}
assert!(!amd_pcm::server::to_json(&m).contains("-0.0"));
```

## Evidence

![Iterator::sum starts from -0.0, fold(0.0) from +0.0](assets/15-negative-zero-sum.svg)

| Field (empty inventory) | Before `30b3732` | After `30b3732` |
|---|---|---|
| JSON `system.instructions_per_s` | `-0.0` | `0.0` |
| JSON `system.cycles_per_s` | `-0.0` | `0.0` |
| JSON `sockets[0].instructions_per_s` | `-0.0` | `0.0` |
| Prometheus `amd_pcm_socket_instructions_per_second{socket="0"}` | `-0` | `0` |
| `empty_inventory_reports_positive_zero` | FAILED (`got -0.0`) | ok |

Both columns come from running the same test file, with JSON and Prometheus printing added, against source trees exported with `git archive 30b3732^` and `git archive 30b3732`.

## How to check it yourself

```sh
# The language behaviour
printf 'fn main(){let v:Vec<f64>=vec![];println!("{:?} {:?}",v.iter().sum::<f64>(),v.iter().fold(0.0,|a,b|a+b));}' > /tmp/nz.rs
rustc -o /tmp/nz /tmp/nz.rs && /tmp/nz          # -0.0 0.0

# The regression test on HEAD
cargo test --test sensor_server empty_inventory_reports_positive_zero

# The test against the old code (fails with "got -0.0")
mkdir /tmp/old && git archive 30b3732^ | tar -x -C /tmp/old
git show 30b3732:tests/sensor_server.rs > /tmp/old/tests/sensor_server.rs
(cd /tmp/old && cargo test --test sensor_server empty_inventory)

# Scan for new unguarded f64 sums
grep -rn '\.sum()' src/ | grep -v is_empty
```

## Related

- [`src/collector.rs`](../src/collector.rs), `Calc::compute()`
- [`src/sampler.rs`](../src/sampler.rs), `system_total_mbs`
- [`tests/sensor_server.rs`](../tests/sensor_server.rs), `empty_inventory_reports_positive_zero`
- Commit `30b3732` (collector: report positive zero when no counters are available)
- [18 · Cloud test machines block counters](18-cloud-test-machines-block-counters.md), where it was found
- [`docs/23-cloud-platform-test-log.md`](23-cloud-platform-test-log.md), "Bugs found and fixed"
