# Build

Tools: Vivado and Vitis HLS **2022.2**; Rust stable; a PYNQ image on the
AUP-ZU3 boards.

The evaluated bitstream is in `hw/bitstream/` and needs no rebuild:

| File | Size | MD5 |
|---|---|---|
| `aten_ring_v1_1e.bit` | 5,568,792 bytes | `0a740d859763eaf1e23070e606db7e2a` |
| `aten_ring_v1_1e.hwh` | | |

## Fetcher (Vitis HLS)

1. Create a solution for `xczu3eg-sfvc784-2-e` at 3.0 ns with
   `hw/fetcher/ring_fetcher_zu3.cpp` as source and `tb_ring.cpp` as testbench.
2. Set `config_rtl -reset control`.
3. Run C simulation, synthesis and C/RTL co-simulation, then export the IP.

The control and confirmation loops carry `PIPELINE off`; the data loops keep
`II=1`. Leave both as written: Vitis HLS 2022.2 pipelines small loops by
default, which copies the AXI request and compare logic per iteration.

## Block design (Vivado)

1. Add the fetcher to the lane block design:
   - `s_axi CTRL` to a new master port on `ps8_0_axi_periph`;
   - `m_axi gmem` to `S_AXI_HPC0_FPD`;
   - `m_axi ctrlbus` to a new slave port on `ps8_0_axi_periph`;
   - `out_s` to the distributor's `s_axis`, and the collector FIFO's `M_AXIS` to `in_s`.
2. After any IP upgrade, re-assign the seven control addresses in the
   Address Editor for the fetcher's `ctrlbus`: the distributor at
   `0xA001_0000` and the lanes at `0x8001_0000`, `0xA002_0000`, `0xA003_0000`
   and `0xA004_0000`, plus the fetcher's own CTRL and the gmem DDR range.
3. Generate the bitstream and copy the `.bit` and `.hwh` together, with the
   same base name.

## Software

```
cd sw/atend
cargo build --release --locked
./target/release/atend selftest     # simulation, no boards needed
```

On each board, put the bitstream at the path `alloc_hold.py` expects (or
pass it as the first argument), build `atend` under `/home/xilinx/atend`, and
install `atend-worker.service`.
