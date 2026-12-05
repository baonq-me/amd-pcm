# 04 · Idle GPUs downtrain their PCIe link

**Type:** problem · **Status:** fixed in `4df8bd4` · **Area:** pcie / amd-pcm-iio · **Affects:** link capacity, bar scaling, `util` %, `amd_pcm_pcie_link_*` metrics

## TL;DR

An idle NVIDIA GPU drops its PCIe link to Gen1 (2.5 GT/s) to save power and retrains to Gen4 when traffic starts. If capacity came from sysfs `current_link_speed`, an idle Gen4 x16 GPU would be rated at 4.0 GB/s instead of 31.5 GB/s, and utilisation would be wrong by up to 8× as soon as it woke up. amd-pcm takes capacity from the best link the device and its upstream port can both do, and caps NICs at their port speed.

## Symptom

On the idle validation host, sysfs reports the current link far below the maximum for every GPU:

| Device | `current_link_speed` / width | `max_link_speed` / width | Capacity from current link | Capacity from max link |
|---|---|---|---:|---:|
| 01:00.0 RTX A3000 | 2.5 GT/s x16 (Gen1) | 16 GT/s x16 (Gen4) | 4.0 GB/s | 31.5 GB/s |
| 41:00.0 RTX 4090 | 5.0 GT/s x16 (Gen2) at the time of this run, 2.5 GT/s when fully idle | 16 GT/s x16 | 8.0 GB/s | 31.5 GB/s |
| 42:00.0 RTX A3000 | 2.5 GT/s x16 | 16 GT/s x16 | 4.0 GB/s | 31.5 GB/s |
| 61:00.0 RTX A3000 | 2.5 GT/s x16 | 16 GT/s x16 | 4.0 GB/s | 31.5 GB/s |
| 62:00.0 RTX A3000 | 2.5 GT/s x16 | 16 GT/s x16 | 4.0 GB/s | 31.5 GB/s |

A single-GPU H2D copy on these cards runs at about 24.7 GB/s. Against a 4.0 GB/s "capacity" that would be shown as 618 % utilisation; against 31.5 GB/s it is 78 %.

## Root cause

Link power management lowers the negotiated link speed while the GPU is idle. `current_link_speed` is a snapshot of that negotiated state, so it changes with load. Capacity has to be a stable property of the slot, and a device can also sit in a slot (or behind a bridge) that is slower than the device itself.

```mermaid
flowchart TD
    A["sysfs device dir, e.g. 0000:41:00.0"] --> B["current_link_speed/width: 2.5 GT/s x16 when idle"]
    A --> C["max_link_speed/width: 16 GT/s x16"]
    A --> D["parent bridge 0000:40:01.1 max_link: 16 GT/s x16"]
    B -. "not used for capacity" .-> X["would give 4.0 GB/s"]
    C --> E["cap_link = min(device max, upstream port max)"]
    D --> E
    E --> F["Gen4 x16 = 16 GT/s x 16 x 128/130 / 8 = 31.5 GB/s per direction"]
    F --> G{"NIC with a port that has link?"}
    G -- yes --> H["capacity = min(link, sum of port speeds)"]
    G -- no --> I["capacity = link"]
```

Encoding: 8b/10b up to Gen2 (×0.8), 128b/130b from Gen3, ~242/256 for Gen6 FLIT. The capacity is per direction, since PCIe is full duplex; `util` uses the busier direction.

## Fix

`src/pcie.rs` keeps the current link for display but computes capacity from `cap_link`, the per-field minimum of the device's and its parent bridge's maximum link:

```rust
// src/pcie.rs, discover_with()
link: link_at(&dir, "current"),
max_link: link_at(&dir, "max"),
cap_link: {
    let mine = link_at(&dir, "max");
    let up = real.parent().and_then(|p| link_at(p, "max"));
    match (mine, up) {
        (Some(a), Some(b)) => Some(Link {
            gts: a.gts.min(b.gts),
            width: a.width.min(b.width),
        }),
        (a, b) => a.or(b),
    }
},
```

```rust
// src/pcie.rs
pub fn capacity_bps(&self) -> Option<f64> {
    let link = self
        .cap_link
        .or(self.link)
        .map(|l| l.bytes_per_sec())
        .filter(|v| *v > 0.0);
    let port = self.port_speed_mbps.map(|m| m as f64 * 1e6 / 8.0);
    match (link, port) {
        (Some(l), Some(p)) => Some(l.min(p)),
        (a, b) => a.or(b),
    }
}
```

`port_speed_mbps` is the sum of `/sys/class/net/<if>/speed` over the function's netdevs that have link (speed > 0). The X550 ports have no cable (speed −1) and the Wi-Fi adapter does not report a speed, so both fall back to the link.

## Evidence

`amd-pcm-iio -topo` on the idle host (no root needed). The `link` column is the current link, `max` the device maximum, `capacity` comes from `cap_link`:

```
BDF           kind name                       root     iommu  mode       link     max     capacity   numa  netdev/rdma
0000:01:00.0  GPU  RTX A3000 Mobile           0000:00  ivhd3  translated G1x16    G4x16   31.5 GB/s  -
0000:24:00.0  NIC  Ethernet Controller X550   0000:20  ivhd2  translated G3x4     G3x4    3.9 GB/s   -     enp36s0f0
0000:24:00.1  NIC  Ethernet Controller X550   0000:20  ivhd2  translated G3x4     G3x4    3.9 GB/s   -     enp36s0f1
0000:25:00.0  NIC  Wi-Fi 6 AX200              0000:20  ivhd2  translated G2x1     G2x1    0.5 GB/s   -     wlp37s0
0000:41:00.0  GPU  GeForce RTX 4090           0000:40  ivhd1  translated G2x16    G4x16   31.5 GB/s  -
0000:42:00.0  GPU  RTX A3000 Mobile           0000:40  ivhd1  translated G1x16    G4x16   31.5 GB/s  -
0000:61:00.0  GPU  RTX A3000 Mobile           0000:60  ivhd0  translated G1x16    G4x16   31.5 GB/s  -
0000:62:00.0  GPU  RTX A3000 Mobile           0000:60  ivhd0  translated G1x16    G4x16   31.5 GB/s  -
```

![Per-direction capacity from the idle current link (4.0 or 8.0 GB/s) vs from min(device max, port max) (31.5 GB/s) for the five GPUs; equal 0.5 GB/s for the Wi-Fi adapter](assets/04-capacity-current-vs-max.svg)

| Device | Upstream port (max) | Current link | Capacity from current | `cap_link` | Capacity used |
|---|---|---|---:|---|---:|
| 01:00.0 | 00:03.1 (16 GT/s x16) | G1x16 | 4.0 GB/s | G4x16 | 31.5 GB/s |
| 41:00.0 | 40:01.1 (16 GT/s x16) | G2x16 | 8.0 GB/s | G4x16 | 31.5 GB/s |
| 42:00.0 | 40:03.1 (16 GT/s x16) | G1x16 | 4.0 GB/s | G4x16 | 31.5 GB/s |
| 61:00.0 | 60:01.1 (16 GT/s x16) | G1x16 | 4.0 GB/s | G4x16 | 31.5 GB/s |
| 62:00.0 | 60:03.1 (16 GT/s x16) | G1x16 | 4.0 GB/s | G4x16 | 31.5 GB/s |
| 25:00.0 Wi-Fi | 22:03.0 (16 GT/s x1) | G2x1 | 0.5 GB/s | G2x1 (device limit) | 0.5 GB/s |

## How to check it yourself

```sh
./target/release/amd-pcm-iio -topo                           # no root needed
for d in /sys/bus/pci/devices/0000:{01,41,42,61,62}:00.0; do
  echo "$d $(cat $d/current_link_speed) x$(cat $d/current_link_width) / max $(cat $d/max_link_speed) x$(cat $d/max_link_width)"
  p=$(dirname $(readlink -f $d)); echo "  upstream $(basename $p): $(cat $p/max_link_speed) x$(cat $p/max_link_width)"
done
cargo test --lib pcie::tests::link_capacity                  # 31.508 GB/s for Gen4 x16
cargo test --test pcie_discovery                             # fake sysfs tree incl. cap_link
```

Start a copy (`CUDA_DEVICE_ORDER=PCI_BUS_ID ./target/gpu_copy 1 h2d 10 &`) and re-read `current_link_speed` for 41:00.0: it reads 16.0 GT/s while the GPU is busy.

## Related

* `src/pcie.rs` (`Link::bytes_per_sec`, `cap_link`, `capacity_bps`, `capacity_label`), `src/render/iio.rs` (bars and link gauge), `tests/pcie_discovery.rs`
* Commits `4df8bd4` (pcie discovery with link capacity), `1c5f41e` (amd-pcm-iio `-topo`)
* [docs/20-amd-pcm-iio-guide.md § Capacity](20-amd-pcm-iio-guide.md#capacity)
* [03 · NVML direction sampling](03-nvml-direction-sampling.md) (the field-counter poll bound uses this capacity), [07 · Validating NIC bandwidth](07-validating-nic-bandwidth.md)
