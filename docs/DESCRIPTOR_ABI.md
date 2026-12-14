# Descriptor ring ABI (fetcher v1.1e)

The host and the fabric share three buffers in DDR and one register block.
The fetcher reaches DDR through `m_axi gmem` on **S_AXI_HPC0_FPD**, which is
coherent through the CCI, so the host does no cache maintenance.

## Buffers

| Buffer | Contents |
|---|---|
| Ring | `ring_depth` descriptors of 64 bytes (8 × u64). `ring_depth` is a power of two and a multiple of 4. |
| Payload | Job inputs, addressed by each descriptor's `in_off`. |
| Output | 32-byte results, written at each descriptor's `out_off`. |
| Completion | One u64 counter of groups retired, at `compl_addr`. |

## Descriptor layout

| Word | Bits | Field | Meaning |
|---|---|---|---|
| w0 | 31:0 | `seq` | Sequence number |
| w0 | 39:32 | `mode` | 0 = CHAIN, 1 = MERGE_CHAIN |
| w0 | 63:48 | `depth` | Iteration count, written to the lane's `ITERS` |
| w1 | 31:0 | `in_off` | Input offset in the payload buffer |
| w1 | 63:32 | `in_len` | Input length, 32 or 64 bytes |
| w4 | 31:0 | `out_off` | Output offset in the output buffer |
| w2, w3, w5–w7 | | reserved | Written as zero |

Four consecutive descriptors form one **group**, one batch for the four
lanes. A batch shorter than four is padded with zero-depth descriptors.

## Doorbell

The host writes the configuration registers once, then rings the doorbell
by starting the fetcher with `head` and `tail`:

- `head` is a descriptor index in `[0, ring_depth)`.
- `tail = head + n`, **unwrapped**, with `n` a multiple of 4 and `n ≤ ring_depth`.
  Only the physical address is masked by `ring_depth − 1`.

| CTRL argument | Role |
|---|---|
| `ring_base`, `payload_base`, `out_base`, `compl_addr` | Physical addresses of the four buffers |
| `dist_base`, `lane_base0..3` | Control addresses of the distributor and the four lanes |
| `ring_depth`, `head`, `tail` | The batch to run |
| `cyc_ceremony`, `beats_collected`, `groups_done` | Outputs, read after the fetcher returns |

## Dispatch, per group

1. **Program** the distributor's mode registers and every lane's `ITERS` and `MODE`.
2. **Confirm** each register by value read-back, at most 64 attempts each.
3. **Start** all four lanes.
4. **Stream** the concatenated payloads through the distributor, collect the
   128-byte result packet, write the four results, and increment the
   completion counter.

The lane constants (`A_BYTES`, `OUT_BYTES`) are written and confirmed once
per doorbell, before the first group. Mode registers are written only when
the mode changes.

## Outputs and errors

`cyc_ceremony` and `beats_collected` count bus transactions, not cycles.
`groups_done` is the number of groups retired by this doorbell. If a check
fails, the fetcher returns without starting a lane and writes an error
signature to `cyc_ceremony`:

| Value | Name | Cause |
|---|---|---|
| `0xFFFFFFFFFFFFFFFF` | `E_ARGS` | `ring_depth`, `head` or `tail` invalid |
| `0xFFFFFFFFFFFFFFFE` | `E_CONFIRM_TIMEOUT` | A group's lane state never read back |
| `0xFFFFFFFFFFFFFFFD` | `E_CONST_TIMEOUT` | The per-doorbell lane constants never read back |

After any error signature the driver fails the request and recovers the node.

## Lane register offsets

| Offset | Register |
|---|---|
| `0x00` | `CTRL` |
| `0x10` | `A_BYTES` |
| `0x18` | `B_BYTES` |
| `0x20` | `OUT_BYTES` |
| `0x28` | `ITERS` |
| `0x30` | `MODE` |

Distributor mode registers start at `0x10`, one per slot, `0x08` apart.
