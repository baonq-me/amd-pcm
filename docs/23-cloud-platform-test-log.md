# 23 · Cloud platform test log

**Type:** findings · **Status:** recorded 2026-11-26 (`b431b65`, `d186ac0`) · **Area:** validation / platform support · **Affects:** Zen 2 / Zen 4 / Zen 5 validation

## TL;DR

Rented Vast.ai machines (EPYC 7452, Ryzen 5 7600, Ryzen 9 9950X) could not validate the counters:
containers run with `perf_event_paranoid=4`, no `CAP_PERFMON` and no `amd_uncore`, and the KVM VMs were
unreachable with a team API key. Generation detection was correct where it ran (Zen 4, Zen 5), and the
tools failed with clear messages.

## Rented cloud machines (Vast.ai, 2026-11-26)

### Docker container instances
| CPU | Gen | Family/Model detected | Kernel | perf_event_paranoid | CAP_PERFMON | Host PMUs visible |
|-----|-----|-----------------------|--------|---------------------|-------------|-------------------|
| EPYC 7452 | Zen 2 | not run (package install stalled; access checked by hand) | — | 4 | no | cpu, power, ibs, msr (no `amd_df`, no `amd_l3`) |
| Ryzen 5 7600 | Zen 4 | 0x19 / 0x61 → Zen 4 ✓ | 7.0.0-43 | 4 | no | cpu, power, power_core (no `amd_umc`) |
| Ryzen 9 9950X | Zen 5 | 0x1a / 0x44 → Zen 5 ✓ | 6.8.0-151 | 4 | no | cpu, power (no `amd_umc`) |

Result: generation detection was correct on both machines where the probe ran, and both tools fail cleanly with actionable
messages. **No counter can be opened inside these containers.** The hosts run with `perf_event_paranoid=4`,
the containers have no `CAP_PERFMON`/`CAP_SYS_ADMIN`, `/dev/cpu/*/msr` is absent, and the host kernels
have not loaded `amd_uncore` (no DF/UMC/L3 PMUs). This is a host-policy limit, not a tool bug.

Bugs found and fixed: empty float sums printed `-0.0`, and the permission hint named the wrong binary.

### KVM VM instances
VMs (`vastai/kvm:ubuntu_terminal`) give full root and their own kernel, but SSH keys are injected only from
the account's personal key list at creation time. With a team API key no personal key can be added, so
the VMs were unreachable. KVM also virtualises only the core PMU, so DF/UMC/L3 uncore counters would not
be available in a VM anyway. Core IPC would be testable there; memory bandwidth would not.

### What real Zen 2/4/5 validation needs
Bare metal, or a host where we control the kernel: `modprobe amd_uncore`, `perf_event_paranoid <= 0`
(or CAP_PERFMON), plus root for the MSR backend. A container is enough only if it runs `--privileged` or
with `--cap-add PERFMON` on such a host.


## Related

- [18 · Rented cloud machines block the counters](18-cloud-test-machines-block-counters.md), the
  problem write-up with diagrams
- [11 · Zen generation detection](11-zen-generation-detection.md), [15 · `-0.0` in output](15-negative-zero-in-output.md),
  [17 · Permissions](17-permissions-and-capabilities.md)
- Report: [reports/2026-11-26-cloud-platform-test-report.html](reports/2026-11-26-cloud-platform-test-report.html)
