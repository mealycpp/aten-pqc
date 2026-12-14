#include <hls_stream.h>
#include <ap_axi_sdata.h>
#include <ap_int.h>

typedef ap_axiu<64, 0, 0, 0> axis64_t;

static const unsigned int LANES   = 4;
static const unsigned int N_WORDS = 4;

// lane order in collector:
//   in0_s <- lane0
//   in1_s <- lane1
//   in2_s <- lane2
//   in3_s <- lane3
//
// output order to DMA:
//   lane0[0..3], lane1[0..3], lane2[0..3], lane3[0..3]

extern "C" void axis_collector_4lane(
    hls::stream<axis64_t>& in0_s,
    hls::stream<axis64_t>& in1_s,
    hls::stream<axis64_t>& in2_s,
    hls::stream<axis64_t>& in3_s,
    hls::stream<axis64_t>& out_s
) {
#pragma HLS INTERFACE axis port=in0_s
#pragma HLS INTERFACE axis port=in1_s
#pragma HLS INTERFACE axis port=in2_s
#pragma HLS INTERFACE axis port=in3_s
#pragma HLS INTERFACE axis port=out_s
#pragma HLS INTERFACE ap_ctrl_none port=return

    ap_uint<64> lane_buf[LANES][N_WORDS];
#pragma HLS ARRAY_PARTITION variable=lane_buf complete dim=1
#pragma HLS ARRAY_PARTITION variable=lane_buf complete dim=2

    // Read one word from every lane each cycle
    for (unsigned int i = 0; i < N_WORDS; i++) {
#pragma HLS PIPELINE II=1
        axis64_t w0 = in0_s.read();
        axis64_t w1 = in1_s.read();
        axis64_t w2 = in2_s.read();
        axis64_t w3 = in3_s.read();

        lane_buf[0][i] = w0.data;
        lane_buf[1][i] = w1.data;
        lane_buf[2][i] = w2.data;
        lane_buf[3][i] = w3.data;
    }

    // Emit merged output in deterministic lane order
    for (unsigned int lane = 0; lane < LANES; lane++) {
        for (unsigned int i = 0; i < N_WORDS; i++) {
#pragma HLS PIPELINE II=1
            axis64_t out_w;
            out_w.data = lane_buf[lane][i];
            out_w.keep = 0xFF;
            out_w.strb = 0xFF;
            out_w.last = (lane == (LANES - 1) && i == (N_WORDS - 1)) ? 1 : 0;
            out_s.write(out_w);
        }
    }
}
