#!/usr/bin/env python3
"""alloc_hold.py — Stage 1 helper: load the ring bitstream ONCE, allocate the
four DMA buffers (CMA, via pynq), write their PHYSICAL addresses to
addrs.json, then hold them (sleep) so the Rust worker can map them via
/dev/mem. Run as root, keep it running in a second shell:
    sudo -E /usr/local/share/pynq-venv/bin/python3 alloc_hold.py
"""
import json, time, numpy as np
from pynq import Overlay, allocate
import os, sys
BIT = sys.argv[1] if len(sys.argv) > 1 else "/home/xilinx/aten/fpga/ring_v1/aten_ring_v1_1e.bit"
ov = Overlay(BIT)
D = 1024
ring = allocate(shape=(D*8,), dtype=np.uint64)
pay  = allocate(shape=(D*8,), dtype=np.uint64)
out  = allocate(shape=((D+1)*4,), dtype=np.uint64)
cpl  = allocate(shape=(512,), dtype=np.uint64)
for b in (ring, pay, out, cpl): b[:] = 0; b.flush()
addrs = {"ring": ring.device_address, "pay": pay.device_address,
         "out": out.device_address, "cpl": cpl.device_address}
json.dump(addrs, open("addrs.json", "w"))
print("bitstream loaded; buffers held:", {k: hex(v) for k, v in addrs.items()},
      flush=True)
print("addrs.json written — now run the Rust worker in another shell. Ctrl+C here releases.", flush=True)
while True: time.sleep(3600)
