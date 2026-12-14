#include <hls_stream.h>
#include <ap_axi_sdata.h>
#include <ap_int.h>
#include "keccak_perm.hpp"

typedef ap_axiu<64, 0, 0, 0> axis64_t;
typedef ap_uint<8> u8;

// Minimal API:
//   mode = 0 -> CHAIN
//       input stream = A
//       result = SHAKE(A) repeated 'iterations' times
//
//   mode = 1 -> MERGE_CHAIN
//       input stream = A followed by B
//       result = SHAKE(A||B) repeated 'iterations' times
//
// Notes:
//   - Plain merge+hash is mode=1 with iterations=1
//   - b_bytes is ignored in mode=0

static const unsigned int MODE_CHAIN       = 0;
static const unsigned int MODE_MERGE_CHAIN = 1;

static const unsigned int MAX_CHAIN_BYTES = 4096;
static const unsigned int RATE_BYTES      = 136;   // SHAKE256 rate = 1088 bits = 136 bytes
static const unsigned int DSUF            = 0x1F;  // SHAKE domain suffix

static void read_axis_bytes(
    hls::stream<axis64_t>& in_s,
    u8 buf[MAX_CHAIN_BYTES],
    unsigned int nbytes
) {
#pragma HLS INLINE off

    unsigned int full_words = nbytes >> 3;
    unsigned int tail_bytes = nbytes & 7;

    for (unsigned int i = 0; i < full_words; i++) {
#pragma HLS PIPELINE II=1
        axis64_t w = in_s.read();
        for (int b = 0; b < 8; b++) {
#pragma HLS UNROLL
            buf[(i << 3) + b] = w.data.range(8 * b + 7, 8 * b);
        }
    }

    if (tail_bytes != 0) {
#pragma HLS PIPELINE II=1
        axis64_t w = in_s.read();
        unsigned int base = full_words << 3;
        for (int b = 0; b < 8; b++) {
#pragma HLS UNROLL
            if ((unsigned int)b < tail_bytes) {
                buf[base + b] = w.data.range(8 * b + 7, 8 * b);
            }
        }
    }
}

static void write_axis_bytes(
    hls::stream<axis64_t>& out_s,
    const u8 buf[MAX_CHAIN_BYTES],
    unsigned int nbytes
) {
#pragma HLS INLINE off

    unsigned int full_words = nbytes >> 3;
    unsigned int tail_bytes = nbytes & 7;

    for (unsigned int i = 0; i < full_words; i++) {
#pragma HLS PIPELINE II=1
        axis64_t w;
        ap_uint<64> d = 0;

        for (int b = 0; b < 8; b++) {
#pragma HLS UNROLL
            d.range(8 * b + 7, 8 * b) = buf[(i << 3) + b];
        }

        w.data = d;
        w.keep = 0xFF;
        w.strb = 0xFF;
        w.last = (tail_bytes == 0 && i == (full_words - 1)) ? 1 : 0;
        out_s.write(w);
    }

    if (tail_bytes != 0) {
#pragma HLS PIPELINE II=1
        axis64_t w;
        ap_uint<64> d = 0;
        ap_uint<8>  k = 0;

        unsigned int base = full_words << 3;
        for (int b = 0; b < 8; b++) {
#pragma HLS UNROLL
            if ((unsigned int)b < tail_bytes) {
                d.range(8 * b + 7, 8 * b) = buf[base + b];
                k[b] = 1;
            }
        }

        w.data = d;
        w.keep = k;
        w.strb = k;
        w.last = 1;
        out_s.write(w);
    }
}

static void shake256_mem(
    const u8 in_buf[MAX_CHAIN_BYTES],
    unsigned int msg_bytes,
    u8 out_buf[MAX_CHAIN_BYTES],
    unsigned int out_bytes
) {
#pragma HLS INLINE off

    u64 st[25];
#pragma HLS ARRAY_PARTITION variable=st complete dim=1

    for (int i = 0; i < 25; i++) {
#pragma HLS UNROLL
        st[i] = 0;
    }

    unsigned int idx = 0;
    unsigned int remaining = msg_bytes;

    // Absorb full rate blocks
    while (remaining >= RATE_BYTES) {
        for (unsigned int lane = 0; lane < 17; lane++) {
#pragma HLS PIPELINE II=1
            u64 v = 0;
            unsigned int base = idx + (lane << 3);

            for (int b = 0; b < 8; b++) {
#pragma HLS UNROLL
                v.range(8 * b + 7, 8 * b) = in_buf[base + b];
            }

            st[lane] ^= v;
        }

        keccakf1600(st);
        idx += RATE_BYTES;
        remaining -= RATE_BYTES;
    }

    // Absorb final partial block byte-wise
    for (unsigned int i = 0; i < remaining; i++) {
#pragma HLS PIPELINE II=1
        unsigned int pos = i;
        st[pos >> 3] ^= ((u64)in_buf[idx + i]) << (8 * (pos & 7));
    }

    // SHAKE suffix + pad10*1
    st[remaining >> 3] ^= ((u64)DSUF) << (8 * (remaining & 7));
    st[(RATE_BYTES - 1) >> 3] ^= ((u64)0x80) << (8 * ((RATE_BYTES - 1) & 7));

    keccakf1600(st);

    // Squeeze byte-wise
    unsigned int produced = 0;
    while (produced < out_bytes) {
        unsigned int block_bytes = out_bytes - produced;
        if (block_bytes > RATE_BYTES) block_bytes = RATE_BYTES;

        for (unsigned int i = 0; i < block_bytes; i++) {
#pragma HLS PIPELINE II=1
            out_buf[produced + i] = st[i >> 3].range(8 * (i & 7) + 7, 8 * (i & 7));
        }

        produced += block_bytes;
        if (produced < out_bytes) {
            keccakf1600(st);
        }
    }
}

extern "C" void shake_chain_axis(
    hls::stream<axis64_t>& in_s,
    hls::stream<axis64_t>& out_s,
    unsigned int a_bytes,
    unsigned int b_bytes,
    unsigned int out_bytes,
    unsigned int iterations,
    unsigned int mode
) {
#pragma HLS INTERFACE axis port=in_s
#pragma HLS INTERFACE axis port=out_s
#pragma HLS INTERFACE s_axilite port=a_bytes     bundle=CTRL
#pragma HLS INTERFACE s_axilite port=b_bytes     bundle=CTRL
#pragma HLS INTERFACE s_axilite port=out_bytes   bundle=CTRL
#pragma HLS INTERFACE s_axilite port=iterations  bundle=CTRL
#pragma HLS INTERFACE s_axilite port=mode        bundle=CTRL
#pragma HLS INTERFACE s_axilite port=return      bundle=CTRL

    unsigned int a_len   = (a_bytes    > MAX_CHAIN_BYTES) ? MAX_CHAIN_BYTES : a_bytes;
    unsigned int b_len   = (b_bytes    > MAX_CHAIN_BYTES) ? MAX_CHAIN_BYTES : b_bytes;
    unsigned int out_len = (out_bytes  > MAX_CHAIN_BYTES) ? MAX_CHAIN_BYTES : out_bytes;
    unsigned int iters   = (iterations == 0) ? 1 : iterations;

    u8 buf0[MAX_CHAIN_BYTES];
    u8 buf1[MAX_CHAIN_BYTES];
#pragma HLS BIND_STORAGE variable=buf0 type=ram_1p impl=bram
#pragma HLS BIND_STORAGE variable=buf1 type=ram_1p impl=bram

    unsigned int cur_len = 0;

    if (mode == MODE_MERGE_CHAIN) {
        // Stream layout = A followed by B
        unsigned int merged_len = a_len + b_len;
        if (merged_len > MAX_CHAIN_BYTES) {
            merged_len = MAX_CHAIN_BYTES;
        }
        read_axis_bytes(in_s, buf0, merged_len);
        cur_len = merged_len;
    } else {
        // Default = CHAIN
        read_axis_bytes(in_s, buf0, a_len);
        cur_len = a_len;
    }

    bool src_is_buf0 = true;

    // iter 0:
    //   CHAIN       -> SHAKE(A)
    //   MERGE_CHAIN -> SHAKE(A||B)
    //
    // iter 1+:
    //   SHAKE(previous_output)
    for (unsigned int iter = 0; iter < iters; iter++) {
        if (src_is_buf0) {
            shake256_mem(buf0, cur_len, buf1, out_len);
        } else {
            shake256_mem(buf1, cur_len, buf0, out_len);
        }

        src_is_buf0 = !src_is_buf0;
        cur_len = out_len;
    }

    if (src_is_buf0) {
        write_axis_bytes(out_s, buf0, out_len);
    } else {
        write_axis_bytes(out_s, buf1, out_len);
    }
}
