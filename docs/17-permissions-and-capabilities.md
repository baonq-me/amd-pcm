# 17 · Permissions: which privilege each feature needs, and why `setcap` sometimes does nothing

**Type:** problem · **Status:** documented; permission hint fixed in `1889bb5` · **Area:** pmu, topology, all three binaries · **Affects:** every non-root run, systemd/pm2/Docker deployments

## TL;DR

The uncore and core counters (memory bandwidth, L3, RAPL power, IPC, IOMMU) need root, `CAP_PERFMON`, or `kernel.perf_event_paranoid <= 0`, because amd-pcm opens them system-wide per CPU. DIMM speed and channel letters come from the raw SMBIOS table, which is readable only by root, so they need `CAP_DAC_READ_SEARCH`. The recommended setup is `sudo setcap cap_perfmon,cap_dac_read_search+ep <binary>`. That does nothing if the binary sits on a filesystem mounted `nosuid`, such as `/tmp` on the dev host. Topology (`-topo`), NVML and netdev counters need no privilege at all.

## Symptom

Three confusing situations came up during development and the cloud tests.

1. **Unprivileged run.** Every counter fails with `EACCES`. `-topo` still works but leaves out the memory details:

   ```
   $ ./target/release/amd-pcm-memory -i=1
   amd-pcm-memory: perf_event_open(type=19, config=0x2007, cpu=0) failed: Permission denied (os error 13) — run as root,
   or `sudo setcap cap_perfmon+ep $(which amd-pcm-memory)`, or lower /proc/sys/kernel/perf_event_paranoid
   (inside a container the host must allow perf_event_open)

   $ ./target/release/amd-pcm-memory -topo
   Memory   : None @ None MT/s, peak/channel None MB/s
   Labels   : {}
   ```

   `amd-pcm-iio` keeps running but drops to NVML and netdev:

   ```
   amd-pcm-iio: warning: IOMMU counters: perf_event_open(type=15, config=0x10005, cpu=0) failed: Permission denied ...
    amd-pcm-iio · AMD Ryzen Threadripper PRO 5965WX 24-Cores · interval 1.00 s · sources NVML+netdev
   ```

2. **`setcap` applied, still `EACCES`.** The same binary with `cap_dac_read_search,cap_perfmon=ep` failed when run from `/tmp` and worked when run from the home directory:

   ```
   $ getcap /tmp/.../amd-pcm-memory target/captest/amd-pcm-memory
   /tmp/.../amd-pcm-memory        cap_dac_read_search,cap_perfmon=ep
   target/captest/amd-pcm-memory  cap_dac_read_search,cap_perfmon=ep
   $ findmnt -no TARGET,OPTIONS -T /tmp/...
   /tmp rw,nosuid,nodev,nr_inodes=1048576,inode64,usrquota
   $ /tmp/.../amd-pcm-memory -i=1
   amd-pcm-memory: perf_event_open(type=19, config=0x2007, cpu=0) failed: Permission denied (os error 13) ...
   $ target/captest/amd-pcm-memory 1 -i=1
   ...
   |-- System Memory(MB/s)    :  8836.10 --|
   ```

3. **Wrong binary in the hint.** Before `1889bb5`, the sensor server's error told users to run `setcap ... $(which amd-pcm-memory)`. Running that command left the server just as blocked.

## Root cause

```mermaid
flowchart TD
    S["Can amd-pcm read counters here?"] --> P{"PMU listed in<br/>/sys/bus/event_source/devices?<br/>(amd_df or amd_umc_N, amd_l3, power, amd_iommu_N)"}
    P -- "no" --> X["Not on this machine.<br/>Load amd_uncore on the host kernel.<br/>KVM guests never get uncore PMUs."]
    P -- "yes" --> C{"Inside a container?"}
    C -- "yes" --> CC{"Container has CAP_PERFMON<br/>(--cap-add PERFMON or --privileged)?"}
    CC -- "no" --> B["Blocked by host policy.<br/>Only -topo, NVML, netdev work."]
    CC -- "yes" --> R
    C -- "no" --> R{"Running as root?"}
    R -- "yes" --> OK["All counters.<br/>MSR backend also available."]
    R -- "no" --> F{"Binary has file capability<br/>cap_perfmon (getcap)?"}
    F -- "yes" --> M{"Its filesystem mounted nosuid?<br/>(findmnt -no OPTIONS -T binary)"}
    M -- "no" --> OKC["perf counters work.<br/>DIMM info only with cap_dac_read_search.<br/>No MSR backend."]
    M -- "yes" --> I["Capabilities ignored by exec"] --> Q
    F -- "no" --> Q{"kernel.perf_event_paranoid <= 0?"}
    Q -- "yes" --> OKC
    Q -- "no" --> B
```

The reasons behind each branch:

- **System-wide events.** `PerfCounter::open_words()` in `src/pmu.rs` calls `perf_event_open(attr, pid = -1, cpu, -1, PERF_FLAG_FD_CLOEXEC)`. Uncore PMUs accept only `pid = -1`, which means "every task on this CPU". The kernel allows that only with `CAP_PERFMON` (or `CAP_SYS_ADMIN`) or `perf_event_paranoid <= 0`. The core-PMU IPC counters are opened the same way, so they need the same privilege. The AMD IOMMU PMU is system-wide only as well.
- **paranoid = 4 on Ubuntu.** The dev host (Ubuntu, kernel 7.0.0-44) and all Vast.ai hosts run with `perf_event_paranoid = 4`, a Debian/Ubuntu extension that blocks unprivileged `perf_event_open` entirely. `CAP_PERFMON` still works at level 4. Run 2 above is a binary with capabilities on this host.
- **SMBIOS.** DIMM speed and the channel letters (A/C/E/G) are parsed from `/sys/firmware/dmi/tables/DMI`, which is `-r-------- root root`. Reading it as non-root needs `CAP_DAC_READ_SEARCH`. Without it, topology still finds the channels through EDAC, but `Memory` and `Labels` are empty, so the DDR speed and the per-channel peak used for utilisation are unknown.
- **MSR backend.** `/dev/cpu/*/msr` needs real root (`CAP_SYS_RAWIO` plus access to the root-owned device node). File capabilities are not enough, so `--backend msr` is a root-only fallback.
- **nosuid.** On a filesystem mounted `nosuid`, `execve()` ignores set-user-ID bits and file capabilities. `getcap` still lists the capabilities, so nothing looks wrong. `/tmp` on the dev host is mounted `rw,nosuid,nodev`.
- **No privilege needed.** `-topo` and PCIe discovery read sysfs. NVML (`libnvidia-ml.so.1`) is the user-space NVIDIA library and works as any user. netdev byte counters come from `/sys/class/net/*/statistics`.

## Fix

The code cannot grant privileges. What it can do is say exactly what is missing. Since `1889bb5`, `src/pmu.rs` names the binary that is actually running and mentions container policy:

```rust
if fd < 0 {
    let err = std::io::Error::last_os_error();
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "amd-pcm-memory".into());
    let hint = match err.raw_os_error() {
        Some(libc::EACCES) | Some(libc::EPERM) => format!(
            " — run as root, or `sudo setcap cap_perfmon+ep $(which {exe})`, or lower /proc/sys/kernel/perf_event_paranoid \
             (inside a container the host must allow perf_event_open)"
        ),
        Some(libc::ENOENT) | Some(libc::EINVAL) => " — event not supported by this PMU".into(),
        Some(libc::EBUSY) => " — counters busy (another profiler is using them)".into(),
        _ => String::new(),
    };
    bail!("perf_event_open(type={type_id}, config={config:#x}, cpu={cpu}) failed: {err}{hint}");
}
```

The deployment files grant the minimum set:

| Deployment | How privilege is granted |
|---|---|
| systemd (`scripts/systemd/amd-pcm-sensor-server.service`) | `DynamicUser=yes`, `AmbientCapabilities=CAP_PERFMON CAP_DAC_READ_SEARCH`, `CapabilityBoundingSet=` the same two, `NoNewPrivileges=yes` |
| pm2 / manual | `sudo setcap cap_perfmon,cap_dac_read_search+ep /usr/bin/amd-pcm-sensor-server` (README "Permissions") |
| Docker (`Dockerfile`) | `docker run --privileged`, or `--cap-add PERFMON` (comment in the Dockerfile) |
| `amd-pcm-iio` | `sudo setcap cap_perfmon+ep /usr/bin/amd-pcm-iio`. No SMBIOS access needed. |

Ambient capabilities in the systemd unit do not depend on the filesystem's mount flags, so the nosuid problem does not affect that path.

## Evidence

![What each privilege level unlocks](assets/17-privilege-matrix.svg)

Measured on the Zen 3 dev host on 2026-12-05 with `perf_event_paranoid = 4`:

| Binary location and privilege | `amd-pcm-memory -i=1` | `-topo` memory line |
|---|---|---|
| `target/release/`, no capabilities | `Permission denied (os error 13)` | `Memory : None @ None MT/s` |
| scratch dir on `/tmp` (nosuid), `cap_perfmon,cap_dac_read_search=ep` | `Permission denied (os error 13)` | not reached |
| `target/captest/` (home, no nosuid), same capabilities | `System Memory(MB/s) : 8836.10` | `Memory : Some("DDR4") @ Some(3200) MT/s`, 4 populated DIMMs, labels A/C/E/G |
| `sudo` | works (also used for all validation runs) | full |

`amd-pcm-iio -i=1` without any privilege ran to completion and showed NVML-sourced rates for all five GPUs and netdev rates for the three NICs. It only warned that the IOMMU counters could not be opened.

## How to check it yourself

```sh
cat /proc/sys/kernel/perf_event_paranoid                 # 4 on Ubuntu by default
ls /sys/bus/event_source/devices/ | grep -E 'amd_(df|umc|l3|iommu)|^power'
ls -l /sys/firmware/dmi/tables/DMI                       # -r-------- root root

# Grant capabilities on a filesystem that honours them
sudo install -m 0755 target/release/amd-pcm-memory /usr/local/bin/
sudo setcap cap_perfmon,cap_dac_read_search+ep /usr/local/bin/amd-pcm-memory
getcap /usr/local/bin/amd-pcm-memory
findmnt -no OPTIONS -T /usr/local/bin/amd-pcm-memory     # must not contain nosuid
amd-pcm-memory -topo | grep -E 'Memory|DIMM'             # DDR speed and DIMMs listed
amd-pcm-memory 1 -i=1

# Show that nosuid drops the capabilities
findmnt -no OPTIONS /tmp
cp /usr/local/bin/amd-pcm-memory /tmp/ && sudo setcap cap_perfmon+ep /tmp/amd-pcm-memory
/tmp/amd-pcm-memory -i=1                                 # Permission denied if /tmp is nosuid

# Features that need nothing
./target/release/amd-pcm-iio -topo
./target/release/amd-pcm-iio -i=1 -nocolor               # sources NVML+netdev
```

## Related

- [`src/pmu.rs`](../src/pmu.rs), `PerfCounter::open_words()` and the permission hint
- [`scripts/systemd/amd-pcm-sensor-server.service`](../scripts/systemd/amd-pcm-sensor-server.service), [`Dockerfile`](../Dockerfile), [README "Permissions"](../README.md#permissions)
- Commit `1889bb5` (pmu: name the running binary in permission hints)
- [18 · Cloud test machines block counters](18-cloud-test-machines-block-counters.md), where containers failed every branch of the flowchart
- [19 · Static binary build](19-static-binary-build.md), which keeps the same capability model
- Kernel docs: `Documentation/admin-guide/perf-security.rst` (`CAP_PERFMON`, `perf_event_paranoid`)
