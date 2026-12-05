# 18 · Rented cloud machines could not validate Zen 2/4/5: counters blocked, VMs unreachable

**Type:** problem · **Status:** open: needs bare metal with root, or a personal Vast.ai key for VMs (core counters only) · **Area:** validation / platform support · **Affects:** the Zen 2, Zen 4 and Zen 5 rows of the README support matrix ("implemented, not validated on hardware")

## TL;DR

The goal was to validate amd-pcm on Zen 2, Zen 4 and Zen 5 using cheap Vast.ai machines (EPYC 7452, Ryzen 5 7600, Ryzen 9 9950X). In the Docker containers no counter could be opened: the hosts run `perf_event_paranoid=4`, the containers have no `CAP_PERFMON`, `/dev/cpu/*/msr` is absent, and the host kernels have not loaded `amd_uncore`, so `amd_df`, `amd_umc` and `amd_l3` do not exist at all. Generation detection worked (Zen 4 and Zen 5), and both tools failed with clear messages. The KVM VMs would have given root, but every one refused SSH because the account's API key was a team key. KVM exposes only the core PMU anyway. Six VMs and three containers cost about $0.24 in total. All of them are destroyed.

## Symptom

**Containers** (2026-11-26, from [`docs/23-cloud-platform-test-log.md`](23-cloud-platform-test-log.md)):

| CPU | Gen | Family / model detected | Kernel | `perf_event_paranoid` | `CAP_PERFMON` | PMUs visible in the container |
|---|---|---|---|---:|---|---|
| EPYC 7452 | Zen 2 | not run: package install stalled, access checked by hand | — | 4 | no | `cpu`, `power`, `ibs`, `msr` (no `amd_df`, no `amd_l3`) |
| Ryzen 5 7600 | Zen 4 | `0x19 / 0x61` → Zen 4 ✓ | 7.0.0-43 | 4 | no | `cpu`, `power`, `power_core` (no `amd_umc`) |
| Ryzen 9 9950X | Zen 5 | `0x1a / 0x44` → Zen 5 ✓ | 6.8.0-151 | 4 | no | `cpu`, `power` (no `amd_umc`) |

The tools stopped at the first `perf_event_open` with the permission hint from `src/pmu.rs` ([17](17-permissions-and-capabilities.md)). A reference load from `examples/membench` ran fine (read / write / copy: 53.5 / 28.6 / 53.7 GB/s on the Zen 4 box, 50.0 / 31.7 / 47.8 GB/s on Zen 5). There was no amd-pcm reading to compare it with.

**VMs** (`vastai/kvm:ubuntu_terminal`): EPYC 7K62, Ryzen 9 7950X and Ryzen 9 9950X hosts. Two VMs were still booting after more than 6 minutes; they were destroyed and replaced, so six were rented in total. SSH was refused on all six. Registering a key through the API returned:

```
team_ssh_keys_not_supported
```

**File transfer** to the containers: `scp` failed because the images have no `sftp-server` (recent OpenSSH `scp` uses the SFTP protocol by default). The source tree was copied with `tar` over `ssh` instead.

## Root cause

Three independent blocks, any one of which is enough to stop the validation:

```mermaid
flowchart TD
    G["Goal: run amd-pcm on Zen 2 / 4 / 5"] --> T{"Vast.ai instance type"}
    T -- "Docker container" --> C1["Host kernel: perf_event_paranoid = 4"]
    C1 --> C2["Container: no CAP_PERFMON / CAP_SYS_ADMIN"]
    C2 --> C3["perf_event_open: EACCES for core, power"]
    T -- "Docker container" --> C4["Host kernel: amd_uncore not loaded"]
    C4 --> C5["no amd_df / amd_umc / amd_l3 PMU at all"]
    T -- "Docker container" --> C6["/dev/cpu/*/msr absent"]
    C6 --> C7["MSR fallback impossible"]
    C3 --> R1["Result: detection only, 0 counters"]
    C5 --> R1
    C7 --> R1
    T -- "KVM VM" --> V1["SSH keys injected only from the personal key list at creation"]
    V1 --> V2["API key is a team key: team_ssh_keys_not_supported"]
    V2 --> V3["onstart / env key injection: no effect"]
    V3 --> R2["Result: no shell on any VM"]
    T -- "KVM VM" --> V4["KVM virtualises the core PMU only"]
    V4 --> R3["Even with SSH: IPC / GHz testable, memory bandwidth and L3 not"]
```

- **Container policy.** The host decides whether a container may use `perf_event_open`. With `paranoid=4` and no capability in the container, every counter is refused. The tool cannot work around this.
- **Missing driver.** `amd_df`, `amd_umc_N` and `amd_l3` are registered by the host kernel's `amd_uncore` driver. A container shares the host kernel, so if the host has not loaded the module, those PMUs do not exist inside any container on that host.
- **VM access.** Vast.ai VMs take SSH keys only from the account's personal key list when the VM is created. A team API key cannot add personal keys, and putting the key in the onstart script or the environment had no effect.
- **VM PMU.** KVM gives guests a virtual core PMU. It does not pass uncore PMUs (DF, UMC, L3) through to guests, so a VM can never validate memory bandwidth, which is the main feature.

## Fix

Not fixed. Nothing in amd-pcm can unblock these environments. The test still produced two code fixes and one documentation change:

| Commit | Change |
|---|---|
| `30b3732` | Empty `f64` sums printed `-0.0` when every PMU was blocked ([15](15-negative-zero-in-output.md)) |
| `1889bb5` | The permission hint named `amd-pcm-memory` even in the sensor server. It now names the running binary and mentions container policy ([17](17-permissions-and-capabilities.md)) |
| `b431b65`, `d186ac0` | `docs/23-cloud-platform-test-log.md` test log. Zen 2 detection marked as "not observed" because the probe never ran there |

What would close this issue, in order of value (from the test report):

1. **Bare metal with root** on any Zen 2/4/5 machine (a rented dedicated EPYC or Ryzen server), with `modprobe amd_uncore`. This validates every counter, including `amd_umc` on Zen 4/5.
2. **A personal Vast.ai API key**, or the test public key added to the personal account's SSH keys. This unlocks VMs, which can check core IPC, effective GHz and the start-up paths, but not memory bandwidth or L3.
3. A container is enough only on a host that loads `amd_uncore` and runs the container `--privileged` or with `--cap-add PERFMON`. None of the Vast.ai hosts tested did.

## Evidence

![What each test environment exposes](assets/18-environment-matrix.svg)

| Environment | Core PMU | `amd_df` / `amd_umc` | `amd_l3` | RAPL `power` | MSR | IOMMU PMU | SSH |
|---|---|---|---|---|---|---|---|
| Dev host, bare metal (5965WX, Zen 3) | yes | `amd_df` | yes | yes | yes (root) | `amd_iommu_0..3` | local |
| Vast Docker container (Zen 2/4/5) | visible, **blocked** | **absent** | **absent** | visible, **blocked** | **absent** | **absent** | yes |
| Vast KVM VM | not tested | not exposed by KVM | not exposed by KVM | not tested | not tested | not tested | **refused** |

Dev host PMU list, for comparison (`ls /sys/bus/event_source/devices/`, 2026-12-05):

```
amd_df  amd_iommu_0  amd_iommu_1  amd_iommu_2  amd_iommu_3  amd_l3  breakpoint  cpu  ibs_fetch  ibs_op
kprobe  msr  power  power_core  software  tracepoint  uprobe
```

Run summary from [`docs/reports/2026-11-26-cloud-platform-test-report.html`](reports/2026-11-26-cloud-platform-test-report.html):

| Item | Value |
|---|---|
| Machines rented | 3 containers + 6 VMs (2 VMs replaced after hung boots) |
| Zen generation detected | 2 of 2 probed (Zen 4 `0x19/0x61`, Zen 5 `0x1a/0x44`). Zen 2 not observed |
| Counters readable | 0 of 3 containers |
| VMs reachable over SSH | 0 of 6 |
| Cost | about $0.24 (credit $74.72 → $74.48) |
| Instances left running | 0 |

## How to check it yourself

On any candidate machine, before spending time on a full run:

```sh
cat /proc/sys/kernel/perf_event_paranoid             # need <= 0, or CAP_PERFMON / root
ls /sys/bus/event_source/devices/                    # need amd_df (Zen 2/3) or amd_umc_N (Zen 4/5), amd_l3, power
grep -E 'CapEff|CapBnd' /proc/self/status            # decode with: capsh --decode=<hex>
ls /dev/cpu/0/msr 2>&1                               # MSR fallback (root + msr module)
lsmod | grep amd_uncore                              # on the host, not visible from a container
systemd-detect-virt                                  # "none" = bare metal, "kvm" = core PMU only, "docker" = host policy

# Copy the tree when scp fails for lack of sftp-server
tar czf - --exclude=target . | ssh -p PORT root@HOST 'mkdir -p amd-pcm && tar xzf - -C amd-pcm'
# or: scp -O (legacy SCP protocol) if the remote has scp but no sftp-server

./target/release/amd-pcm-memory -topo                # detection works without privilege
sudo ./target/release/amd-pcm-memory 1 -i=3          # the real test
```

## Related

- [`docs/23-cloud-platform-test-log.md`](23-cloud-platform-test-log.md), the cross-platform test log
- [`docs/reports/2026-11-26-cloud-platform-test-report.html`](reports/2026-11-26-cloud-platform-test-report.html), the full report
- Commits `b431b65`, `d186ac0`, `956de9b` (test log and report), `30b3732`, `1889bb5` (fixes found by the test)
- [15 · Negative zero in output](15-negative-zero-in-output.md), [17 · Permissions and capabilities](17-permissions-and-capabilities.md)
- [README support matrix](../README.md#support-matrix)
