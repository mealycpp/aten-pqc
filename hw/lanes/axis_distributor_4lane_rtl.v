`timescale 1ns / 1ps
//////////////////////////////////////////////////////////////////////////////////
// Company: 
// Engineer: 
// 
// Create Date: 03/29/2026 11:28:39 PM
// Design Name: 
// Module Name: axis_distributor_4lane_rtl
// Project Name: 
// Target Devices: 
// Tool Versions: 
// Description: 
// 
// Dependencies: 
// 
// Revision:
// Revision 0.01 - File Created
// Additional Comments:
// 
//////////////////////////////////////////////////////////////////////////////////


module axis_distributor_4lane_rtl #
(
    parameter integer C_S_AXI_CTRL_DATA_WIDTH = 32,
    parameter integer C_S_AXI_CTRL_ADDR_WIDTH = 6
)
(
    input  wire aclk,
    input  wire aresetn,

    // -------------------------------------------------------------------------
    // AXI4-Stream input from DMA MM2S
    // -------------------------------------------------------------------------
    input  wire [63:0] s_axis_tdata,
    input  wire [7:0]  s_axis_tkeep,
    input  wire [7:0]  s_axis_tstrb,
    input  wire        s_axis_tvalid,
    output wire        s_axis_tready,
    input  wire        s_axis_tlast,

    // -------------------------------------------------------------------------
    // AXIS output 0
    // -------------------------------------------------------------------------
    output wire [63:0] m0_axis_tdata,
    output wire [7:0]  m0_axis_tkeep,
    output wire [7:0]  m0_axis_tstrb,
    output wire        m0_axis_tvalid,
    input  wire        m0_axis_tready,
    output wire        m0_axis_tlast,

    // -------------------------------------------------------------------------
    // AXIS output 1
    // -------------------------------------------------------------------------
    output wire [63:0] m1_axis_tdata,
    output wire [7:0]  m1_axis_tkeep,
    output wire [7:0]  m1_axis_tstrb,
    output wire        m1_axis_tvalid,
    input  wire        m1_axis_tready,
    output wire        m1_axis_tlast,

    // -------------------------------------------------------------------------
    // AXIS output 2
    // -------------------------------------------------------------------------
    output wire [63:0] m2_axis_tdata,
    output wire [7:0]  m2_axis_tkeep,
    output wire [7:0]  m2_axis_tstrb,
    output wire        m2_axis_tvalid,
    input  wire        m2_axis_tready,
    output wire        m2_axis_tlast,

    // -------------------------------------------------------------------------
    // AXIS output 3
    // -------------------------------------------------------------------------
    output wire [63:0] m3_axis_tdata,
    output wire [7:0]  m3_axis_tkeep,
    output wire [7:0]  m3_axis_tstrb,
    output wire        m3_axis_tvalid,
    input  wire        m3_axis_tready,
    output wire        m3_axis_tlast,

    // -------------------------------------------------------------------------
    // AXI4-Lite control
    // -------------------------------------------------------------------------
    input  wire [C_S_AXI_CTRL_ADDR_WIDTH-1:0] s_axi_ctrl_awaddr,
    input  wire                               s_axi_ctrl_awvalid,
    output reg                                s_axi_ctrl_awready,

    input  wire [C_S_AXI_CTRL_DATA_WIDTH-1:0] s_axi_ctrl_wdata,
    input  wire [(C_S_AXI_CTRL_DATA_WIDTH/8)-1:0] s_axi_ctrl_wstrb,
    input  wire                               s_axi_ctrl_wvalid,
    output reg                                s_axi_ctrl_wready,

    output reg  [1:0]                         s_axi_ctrl_bresp,
    output reg                                s_axi_ctrl_bvalid,
    input  wire                               s_axi_ctrl_bready,

    input  wire [C_S_AXI_CTRL_ADDR_WIDTH-1:0] s_axi_ctrl_araddr,
    input  wire                               s_axi_ctrl_arvalid,
    output reg                                s_axi_ctrl_arready,

    output reg  [C_S_AXI_CTRL_DATA_WIDTH-1:0] s_axi_ctrl_rdata,
    output reg  [1:0]                         s_axi_ctrl_rresp,
    output reg                                s_axi_ctrl_rvalid,
    input  wire                               s_axi_ctrl_rready
);

    // -------------------------------------------------------------------------
    // AXI-Lite register map
    //   0x10 = mode0
    //   0x18 = mode1
    //   0x20 = mode2
    //   0x28 = mode3
    //
    // mode:
    //   0 = CHAIN = 4 words
    //   1 = MERGE = 8 words
    // -------------------------------------------------------------------------
    localparam [C_S_AXI_CTRL_ADDR_WIDTH-1:0] ADDR_MODE0 = 6'h10;
    localparam [C_S_AXI_CTRL_ADDR_WIDTH-1:0] ADDR_MODE1 = 6'h18;
    localparam [C_S_AXI_CTRL_ADDR_WIDTH-1:0] ADDR_MODE2 = 6'h20;
    localparam [C_S_AXI_CTRL_ADDR_WIDTH-1:0] ADDR_MODE3 = 6'h28;

    reg [31:0] mode0_reg;
    reg [31:0] mode1_reg;
    reg [31:0] mode2_reg;
    reg [31:0] mode3_reg;

    wire write_fire = s_axi_ctrl_awvalid &&
                      s_axi_ctrl_wvalid &&
                      !s_axi_ctrl_awready &&
                      !s_axi_ctrl_wready &&
                      !s_axi_ctrl_bvalid;

    wire read_fire  = s_axi_ctrl_arvalid &&
                      !s_axi_ctrl_arready &&
                      !s_axi_ctrl_rvalid;

    integer byte_i;

    // -------------------------------------------------------------------------
    // AXI-Lite control logic
    // -------------------------------------------------------------------------
    always @(posedge aclk) begin
        if (!aresetn) begin
            mode0_reg <= 32'd0;
            mode1_reg <= 32'd0;
            mode2_reg <= 32'd0;
            mode3_reg <= 32'd0;

            s_axi_ctrl_awready <= 1'b0;
            s_axi_ctrl_wready  <= 1'b0;
            s_axi_ctrl_bresp   <= 2'b00;
            s_axi_ctrl_bvalid  <= 1'b0;

            s_axi_ctrl_arready <= 1'b0;
            s_axi_ctrl_rdata   <= {C_S_AXI_CTRL_DATA_WIDTH{1'b0}};
            s_axi_ctrl_rresp   <= 2'b00;
            s_axi_ctrl_rvalid  <= 1'b0;
        end else begin
            s_axi_ctrl_awready <= 1'b0;
            s_axi_ctrl_wready  <= 1'b0;
            s_axi_ctrl_arready <= 1'b0;

            if (s_axi_ctrl_bvalid && s_axi_ctrl_bready)
                s_axi_ctrl_bvalid <= 1'b0;

            if (s_axi_ctrl_rvalid && s_axi_ctrl_rready)
                s_axi_ctrl_rvalid <= 1'b0;

            if (write_fire) begin
                s_axi_ctrl_awready <= 1'b1;
                s_axi_ctrl_wready  <= 1'b1;
                s_axi_ctrl_bvalid  <= 1'b1;
                s_axi_ctrl_bresp   <= 2'b00;

                case (s_axi_ctrl_awaddr)
                    ADDR_MODE0: begin
                        for (byte_i = 0; byte_i < 4; byte_i = byte_i + 1)
                            if (s_axi_ctrl_wstrb[byte_i])
                                mode0_reg[byte_i*8 +: 8] <= s_axi_ctrl_wdata[byte_i*8 +: 8];
                    end

                    ADDR_MODE1: begin
                        for (byte_i = 0; byte_i < 4; byte_i = byte_i + 1)
                            if (s_axi_ctrl_wstrb[byte_i])
                                mode1_reg[byte_i*8 +: 8] <= s_axi_ctrl_wdata[byte_i*8 +: 8];
                    end

                    ADDR_MODE2: begin
                        for (byte_i = 0; byte_i < 4; byte_i = byte_i + 1)
                            if (s_axi_ctrl_wstrb[byte_i])
                                mode2_reg[byte_i*8 +: 8] <= s_axi_ctrl_wdata[byte_i*8 +: 8];
                    end

                    ADDR_MODE3: begin
                        for (byte_i = 0; byte_i < 4; byte_i = byte_i + 1)
                            if (s_axi_ctrl_wstrb[byte_i])
                                mode3_reg[byte_i*8 +: 8] <= s_axi_ctrl_wdata[byte_i*8 +: 8];
                    end

                    default: begin
                    end
                endcase
            end

            if (read_fire) begin
                s_axi_ctrl_arready <= 1'b1;
                s_axi_ctrl_rvalid  <= 1'b1;
                s_axi_ctrl_rresp   <= 2'b00;

                case (s_axi_ctrl_araddr)
                    ADDR_MODE0: s_axi_ctrl_rdata <= mode0_reg;
                    ADDR_MODE1: s_axi_ctrl_rdata <= mode1_reg;
                    ADDR_MODE2: s_axi_ctrl_rdata <= mode2_reg;
                    ADDR_MODE3: s_axi_ctrl_rdata <= mode3_reg;
                    default:    s_axi_ctrl_rdata <= 32'd0;
                endcase
            end
        end
    end

    // -------------------------------------------------------------------------
    // Stream splitter state
    // -------------------------------------------------------------------------
    reg [1:0] lane_sel;
    reg [3:0] beat_idx;

    wire [3:0] words_this_lane =
        (lane_sel == 2'd0) ? (mode0_reg[0] ? 4'd8 : 4'd4) :
        (lane_sel == 2'd1) ? (mode1_reg[0] ? 4'd8 : 4'd4) :
        (lane_sel == 2'd2) ? (mode2_reg[0] ? 4'd8 : 4'd4) :
                             (mode3_reg[0] ? 4'd8 : 4'd4);

    wire selected_tready =
        (lane_sel == 2'd0) ? m0_axis_tready :
        (lane_sel == 2'd1) ? m1_axis_tready :
        (lane_sel == 2'd2) ? m2_axis_tready :
                             m3_axis_tready;

    wire beat_fire = s_axis_tvalid && s_axis_tready;

    assign s_axis_tready = selected_tready;

    // -------------------------------------------------------------------------
    // Lane select / beat count
    // -------------------------------------------------------------------------
    always @(posedge aclk) begin
        if (!aresetn) begin
            lane_sel <= 2'd0;
            beat_idx <= 4'd0;
        end else begin
            if (beat_fire) begin
                if (beat_idx == (words_this_lane - 1'b1)) begin
                    beat_idx <= 4'd0;

                    if (lane_sel == 2'd3)
                        lane_sel <= 2'd0;
                    else
                        lane_sel <= lane_sel + 2'd1;
                end else begin
                    beat_idx <= beat_idx + 4'd1;
                end
            end
        end
    end

    wire this_is_last = (beat_idx == (words_this_lane - 1'b1));

    // -------------------------------------------------------------------------
    // Route one input stream to one selected output
    // Ignore incoming TLAST and generate TLAST per lane sub-packet
    // -------------------------------------------------------------------------
    assign m0_axis_tdata  = s_axis_tdata;
    assign m0_axis_tkeep  = s_axis_tkeep;
    assign m0_axis_tstrb  = s_axis_tstrb;
    assign m0_axis_tvalid = (lane_sel == 2'd0) ? s_axis_tvalid : 1'b0;
    assign m0_axis_tlast  = (lane_sel == 2'd0) ? this_is_last : 1'b0;

    assign m1_axis_tdata  = s_axis_tdata;
    assign m1_axis_tkeep  = s_axis_tkeep;
    assign m1_axis_tstrb  = s_axis_tstrb;
    assign m1_axis_tvalid = (lane_sel == 2'd1) ? s_axis_tvalid : 1'b0;
    assign m1_axis_tlast  = (lane_sel == 2'd1) ? this_is_last : 1'b0;

    assign m2_axis_tdata  = s_axis_tdata;
    assign m2_axis_tkeep  = s_axis_tkeep;
    assign m2_axis_tstrb  = s_axis_tstrb;
    assign m2_axis_tvalid = (lane_sel == 2'd2) ? s_axis_tvalid : 1'b0;
    assign m2_axis_tlast  = (lane_sel == 2'd2) ? this_is_last : 1'b0;

    assign m3_axis_tdata  = s_axis_tdata;
    assign m3_axis_tkeep  = s_axis_tkeep;
    assign m3_axis_tstrb  = s_axis_tstrb;
    assign m3_axis_tvalid = (lane_sel == 2'd3) ? s_axis_tvalid : 1'b0;
    assign m3_axis_tlast  = (lane_sel == 2'd3) ? this_is_last : 1'b0;

endmodule
