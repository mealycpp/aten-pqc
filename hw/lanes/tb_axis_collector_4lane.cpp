#include <iostream>
#include <iomanip>
#include <sstream>
#include <string>
#include <hls_stream.h>
#include <ap_axi_sdata.h>
#include <ap_int.h>

typedef ap_axiu<64, 0, 0, 0> axis64_t;

static const unsigned int LANES   = 4;
static const unsigned int N_WORDS = 4;
static const unsigned int TOTAL_WORDS = LANES * N_WORDS;

// -----------------------------------------------------------------------------
// DUT
// -----------------------------------------------------------------------------
extern "C" void axis_collector_4lane(
    hls::stream<axis64_t>& in0_s,
    hls::stream<axis64_t>& in1_s,
    hls::stream<axis64_t>& in2_s,
    hls::stream<axis64_t>& in3_s,
    hls::stream<axis64_t>& out_s
);

// -----------------------------------------------------------------------------
// Helpers
// -----------------------------------------------------------------------------
static std::string hex64(ap_uint<64> x) {
    std::ostringstream oss;
    oss << "0x"
        << std::hex << std::setw(16) << std::setfill('0')
        << (unsigned long long)x;
    return oss.str();
}

static bool check_word(
    const axis64_t& w,
    ap_uint<64> expected_data,
    bool expected_last,
    const std::string& tag
) {
    bool ok = true;

    if (w.data != expected_data) {
        std::cerr << "[ERROR] " << tag
                  << " data mismatch: got=" << hex64(w.data)
                  << " expected=" << hex64(expected_data) << "\n";
        ok = false;
    }

    if (w.keep != 0xFF) {
        std::cerr << "[ERROR] " << tag
                  << " keep mismatch: got=0x" << std::hex
                  << (unsigned)w.keep.to_uint()
                  << " expected=0xFF\n" << std::dec;
        ok = false;
    }

    if (w.strb != 0xFF) {
        std::cerr << "[ERROR] " << tag
                  << " strb mismatch: got=0x" << std::hex
                  << (unsigned)w.strb.to_uint()
                  << " expected=0xFF\n" << std::dec;
        ok = false;
    }

    if ((bool)w.last != expected_last) {
        std::cerr << "[ERROR] " << tag
                  << " last mismatch: got=" << (unsigned)w.last.to_uint()
                  << " expected=" << (expected_last ? 1 : 0) << "\n";
        ok = false;
    }

    return ok;
}

static void push_lane(
    hls::stream<axis64_t>& s,
    ap_uint<64> base,
    const bool last_pattern[N_WORDS],
    const ap_uint<8> keep_pattern[N_WORDS],
    const ap_uint<8> strb_pattern[N_WORDS]
) {
    for (unsigned int i = 0; i < N_WORDS; i++) {
        axis64_t w;
        w.data = base + i;
        w.keep = keep_pattern[i];
        w.strb = strb_pattern[i];
        w.last = last_pattern[i] ? 1 : 0;
        s.write(w);
    }
}

static bool stream_empty(
    hls::stream<axis64_t>& s,
    const std::string& name
) {
    if (!s.empty()) {
        std::cerr << "[ERROR] " << name << " still has leftover data\n";
        while (!s.empty()) {
            (void)s.read();
        }
        return false;
    }
    return true;
}

// -----------------------------------------------------------------------------
// One test case
// -----------------------------------------------------------------------------
static bool run_case(
    const std::string& name,
    const bool       lane_last[LANES][N_WORDS],
    const ap_uint<8> lane_keep[LANES][N_WORDS],
    const ap_uint<8> lane_strb[LANES][N_WORDS]
) {
    std::cout << "==== Running case: " << name << " ====\n";

    hls::stream<axis64_t> in0_s;
    hls::stream<axis64_t> in1_s;
    hls::stream<axis64_t> in2_s;
    hls::stream<axis64_t> in3_s;
    hls::stream<axis64_t> out_s;

    const ap_uint<64> BASE[LANES] = {
        0x1000000000000000ULL,
        0x2000000000000000ULL,
        0x3000000000000000ULL,
        0x4000000000000000ULL
    };

    push_lane(in0_s, BASE[0], lane_last[0], lane_keep[0], lane_strb[0]);
    push_lane(in1_s, BASE[1], lane_last[1], lane_keep[1], lane_strb[1]);
    push_lane(in2_s, BASE[2], lane_last[2], lane_keep[2], lane_strb[2]);
    push_lane(in3_s, BASE[3], lane_last[3], lane_keep[3], lane_strb[3]);

    axis_collector_4lane(in0_s, in1_s, in2_s, in3_s, out_s);

    bool ok = true;

    // Expected output order:
    // lane0[0..3], lane1[0..3], lane2[0..3], lane3[0..3]
    for (unsigned int lane = 0; lane < LANES; lane++) {
        for (unsigned int i = 0; i < N_WORDS; i++) {
            unsigned int out_idx = lane * N_WORDS + i;

            if (out_s.empty()) {
                std::cerr << "[ERROR] " << name
                          << " output ended early at out[" << out_idx << "]\n";
                return false;
            }

            axis64_t w = out_s.read();

            std::ostringstream tag;
            tag << name << " / out[" << out_idx << "]";

            ok &= check_word(
                w,
                BASE[lane] + i,
                (out_idx == (TOTAL_WORDS - 1)),
                tag.str()
            );
        }
    }

    ok &= stream_empty(out_s, name + " / out_s");
    ok &= stream_empty(in0_s, name + " / in0_s");
    ok &= stream_empty(in1_s, name + " / in1_s");
    ok &= stream_empty(in2_s, name + " / in2_s");
    ok &= stream_empty(in3_s, name + " / in3_s");

    std::cout << (ok ? "[PASS] " : "[FAIL] ") << name << "\n";
    return ok;
}

// -----------------------------------------------------------------------------
// Main
// -----------------------------------------------------------------------------
int main() {
    bool all_ok = true;

    // Case 1: normal packets
    {
        const bool lane_last[LANES][N_WORDS] = {
            {false, false, false, true},
            {false, false, false, true},
            {false, false, false, true},
            {false, false, false, true}
        };

        const ap_uint<8> lane_keep[LANES][N_WORDS] = {
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF}
        };

        const ap_uint<8> lane_strb[LANES][N_WORDS] = {
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF}
        };

        all_ok &= run_case("normal_lane_packets", lane_last, lane_keep, lane_strb);
    }

    // Case 2: weird TLAST on inputs, output TLAST must still be correct
    {
        const bool lane_last[LANES][N_WORDS] = {
            {true,  false, true,  false},
            {false, true,  false, false},
            {true,  true,  true,  true },
            {false, false, false, false}
        };

        const ap_uint<8> lane_keep[LANES][N_WORDS] = {
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF}
        };

        const ap_uint<8> lane_strb[LANES][N_WORDS] = {
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF},
            {0xFF, 0xFF, 0xFF, 0xFF}
        };

        all_ok &= run_case("incoming_tlast_ignored", lane_last, lane_keep, lane_strb);
    }

    // Case 3: weird KEEP/STRB on inputs, output must force full-width valid
    {
        const bool lane_last[LANES][N_WORDS] = {
            {false, false, false, true},
            {false, false, false, true},
            {false, false, false, true},
            {false, false, false, true}
        };

        const ap_uint<8> lane_keep[LANES][N_WORDS] = {
            {0x0F, 0x01, 0xAA, 0x00},
            {0x11, 0x22, 0x33, 0x44},
            {0xFE, 0x7F, 0x3F, 0x1F},
            {0x00, 0x80, 0x08, 0xF0}
        };

        const ap_uint<8> lane_strb[LANES][N_WORDS] = {
            {0x55, 0x66, 0x77, 0x88},
            {0x99, 0xAB, 0xCD, 0xEF},
            {0x10, 0x20, 0x40, 0x80},
            {0x01, 0x02, 0x04, 0x08}
        };

        all_ok &= run_case("keep_strb_overwritten", lane_last, lane_keep, lane_strb);
    }

    std::cout << "\n======================================\n";
    if (all_ok) {
        std::cout << "All axis_collector_4lane tests PASSED.\n";
    } else {
        std::cout << "Some axis_collector_4lane tests FAILED.\n";
    }
    std::cout << "======================================\n";

    return all_ok ? 0 : 1;
}
