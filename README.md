# AMD Performance Counter Monitor (amd-pcm)

amd-pcm is a set of command-line tools and a metrics server for **AMD Zen** processors, modelled on
[Intel PCM](https://github.com/intel/pcm). It reads the Data Fabric, UMC, L3, RAPL and core performance
counters through the Linux `perf_event_open` interface (or raw MSRs as a fallback). It is written in
Rust, ships as static binaries, and needs no out-of-tree kernel modules.

| Tool | Intel PCM equivalent | What it shows |
|------|----------------------|---------------|
| `amd-pcm-memory` | `pcm-memory` | DRAM read/write bandwidth **per memory channel**, per socket and system-wide |
| `amd-pcm-sensor-server` | `pcm-sensor-server` | HTTP(S) endpoint with Prometheus/JSON metrics, a Grafana dashboard and a live web UI |

## amd-pcm-memory

```
|---------------------------------------|
|--            Socket  0              --|
|---------------------------------------|
|--     Memory Channel Monitoring     --|
|---------------------------------------|
|-- Mem Ch  0: Reads (MB/s):  3038.96 --|
|--            Writes(MB/s): 11311.24 --|
|--            Util  (%)   :    56.06 --|
|-- Mem Ch  3: Reads (MB/s):  6372.98 --|
|--            Writes(MB/s): 10619.37 --|
...
|-- NODE 0 Mem Read (MB/s) : 29475.40 --|
|-- NODE 0 Mem Write(MB/s) : 29544.55 --|
|-- NODE 0 Memory (MB/s)   : 59019.95 --|
|---------------------------------------|
```

```
amd-pcm-memory [delay] [-csv[=file]] [-json] [-bar] [-all] [-i=N] [-total] [-nutil]
               [-backend=df|umc|msr] [-map=0:A,3:C] [-serve=127.0.0.1:9101] [-topo] [-- cmd args]
```

## amd-pcm-sensor-server

```
sudo amd-pcm-sensor-server            # http://0.0.0.0:9738/
amd-pcm-sensor-server -s --cert c.pem --key k.pem -l 127.0.0.1 -p 9738 -d
```

| Endpoint | Content |
|----------|---------|
| `/` | live HTML dashboard (`Accept: application/json` gives JSON, `text/plain` gives Prometheus) |
| `/metrics` | Prometheus text format, last interval |
| `/persecond`, `/persecond/N` | JSON for the last interval / averaged over the last N seconds |
| `/inventory` | detected CPUs, channels, CCXs, energy domains and warnings |
| `/dashboard` | Grafana dashboard JSON (Prometheus datasource) |

See [doc/SENSOR_SERVER.md](doc/SENSOR_SERVER.md) for the metric list.

## Support matrix

| Generation | Memory counters | Read/Write split | Status |
|-----------|-----------------|------------------|--------|
| Zen 2 (Fam 17h) | `amd_df` / MSR | combined only | implemented, not validated on hardware |
| **Zen 3 (Fam 19h)** | `amd_df` / MSR | **yes** (umask 0x20 / 0x18) | **validated** (Threadripper PRO 5965WX) |
| Zen 4 / Zen 5 | `amd_umc_*` (Linux 6.7+) | yes (CAS rd/wr) | implemented, not validated on hardware |

Power (RAPL `power`, `power_core`), IPC (core PMU) and L3 (`amd_l3`) metrics work on any Zen with
`amd_uncore` loaded.

## Building

```
cargo build --release          # target/release/amd-pcm-memory, target/release/amd-pcm-sensor-server
cargo test                     # unit and integration tests (no hardware needed)
cargo deb                      # Debian package, includes the systemd unit (needs cargo-deb)
docker build -t amd-pcm .      # container running the sensor server
```

## Permissions

Run as root, or grant capabilities once:

```
sudo setcap cap_perfmon,cap_dac_read_search+ep /usr/bin/amd-pcm-memory
sudo setcap cap_perfmon,cap_dac_read_search+ep /usr/bin/amd-pcm-sensor-server
```

`cap_dac_read_search` is only needed to read SMBIOS DIMM data (speed and channel letters). The MSR
backend needs real root.

## Repository layout

| Directory | Contents |
|-----------|----------|
| `src/` | library (`pmu`, `topology`, `backend/`, `sampler`, `collector`, `render/`, `server`) and the tool sources `amd-pcm-memory.rs`, `amd-pcm-sensor-server.rs` |
| `tests/` | integration tests with mock counters |
| `examples/` | `membench` calibration load, `spike_df` DF umask sweep |
| `scripts/` | systemd, pm2, Caddy (HTTPS), Grafana/Prometheus configs |
| `doc/` | sensor-server guide, hardware findings, plan and validation report |

## Accuracy (Threadripper PRO 5965WX, DDR4-3200 × 4 channels)

| Load | Benchmark | amd-pcm-memory | Error |
|------|-----------|----------------|-------|
| read | 57 587 MB/s | 57 928 MB/s | +0.6 % |
| NT write | 48 699 MB/s | 48 037 MB/s | −1.4 % |
| copy | 60 691 MB/s | 58 584 MB/s | −3.5 % |

Sensor server vs `perf stat` over the same 10 s window: package power within 0.5 %, instructions
within 0.5 %, cycles within 1.6 %. See [doc/PHASE0_FINDINGS.md](doc/PHASE0_FINDINGS.md).

## License

BSD 3-Clause, see [LICENSE](LICENSE).
