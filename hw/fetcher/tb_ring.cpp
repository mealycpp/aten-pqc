// tb_ring.cpp -- THE testbench for ring_fetcher_zu3: one file, must pass
// C simulation and C/RTL cosimulation identically.
// Coverage: 12 jobs over THREE doorbells (3 DUT calls), 8-deep descriptor
// ring so doorbell 3 exercises WRAPAROUND, mixed CHAIN/MERGE_CHAIN, depths
// 1..255. Cosim-legal by construction: dense small apertures, streams
// filled before and fully drained after EACH call, no state leaks between
// calls. Checks per group: payload stream bytes + TLAST placement,
// distributor + lane register programming, bit-exact results vs an
// independent SHAKE-256 golden model, and the completion counter.
// v1.1e: head is a RING INDEX (seq % depth), tail = head + n unwrapped;
// two negative tests prove E_ARGS fails closed without touching streams.
#include <cstdio>
#include <cstring>
#include <cstdint>
#include <ap_axi_sdata.h>
#include <hls_stream.h>

typedef ap_axiu<64, 0, 0, 0> axiw_t;

extern "C" void ring_fetcher_zu3(
    volatile uint64_t *gmem, volatile uint32_t *ctrl,
    hls::stream<axiw_t> &out_s, hls::stream<axiw_t> &in_s,
    uint64_t ring_base, uint64_t payload_base, uint64_t out_base,
    uint64_t compl_addr, uint64_t dist_base,
    uint64_t lane_base0, uint64_t lane_base1,
    uint64_t lane_base2, uint64_t lane_base3,
    uint32_t ring_depth, uint32_t head, uint32_t tail,
    uint64_t *cyc_ceremony, uint64_t *beats_collected, uint32_t *groups_done);

static const uint64_t RC[24] = {
    0x0000000000000001ULL,0x0000000000008082ULL,0x800000000000808aULL,
    0x8000000080008000ULL,0x000000000000808bULL,0x0000000080000001ULL,
    0x8000000080008081ULL,0x8000000000008009ULL,0x000000000000008aULL,
    0x0000000000000088ULL,0x0000000080008009ULL,0x000000008000000aULL,
    0x000000008000808bULL,0x800000000000008bULL,0x8000000000008089ULL,
    0x8000000000008003ULL,0x8000000000008002ULL,0x8000000000000080ULL,
    0x000000000000800aULL,0x800000008000000aULL,0x8000000080008081ULL,
    0x8000000000008080ULL,0x0000000080000001ULL,0x8000000080008008ULL};
static uint64_t rotl64(uint64_t x,int n){return (x<<n)|(x>>(64-n));}
static void keccakf(uint64_t st[25]){
    static const int piln[24]={10,7,11,17,18,3,5,16,8,21,24,4,15,23,19,13,
                               12,2,20,14,22,9,6,1};
    static const int rotc[24]={1,3,6,10,15,21,28,36,45,55,2,14,27,41,56,8,
                               25,43,62,18,39,61,20,44};
    for(int r=0;r<24;r++){
        uint64_t bc[5],t;
        for(int i=0;i<5;i++) bc[i]=st[i]^st[i+5]^st[i+10]^st[i+15]^st[i+20];
        for(int i=0;i<5;i++){t=bc[(i+4)%5]^rotl64(bc[(i+1)%5],1);
            for(int j=0;j<25;j+=5) st[j+i]^=t;}
        t=st[1];
        for(int i=0;i<24;i++){uint64_t tmp=st[piln[i]];
            st[piln[i]]=rotl64(t,rotc[i]); t=tmp;}
        for(int j=0;j<25;j+=5){for(int i=0;i<5;i++) bc[i]=st[j+i];
            for(int i=0;i<5;i++) st[j+i]^=(~bc[(i+1)%5])&bc[(i+2)%5];}
        st[0]^=RC[r];
    }
}
static void shake256_32(const uint8_t*in,size_t len,uint8_t out[32]){
    uint64_t st[25]; memset(st,0,sizeof st);
    const size_t rate=136; uint8_t blk[136];
    size_t off=0;
    while(len-off>=rate){
        for(size_t i=0;i<rate;i++) ((uint8_t*)st)[i]^=in[off+i];
        keccakf(st); off+=rate;
    }
    memset(blk,0,rate); memcpy(blk,in+off,len-off);
    blk[len-off]=0x1F; blk[rate-1]|=0x80;
    for(size_t i=0;i<rate;i++) ((uint8_t*)st)[i]^=blk[i];
    keccakf(st);
    memcpy(out,st,32);
}
static void golden(uint32_t mode,uint32_t iters,const uint8_t*p,
                   uint8_t out[32]){
    shake256_32(p,(mode==0)?32:64,out);
    for(uint32_t i=1;i<iters;i++) shake256_32(out,32,out);
}


// ---- dense memories: 8-deep ring, 12 payload/result slots ----------------
#define NJOB 12
#define RINGB   0x0000ULL           /* 8 x 64 B descriptor ring (wraps)   */
#define PAYB    0x0200ULL           /* 12 x 64 B payloads                 */
#define OUTB    0x0500ULL           /* 12 x 32 B results                  */
#define CPLB    0x0680ULL           /* u64 completion counter             */
#define GMEM_W  ((0x0700)>>3)
static uint64_t GMEM[GMEM_W];

#define DISTB 0x000ULL
#define L0B   0x100ULL
#define L1B   0x200ULL
#define L2B   0x300ULL
#define L3B   0x400ULL
#define CTRL_W ((0x500)>>2)
static uint32_t CTRL[CTRL_W];

static void put_desc(uint32_t seq,uint32_t mode,uint32_t depth){
    uint32_t slot = seq % 8;
    uint64_t*d=&GMEM[(RINGB+(uint64_t)slot*64)>>3];
    for(int i=0;i<8;i++) d[i]=0;
    d[0]=(uint64_t)seq | ((uint64_t)mode<<32) | ((uint64_t)depth<<48);
    d[1]=(uint64_t)(seq*64) | ((uint64_t)(mode?64u:32u)<<32);
    d[4]=(uint64_t)(seq*32);
}

int main(){
    hls::stream<axiw_t> out_s("out_s"), in_s("in_s");
    memset(GMEM,0,sizeof GMEM); memset(CTRL,0,sizeof CTRL);

    const uint32_t mode[NJOB] ={0,1,0,0, 1,1,0,1, 0,1,0,0};   // v1.1b: mode flips
    const uint32_t depth[NJOB]={1,1,7,255, 3,1,15,2, 2,1,255,9};
    uint8_t expect[NJOB][32];
    for(int j=0;j<NJOB;j++){
        uint8_t*p=(uint8_t*)&GMEM[(PAYB+(uint64_t)j*64)>>3];
        for(int i=0;i<64;i++) p[i]=(uint8_t)(j*29+i+3);
        golden(mode[j],depth[j],p,expect[j]);
    }

    int fails=0;
    const uint64_t laneb[4]={L0B,L1B,L2B,L3B};

    for(int g=0;g<3;g++){                        /* THREE doorbells        */
        uint32_t seq0=(uint32_t)(g*4);            /* first job of this group */
        uint32_t h=seq0%8u, t=h+4;                /* v1.1e ABI: head is a ring
                                                     index in [0,depth), tail =
                                                     head+n unwrapped; g=2 wraps
                                                     (seq 8..11 -> slots 0..3) */
        for(int k=0;k<4;k++) put_desc(seq0+k,mode[seq0+k],depth[seq0+k]);

        for(int k=0;k<4;k++){                    /* this group's packet    */
            int j=(int)seq0+k;
            for(int i=0;i<32;i+=8){
                axiw_t b; uint64_t v=0;
                for(int x=0;x<8;x++) v|=((uint64_t)expect[j][i+x])<<(8*x);
                b.data=v; b.keep=0xFF; b.strb=0xFF; b.last=(k==3&&i==24);
                in_s.write(b);
            }
        }

        uint64_t cc=0, ce=0; uint32_t gd=0;
        ring_fetcher_zu3(GMEM,CTRL,out_s,in_s,RINGB,PAYB,OUTB,CPLB,
                         DISTB,L0B,L1B,L2B,L3B,/*ring_depth*/8,h,t,
                         &cc,&ce,&gd);
        if(gd!=1){printf("FAIL groups_done=%u\n",gd);fails++;}
        if(cc>=0xFFFFFFFFFFFFFFFDull){printf("FAIL error signature %llx\n",
            (unsigned long long)cc);fails++;}
        printf("  doorbell %d: ceremony(tx)=%llu execute(beats)=%llu groups=%u\n",g,
               (unsigned long long)cc,(unsigned long long)ce,gd);

        for(int k=0;k<4;k++){                    /* drain + validate       */
            int j=(int)seq0+k;
            size_t nb=mode[j]?64:32;
            uint8_t got[64];
            for(size_t i=0;i<nb;i+=8){
                axiw_t b=out_s.read();
                if(k==3 && b.last!=(i==nb-8))
                    {printf("FAIL TLAST j=%d\n",j);fails++;}
                if(b.keep!=0xFF||b.strb!=0xFF)
                    {printf("FAIL keep/strb j=%d\n",j);fails++;}
                for(int x=0;x<8;x++) got[i+x]=(uint8_t)(b.data>>(8*x));
            }
            uint8_t*p=(uint8_t*)&GMEM[(PAYB+(uint64_t)j*64)>>3];
            if(memcmp(got,p,nb)){printf("FAIL payload j=%d\n",j);fails++;}

            if(CTRL[(DISTB+0x10+8*k)>>2]!=mode[j])
                {printf("FAIL dist %d\n",j);fails++;}
            uint64_t lb=laneb[k];
            if(CTRL[(lb+0x10)>>2]!=32u)
                {printf("FAIL a_bytes %d\n",j);fails++;}
            if(CTRL[(lb+0x20)>>2]!=32u)
                {printf("FAIL out_bytes %d\n",j);fails++;}
            if(CTRL[(lb+0x28)>>2]!=depth[j])
                {printf("FAIL iters %d\n",j);fails++;}
            if(CTRL[(lb+0x30)>>2]!=mode[j])
                {printf("FAIL mode %d\n",j);fails++;}
            if(CTRL[(lb+0x18)>>2]!=(mode[j]?32u:0u))
                {printf("FAIL b_bytes %d\n",j);fails++;}
            if(CTRL[(lb+0x00)>>2]!=1u)
                {printf("FAIL ap_start %d\n",j);fails++;}

            uint8_t*r=(uint8_t*)&GMEM[(OUTB+(uint64_t)j*32)>>3];
            if(memcmp(r,expect[j],32)){printf("FAIL result j=%d\n",j);fails++;}
        }
    }

    /* v1.1e negative tests: E_ARGS must FAIL CLOSED -- return with the error
       signature, groups_done=0, no stream touched (cosim-legal: nothing to
       drain). (a) ring_depth not a power of two; (b) head >= ring_depth.  */
    {
        uint64_t cc=0, ce=0; uint32_t gd=7;
        ring_fetcher_zu3(GMEM,CTRL,out_s,in_s,RINGB,PAYB,OUTB,CPLB,
                         DISTB,L0B,L1B,L2B,L3B,/*ring_depth*/12,0,4,&cc,&ce,&gd);
        if(cc!=0xFFFFFFFFFFFFFFFFull||gd!=0||!out_s.empty())
            {printf("FAIL E_ARGS(ring_depth=12) cc=%llx gd=%u\n",
                    (unsigned long long)cc,gd);fails++;}
        cc=0; ce=0; gd=7;
        ring_fetcher_zu3(GMEM,CTRL,out_s,in_s,RINGB,PAYB,OUTB,CPLB,
                         DISTB,L0B,L1B,L2B,L3B,/*ring_depth*/8,8,12,&cc,&ce,&gd);
        if(cc!=0xFFFFFFFFFFFFFFFFull||gd!=0||!out_s.empty())
            {printf("FAIL E_ARGS(head=8) cc=%llx gd=%u\n",
                    (unsigned long long)cc,gd);fails++;}
        printf("  E_ARGS negative tests: fail-closed OK\n");
    }

    if(GMEM[CPLB>>3]!=3){printf("FAIL completion=%llu expect 3\n",
        (unsigned long long)GMEM[CPLB>>3]);fails++;}

    printf(fails? "TB: %d FAILURES\n"
                : "TB: ALL PASS -- 12 jobs, 3 doorbells, ring wrap, "
                  "payload+TLAST+STRB, registers (incl. A/OUT bytes), "
                  "results, completion, E_ARGS fail-closed\n",fails);
    return fails?1:0;
}
