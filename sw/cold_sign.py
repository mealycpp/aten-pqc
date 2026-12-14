#!/usr/bin/env python3
"""cold_sign.py — the COLD dispatch baseline for one signature, measured in
the frozen ATEN instantiation so it is comparable with every other rung.

The cold path is what the published pair prototype did: every four-job batch
pays a fresh remote process, a driver import, and a full bitstream download.
Here the same signature's job list is executed that way, batch by batch.

Run ON THE BOARD, with the worker stopped so the PL is free:

    sudo systemctl stop atend-worker
    sudo -E /usr/local/share/pynq-venv/bin/python3 cold_sign.py --w 2 --h 6 --batches 4
    sudo systemctl start atend-worker

--batches N limits how many batches are actually executed cold (default: all).
With a limit, the per-batch cost is measured directly and the full-signature
figure is reported as measured-per-batch x batch-count, labelled PROJECTED.
Nothing is projected when --batches is omitted.
"""
from __future__ import annotations

import argparse
import hashlib
import math
import statistics
import subprocess
import sys
import time

BIT = "/home/xilinx/aten/fpga/ring_v1/aten_ring_v1_1d.bit"


def shake(b: bytes) -> bytes:
    return hashlib.shake_256(b).digest(32)


def idx32(tag: bytes, *ints) -> bytes:
    b = tag.ljust(8, b"\0")
    for v in ints:
        b += int(v).to_bytes(8, "big")
    return b.ljust(32, b"\0")[:32]


def chain_params(bits):
    n_msg = math.ceil(256 / bits)
    steps = (1 << bits) - 1
    chk = max(1, math.ceil((n_msg * steps).bit_length() / bits))
    return steps, n_msg + chk


def digits(md, bits, n_msg, n_chk, steps):
    val = int.from_bytes(md, "big")
    mask = (1 << bits) - 1
    d = [(val >> max(0, 256 - (i + 1) * bits)) & mask for i in range(n_msg)]
    chk = sum(steps - x for x in d)
    d += [(chk >> (bits * (n_chk - 1 - i))) & mask for i in range(n_chk)]
    return d


# one cold batch: a fresh interpreter that loads the overlay and runs 4 jobs
WORKER = r'''
import sys, json, numpy as np, time
sys.path.insert(0, "/home/xilinx/overlay_test/api")
from pynq import Overlay, allocate
from khepri_4lane_api import FourLaneShakeAPI, HashMode, LaneJob
req = json.loads(sys.stdin.read())
t0 = time.perf_counter()
api = FourLaneShakeAPI()                     # downloads the bitstream
jobs = [LaneJob(mode=HashMode.MERGE_CHAIN if j["m"] else HashMode.CHAIN,
                iterations=j["it"], a=bytes.fromhex(j["a"]),
                b=bytes.fromhex(j["b"])) for j in req["jobs"]]
res = api.run_jobs(jobs)
print(json.dumps({"t_ms": (time.perf_counter() - t0) * 1000,
                  "out": [r.hex() for r in res]}))
'''


def cold_batch(jobs):
    p = subprocess.run(
        ["/usr/local/share/pynq-venv/bin/python3", "-c", WORKER],
        input=__import__("json").dumps({"jobs": jobs}),
        capture_output=True, text=True)
    if p.returncode != 0:
        print(p.stderr[-800:], file=sys.stderr)
        raise SystemExit("cold batch failed — is the worker stopped?")
    return __import__("json").loads(p.stdout.strip().splitlines()[-1])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--w", type=int, default=2)
    ap.add_argument("--h", type=int, default=6)
    ap.add_argument("--batches", type=int, default=0)
    ap.add_argument("--seed", default="ATEN-campaign")
    a = ap.parse_args()

    seed = shake(a.seed.encode())
    steps, p = chain_params(a.w)
    n_msg = math.ceil(256 / a.w)
    md = shake(seed + shake(b"cold") + (0).to_bytes(8, "big"))
    ds = digits(md, a.w, n_msg, p - n_msg, steps)

    # the signature's job list in the frozen instantiation: p fused
    # derive-and-chain jobs + h auth-node jobs, all MERGE_CHAIN
    jobs = [{"m": 1, "it": 1 + ds[j], "a": seed.hex(),
             "b": idx32(b"sk", 0, j).hex()} for j in range(p)]
    jobs += [{"m": 1, "it": 1, "a": seed.hex(),
              "b": idx32(b"auth", l, 1).hex()} for l in range(a.h)]
    groups = [jobs[i:i + 4] for i in range(0, len(jobs), 4)]
    while len(groups[-1]) < 4:
        groups[-1].append({"m": 0, "it": 1, "a": "00" * 32, "b": ""})

    n_exec = len(groups) if a.batches <= 0 else min(a.batches, len(groups))
    print(f"signature w={a.w} h={a.h}: {len(jobs)} jobs, {len(groups)} batches")
    print(f"executing {n_exec} of them on the COLD path "
          f"(fresh process + bitstream per batch)\n")

    times = []
    t_wall = time.perf_counter()
    for i in range(n_exec):
        r = cold_batch(groups[i])
        times.append(r["t_ms"])
        print(f"  batch {i+1}/{n_exec}: {r['t_ms']:8.1f} ms")
    wall = (time.perf_counter() - t_wall) * 1000

    med = statistics.median(times)
    print(f"\nper-batch median : {med:.1f} ms  (in-process; wall per batch "
          f"{wall/n_exec:.1f} ms including process spawn)")
    if n_exec == len(groups):
        print(f"FULL SIGNATURE, COLD PATH (measured): {wall:.0f} ms "
              f"= {wall/1000:.2f} s")
    else:
        proj = wall / n_exec * len(groups)
        print(f"FULL SIGNATURE, COLD PATH (PROJECTED from {n_exec} batches): "
              f"{proj:.0f} ms = {proj/1000:.2f} s")
        print("  -> rerun without --batches for a fully measured figure")
    print(f"energy at 9.1 W: {9.1 * (wall if n_exec == len(groups) else proj)/1000:.1f} J")


if __name__ == "__main__":
    main()
