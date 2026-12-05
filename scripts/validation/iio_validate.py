#!/usr/bin/env python3
"""Accuracy validation for amd-pcm-iio (run as root on the machine under test).

For each scenario it starts a known PCIe load, samples `amd-pcm-iio -json` over the steady
part of the run and compares each device/direction with the load generator's own rate.

  GPU load : target/gpu_copy (examples/gpu_copy.cu), pinned cudaMemcpyAsync loops
  NIC load : HTTP download/upload with curl (wire bytes measured by curl itself)
  DRAM     : amd-pcm-memory -json during pure H2D / D2H (how the DF counters see DMA)

Usage: sudo scripts/validation/iio_validate.py [--quick] [--out target/iio_validation.json]
"""
import json, os, subprocess, sys, time, threading

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
IIO = os.path.join(ROOT, "target/release/amd-pcm-iio")
MEM = os.path.join(ROOT, "target/release/amd-pcm-memory")
COPY = os.path.join(ROOT, "target/gpu_copy")
ENV = dict(os.environ, CUDA_DEVICE_ORDER="PCI_BUS_ID")
RUN_S = 14          # load duration
WARM_S = 2.5        # skip before sampling
SAMPLES = 7         # 1 s samples kept from the steady window
DL_URL = "https://proof.ovh.net/files/10Gb.dat"
UL_URL = "https://speed.cloudflare.com/__up"


def gpu_bdfs():
    out = subprocess.run(["nvidia-smi", "--query-gpu=index,pci.bus_id,name", "--format=csv,noheader"],
                         capture_output=True, text=True, check=True).stdout
    res = []
    for line in out.strip().splitlines():
        i, bus, name = [x.strip() for x in line.split(",")]
        res.append((int(i), "0000:" + bus.split(":", 1)[1].lower(), name))
    return res


SKIP = 2            # first samples dropped: NVML auto mode needs ~2 s to pick its source


def sample_iio(args, n=SAMPLES):
    p = subprocess.run([IIO, "-json", f"-i={n + SKIP}"] + args, capture_output=True, text=True)
    return [json.loads(l) for l in p.stdout.splitlines() if l.startswith("{")][SKIP:]


def avg_dev(snaps, bdf, key):
    vals = [d[key] for s in snaps for d in s["devices"] if d["bdf"] == bdf and d[key] is not None]
    return sum(vals) / len(vals) if vals else None


def run_gpu(loads):
    """loads: [(cuda_idx, mode)] → per load: bench rates; plus iio snapshots."""
    procs = [subprocess.Popen([COPY, str(i), m, str(RUN_S)], stdout=subprocess.PIPE, text=True, env=ENV)
             for i, m in loads]
    time.sleep(WARM_S)
    snaps = sample_iio(["-gpu"])
    res = []
    for p in procs:
        out = p.communicate()[0]
        kv = dict(x.split("=") for x in out.split())
        res.append({"h2d": float(kv["h2d_GBps"]) * 1000, "d2h": float(kv["d2h_GBps"]) * 1000})
    return res, snaps


def err(tool, bench):
    if tool is None:
        return None
    if bench < 50:  # idle direction: report absolute MB/s instead of %
        return None
    return (tool - bench) / bench * 100.0


def gpu_scenario(name, loads, gpus):
    bench, snaps = run_gpu(loads)
    rows = []
    for (idx, mode), b in zip(loads, bench):
        bdf = [g[1] for g in gpus if g[0] == idx][0]
        gname = [g[2] for g in gpus if g[0] == idx][0]
        th, td = avg_dev(snaps, bdf, "h2d_mbs"), avg_dev(snaps, bdf, "d2h_mbs")
        req = avg_dev(snaps, bdf, "iommu_requests_per_s")
        rows.append({
            "bdf": bdf, "gpu": gname, "mode": mode,
            "bench_h2d": b["h2d"], "bench_d2h": b["d2h"], "tool_h2d": th, "tool_d2h": td,
            "err_h2d_pct": err(th, b["h2d"]), "err_d2h_pct": err(td, b["d2h"]),
            "idle_leak_mbs": max([(th or 0) if b["h2d"] < 50 else 0, (td or 0) if b["d2h"] < 50 else 0]),
            "bytes_per_request": ((b["h2d"] + b["d2h"]) * 1e6 / req) if req else None,
            "disagree": any(d["disagree"] for s in snaps for d in s["devices"] if d["bdf"] == bdf),
        })
    rc = {}
    for s in snaps:
        for r in s["roots"]:
            rc.setdefault(r["root"], []).append(r["total_mbs"])
    print(f"  {name}: " + "; ".join(
        f"{r['bdf'][5:]} {r['mode']} h2d {r['bench_h2d']:.0f}/{(r['tool_h2d'] or 0):.0f} d2h {r['bench_d2h']:.0f}/{(r['tool_d2h'] or 0):.0f}"
        for r in rows), flush=True)
    return {"name": name, "rows": rows, "roots": {k: sum(v) / len(v) for k, v in rc.items()}}


def nic_scenario(direction, bdf):
    """Transfer through the default-route NIC under `amd-pcm-iio -- cmd` and compare the
    bytes the tool integrated over the whole run with the payload curl moved (netdev bytes
    include TCP/IP headers, so the tool is expected ~3-6% above the payload)."""
    res = "/tmp/amd-pcm-nic-bytes.txt"
    if direction == "rx":
        xfer = f"curl -s -o /dev/null --max-time 12 -w '%{{size_download}}\\n' {DL_URL} > {res}"
    else:
        xfer = (f": > {res}; for i in 1 2 3; do head -c 100000000 /dev/zero | curl -s -o /dev/null "
                f"--max-time 12 -w '%{{size_upload}}\\n' -X POST --data-binary @- {UL_URL} >> {res}; done")
    p = subprocess.run([IIO, "-json", "-nic", f"-dev={bdf}", "0.5", "--", "sh", "-c", xfer],
                       capture_output=True, text=True)
    snaps = [json.loads(l) for l in p.stdout.splitlines() if l.startswith("{")]
    payload = sum(float(x) for x in open(res).read().split())
    key = "d2h_mbs" if direction == "rx" else "h2d_mbs"
    tool_bytes = sum((d[key] or 0) * 1e6 * s["interval_s"] for s in snaps for d in s["devices"] if d["bdf"] == bdf)
    reqs = sum((d["iommu_requests_per_s"] or 0) * s["interval_s"] for s in snaps for d in s["devices"] if d["bdf"] == bdf)
    secs = sum(s["interval_s"] for s in snaps)
    row = {"direction": direction, "payload_bytes": payload, "tool_bytes": tool_bytes, "seconds": secs,
           "tool_vs_payload_pct": (tool_bytes - payload) / payload * 100 if payload else None,
           "avg_mbs": tool_bytes / secs / 1e6 if secs else None,
           "iommu_requests": reqs, "wire_bytes_per_iommu_request": tool_bytes / reqs if reqs else None,
           "disagree_intervals": sum(1 for s in snaps for d in s["devices"] if d["bdf"] == bdf and d["disagree"])}
    print(f"  NIC {direction}: payload {payload/1e6:.1f} MB, tool {tool_bytes/1e6:.1f} MB "
          f"({row['tool_vs_payload_pct']:+.1f}%) over {secs:.1f}s, {row['wire_bytes_per_iommu_request'] or 0:.0f} B/IOMMU request, "
          f"{row['disagree_intervals']} flagged intervals", flush=True)
    return row


def dram_scenario(idx, mode):
    p = subprocess.Popen([COPY, str(idx), mode, str(RUN_S)], stdout=subprocess.PIPE, text=True, env=ENV)
    time.sleep(WARM_S)
    m = subprocess.run([MEM, "-json", "-i=5"], capture_output=True, text=True).stdout
    snaps = [json.loads(l) for l in m.splitlines() if l.startswith("{")][1:]
    kv = dict(x.split("=") for x in p.communicate()[0].split())
    r = sum(s["system_read_mbs"] for s in snaps) / len(snaps)
    w = sum(s["system_write_mbs"] for s in snaps) / len(snaps)
    row = {"mode": mode, "bench_h2d": float(kv["h2d_GBps"]) * 1000, "bench_d2h": float(kv["d2h_GBps"]) * 1000,
           "dram_read": r, "dram_write": w}
    print(f"  DRAM during {mode}: bench up {row['bench_h2d']:.0f} down {row['bench_d2h']:.0f} | DF read {r:.0f} write {w:.0f}", flush=True)
    return row


def overhead():
    """CPU time of a 30-sample amd-pcm-iio run (all sources on)."""
    p = subprocess.Popen([IIO, "-silent", "-i=30"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    _, _, ru = os.wait4(p.pid, 0)
    return ru


def main():
    quick = "--quick" in sys.argv
    if "--nic-only" in sys.argv:
        nic = subprocess.run(["sh", "-c", "readlink -f /sys/class/net/$(ip route show default | awk '{print $5; exit}')/device"],
                             capture_output=True, text=True).stdout.strip().rsplit("/", 1)[-1]
        out = os.path.join(ROOT, "target/iio_validation.json")
        res = json.load(open(out))
        res["nic"] = [nic_scenario(d, nic) for d in ("rx", "tx")]
        json.dump(res, open(out, "w"), indent=1)
        return
    out = sys.argv[sys.argv.index("--out") + 1] if "--out" in sys.argv else os.path.join(ROOT, "target/iio_validation.json")
    gpus = gpu_bdfs()
    res = {"host": open("/proc/cpuinfo").read().split("model name")[1].split(":")[1].split("\n")[0].strip(),
           "kernel": os.uname().release, "gpus": [{"idx": i, "bdf": b, "name": n} for i, b, n in gpus],
           "gpu": [], "nic": [], "dram": []}
    print("== single GPU, each direction", flush=True)
    targets = gpus[:2] if quick else gpus
    for i, _, _ in targets:
        for mode in ("h2d", "d2h", "bidir"):
            res["gpu"].append(gpu_scenario(f"gpu{i} {mode}", [(i, mode)], gpus))
    print("== concurrent", flush=True)
    res["gpu"].append(gpu_scenario("same RC: 41 h2d + 42 d2h", [(1, "h2d"), (2, "d2h")], gpus))
    if not quick:
        for mode in ("h2d", "d2h", "bidir"):
            res["gpu"].append(gpu_scenario(f"all 5 GPUs {mode}", [(i, mode) for i, _, _ in gpus], gpus))
        res["gpu"].append(gpu_scenario("mixed 5", [(0, "d2h"), (1, "h2d"), (2, "d2h"), (3, "bidir"), (4, "h2d")], gpus))
    print("== NIC (default route)", flush=True)
    nic = subprocess.run(["sh", "-c", "readlink -f /sys/class/net/$(ip route show default | awk '{print $5; exit}')/device"],
                         capture_output=True, text=True).stdout.strip().rsplit("/", 1)[-1]
    res["nic_bdf"] = nic
    for d in ("rx", "tx"):
        try:
            res["nic"].append(nic_scenario(d, nic))
        except Exception as e:  # network may be unavailable
            print(f"  NIC {d} skipped: {e}")
    print("== DRAM view of DMA", flush=True)
    for mode in ("h2d", "d2h", "bidir"):
        res["dram"].append(dram_scenario(1, mode))
    print("== overhead", flush=True)
    t0 = time.time()
    r = overhead()
    wall = time.time() - t0
    res["overhead"] = {"wall_s": wall, "cpu_s": r.ru_utime + r.ru_stime, "cpu_pct_of_one_core": (r.ru_utime + r.ru_stime) / wall * 100}
    print(f"  {res['overhead']['cpu_pct_of_one_core']:.2f}% of one core", flush=True)
    json.dump(res, open(out, "w"), indent=1)
    print("wrote", out)


if __name__ == "__main__":
    main()
