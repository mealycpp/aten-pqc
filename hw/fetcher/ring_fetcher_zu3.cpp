// ring_fetcher_zu3.cpp — ATEN descriptor-ring engine v1.1e (r7: area diet + control loops unpipelined)
// r6:    identical logic to r5; implementation cost reduced — 32-bit control
//        addressing (all lane/distributor addresses fit in 32 bits), 32-bit
//        transaction counters inside the loops (widened to the 64-bit ABI
//        outputs at return), minimal ctrlbus adapter (single outstanding
//        read, no bursts: the control path is polled register access).
// r7:    PIPELINE off on every control/confirmation loop (Vitis HLS 2022.2
//        auto-pipelines small loops, replicating the AXI request/compare
//        datapath per iteration); the data-movement loops fd/so/co keep
//        PIPELINE II=1. Solution must use config_rtl -reset control.
// v1.1e: three-phase group dispatch — PROGRAM all slots, CONFIRM all slots by
//        value read-back, START all lanes, then STREAM. v1.1d read LANE_CTRL
//        (never written) and derived ap_start from (rb & 0) | 1 == 1: a delay,
//        not a dependency and not a completion proof; AXI read and write
//        channels are independent. Read-back confirms that the REQUIRED
//        register state is visible at the slave before START; when the
//        previous value already equals the requested value, that state is
//        already sufficient (state correctness, not per-write completion).
//        Confirmation timeouts FAIL CLOSED (error signature, no start). Lane
//        A_BYTES/OUT_BYTES are confirmed once per doorbell before any group.
//        last_mode advances only after confirmation (= last mode known to
//        have landed). Residual: the distributor's per-batch mode write is an
//        ARM EVENT; a value read-back cannot prove a new arm when old == new.
//        v1.1e arms first and confirms all lane state before any start or
//        beat, which only increases the arm's settling opportunity; the
//        rigorous fix is a distributor epoch/ack register (v1.2, distributor
//        RTL). TSTRB set; ring_depth power-of-two, head and pending
//        validated; zero-depth padding contract; counters are TRANSACTION
//        counts (ABI names retained).
// v1.1d: ITERATIONS->ap_start "dependence edge" via a LANE_CTRL read (see above)
// v1.1c: distributor mode regs restored to per-group (arm semantics)
// v1.1b: register-write minimization — constants once per doorbell, mode
//        regs on change only, no read-back.
// v1.1:  out_off authoritative (v1.0 seq fallback removed — slot-0 bug),
//        activity counters exposed on CTRL.
// Target: keccak_lane1 wrapper block design, AUP-ZU3, Vivado/Vitis HLS 2022.2
//
// Integration contract (grounded in the open project, Sept 12 2026):
//   s_axi CTRL   -> ps8_0_axi_periph (new M port): doorbell + config
//   m_axi gmem   -> S_AXI_HPC0_FPD (or HPC1): descriptors/payloads/results,
//                   COHERENT via CCI — no software cache maintenance
//   m_axi ctrl   -> new SI on ps8_0_axi_periph: writes distributor mode regs
//                   (0xA001_0000 + 0x10/0x18/0x20/0x28) and lane regs
//                   (bases 0x8001_0000, 0xA002/3/4_0000 + LANE_* offsets)
//   m_axis out_s -> axis_distributor_4la_1.s_axis   (takes DMA MM2S seat)
//   s_axis in_s  <- axis_data_fifo_5.M_AXIS         (takes DMA S2MM seat)
//
// ABI: head is a ring index in [0, ring_depth); tail = head + n UNWRAPPED
//      (the driver supplies head + n, n a multiple of 4, n <= ring_depth);
//      only physical descriptor addressing is masked by ring_depth - 1.
//      cyc_ceremony / beats_collected: ABI names retained; they count
//      control/data bus events (one per C-level transaction, stalls not
//      counted), NOT elapsed cycles. Error signatures in cyc_ceremony:
//        0xFFFFFFFFFFFFFFFF  E_ARGS            (ring_depth/head/tail invalid)
//        0xFFFFFFFFFFFFFFFE  E_CONFIRM_TIMEOUT (per-group lane state never read back)
//        0xFFFFFFFFFFFFFFFD  E_CONST_TIMEOUT   (per-doorbell lane constants never read back)
//      After any error signature the fetcher has returned without completing
//      the batch; the driver must fail the request and recover the node.
//
// Writes/group: 12 fixed (4 dist + 4 ITERS + 4 START) + up to 8 on mode
// change; reads/group: >= 16 (confirm-land); per doorbell: 8 constant writes
// + >= 8 confirm reads.
//
// COSIM NOTE: depth=224 (gmem, u64 words) and depth=320 (ctrl, u32 words)
// mirror tb_ring.cpp's GMEM/CTRL array sizes exactly — cosim's wrapper
// allocates from these. Depth does not affect the synthesized RTL.
//
// Lane register map = the deployed contract driven daily by
// khepri_4lane_api.py; VERIFY against shake256_chain_axis_1lane's _hw.h
// before synthesis and adjust the five offsets below if they differ.
//
// Descriptor GROUP (one 4-lane batch) = 4 x 64-byte descriptors, spec v0.1
// fields; group dispatch: arm distributor + program lanes, confirm, start,
// stream concatenated payloads, collect 128-byte result packet, write back,
// bump completion counter. depth -> LANE_ITERS (composes on this kernel).

#include <ap_axi_sdata.h>
#include <hls_stream.h>
#include <cstdint>

typedef ap_axiu<64, 0, 0, 0> axiw_t;

#define OUT_BYTES        32
#define DESC_WORDS       8
#define CONFIRM_SPINS    64          // bounded read-back attempts per confirm

// distributor (base configured at runtime via s_axilite)
#define DIST_MODE0       0x10
#define DIST_MODE_STEP   0x08
// lane offsets — VERIFY vs shake256_chain_axis_1lane _hw.h
#define LANE_CTRL        0x00
#define LANE_A_BYTES     0x10
#define LANE_B_BYTES     0x18
#define LANE_OUT_BYTES   0x20
#define LANE_ITERS       0x28
#define LANE_MODE        0x30

// error signatures (cyc_ceremony)
#define E_ARGS             0xFFFFFFFFFFFFFFFFull
#define E_CONFIRM_TIMEOUT  0xFFFFFFFFFFFFFFFEull
#define E_CONST_TIMEOUT    0xFFFFFFFFFFFFFFFDull

struct Desc {
    uint32_t seq;
    uint32_t mode;      // 0 CHAIN, 1 MERGE_CHAIN
    uint32_t depth;     // -> LANE_ITERS
    uint32_t in_off;
    uint32_t in_len;    // 32 or 64
    uint32_t out_off;
};

static Desc unpack(const uint64_t w[DESC_WORDS]) {
#pragma HLS INLINE
    Desc d;
    d.seq    = (uint32_t)(w[0] & 0xFFFFFFFFu);
    d.mode   = (uint32_t)((w[0] >> 32) & 0xFFu);
    d.depth  = (uint32_t)((w[0] >> 48) & 0xFFFFu);
    d.in_off = (uint32_t)(w[1] & 0xFFFFFFFFu);
    d.in_len = (uint32_t)((w[1] >> 32) & 0xFFFFFFFFu);
    d.out_off= (uint32_t)(w[4] & 0xFFFFFFFFu);
    return d;
}

extern "C" void ring_fetcher_zu3(
    volatile uint64_t *gmem,         // HPC0 coherent view of DDR
    volatile uint32_t *ctrl,         // control-network master (byte addr /4)
    hls::stream<axiw_t> &out_s,      // -> distributor s_axis
    hls::stream<axiw_t> &in_s,       // <- collector fifo
    uint64_t ring_base,              // descriptor ring, 64B descriptors
    uint64_t payload_base,
    uint64_t out_base,
    uint64_t compl_addr,             // u64 completion counter (groups done)
    uint64_t dist_base,              // 0xA0010000
    uint64_t lane_base0,             // 0x80010000
    uint64_t lane_base1,             // 0xA0020000
    uint64_t lane_base2,             // 0xA0030000
    uint64_t lane_base3,             // 0xA0040000
    uint32_t ring_depth,             // descriptors: power of two, multiple of 4
    uint32_t head,                   // first DESCRIPTOR index, in [0, ring_depth)
    uint32_t tail,                   // head + n, UNWRAPPED (n multiple of 4)
    uint64_t *cyc_ceremony,          // ABI name retained; OUT: counted control/data
                                     // bus transactions (not elapsed cycles), or
                                     // an error signature (see header)
    uint64_t *beats_collected,       // OUT: result beats collected
    uint32_t *groups_done            // OUT: groups retired this doorbell
) {
#pragma HLS INTERFACE s_axilite port=cyc_ceremony bundle=CTRL
#pragma HLS INTERFACE s_axilite port=beats_collected  bundle=CTRL
#pragma HLS INTERFACE s_axilite port=groups_done  bundle=CTRL
#pragma HLS INTERFACE m_axi     port=gmem  offset=slave bundle=gmem \
    depth=224 max_read_burst_length=64 max_write_burst_length=16 \
    num_read_outstanding=4
#pragma HLS INTERFACE m_axi     port=ctrl  offset=slave bundle=ctrlbus \
    depth=320 max_read_burst_length=1 max_write_burst_length=1 \
    num_read_outstanding=1 num_write_outstanding=2
#pragma HLS INTERFACE axis      port=out_s
#pragma HLS INTERFACE axis      port=in_s
#pragma HLS INTERFACE s_axilite port=ring_base    bundle=CTRL
#pragma HLS INTERFACE s_axilite port=payload_base bundle=CTRL
#pragma HLS INTERFACE s_axilite port=out_base     bundle=CTRL
#pragma HLS INTERFACE s_axilite port=compl_addr   bundle=CTRL
#pragma HLS INTERFACE s_axilite port=dist_base    bundle=CTRL
#pragma HLS INTERFACE s_axilite port=lane_base0   bundle=CTRL
#pragma HLS INTERFACE s_axilite port=lane_base1   bundle=CTRL
#pragma HLS INTERFACE s_axilite port=lane_base2   bundle=CTRL
#pragma HLS INTERFACE s_axilite port=lane_base3   bundle=CTRL
#pragma HLS INTERFACE s_axilite port=ring_depth   bundle=CTRL
#pragma HLS INTERFACE s_axilite port=head         bundle=CTRL
#pragma HLS INTERFACE s_axilite port=tail         bundle=CTRL
#pragma HLS INTERFACE s_axilite port=return       bundle=CTRL

    // 32-bit control addressing: every lane/distributor register lives below
    // 4 GiB (0x8001_0000, 0xA00x_0000); narrowing the bases once removes a
    // 64-bit adder and a 64-bit 4:1 mux from every ctrl access below.
    const uint32_t lane_base[4] = {(uint32_t)lane_base0, (uint32_t)lane_base1,
                                   (uint32_t)lane_base2, (uint32_t)lane_base3};
    const uint32_t dist_lo = (uint32_t)dist_base;
    uint64_t completed = gmem[compl_addr >> 3];
    uint32_t idx = head;
    uint32_t c_cer = 0, c_exe = 0;    // TRANSACTION counters (32-bit in-loop,
    uint32_t g_done = 0;              // widened to the 64-bit ABI at return):
                                      // one tick per C-level bus event; stalls
                                      // not counted

    // CONTRACT: ring_depth power of two and multiple of 4; head in
    // [0, ring_depth); tail - head is a multiple of 4 and at most ring_depth
    // (see ABI note). depth==0 is reserved for padding descriptors (executed
    // as ONE hash, disposable result); a semantic zero-depth chain H^0(x)=x
    // never reaches this engine; padding descriptors are well-formed 32-byte
    // one-iteration CHAIN jobs (in_len==0 would starve a lane and deadlock).
    uint32_t pending = tail - head;
    if (ring_depth == 0u || (ring_depth & 3u) != 0u ||
        (ring_depth & (ring_depth - 1u)) != 0u ||
        head >= ring_depth ||
        (pending & 3u) != 0u || pending > ring_depth) {
        *cyc_ceremony = E_ARGS;
        *beats_collected = 0; *groups_done = 0;
        return;
    }

    // Per-doorbell lane constants, CONFIRM-LANDED before any group; fail closed.
    uint32_t last_mode[4];
    consts: for (int k = 0; k < 4; k++) {
#pragma HLS PIPELINE off
        uint32_t lb = lane_base[k];
        ctrl[(lb + LANE_A_BYTES) >> 2]   = 32u;
        ctrl[(lb + LANE_OUT_BYTES) >> 2] = OUT_BYTES;
        c_cer += 2;
        bool ok0 = false;
    landed0: for (int t = 0; t < CONFIRM_SPINS; t++) {
#pragma HLS PIPELINE off
#pragma HLS LOOP_TRIPCOUNT min=1 max=64
            uint32_t ra = ctrl[(lb + LANE_A_BYTES) >> 2];
            uint32_t ro = ctrl[(lb + LANE_OUT_BYTES) >> 2];
            c_cer += 2;
            if (ra == 32u && ro == OUT_BYTES) { ok0 = true; break; }
        }
        if (!ok0) {
            *cyc_ceremony = E_CONST_TIMEOUT;
            *beats_collected = 0; *groups_done = 0;
            return;                                   // never start after a timeout
        }
        last_mode[k] = 0xFFFFFFFFu;    // force first-group mode programming
    }

groups: while (idx != tail) {
#pragma HLS LOOP_TRIPCOUNT min=4 max=4096
        Desc d[4];
    fetch_descs: for (int k = 0; k < 4; k++) {
            uint64_t w[DESC_WORDS];
            uint64_t dbase =
                (ring_base + ((uint64_t)((idx + k) & (ring_depth - 1))
                              * 64)) >> 3;
        fd: for (int i = 0; i < DESC_WORDS; i++) {
#pragma HLS PIPELINE II=1
                w[i] = gmem[dbase + i];
                c_cer++;
            }
            d[k] = unpack(w);
        }

        // PHASE A — PROGRAM all four slots (distributor arm first, then lanes).
        uint32_t it[4], bb[4]; bool chg[4];
    progA: for (int k = 0; k < 4; k++) {
#pragma HLS PIPELINE off
            uint32_t lb = lane_base[k];
            it[k]  = (d[k].depth == 0u) ? 1u : d[k].depth;
            bb[k]  = (d[k].mode == 0u) ? 0u : 32u;
            chg[k] = (d[k].mode != last_mode[k]);
            // distributor mode reg EVERY group: the RTL distributor treats the
            // write as its per-batch arm (v1.1b change-only -> hang)
            ctrl[(dist_lo + DIST_MODE0 + k * DIST_MODE_STEP) >> 2] = d[k].mode;
            c_cer++;
            if (chg[k]) {
                ctrl[(lb + LANE_B_BYTES) >> 2] = bb[k];
                ctrl[(lb + LANE_MODE) >> 2]    = d[k].mode;
                c_cer += 2;
            }
            ctrl[(lb + LANE_ITERS) >> 2] = it[k];
            c_cer++;
        }

        // PHASE B — CONFIRM all four slots by value read-back; fail closed.
    progB: for (int k = 0; k < 4; k++) {
#pragma HLS PIPELINE off
            uint32_t lb = lane_base[k];
            uint32_t da = (dist_lo + DIST_MODE0 + k * DIST_MODE_STEP) >> 2;
            bool ok = false;
        landed: for (int t = 0; t < CONFIRM_SPINS; t++) {
#pragma HLS PIPELINE off
#pragma HLS LOOP_TRIPCOUNT min=1 max=64
                uint32_t r_d = ctrl[da];
                uint32_t r_m = ctrl[(lb + LANE_MODE)    >> 2];
                uint32_t r_b = ctrl[(lb + LANE_B_BYTES) >> 2];
                uint32_t r_i = ctrl[(lb + LANE_ITERS)   >> 2];
                c_cer += 4;
                if (r_d == d[k].mode && r_m == d[k].mode &&
                    r_b == bb[k] && r_i == it[k]) { ok = true; break; }
            }
            if (!ok) {
                *cyc_ceremony = E_CONFIRM_TIMEOUT;
                *beats_collected = (uint64_t)c_exe; *groups_done = g_done;
                return;                                   // never start after a timeout
            }
            if (chg[k]) last_mode[k] = d[k].mode;         // last mode KNOWN to have landed
        }

        // PHASE C — START all four lanes, only now.
    progC: for (int k = 0; k < 4; k++) {
#pragma HLS PIPELINE off
            ctrl[(lane_base[k] + LANE_CTRL) >> 2] = 0x01u;   // ap_start
            c_cer++;
        }

        // PHASE D — stream concatenated payloads (distributor slices per mode)
    stream_out: for (int k = 0; k < 4; k++) {
            uint64_t pbase = (payload_base + d[k].in_off) >> 3;
            uint32_t nw = d[k].in_len >> 3;
        so: for (uint32_t i = 0; i < nw; i++) {
#pragma HLS PIPELINE II=1
#pragma HLS LOOP_TRIPCOUNT min=4 max=8
                axiw_t beat;
                beat.data = gmem[pbase + i];
                beat.keep = 0xFF;
                beat.strb = 0xFF;
                beat.last = (k == 3) && (i == nw - 1);
                out_s.write(beat);
                c_cer++;
            }
        }

        // collect 4 x 32 B result packet, write back per descriptor
    collect: for (int k = 0; k < 4; k++) {
            uint64_t obase = (out_base + (uint64_t)d[k].out_off) >> 3;
        co: for (int i = 0; i < OUT_BYTES / 8; i++) {
#pragma HLS PIPELINE II=1
                axiw_t beat = in_s.read();
                gmem[obase + i] = beat.data;
                c_exe++;
            }
        }

        completed++;
        g_done++;
        gmem[compl_addr >> 3] = completed;   // coherent — host just reads
        idx += 4;
    }
    *cyc_ceremony = (uint64_t)c_cer;
    *beats_collected  = (uint64_t)c_exe;
    *groups_done  = g_done;
}
