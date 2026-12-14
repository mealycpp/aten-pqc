#include <hls_stream.h>
#include <ap_int.h>
#include <ap_axi_sdata.h>

typedef ap_uint<64> u64;
typedef ap_axiu<64, 0, 0, 0> axis64_t;

// resource-lean rotate
static u64 rol(u64 x, int n) {
#pragma HLS INLINE off
    return (x << n) | (x >> (64 - n));
}

// Keccak-f[1600] permutation, 24 rounds (resource-lean)
static void keccakf1600(u64 s[25]) {
#pragma HLS INLINE off

    static const u64 RC[24] = {
        0x0000000000000001ULL, 0x0000000000008082ULL,
        0x800000000000808aULL, 0x8000000080008000ULL,
        0x000000000000808bULL, 0x0000000080000001ULL,
        0x8000000080008081ULL, 0x8000000000008009ULL,
        0x000000000000008aULL, 0x0000000000000088ULL,
        0x0000000080008009ULL, 0x000000008000000aULL,
        0x000000008000808bULL, 0x800000000000008bULL,
        0x8000000000008089ULL, 0x8000000000008003ULL,
        0x8000000000008002ULL, 0x8000000000000080ULL,
        0x000000000000800aULL, 0x800000008000000aULL,
        0x8000000080008081ULL, 0x8000000000008080ULL,
        0x0000000080000001ULL, 0x8000000080008008ULL
    };

    static const int R[25] = {
         0,  1, 62, 28, 27,
        36, 44,  6, 55, 20,
         3, 10, 43, 25, 39,
        41, 45, 15, 21,  8,
        18,  2, 61, 56, 14
    };

    // Pi destination index for idx = x + 5*y
    static const int PI[25] = {
         0, 10, 20,  5, 15,
        16,  1, 11, 21,  6,
         7, 17,  2, 12, 22,
        23,  8, 18,  3, 13,
        14, 24,  9, 19,  4
    };

    for (int round = 0; round < 24; round++) {
        u64 C[5], D[5];
        u64 B[25];

        // Theta
        for (int x = 0; x < 5; x++) {
            C[x] = s[x] ^ s[x + 5] ^ s[x + 10] ^ s[x + 15] ^ s[x + 20];
        }
        for (int x = 0; x < 5; x++) {
            int xm1 = (x == 0) ? 4 : (x - 1);
            int xp1 = (x == 4) ? 0 : (x + 1);
            D[x] = C[xm1] ^ rol(C[xp1], 1);
        }
        for (int y = 0; y < 5; y++) {
            for (int x = 0; x < 5; x++) {
                s[x + 5*y] ^= D[x];
            }
        }

        // Rho + Pi
        for (int idx = 0; idx < 25; idx++) {
            B[PI[idx]] = rol(s[idx], R[idx]);
        }

        // Chi
        for (int y = 0; y < 5; y++) {
            int row = 5*y;
            for (int x = 0; x < 5; x++) {
                int x1 = (x == 4) ? 0 : (x + 1);
                int x2 = (x >= 3) ? (x - 3) : (x + 2);
                u64 b0 = B[row + x];
                u64 b1 = B[row + x1];
                u64 b2 = B[row + x2];
                s[row + x] = b0 ^ ((~b1) & b2);
            }
        }

        // Iota
        s[0] ^= RC[round];
    }
}

extern "C" void keccak_lane1(
    hls::stream<axis64_t>& in_s,
    hls::stream<axis64_t>& out_s,
    unsigned int nstates
) {
#pragma HLS INTERFACE axis port=in_s
#pragma HLS INTERFACE axis port=out_s
#pragma HLS INTERFACE s_axilite port=nstates bundle=CTRL
#pragma HLS INTERFACE s_axilite port=return  bundle=CTRL

    for (unsigned int k = 0; k < nstates; k++) {
        u64 st[25];

        for (int i = 0; i < 25; i++) {
            axis64_t w = in_s.read();
            st[i] = (u64)w.data;
        }

        keccakf1600(st);

        for (int i = 0; i < 25; i++) {
            axis64_t w;
            w.data = st[i];
            w.keep = 0xFF;
            w.strb = 0xFF;

            // ✅ FIX: assert TLAST only once per *entire batch*
            w.last = ((k == (nstates - 1)) && (i == 24)) ? 1 : 0;

            out_s.write(w);
        }
    }
}
