# Architecture

ATEN has three layers: an orchestrator that places work, a Rust worker on
each node that owns the node's ring, and the fabric that runs it.

## The fabric (per node)

| Block | Role |
|---|---|
| Ring fetcher (`hw/fetcher`) | HLS kernel. Reads descriptors from DDR over HPC0, programs and confirms the lanes, starts them, streams payloads, writes results. 333 MHz. |
| Distributor (`hw/lanes/axis_distributor_4lane_rtl.v`) | Splits the concatenated payload stream across the four lane slots by the per-slot mode. |
| Four SHAKE-256 lanes (`hw/lanes/shake_chain_axis.cpp`) | Each runs one job: CHAIN (iterate SHAKE-256 `depth` times on 32 bytes) or MERGE_CHAIN (hash 64 bytes, then iterate). Lanes run in lockstep. |
| Collector (`hw/lanes/axis_collector_4lane.cpp`) | Gathers the four 32-byte results into one 128-byte packet back to the fetcher. |

The lanes, distributor and collector are carried over from the earlier
accelerator unchanged. Only the fetcher is new. It takes the seats the DMA
engine used to occupy, so the host writes descriptors instead of
programming a DMA transfer and every lane for each batch.

The fetcher is single-shot: one batch is in flight per doorbell. The
ring's depth lets the host prepare the next descriptors while the current
batch runs.

## The worker (per node)

`atend worker` listens for operation-level intents from the orchestrator
(operation, parameters, leaf range), expands each into hash jobs, groups
jobs of similar depth into batches of four, writes them to the ring and
rings the doorbell. Per-chain secret derivation stays inside the fabric
job, so the host never holds a derived secret.

`alloc_hold.py` loads the bitstream and holds the four DMA buffers in CMA;
the worker maps them through `/dev/mem` from `addrs.json`.

## The orchestrator

The orchestrator applies the placement rule once per operation type:

| Operation | Unit placed on a node |
|---|---|
| Signing | One whole signature |
| Key generation | A range of leaves; the root is merged once |
| Rotation | A whole tree |

Intermediate state never crosses the interconnect inside a unit, which is
what removes the cost of the earlier level-granular division.

## Tree lifecycle

A tree carries its state in its type:

```
Tree<Building> --complete--> Tree<Ready> --activate--> Tree<Active> --promote--> Tree<Exhausted>
```

`sign` exists only on `Tree<Active>`. No operation takes `Tree<Exhausted>`,
so signing with a used-up tree does not compile. Rotation pairs a signer
node with a builder node: when the active tree's remaining leaves cross a
threshold, its successor is built on the other node, and at the last leaf
promotion swaps them under a lock.

## Assurance

A node cannot audit its own output, so the orchestrator re-verifies a
sampled fraction of each node's signatures on the other node
(`ATEN_AUDIT_RATE`, 5% in the paper's campaign).
