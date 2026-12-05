# 07 · Validating NIC bandwidth

**Type:** problem · **Status:** fixed in `e88a5d4` (validation method) · **Area:** scripts/validation, io / netdev · **Affects:** confidence in CPU↔NIC numbers; wired NICs and RDMA remain unvalidated

## TL;DR

The only NIC with a link on the validation host is a Wi-Fi 6 AX200 on PCIe Gen2 x1. The first attempt compared curl's average rate with amd-pcm-iio's per-interval rates over windows that did not line up, and the bursty Wi-Fi traffic made them disagree by about 3×. The working method runs the transfer as a child of `amd-pcm-iio -- cmd` and compares bytes integrated over the whole run with the payload curl moved. Download came out 5.3 % above payload (TCP/IP headers) and upload 0.5 % above, with no disagreement flags.

## Symptom

Attempt 1 failed in three ways:

| Problem | Observed |
|---|---|
| Upload endpoint rejected the test body | a 2 GB POST was refused after 0.2 s, so almost nothing was sent |
| First download URL (Cloudflare) | HTTP 403 |
| Rates over mismatched windows | curl average 10.3 MB/s vs amd-pcm-iio 3.6 MB/s |

The NIC inventory explains why only one adapter could be tested (`amd-pcm-iio -topo`):

| BDF | Device | Link | State |
|---|---|---|---|
| 24:00.0, 24:00.1 | Intel X550 10 GbE | G3x4 | no cable (speed −1) |
| 25:00.0 | Intel Wi-Fi 6 AX200 (`wlp37s0`) | G2x1, 0.5 GB/s | default route, tested |

## Root cause

curl's average covers only the time data was flowing, from its own start to its own end. The tool's samples were taken over a fixed window that started and stopped at different times, and Wi-Fi throughput comes in bursts with idle gaps. Dividing different byte counts by different durations produced different "rates" even though both sources were counting the same packets.

```mermaid
sequenceDiagram
    participant S as validation script
    participant I as amd-pcm-iio -json 0.5
    participant C as child sh -c curl
    participant N as netdev wlp37s0 and IOMMU
    S->>I: start with -nic -dev=25:00.0
    I->>N: baseline counters
    I->>C: spawn child command
    loop every 0.5 s
        I->>N: read rx/tx bytes, IOMMU requests
        I-->>S: JSON line (rate x interval_s)
    end
    C-->>I: exit (payload size written to a file)
    I->>N: final sample
    I-->>S: exit with the child's exit code
    S->>S: sum(rate x interval_s) vs curl payload
```

Running the transfer as the child of the monitor makes both windows identical: sampling starts before the first byte and ends after the last. Comparing integrated bytes instead of average rates removes the dependence on burst timing.

## Fix

`nic_scenario()` in `scripts/validation/iio_validate.py`:

```python
# scripts/validation/iio_validate.py
p = subprocess.run([IIO, "-json", "-nic", f"-dev={bdf}", "0.5", "--", "sh", "-c", xfer],
                   capture_output=True, text=True)
snaps = [json.loads(l) for l in p.stdout.splitlines() if l.startswith("{")]
payload = sum(float(x) for x in open(res).read().split())
key = "d2h_mbs" if direction == "rx" else "h2d_mbs"
tool_bytes = sum((d[key] or 0) * 1e6 * s["interval_s"] for s in snaps for d in s["devices"] if d["bdf"] == bdf)
reqs = sum((d["iommu_requests_per_s"] or 0) * s["interval_s"] for s in snaps for d in s["devices"] if d["bdf"] == bdf)
```

* Download: `curl --max-time 12` from `https://proof.ovh.net/files/10Gb.dat`, payload from `%{size_download}`.
* Upload: three 100 MB POSTs of `/dev/zero` to `https://speed.cloudflare.com/__up`, payload from `%{size_upload}` (small enough bodies to be accepted).
* NIC direction mapping: rx = device writes host memory = `d2h`, tx = device reads host memory = `h2d`.

## Evidence

![Bytes over the whole transfer: download 395.6 MB payload vs 416.6 MB measured, upload 300.0 MB vs 301.6 MB](assets/07-nic-integrated-bytes.svg)

| Run (25:00.0, Wi-Fi AX200) | Duration | curl payload | amd-pcm-iio bytes | Difference | Avg rate | IOMMU requests | Wire B/request | Flagged intervals |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| download (rx, d2h) | 12.0 s | 395.6 MB | 416.6 MB | +5.3 % | 34.7 MB/s | 7,818,217 | 53.3 | 0 |
| upload (tx, h2d) | 11.9 s | 300.0 MB | 301.6 MB | +0.5 % | 25.3 MB/s | 3,833,037 | 78.7 | 0 |

The tool counts netdev bytes, which include TCP/IP headers, so it is expected to read slightly above the HTTP payload. Download at +5.3 % is consistent with TCP/IP header overhead. Upload read only +0.5 % over payload; why the tx overhead is smaller was not investigated. The IOMMU cross-check (device bytes must fit under `C × 128 B` + 15 %) never fired; the low bytes per request reflects descriptor and header DMA ([06](06-bytes-per-iommu-request.md)).

## How to check it yourself

```sh
BDF=$(basename $(readlink -f /sys/class/net/$(ip route show default | awk '{print $5; exit}')/device))
sudo ./target/release/amd-pcm-iio -json -nic -dev=$BDF 0.5 -- \
  sh -c "curl -s -o /dev/null --max-time 12 -w '%{size_download}' https://proof.ovh.net/files/10Gb.dat > payload.txt" \
  | grep '^{' > nic.jsonl
jq -s --arg b "$BDF" '[.[] | .interval_s as $t | .devices[] | select(.bdf == $b) | (.d2h_mbs // 0) * 1e6 * $t] | add' nic.jsonl
cat payload.txt    # curl payload in bytes; expect the jq sum a few % higher

sudo scripts/validation/iio_validate.py --nic-only    # both directions, results in the "nic" rows
```

**Untested:** the X550 10 GbE ports (no cable), any 25/100 GbE NIC, and RDMA / InfiniBand counters (`port_xmit_data`, `port_rcv_data`). Wi-Fi at ~35 MB/s does not exercise the higher-rate paths.

## Related

* `scripts/validation/iio_validate.py` (`nic_scenario`), `src/io/netdev.rs`, `src/io/mod.rs` (`fuse`, NIC branch), `src/pcie.rs` (port speed capacity)
* Commits `e88a5d4` (validation harness), `012789b` (netdev source), `10ac36f` (validation results in docs/20-amd-pcm-iio-guide.md)
* [docs/20-amd-pcm-iio-guide.md § Validation](20-amd-pcm-iio-guide.md#validation)
* [12 · Accuracy window misalignment](12-accuracy-window-misalignment.md) (the same window problem for amd-pcm-memory)
* [06 · Bytes per IOMMU request](06-bytes-per-iommu-request.md), [02 · IOMMU counts have no direction](02-iommu-counts-have-no-direction.md), [04 · Idle GPU link downtraining](04-idle-gpu-link-downtraining.md)
