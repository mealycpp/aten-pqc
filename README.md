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
  <img src="docs/img/anim/aten_overview.gif" width="100%" alt="ATEN on one node: the orchestrator places work; the Rust host daemon prepares descriptors; the descriptor ring in DDR; the ring fetcher in programmable logic drives the distributor, four SHAKE-256 lanes and the collector. Inherited hardware in blue, host software in red, new in ATEN in gold.">
</p>

ATEN keeps the four-lane SHAKE-256 kernel exactly as it was and adds three
mechanisms above it: a descriptor ring with a fetcher in the fabric, a
partitioning rule that decides where work is divided, and a typestate that
governs tree rotation.

### The ring: one doorbell per batch

<p align="center">
  <img src="docs/img/anim/dma_vs_ring.gif" width="100%" alt="Sequence diagrams. Prior DMA path: the host programs lane and distributor registers, configures the DMA, waits and drains results, 1.44 ms per batch. ATEN descriptor path: the host writes descriptors for the whole wave and one doorbell; the fetcher fetches, programs, confirms, streams and retires, 10 µs per batch.">
</p>

On the earlier DMA path the host programmed every lane and the distributor,
launched the transfer, polled and drained, for every batch. With the ring the
host writes the whole wave of descriptors once and rings one doorbell; the
fetcher in the fabric does the rest.

<p align="center">
  <img src="docs/img/anim/descriptor.gif" width="100%" alt="The 64-byte descriptor: seq, mode, depth, in_off, in_len, out_off and reserved fields, with the ring in DDR filled by the host and drained by the fetcher four at a time, beside the payload and result buffers.">
</p>

One 64-byte record names one hardware job: its mode (chain or merge-chain),
its iteration depth, where its input sits and where its 32-byte result must
land. The host fills the ring in parallel across cores; the fetcher drains it
over HPC0, four records per batch. Field-level detail is in
[docs/DESCRIPTOR_ABI.md](docs/DESCRIPTOR_ABI.md).

<p align="center">
  <img src="docs/img/anim/fetcher_states.gif" width="100%" alt="Fetcher state machine: idle, fetch, program, confirm by read-back, execute, retire, with an abort path to an error code when read-back attempts are exceeded.">
</p>

The fetcher confirms every register before it starts a lane. AXI read and
write channels are independent and the four lanes sit on interconnect
branches of different depth, so a start issued after a fixed delay could
overtake a register write. A read that returns the programmed value cannot.
If read-back fails to confirm, the batch aborts with an error code instead of
starting a lane. The fetcher is single-shot, one batch in flight, and it is
cheap: the complete build, ring included, uses 52.6K LUTs, 69.5K flip-flops
and 41 BRAMs and closes at 333 MHz.

### The partitioning rule: divide where state stops crossing

<p align="center">
  <img src="docs/img/anim/two_cuts.gif" width="100%" alt="The same LMS key-generation graph cut two ways: level-granular, exposing 17,022 edges across nodes, and leaf-range, exposing only 64 leaf values.">
</p>

The same key-generation graph can be cut by dependency level, which sends
17,022 intermediate values across the interconnect, or by leaf range, which
sends 64. Nothing in the fabric changes, and two-node key generation goes
from 1.26 s to 27.5 ms.

<p align="center">
  <img src="docs/img/anim/placement_rule.gif" width="100%" alt="A balance: work moved off the node against the cost of crossing. Signatures are never split, key generation is split at leaves, a tree is the unit of rotation.">
</p>

Work moves to another node only when the work it removes outweighs the cost
of moving it. A signature is never split, key generation is split at leaves,
and a tree is the unit of rotation. The decision is made once per operation
type, never per request. See [docs/PLACEMENT.md](docs/PLACEMENT.md).

### Rotation and the typestate

<p align="center">
  <img src="docs/img/anim/rotation.gif" width="100%" alt="Timeline of adaptive tree rotation: the active tree keeps signing while its successor is built on the other node and becomes ready; at the last leaf, promotion swaps them with a 4 µs gap.">
</p>

<p align="center">
  <img src="docs/img/anim/typestate.gif" width="100%" alt="Tree lifecycle: building, ready, active, exhausted. Sign loops on active; no lifecycle operation accepts exhausted.">
</p>

A successor tree is built on the other node before the active one runs out,
so the service never waits for a build: promotion is a pointer swap with a
4 µs gap. The lifecycle lives in the Rust type system, so once a tree is
exhausted, signing with it does not compile.

### The platform

<p align="center">
  <img src="docs/img/anim/platform.gif" width="100%" alt="Two Zynq UltraScale+ ZU3EG nodes, each with a Cortex-A53 host and four SHAKE-256 lanes at 333 MHz, driven by a ClusterHAT orchestrator over operation-level intents.">
</p>

Two AUP-ZU3 boards, each a Zynq UltraScale+ ZU3EG with four lanes at 333 MHz,
driven by an orchestrator that sends operation-level intents rather than
serialized accelerator jobs. One campaign command runs every measurement
below, each result checked against a software model.

<p align="center">
  <img src="docs/img/arch.png" width="100%" alt="One node in detail: the ARM host writes descriptors into a ring in DDR and rings one doorbell per batch; in the programmable logic at 333 MHz the ring fetcher programs, confirms, starts and streams four SHAKE-256 lanes through a distributor and collector.">
</p>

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
