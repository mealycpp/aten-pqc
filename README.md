<p align="center">
  <img src="docs/img/banner.png" width="100%" alt="ATEN: Adaptive Tree-Rotation and Energy-Accounted Node Orchestration for Post-Quantum Services on Heterogeneous Edge Platforms. Reconfigurable Space Computing Lab, Cal Poly Pomona. IEEE FPT 2026.">
</p>

<p align="center">
  An FPGA that hashes in microseconds can still take a second to sign.<br>
  ATEN keeps the accelerator and repairs everything above it.
</p>

<p align="center">
  <img src="docs/img/stats.png" width="100%" alt="10 microseconds per batch at the interface, down from 1.44 ms. 28 ms LMS key generation on two nodes, down from 8.97 s. 661 LMS signatures per second on two nodes, 1.98x scaling, 36 per joule. 348 of 348 hardware cells checked across LMS, XMSS and SLH-DSA.">
</p>

<p align="center">
  <sub>Reconfigurable Space Computing Lab (RSCL) · California State Polytechnic University, Pomona<br>
  Prof. Mohamed El-Hadedy · IEEE FPT 2026, Honolulu · Special session on Hardware Acceleration for Post-Quantum Cryptography</sub>
</p>

---

## The problem

On our earlier two-node accelerator for hash-based signatures, the
SHAKE-256 fabric accounted for less than 0.1% of the end-to-end time. The
rest went to programming the data path for every batch, moving
intermediate state between nodes, and running the service around it. A
faster hash core would not have changed the answer.

ATEN is the runtime and interface architecture for the stateful families
**LMS** and **XMSS** and the stateless **SLH-DSA (FIPS 205)**. Its four-lane
SHAKE-256 accelerator, at 333 MHz on Zynq UltraScale+ ZU3EG nodes, is
carried over unmodified. Every result comes from three repairs above it.

**A descriptor ring.** The host writes 64-byte job descriptors into DDR and
rings one doorbell per batch. A fetcher in the fabric reads them, programs
the lanes, confirms every register by reading it back, starts the lanes,
streams the payloads, and retires the results. Per-batch interface cost
falls from 1.44 ms to 10 µs.

**A partitioning rule.** Distribution granularity, not compute, sets the gap
to the fabric bound. Work is divided where intermediate state stops crossing
the interconnect: a signature is placed whole, key generation is split at
leaves, and a tree is the unit of rotation. Changing only where the work is
divided takes two-node key generation from 1.26 s to 28 ms.

**A typestate.** A tree's lifecycle is encoded in the Rust type system, so
once a tree is exhausted, signing with it is unrepresentable at compile
time. Rotation hands signing to a successor tree with a 4 µs service gap.

## Architecture

<p align="center">
  <img src="docs/img/arch.png" width="100%" alt="Orchestrator on the left places work across two identical nodes. On each node the ARM host runs the Rust worker, writes descriptors into a ring in DDR and rings one doorbell per batch. In the programmable logic at 333 MHz the ring fetcher programs, confirms, starts and streams four SHAKE-256 lanes through a distributor and collector.">
</p>

The orchestrator applies the placement rule once per operation type, never
per request, and sends nodes operation-level intents (operation,
parameters, leaf range) instead of serialized accelerator jobs. Each node's
Rust daemon owns its ring, groups jobs of similar depth into batches of
four, and keeps per-chain secret derivation inside the fabric so the host
never materializes a derived secret.

The fetcher is single-shot, one batch in flight, so the ring's depth serves
descriptor preparation rather than pipelining. Its dispatch has three
phases: program the distributor and every lane, confirm each register by
value read-back, then start. AXI read and write channels are independent and
the four lanes sit on interconnect branches of different depth, so a start
issued after a fixed delay could overtake a register write on the deepest
branch. A read that returns the programmed value cannot. A read-back that
fails to confirm aborts the batch with an error code instead of starting a
lane.

The ring costs little fabric: the full build uses 52.6K LUTs, 69.5K
flip-flops and 41 BRAMs on the ZU3EG and closes timing at 333 MHz with
positive slack. Details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
[docs/DESCRIPTOR_ABI.md](docs/DESCRIPTOR_ABI.md).

## Results

All numbers come from one campaign on two AUP-ZU3 boards with all four lanes
active ([results/aten_campaign_20260915T232450Z](results/aten_campaign_20260915T232450Z)).

<p align="center">
  <img src="docs/img/fig_ladder.png" width="49%" alt="Key generation, LMS w=2, h=6, across successive orchestration changes">
  <img src="docs/img/fig_scaling.png" width="49%" alt="LMS w=2 on one and two nodes: key generation versus tree height, and signing throughput versus in-flight requests">
</p>

<sub><b>Left.</b> LMS key generation (ω=2, h=6) across successive orchestration
changes; the last two rungs are the evaluated configuration. The fabric bound
is 1.9 ms on every rung; only the per-batch cost moves. <b>Right.</b> One and
two nodes: key generation against tree height with the two-node speedup, and
signing throughput against requests in flight, labelled with signatures per
joule.</sub>

| | One node | Two nodes |
|---|---|---|
| LMS key generation, h=6 | 49.1 ms | **27.5 ms** |
| LMS key generation, h=10 | 711 ms | **367 ms** |
| LMS signing throughput (ω=2, h=6) | 334 per second | **661 per second** (1.98×) |
| Signatures per joule, at saturation | 37 | 36 |
| Rotation service gap | | **4 µs** |
| Cross-node audit of 5% of signatures | | 10 of 10 accepted, 7.3 ms per check |

Power is activity-flat on these boards, so a second node is a deadline
lever, not an efficiency lever, at the measured operating points.

**Coverage.** Every single-tree LMS and XMSS standard parameter set and the
six SHAKE-based FIPS 205 SLH-DSA parameter-set structures, each signed and
verified in hardware and checked against a software model: 58 cells, three
repetitions, two boards, **348 of 348** correct.

| Median sign / verify (ms) | h=5 | h=10 | h=15 | h=20 | h=25 |
|---|---|---|---|---|---|
| LMS ω=1 | 8.1 / 5.1 | 8.9 / 5.8 | 8.6 / 5.7 | 8.6 / 5.4 | 8.8 / 6.2 |
| LMS ω=2 | 5.8 / 3.8 | 5.9 / 4.1 | 5.9 / 4.0 | 5.9 / 4.2 | 6.5 / 4.5 |
| LMS ω=4 | 4.1 / 2.5 | 4.1 / 2.5 | 4.4 / 2.5 | 4.5 / 2.4 | 4.8 / 2.7 |
| LMS ω=8 | 3.6 / 2.8 | 3.9 / 3.1 | 3.7 / 3.3 | 4.0 / 3.3 | 4.1 / 2.5 |

| | h=10 | h=16 | h=20 |
|---|---|---|---|
| XMSS ω=4 | 4.4 / 2.5 | 4.4 / 2.4 | 4.5 / 2.4 |

| | 128s | 128f | 192s | 192f | 256s | 256f |
|---|---|---|---|---|---|---|
| SLH-DSA | 10 / 12 | 21 / 26 | 12 / 14 | 23 / 27 | 15 / 17 | 21 / 25 |

The instantiation is n=32 with untweaked SHAKE-256 throughout. The
contribution is the orchestration and interface layer; no RFC or FIPS
conformance is claimed.

## Repository

```
hw/fetcher/     ring_fetcher_zu3.cpp   the descriptor-ring fetcher (Vitis HLS 2022.2, v1.1e)
                tb_ring.cpp            C/RTL co-simulation testbench
hw/lanes/       SHAKE-256 lane, four-slot distributor and collector (carried over unchanged)
hw/bitstream/   aten_ring_v1_1e.bit / .hwh   the evaluated build for the AUP-ZU3
sw/atend/       Rust orchestrator and worker daemon (campaign, worker, rotate, matrix, keygen-pair)
sw/             alloc_hold.py, atend-worker.service, cold_sign.py
results/        aten_campaign_20260915T232450Z: the paper's dataset, as CSV
docs/           architecture, descriptor ABI, build, reproduction, placement rules, baselines
paper/          the paper's figures
```

To rebuild the hardware and repeat the campaign, see
[docs/BUILD.md](docs/BUILD.md) and [docs/REPRODUCE.md](docs/REPRODUCE.md).

## Citation

```bibtex
@inproceedings{elhadedy2026aten,
  author    = {Mohamed El-Hadedy},
  title     = {{ATEN}: Adaptive Tree-Rotation and Energy-Accounted Node
               Orchestration for Post-Quantum Services on Heterogeneous
               Edge Platforms},
  booktitle = {Proceedings of the International Conference on
               Field-Programmable Technology (FPT)},
  address   = {Honolulu, HI, USA},
  year      = {2026},
  note      = {Special session on Hardware Acceleration for Post-Quantum Cryptography}
}
```

## Acknowledgments

<p align="center">
  <img src="docs/img/sponsor-neec.png" width="24%" alt="U.S. Navy NEEC">
  <img src="docs/img/sponsor-onr.png" width="24%" alt="ONR Summer Faculty Research Program">
  <img src="docs/img/sponsor-dod.png" width="24%" alt="U.S. Department of Defense">
  <img src="docs/img/sponsor-afrl.png" width="24%" alt="Air Force Research Laboratory">
</p>

This work was supported by the U.S. Navy Naval Engineering Education
Consortium (NEEC) (Grant N001742310002), the Office of Naval Research Summer
Faculty Research Program (SFRP), the U.S. Department of Defense under award
W911NF-24-1-0265, and the Air Force Research Laboratory (AFRL) under
agreement FA8650-24-2-2403. The author thanks AMD for providing the Zynq
UltraScale+ development boards used in this work. The views and conclusions
contained herein are those of the author and should not be interpreted as
necessarily representing the official policies or endorsements, either
expressed or implied, of AFRL or the U.S. Government.

---

<p align="center">
  <sub>© 2026 Mohamed El-Hadedy · Reconfigurable Space Computing Lab · Cal Poly Pomona ·
  <a href="https://github.com/mealycpp">github.com/mealycpp</a></sub>
</p>
