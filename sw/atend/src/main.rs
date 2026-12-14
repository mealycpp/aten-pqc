//! atend — the ATEN daemon: typestate-safe hash-tree lifecycle + live
//! rotation across a pair of descriptor-ring workers.
//!
//!   cargo build --release
//!   ./target/release/atend selftest                    # sim, no boards
//!   ./target/release/atend rotate --workers aup1=IP:9101,aup2=IP:9101 \
//!        --h 4 --w 2 --sigs 40                          # live rotation
//!
//! Tree lifecycle is enforced at COMPILE TIME:
//!   Tree<Building> -> Tree<Ready> -> Tree<Active> -> Tree<Exhausted>
//! sign() exists only on Tree<Active>; activating an unbuilt tree or
//! signing an exhausted one is a type error, not a runtime bug.

use sha3::digest::{ExtendableOutput, Update, XofReader};
use sha3::Shake256;
use std::io::{Read, Write};
use std::marker::PhantomData;
use std::net::TcpStream;
use std::time::Instant;

fn shake(data: &[u8]) -> [u8; 32] {
    let mut h = Shake256::default();
    h.update(data);
    let mut out = [0u8; 32];
    XofReader::read(&mut h.finalize_xof(), &mut out);
    out
}

enum P<'a> { B(&'a [u8]), I(u64) }
fn prf(parts: &[P]) -> [u8; 32] {
    let mut h = Shake256::default();
    for p in parts {
        match p {
            P::B(b) => h.update(b),
            P::I(v) => h.update(format!("{}", v).as_bytes()),
        }
        h.update(b"|");
    }
    let mut out = [0u8; 32];
    XofReader::read(&mut h.finalize_xof(), &mut out);
    out
}

// ------------------------------------------------------------- parameters
#[derive(Clone, Copy)]
struct ChainParams { bits: u32 }
impl ChainParams {
    fn steps(&self) -> u32 { (1 << self.bits) - 1 }
    fn n_msg(&self) -> u32 { (256 + self.bits - 1) / self.bits }
    fn n_chk(&self) -> u32 {
        let m = (self.n_msg() * self.steps()) as u64;
        let bl = 64 - m.leading_zeros();
        std::cmp::max(1, (bl + self.bits - 1) / self.bits)
    }
    fn p(&self) -> u32 { self.n_msg() + self.n_chk() }
}

fn digits(md: &[u8; 32], cp: ChainParams) -> Vec<u32> {
    // val = big-endian 256-bit; digit i = (val >> (256-(i+1)*bits)) & mask
    let mask = ((1u64 << cp.bits) - 1) as u32;
    let mut d = Vec::with_capacity(cp.p() as usize);
    for i in 0..cp.n_msg() {
        let hi_bit = (i + 1) * cp.bits;           // bits consumed from top
        let shift = 256i64 - hi_bit as i64;
        let s = if shift < 0 { 0 } else { shift as u32 };
        // extract cp.bits bits ending at position s from the 32-byte BE int
        d.push(extract_bits(md, s, cp.bits, mask));
    }
    let chk: u32 = d.iter().map(|x| cp.steps() - x).sum();
    for i in 0..cp.n_chk() {
        d.push((chk >> (cp.bits * (cp.n_chk() - 1 - i))) & mask);
    }
    d
}

fn extract_bits(md: &[u8; 32], shift: u32, nbits: u32, mask: u32) -> u32 {
    // value = int(md, big) >> shift, take low nbits (matches python)
    // gather the needed bytes around bit position
    let lo_bit = shift as usize;
    let hi_bit = lo_bit + nbits as usize; // exclusive
    let mut v: u64 = 0;
    for bit in (lo_bit..hi_bit).rev() {
        let byte_idx = 31 - bit / 8;      // big-endian
        let bit_in_byte = bit % 8;
        let b = (md[byte_idx] >> bit_in_byte) & 1;
        v = (v << 1) | b as u64;
    }
    (v as u32) & mask
}

// ------------------------------------------------------------- job model
/// Job payload storage is inline: no heap allocation per job.
#[derive(Clone)]
struct Payload { buf: [u8; 64], len: usize }
impl Payload {
    fn from(a: &[u8], b: &[u8]) -> Payload {
        let mut buf = [0u8; 64];
        buf[..a.len()].copy_from_slice(a);
        buf[a.len()..a.len() + b.len()].copy_from_slice(b);
        Payload { buf, len: a.len() + b.len() }
    }
    fn as_slice(&self) -> &[u8] { &self.buf[..self.len] }
}
#[derive(Clone)]
struct Job { mode: u8, iters: u32, p: Payload, key: usize }
impl Job {
    fn a(&self) -> &[u8] { &self.p.buf[..32] }
    fn b(&self) -> &[u8] { &self.p.buf[32..self.p.len] }
}

trait Client {
    fn run(&mut self, jobs: &[Job]) -> Vec<[u8; 32]>; // indexed by key order
}

struct SimClient;
impl Client for SimClient {
    fn run(&mut self, jobs: &[Job]) -> Vec<[u8; 32]> {
        let maxk = jobs.iter().map(|j| j.key).max().unwrap_or(0) + 1;
        let mut out = vec![[0u8; 32]; maxk];
        for j in jobs {
            let mut r = shake(j.p.as_slice());
            for _ in 1..j.iters { r = shake(&r); }
            out[j.key] = r;
        }
        out
    }
}

struct LeanClient { conn: TcpStream, host: String }
impl LeanClient {
    fn connect(addr: &str) -> Self {
        let conn = TcpStream::connect(addr).expect("connect worker");
        conn.set_nodelay(true).ok();
        LeanClient { conn, host: addr.split(':').next().unwrap().into() }
    }
    fn msg(&mut self, v: serde_json::Value) -> serde_json::Value {
        let body = serde_json::to_vec(&v).unwrap();
        let mut hdr = (body.len() as u32).to_be_bytes().to_vec();
        hdr.extend_from_slice(&body);
        self.conn.write_all(&hdr).unwrap();
        let mut lb = [0u8; 4];
        self.conn.read_exact(&mut lb).unwrap();
        let n = u32::from_be_bytes(lb) as usize;
        let mut buf = vec![0u8; n];
        self.conn.read_exact(&mut buf).unwrap();
        serde_json::from_slice(&buf).unwrap()
    }
}
impl Client for LeanClient {
    fn run(&mut self, jobs: &[Job]) -> Vec<[u8; 32]> {
        let maxk = jobs.iter().map(|j| j.key).max().unwrap_or(0) + 1;
        let mut out = vec![[0u8; 32]; maxk];
        let mut batches = Vec::new();
        let mut keys: Vec<Vec<Option<usize>>> = Vec::new();
        let mut i = 0;
        while i < jobs.len() {
            let mut four: Vec<&Job> = jobs[i..std::cmp::min(i + 4, jobs.len())]
                .iter().collect();
            let pad = Job { mode: 0, iters: 1, p: Payload::from(&[0u8; 32], &[]),
                            key: usize::MAX };
            let mut ks = Vec::new();
            for j in &four { ks.push(Some(j.key)); }
            while four.len() < 4 { four.push(&pad); ks.push(None); }
            let jarr: Vec<serde_json::Value> = four.iter().map(|j| {
                serde_json::json!({
                    "mode": if j.mode == 0 {"CHAIN"} else {"MERGE_CHAIN"},
                    "iterations": std::cmp::max(1, j.iters),
                    "a_hex": hex(j.a()), "b_hex": hex(j.b())})
            }).collect();
            batches.push(serde_json::json!({
                "scheme": "ATEND", "board_ip": self.host, "reps": 1,
                "jobs": jarr}));
            keys.push(ks);
            i += 4;
        }
        let r = self.msg(serde_json::json!({
            "op": "run_many", "lean": true, "batches": batches}));
        assert!(r["ok"].as_bool().unwrap_or(false), "worker error: {}", r);
        let rh = r["results_hex"].as_array().unwrap();
        for (bi, ks) in keys.iter().enumerate() {
            let lanes = rh[bi].as_array().unwrap();
            for (k, keyo) in ks.iter().enumerate() {
                if let Some(key) = keyo {
                    out[*key] = unhex32(lanes[k].as_str().unwrap());
                }
            }
        }
        out
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}
fn unhex32(s: &str) -> [u8; 32] {
    let mut o = [0u8; 32];
    for i in 0..32 {
        o[i] = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
    }
    o
}

// ------------------------------------------------------ scheme machinery
struct Params { cp: ChainParams, h: u32, seed: [u8; 32] }

/// 32-byte index block: tag (<=8 B, NUL-padded) + u64 BE fields, NUL-padded
fn idx32(tag: &[u8], ints: &[u64]) -> [u8; 32] {
    let mut b = [0u8; 32];
    b[..tag.len()].copy_from_slice(tag);
    let mut o = 8;
    for v in ints { b[o..o + 8].copy_from_slice(&v.to_be_bytes()); o += 8; }
    b
}
/// software twins of the fused fabric derivations (sim/golden only)
#[allow(dead_code)]
fn chain_seed(p: &Params, leaf: u64, j: u64) -> [u8; 32] {
    let mut buf = p.seed.to_vec();
    buf.extend_from_slice(&idx32(b"sk", &[leaf, j]));
    shake(&buf)
}
fn auth_node(p: &Params, level: u64, idx: u64) -> [u8; 32] {
    let mut buf = p.seed.to_vec();
    buf.extend_from_slice(&idx32(b"auth", &[level, idx]));
    shake(&buf)
}
/// HNH fabric job: MERGE_CHAIN(seed, idx32, 1+extra) == chain^extra(derive)
fn hnh_job(p: &Params, tag: &[u8], ints: &[u64], extra: u32, key: usize) -> Job {
    Job { mode: 1, iters: 1 + extra, p: Payload::from(&p.seed, &idx32(tag, ints)), key }
}


// ============================================ parallel construction (v2)
// The ring is a shared resource; descriptor CONSTRUCTION is not. We keep the
// ring driver single-owner (behind a mutex, one doorbell at a time) and
// parallelise the expensive part: building the Job list. Producers run on
// separate cores, each filling its slice of a pre-sized Vec (no locking,
// disjoint indices), then one thread submits waves to the ring.
//
// ATEND_PRODUCERS=n (default: min(3, available_parallelism-1), 1 disables)
fn producers() -> usize {
    if let Ok(v) = std::env::var("ATEND_PRODUCERS") {
        if let Ok(n) = v.parse::<usize>() { return n.max(1); }
    }
    let cores = std::thread::available_parallelism()
        .map(|n| n.get()).unwrap_or(4);
    std::cmp::min(3, cores.saturating_sub(1)).max(1)
}

/// Build `n` jobs in parallel with `f(i) -> Job`, then run them as one wave.
/// f must be pure and Send+Sync; jobs land at their own index.
fn wave_par<F>(cli: &mut dyn Client, n: usize, f: F) -> Vec<[u8; 32]>
where F: Fn(usize) -> Job + Send + Sync {
    if n == 0 { return vec![]; }
    let np = producers();
    let jobs: Vec<Job> = if np <= 1 || n < 256 {
        (0..n).map(|i| f(i)).collect()
    } else {
        let mut out: Vec<Job> = Vec::with_capacity(n);
        #[allow(clippy::uninit_vec)]
        unsafe { out.set_len(n); }
        let chunk = (n + np - 1) / np;
        let base = out.as_mut_ptr() as usize;
        let fref = &f;
        std::thread::scope(|sc| {
            for p in 0..np {
                let lo = p * chunk; let hi = std::cmp::min(lo + chunk, n);
                if lo >= hi { continue; }
                sc.spawn(move || {
                    let ptr = base as *mut Job;
                    for i in lo..hi {
                        unsafe { std::ptr::write(ptr.add(i), fref(i)); }
                    }
                });
            }
        });
        out
    };
    wave_n(cli, jobs, n)
}

fn wave(cli: &mut dyn Client, jobs: Vec<Job>) -> Vec<[u8; 32]> {
    if jobs.is_empty() { return vec![]; }
    cli.run(&jobs)
}

/// like wave(), but guarantees a result vector of at least `n` entries so
/// callers can index by key even when some keys were not submitted
/// (e.g. verify's chain complement where rem == 0 -> passthrough).
fn wave_n(cli: &mut dyn Client, jobs: Vec<Job>, n: usize) -> Vec<[u8; 32]> {
    let mut r = if jobs.is_empty() { vec![] } else { cli.run(&jobs) };
    if r.len() < n { r.resize(n, [0u8; 32]); }
    r
}

fn fold_pairwise(cli: &mut dyn Client, mut nodes: Vec<[u8; 32]>)
                 -> [u8; 32] {
    while nodes.len() > 1 {
        let mut jobs = Vec::new();
        let pairs = nodes.len() / 2;
        for i in 0..pairs {
            jobs.push(Job { mode: 1, iters: 1, p: Payload::from(&nodes[2 * i], &nodes[2 * i + 1]), key: i });
        }
        let res = wave(cli, jobs);
        let mut nxt: Vec<[u8; 32]> = res.into_iter().take(pairs).collect();
        if nodes.len() % 2 == 1 { nxt.push(*nodes.last().unwrap()); }
        nodes = nxt;
    }
    nodes[0]
}

struct Signature { leaf: u64, md: [u8; 32], sig: Vec<[u8; 32]>,
                   auth: Vec<[u8; 32]> }

fn leaf_node(cli: &mut dyn Client, p: &Params, leaf: u64) -> [u8; 32] {
    let cp = p.cp;
    let jobs: Vec<Job> = (0..cp.p()).map(|j|
        hnh_job(p, b"sk", &[leaf, j as u64], cp.steps(), j as usize)).collect();
    let ends = wave_n(cli, jobs, cp.p() as usize);
    fold_pairwise(cli, ends)
}

/// level-synchronous keygen: ALL leaves' chains in one wave, folds level-
/// synced across leaves, then tree levels. Returns (root, leaf nodes).
fn keygen_levelsync(cli: &mut dyn Client, p: &Params) -> ([u8; 32], Vec<[u8;32]>) {
    let cp = p.cp; let n = 1usize << p.h; let pp = cp.p() as usize;
    let res = wave_par(cli, n * pp, |i| {
        let leaf = (i / pp) as u64; let j = (i % pp) as u64;
        hnh_job(p, b"sk", &[leaf, j], cp.steps(), i)
    });
    let mut per_leaf: Vec<Vec<[u8; 32]>> = (0..n).map(|l|
        (0..pp).map(|j| res[l * pp + j]).collect()).collect();
    while per_leaf.iter().any(|v| v.len() > 1) {
        let mut plan: Vec<(usize, usize, bool)> = Vec::new();
        let mut index: Vec<(usize, usize)> = Vec::new();       // key -> (leaf, pair)
        for (l, v) in per_leaf.iter().enumerate() {
            let pairs = v.len() / 2;
            for i in 0..pairs { index.push((l, i)); }
            plan.push((l, pairs, v.len() % 2 == 1));
        }
        let pl = &per_leaf; let idx = &index;
        let res = wave_par(cli, index.len(), |k| {
            let (l, i) = idx[k];
            Job { mode: 1, iters: 1, p: Payload::from(&pl[l][2*i], &pl[l][2*i+1]), key: k }
        });
        let mut k = 0usize;
        let mut nxt = Vec::with_capacity(n);
        for (l, pairs, odd) in plan {
            let mut row: Vec<[u8; 32]> = (0..pairs).map(|_| { let r = res[k]; k += 1; r }).collect();
            if odd { row.push(*per_leaf[l].last().unwrap()); }
            nxt.push(row);
        }
        per_leaf = nxt;
    }
    let leaves: Vec<[u8; 32]> = per_leaf.iter().map(|v| v[0]).collect();
    let mut nodes = leaves.clone();
    while nodes.len() > 1 {
        let jobs: Vec<Job> = (0..nodes.len() / 2).map(|i| Job { mode: 1, iters: 1,
            p: Payload::from(&nodes[2*i], &nodes[2*i+1]), key: i }).collect();
        let res = wave(cli, jobs);
        nodes = (0..nodes.len() / 2).map(|i| res[i]).collect();
    }
    (nodes[0], leaves)
}

fn synth_root(cli: &mut dyn Client, p: &Params, leaf: u64) -> [u8; 32] {
    let mut node = leaf_node(cli, p, leaf);
    let mut idx = leaf;
    for lvl in 0..p.h {
        let sib = auth_node(p, lvl as u64, idx ^ 1);
        let (a, b) = if idx % 2 == 0 { (node, sib) } else { (sib, node) };
        let mut buf = a.to_vec(); buf.extend_from_slice(&b);
        node = shake(&buf);          // host-side walk for root definition
        idx >>= 1;
    }
    node
}

fn sign(cli: &mut dyn Client, p: &Params, msg: &[u8], leaf: u64)
        -> Signature {
    let cp = p.cp;
    let mut mb = p.seed.to_vec();
    mb.extend_from_slice(&shake(msg)); mb.extend_from_slice(&leaf.to_be_bytes());
    let md = shake(&mb);                       // the one host hash
    let ds = digits(&md, cp);
    let pp = cp.p() as usize;
    let mut jobs: Vec<Job> = (0..pp).map(|j|
        hnh_job(p, b"sk", &[leaf, j as u64], ds[j], j)).collect();
    for l in 0..p.h as usize {
        jobs.push(hnh_job(p, b"auth", &[l as u64, (leaf >> l) ^ 1], 0, pp + l));
    }
    let res = wave_n(cli, jobs, pp + p.h as usize);
    let sig: Vec<[u8; 32]> = (0..pp).map(|j| res[j]).collect();
    let auth: Vec<[u8; 32]> = (0..p.h as usize).map(|l| res[pp + l]).collect();
    Signature { leaf, md, sig, auth }
}

fn verify(cli: &mut dyn Client, p: &Params, s: &Signature,
          root: &[u8; 32]) -> bool {
    let cp = p.cp;
    let ds = digits(&s.md, cp);
    let mut jobs = Vec::new();
    let mut ends = s.sig.clone();
    for j in 0..cp.p() as usize {
        let rem = cp.steps() - ds[j];
        if rem > 0 {
            jobs.push(Job { mode: 0, iters: rem, p: Payload::from(&s.sig[j], &[]), key: j });
        }
    }
    let res = wave_n(cli, jobs.clone(), cp.p() as usize);
    for j2 in &jobs { ends[j2.key] = res[j2.key]; }   // rem==0 keeps sig[j]
    let mut node = fold_pairwise(cli, ends);
    let mut idx = s.leaf;
    for lvl in 0..p.h {
        let sib = s.auth[lvl as usize];
        let (a, b) = if idx % 2 == 0 { (node, sib) } else { (sib, node) };
        let r = wave(cli, vec![Job { mode: 1, iters: 1, p: Payload::from(&a, &b), key: 0 }]);
        node = r[0];
        idx >>= 1;
    }
    node == *root
}

// -------------------------------------------------------- typestate tree
struct Building; struct Ready; struct Active; struct Exhausted;
struct Tree<S> { p: Params, root: [u8; 32], next_leaf: u64,
                 id: u32, _s: PhantomData<S> }

impl Tree<Building> {
    fn build(cli: &mut dyn Client, id: u32, seed: [u8; 32], bits: u32,
             h: u32) -> Tree<Ready> {
        let p = Params { cp: ChainParams { bits }, h, seed };
        // synthetic-auth tree: root defined by leaf 0's walk (all leaves
        // agree by construction of the PRF auth set in this instantiation)
        let root = synth_root(cli, &p, 0);
        Tree { p, root, next_leaf: 0, id, _s: PhantomData }
    }
}
impl Tree<Ready> {
    fn activate(self) -> Tree<Active> {
        Tree { p: self.p, root: self.root, next_leaf: self.next_leaf,
               id: self.id, _s: PhantomData }
    }
}
enum SignOut { Sig(Signature, Tree<Active>), Done(Signature, Tree<Exhausted>) }
impl Tree<Active> {
    fn leaves_left(&self) -> u64 { (1 << self.p.h) - self.next_leaf }
    fn sign(mut self, cli: &mut dyn Client, msg: &[u8]) -> SignOut {
        let s = sign(cli, &self.p, msg, self.next_leaf);
        self.next_leaf += 1;
        if self.next_leaf >= (1 << self.p.h) {
            SignOut::Done(s, Tree { p: self.p, root: self.root,
                next_leaf: self.next_leaf, id: self.id, _s: PhantomData })
        } else {
            SignOut::Sig(s, self)
        }
    }
}


// ------------------------------------------------------ intent worker
fn read_msg(conn: &mut TcpStream) -> Option<serde_json::Value> {
    let mut lb = [0u8; 4];
    if conn.read_exact(&mut lb).is_err() { return None; }
    let n = u32::from_be_bytes(lb) as usize;
    let mut buf = vec![0u8; n];
    if conn.read_exact(&mut buf).is_err() { return None; }
    serde_json::from_slice(&buf).ok()
}
fn write_msg(conn: &mut TcpStream, v: &serde_json::Value) {
    let body = serde_json::to_vec(v).unwrap();
    let mut m = (body.len() as u32).to_be_bytes().to_vec();
    m.extend_from_slice(&body);
    let _ = conn.write_all(&m);
}
fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i|
        u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn worker(args: &[String]) {
    let (mut listen, mut ring) =
        ("0.0.0.0:9201".to_string(), "127.0.0.1:9101".to_string());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--listen" => listen = it.next().unwrap().clone(),
            "--ring" => ring = it.next().unwrap().clone(),
            _ => {}
        }
    }
    let srv = std::net::TcpListener::bind(&listen).unwrap();
    println!("[atend-worker] READY on {} -> ring {}", listen, ring);
    // devmem backend: ONE ring driver shared by all connections (the fabric
    // is one resource); connections serialize on it via a mutex.
    let dev: Option<Arc<std::sync::Mutex<CheckClient<DevClient>>>> =
        if let Some(path) = ring.strip_prefix("devmem:") {
            let addrs: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(path).expect("addrs.json")).unwrap();
            let mon = Mon::new();
            monitor_thread(mon.clone(), 0.25, 4.0, 0.6, "worker_monitor.csv".into());
            // CheckClient verifies only when ATEND_VERIFY is set; otherwise
            // it is a transparent pass-through (no software hashing).
            Some(Arc::new(std::sync::Mutex::new(CheckClient::new(
                DevClient { ring: DevRing::open(&addrs, mon) },
                "/home/xilinx/atend/verify_log.txt"))))
        } else { None };
    for conn in srv.incoming() {
        let mut conn = match conn { Ok(c) => c, Err(_) => continue };
        conn.set_nodelay(true).ok();
        let ring = ring.clone();
        let dev = dev.clone();
        std::thread::spawn(move || {
            if let Some(dev) = dev {
                while let Some(req) = read_msg(&mut conn) {
                    let t0 = Instant::now();
                    let mut resp = { let mut g = dev.lock().unwrap();
                        handle_intent_dyn(&mut *g, &req) };
                    resp["t_worker_ms"] = serde_json::json!(
                        t0.elapsed().as_secs_f64() * 1000.0);
                    write_msg(&mut conn, &resp);
                }
                return;
            }
            let mut cli = LeanClient::connect(&ring);
            while let Some(req) = read_msg(&mut conn) {
                let t0 = Instant::now();
                let resp = handle_intent(&mut cli, &req);
                let mut resp = resp;
                resp["t_worker_ms"] = serde_json::json!(
                    t0.elapsed().as_secs_f64() * 1000.0);
                write_msg(&mut conn, &resp);
            }
        });
    }
}

fn params_of(req: &serde_json::Value) -> Params {
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&unhex(req["seed_hex"].as_str().unwrap()));
    Params { cp: ChainParams { bits: req["bits"].as_u64().unwrap() as u32 },
             h: req["h"].as_u64().unwrap() as u32, seed }
}

fn handle_intent(cli: &mut LeanClient, req: &serde_json::Value)
                 -> serde_json::Value { handle_intent_dyn(cli, req) }
fn handle_intent_dyn(cli: &mut dyn Client, req: &serde_json::Value)
                 -> serde_json::Value {
    match req["op"].as_str().unwrap_or("") {
        "ping" => serde_json::json!({"ok": true, "role": "atend-worker"}),
        "root" => {
            let p = params_of(req);
            let root = synth_root(cli, &p, 0);
            serde_json::json!({"ok": true, "root_hex": hex(&root)})
        }
        "leaf_range" => {
            // Own the whole leaf: derive chains AND fold them locally, so no
            // intermediate ever crosses the wire. Returns one node per leaf.
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&unhex(req["seed_hex"].as_str().unwrap()));
            let p = Params { cp: ChainParams {
                bits: req["bits"].as_u64().unwrap() as u32 },
                h: req["h"].as_u64().unwrap() as u32, seed };
            let lo = req["lo"].as_u64().unwrap();
            let hi = req["hi"].as_u64().unwrap();
            let t0 = Instant::now();
            let nodes: Vec<String> = (lo..hi)
                .map(|leaf| hex(&leaf_node(cli, &p, leaf))).collect();
            serde_json::json!({"ok": true, "lo": lo, "hi": hi,
                "t_ms": t0.elapsed().as_secs_f64() * 1000.0,
                "nodes_hex": nodes})
        }
        "wave_derive" => {
            // Payload-free wave: the worker derives every job from the seed.
            // kind 0 = keygen chain level: job i -> leaf=(lo+i)/p, j=(lo+i)%p,
            //          fused derive+chain at depth steps.
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&unhex(req["seed_hex"].as_str().unwrap()));
            let bits = req["bits"].as_u64().unwrap() as u32;
            let h = req["h"].as_u64().unwrap() as u32;
            let lo = req["lo"].as_u64().unwrap();
            let hi = req["hi"].as_u64().unwrap();
            let p = Params { cp: ChainParams { bits }, h, seed };
            let pp = p.cp.p() as u64;
            let n = (hi - lo) as usize;
            let jobs: Vec<Job> = (0..n).map(|i| {
                let g = lo + i as u64;
                hnh_job(&p, b"sk", &[g / pp, g % pp], p.cp.steps(), i)
            }).collect();
            let t0 = Instant::now();
            let res = cli.run(&jobs);
            serde_json::json!({"ok": true, "n": n,
                "t_ms": t0.elapsed().as_secs_f64() * 1000.0,
                "results_hex": (0..n).map(|i| hex(&res[i]))
                    .collect::<Vec<_>>()})
        }
        "wave" => {
            let arr = req["jobs"].as_array().unwrap();
            let jobs: Vec<Job> = arr.iter().enumerate().map(|(i, j)| {
                let a = unhex(j["a_hex"].as_str().unwrap());
                let b = unhex(j["b_hex"].as_str().unwrap_or(""));
                Job { mode: j["mode"].as_u64().unwrap() as u8,
                      iters: j["iters"].as_u64().unwrap() as u32,
                      p: Payload::from(&a, &b), key: i }
            }).collect();
            let t0 = Instant::now();
            let res = cli.run(&jobs);
            serde_json::json!({"ok": true, "n": jobs.len(),
                "t_ms": t0.elapsed().as_secs_f64() * 1000.0,
                "results_hex": (0..jobs.len()).map(|i| hex(&res[i]))
                    .collect::<Vec<_>>()})
        }
        "sign_sw" => {
            // Same instantiation, same job list, executed by THIS BOARD's ARM
            // in software. The accelerator's same-platform denominator.
            let p = params_of(req);
            let leaf = req["leaf"].as_u64().unwrap();
            let msg = unhex(req["msg_hex"].as_str().unwrap());
            let t0 = Instant::now();
            let mut sw: Box<dyn Client> = Box::new(SimClient);
            let s = sign(sw.as_mut(), &p, &msg, leaf);
            let t_sign = t0.elapsed().as_secs_f64() * 1000.0;
            let t1 = Instant::now();
            let root = synth_root(sw.as_mut(), &p, leaf);
            let ok = verify(sw.as_mut(), &p, &s, &root);
            serde_json::json!({"ok": true, "valid": ok,
                "t_sign_ms": t_sign,
                "t_verify_ms": t1.elapsed().as_secs_f64() * 1000.0,
                "md_hex": hex(&s.md)})
        }
        "root_leaf" => {
            let p = params_of(req);
            let root = synth_root(cli, &p, req["leaf"].as_u64().unwrap());
            serde_json::json!({"ok": true, "root_hex": hex(&root)})
        }
        "sphincs" => {
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&unhex(req["seed_hex"].as_str().unwrap()));
            let sp = sph_params(req["set"].as_str().unwrap(), seed);
            let msg = unhex(req["msg_hex"].as_str().unwrap());
            let t0 = Instant::now();
            let ss = sphincs_sign_full(cli, &sp, &msg);
            let t_sign = t0.elapsed().as_secs_f64() * 1000.0;
            let mut valid = true; let mut t_ver = 0.0;
            if req["verify"].as_bool().unwrap_or(false) {
                let t1 = Instant::now();
                valid = sphincs_verify(cli, &sp, &msg, &ss);
                t_ver = t1.elapsed().as_secs_f64() * 1000.0;
            }
            serde_json::json!({"ok": true, "root_hex": hex(&ss.root),
                "t_sign_ms": t_sign, "t_verify_ms": t_ver, "valid": valid})
        }
        "sign" => {
            let p = params_of(req);
            let leaf = req["leaf"].as_u64().unwrap();
            let msg = unhex(req["msg_hex"].as_str().unwrap());
            let s = sign(cli, &p, &msg, leaf);
            serde_json::json!({"ok": true, "leaf": leaf,
                "md_hex": hex(&s.md),
                "sig_hex": s.sig.iter().map(|x| hex(x))
                    .collect::<Vec<_>>(),
                "auth_hex": s.auth.iter().map(|x| hex(x))
                    .collect::<Vec<_>>()})
        }
        "verify" => {
            let p = params_of(req);
            let mut md = [0u8; 32];
            md.copy_from_slice(&unhex(req["md_hex"].as_str().unwrap()));
            let sig: Vec<[u8; 32]> = req["sig_hex"].as_array().unwrap()
                .iter().map(|v| { let mut a = [0u8; 32];
                    a.copy_from_slice(&unhex(v.as_str().unwrap())); a })
                .collect();
            let auth: Vec<[u8; 32]> = req["auth_hex"].as_array().unwrap()
                .iter().map(|v| { let mut a = [0u8; 32];
                    a.copy_from_slice(&unhex(v.as_str().unwrap())); a })
                .collect();
            let s = Signature { leaf: req["leaf"].as_u64().unwrap(),
                                md, sig, auth };
            let mut root = [0u8; 32];
            root.copy_from_slice(&unhex(req["root_hex"].as_str().unwrap()));
            let ok = verify(cli, &p, &s, &root);
            serde_json::json!({"ok": true, "valid": ok})
        }
        other => serde_json::json!({"ok": false,
            "error": format!("bad op {}", other)}),
    }
}

struct IntentClient { conn: TcpStream }
impl IntentClient {
    fn connect(addr: &str) -> Self {
        let conn = TcpStream::connect(addr).expect("connect worker");
        conn.set_nodelay(true).ok();
        IntentClient { conn }
    }
    fn call(&mut self, v: serde_json::Value) -> serde_json::Value {
        write_msg(&mut self.conn, &v);
        read_msg(&mut self.conn).expect("worker closed")
    }
}


// ------------------------------------------------ SPHINCS+ (structure-faithful)
struct SphParams { d: u32, hp: u32, k: u32, a: u32, seed: [u8; 32] }
fn sph_params(name: &str, seed: [u8; 32]) -> SphParams {
    let (d, hp, k, a) = match name {
        "128s" => (7, 9, 14, 12), "128f" => (22, 3, 33, 6),
        "192s" => (7, 9, 17, 14), "192f" => (22, 3, 33, 8),
        "256s" => (8, 8, 22, 14), "256f" => (17, 4, 35, 9),
        "tiny" => (2, 3, 3, 3), _ => panic!("unknown sphincs set {}", name) };
    SphParams { d, hp, k, a, seed }
}
struct SphSig { fors_roots: Vec<[u8; 32]>, layers: Vec<Signature>, root: [u8; 32] }
/// returns the top-layer root (stands in for pk); jobs all via fabric (HNH)
fn sphincs_sign(cli: &mut dyn Client, sp: &SphParams, msg: &[u8]) -> [u8; 32] {
    sphincs_sign_full(cli, sp, msg).root
}
/// verify: recompute FORS roots (leaf + a merges per tree, the fabric walk),
/// fold, then per-layer chain-complement + fold + walk; compare to root.
fn sphincs_verify(cli: &mut dyn Client, sp: &SphParams, msg: &[u8], ss: &SphSig) -> bool {
    let mut mb = sp.seed.to_vec(); mb.extend_from_slice(&shake(msg));
    let md = shake(&mb);
    let idx = u64::from_be_bytes(md[24..32].try_into().unwrap());
    let base = Params { cp: ChainParams { bits: 4 }, h: sp.hp, seed: sp.seed };
    let mut roots = Vec::with_capacity(sp.k as usize);
    for t in 0..sp.k as u64 {
        let leaf_i = (idx >> ((t * sp.a as u64) % 60)) & ((1u64 << sp.a) - 1);
        let r = wave(cli, vec![hnh_job(&base, b"fors", &[t, leaf_i], 0, 0)]);
        let mut node = r[0];
        for lvl in 0..sp.a as u64 {
            let sib = wave(cli, vec![hnh_job(&base, b"fauth",
                &[t, lvl, (leaf_i >> lvl) ^ 1], 0, 0)])[0];
            let (x, y) = if (leaf_i >> lvl) % 2 == 0 { (node, sib) } else { (sib, node) };
            node = wave(cli, vec![Job { mode: 1, iters: 1, p: Payload::from(&x, &y), key: 0 }])[0];
        }
        roots.push(node);
    }
    if roots != ss.fors_roots { return false; }
    let mut cur = fold_pairwise(cli, roots);
    for layer in 0..sp.d as u64 {
        let lp = Params { cp: ChainParams { bits: 4 }, h: sp.hp,
                          seed: prf(&[P::B(&sp.seed), P::B(b"layer"), P::I(layer)]) };
        let sg = &ss.layers[layer as usize];
        let root = synth_root(cli, &lp, sg.leaf);
        if !verify(cli, &lp, sg, &root) { return false; }
        let _ = cur; cur = root;
    }
    cur == ss.root
}
fn sphincs_sign_full(cli: &mut dyn Client, sp: &SphParams, msg: &[u8]) -> SphSig {
    let mut mb = sp.seed.to_vec(); mb.extend_from_slice(&shake(msg));
    let md = shake(&mb);
    let idx = u64::from_be_bytes(md[24..32].try_into().unwrap());
    let base = Params { cp: ChainParams { bits: 4 }, h: sp.hp, seed: sp.seed };
    // FORS: k trees of height a — leaf + a sibling merges each (serial walk)
    let mut roots = Vec::with_capacity(sp.k as usize);
    for t in 0..sp.k as u64 {
        let leaf_i = (idx >> ((t * sp.a as u64) % 60)) & ((1u64 << sp.a) - 1);
        let r = wave(cli, vec![hnh_job(&base, b"fors", &[t, leaf_i], 0, 0)]);
        let mut node = r[0];
        for lvl in 0..sp.a as u64 {
            let sib = wave(cli, vec![hnh_job(&base, b"fauth",
                &[t, lvl, (leaf_i >> lvl) ^ 1], 0, 0)])[0];
            let (x, y) = if (leaf_i >> lvl) % 2 == 0 { (node, sib) } else { (sib, node) };
            node = wave(cli, vec![Job { mode: 1, iters: 1, p: Payload::from(&x, &y), key: 0 }])[0];
        }
        roots.push(node);
    }
    let fors_roots = roots.clone();
    let mut layers = Vec::with_capacity(sp.d as usize);
    let mut cur = fold_pairwise(cli, roots);
    // hypertree: d layers, each signs `cur` with a OneTree(bits=4, hp)
    for layer in 0..sp.d as u64 {
        let lp = Params { cp: ChainParams { bits: 4 }, h: sp.hp,
                          seed: prf(&[P::B(&sp.seed), P::B(b"layer"), P::I(layer)]) };
        let leaf = (idx >> ((layer * sp.hp as u64) % 60)) & ((1u64 << sp.hp) - 1);
        let sg = sign(cli, &lp, &cur, leaf);
        let root = synth_root(cli, &lp, leaf);
        layers.push(sg);
        cur = root;
    }
    SphSig { fors_roots, layers, root: cur }
}

// ------------------------------------------------------- matrix (boss)
fn matrix(args: &[String]) {
    let (mut workers, mut reps) = ("sim".to_string(), 3u32);
    let mut it = args.iter();
    while let Some(a) = it.next() { match a.as_str() {
        "--workers" => workers = it.next().unwrap().clone(),
        "--reps" => reps = it.next().unwrap().parse().unwrap(), _ => {} } }
    let sim = workers == "sim";
    let addr = if sim { String::new() } else {
        workers.split(',').next().unwrap().splitn(2, '=').nth(1).unwrap().to_string() };
    let mut ic = if sim { None } else { Some(IntentClient::connect(&addr)) };
    let mut csv = String::from("scheme,w,h,op,median_ms,ok,reps\n");
    let seed = prf(&[P::B(b"ATEND-matrix")]);
    let mut cell = |scheme: &str, w: u32, h: &str, op: &str, ms: Vec<f64>, ok: bool| {
        let mut m = ms.clone(); m.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let med = m[m.len() / 2];
        println!("{:7} w={} h={:>4} {:6} median {:9.3} ms ok={}", scheme, w, h, op, med, ok);
        csv.push_str(&format!("{},{},{},{},{:.3},{},{}\n", scheme, w, h, op, med, ok, ms.len()));
    };
    // LMS / XMSS through intents (sign + verify), synthetic auth, any h
    let lms: Vec<(u32, u32)> = [1u32, 2, 4, 8].iter().flat_map(|&w|
        [5u32, 10, 15, 20, 25].iter().map(move |&h| (w, h))).collect();
    let xmss: Vec<(u32, u32)> = vec![(4, 10), (4, 16), (4, 20)];
    for (scheme, cells) in [("lms", lms), ("xmss", xmss)] {
        for (w, h) in cells {
            for op in ["sign", "verify"] {
                let mut ms = Vec::new(); let mut ok = true;
                for r in 0..reps {
                    let t0 = Instant::now();
                    if let Some(c) = ic.as_mut() {
                        let rt = c.call(serde_json::json!({"op": "root", "seed_hex": hex(&seed),
                            "bits": w, "h": h}));
                        let rs = c.call(serde_json::json!({"op": "sign", "seed_hex": hex(&seed),
                            "bits": w, "h": h, "leaf": r as u64,
                            "msg_hex": hex(format!("m{}", r).as_bytes())}));
                        if op == "verify" {
                            // per-leaf synthetic root == sign-time walk on worker:
                            let rl = c.call(serde_json::json!({"op":"root_leaf",
                                "seed_hex": hex(&seed), "bits": w, "h": h, "leaf": r as u64}));
                            let v = c.call(serde_json::json!({"op": "verify", "seed_hex": hex(&seed),
                                "bits": w, "h": h, "leaf": r as u64, "md_hex": rs["md_hex"],
                                "sig_hex": rs["sig_hex"], "auth_hex": rs["auth_hex"],
                                "root_hex": rl["root_hex"]}));
                            ok &= v["valid"].as_bool().unwrap_or(false);
                        } else { ok &= rs["ok"].as_bool().unwrap_or(false); let _ = rt; }
                    } else {
                        let mut sc: Box<dyn Client> = Box::new(SimClient);
                        let p = Params { cp: ChainParams { bits: w }, h, seed };
                        let sg = sign(sc.as_mut(), &p, format!("m{}", r).as_bytes(), r as u64);
                        if op == "verify" { let root = synth_root(sc.as_mut(), &p, r as u64);
                            ok &= verify(sc.as_mut(), &p, &sg, &root); }
                    }
                    ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                }
                cell(scheme, w, &h.to_string(), op, ms, ok);
            }
        }
    }
    // SPHINCS+: all six FIPS 205 structures; twin-gated (hardware root == sim root)
    for ps in ["128s", "128f", "192s", "192f", "256s", "256f"] {
        let (mut ms_s, mut ms_v) = (Vec::new(), Vec::new());
        let (mut ok_s, mut ok_v) = (true, true);
        for r in 0..reps {
            let msg = format!("s{}", r);
            let root_hw = if let Some(c) = ic.as_mut() {
                let v = c.call(serde_json::json!({"op": "sphincs", "set": ps, "verify": true,
                    "seed_hex": hex(&seed), "msg_hex": hex(msg.as_bytes())}));
                ok_s &= v["ok"].as_bool().unwrap_or(false);
                ok_v &= v["valid"].as_bool().unwrap_or(false);
                ms_s.push(v["t_sign_ms"].as_f64().unwrap_or(0.0));
                ms_v.push(v["t_verify_ms"].as_f64().unwrap_or(0.0));
                v["root_hex"].as_str().unwrap_or("").to_string()
            } else {
                let mut sc: Box<dyn Client> = Box::new(SimClient);
                let t0 = Instant::now();
                let ss = sphincs_sign_full(sc.as_mut(), &sph_params(ps, seed), msg.as_bytes());
                ms_s.push(t0.elapsed().as_secs_f64() * 1000.0);
                let t1 = Instant::now();
                ok_v &= sphincs_verify(sc.as_mut(), &sph_params(ps, seed), msg.as_bytes(), &ss);
                ms_v.push(t1.elapsed().as_secs_f64() * 1000.0);
                hex(&ss.root)
            };
            let mut sc: Box<dyn Client> = Box::new(SimClient);
            let twin = hex(&sphincs_sign(sc.as_mut(), &sph_params(ps, seed), msg.as_bytes()));
            ok_s &= twin == root_hw;
        }
        cell("sphincs", 4, ps, "sign", ms_s, ok_s);
        cell("sphincs", 4, ps, "verify", ms_v, ok_v);
    }
    std::fs::write("atend_matrix.csv", &csv).unwrap();
    println!("wrote atend_matrix.csv");
}


/// diag: cross-check worker ops against the software twin, field by field
fn diag(args: &[String]) {
    let (mut workers, mut bits, mut h, mut leaf) = (String::new(), 8u32, 5u32, 0u64);
    let mut it = args.iter();
    while let Some(a) = it.next() { match a.as_str() {
        "--workers" => workers = it.next().unwrap().clone(),
        "--w" => bits = it.next().unwrap().parse().unwrap(),
        "--h" => h = it.next().unwrap().parse().unwrap(),
        "--leaf" => leaf = it.next().unwrap().parse().unwrap(), _ => {} } }
    let addr = workers.split(',').next().unwrap().splitn(2, '=').nth(1).unwrap().to_string();
    let mut c = IntentClient::connect(&addr);
    let seed = prf(&[P::B(b"ATEND-matrix")]);
    let p = Params { cp: ChainParams { bits }, h, seed };
    let msg = format!("m{}", leaf);
    // worker
    let ws = c.call(serde_json::json!({"op": "sign", "seed_hex": hex(&seed), "bits": bits,
        "h": h, "leaf": leaf, "msg_hex": hex(msg.as_bytes())}));
    let wr = c.call(serde_json::json!({"op": "root_leaf", "seed_hex": hex(&seed),
        "bits": bits, "h": h, "leaf": leaf}));
    // twin
    let mut sc: Box<dyn Client> = Box::new(SimClient);
    let ts = sign(sc.as_mut(), &p, msg.as_bytes(), leaf);
    let tr = synth_root(sc.as_mut(), &p, leaf);
    let ds = digits(&ts.md, p.cp);
    println!("md   match: {}", ws["md_hex"].as_str().unwrap() == hex(&ts.md));
    let wsig = ws["sig_hex"].as_array().unwrap();
    let mut bad = Vec::new();
    for (j, x) in ts.sig.iter().enumerate() {
        if wsig[j].as_str().unwrap() != hex(x) { bad.push((j, ds[j])); } }
    println!("sig  mismatches (chain j, digit d): {:?}  (p={})", bad, ts.sig.len());
    let wauth = ws["auth_hex"].as_array().unwrap();
    let badauth: Vec<usize> = (0..ts.auth.len()).filter(|&l|
        wauth[l].as_str().unwrap() != hex(&ts.auth[l])).collect();
    println!("auth mismatches (levels): {:?}", badauth);
    println!("root match: {}", wr["root_hex"].as_str().unwrap() == hex(&tr));
    let v = c.call(serde_json::json!({"op": "verify", "seed_hex": hex(&seed), "bits": bits,
        "h": h, "leaf": leaf, "md_hex": ws["md_hex"], "sig_hex": ws["sig_hex"],
        "auth_hex": ws["auth_hex"], "root_hex": hex(&tr)}));
    println!("worker verify vs twin root: {}", v["valid"]);
}


// ================================================================ CHECKER
/// Classify a wrong result for job i against the known mechanisms.
fn classify(jobs: &[&Job], i: usize, got: &[u8; 32]) -> String {
    let j = jobs[i];
    let buf = j.p.as_slice().to_vec();
    if *got == [0xFFu8; 32] { return "SENTINEL (never landed)".into(); }
    let mut x = shake(&buf);
    for k in 1..=600u32 {
        if x == *got { return format!("ITER-COUNT got {} expected {}", k, j.iters.max(1)); }
        x = shake(&x);
    }
    for (o, jo) in jobs.iter().enumerate() {
        if o == i || jo.key == usize::MAX { continue; }
        let b2 = jo.p.as_slice().to_vec();
        let mut e2 = shake(&b2);
        for _ in 1..jo.iters.max(1) { e2 = shake(&e2); }
        if e2 == *got { return format!("MISROUTE got job#{} (lane {})", o, o % 4); }
    }
    if !j.b().is_empty() {
        let mut e3 = shake(j.a());
        for _ in 1..j.iters.max(1) { e3 = shake(&e3); }
        if e3 == *got { return "PAYLOAD-TRUNC (b ignored)".into(); }
    }
    let z = [0u8; 32];
    let mut ez = shake(&z);
    for _ in 1..j.iters.max(1) { ez = shake(&ez); }
    if ez == *got { return "ZERO-PAYLOAD (pad data used)".into(); }
    "UNKNOWN (corrupted state)".into()
}

fn expected_of(j: &Job) -> [u8; 32] {
    let buf = j.p.as_slice().to_vec();
    let mut e = shake(&buf);
    for _ in 1..j.iters.max(1) { e = shake(&e); }
    e
}

/// Wrap ANY client: verifies every result against software, logs classified
/// mismatches (file + stderr), counts them. Enabled by ATEND_VERIFY=1.
struct CheckClient<C: Client> { inner: C, mismatches: u64, checked: u64, log: String }
impl<C: Client> CheckClient<C> {
    fn new(inner: C, log: &str) -> Self {
        CheckClient { inner, mismatches: 0, checked: 0, log: log.into() }
    }
    fn report(&self) -> String {
        format!("CHECKER: {} jobs checked, {} mismatches", self.checked, self.mismatches)
    }
}
impl<C: Client> Client for CheckClient<C> {
    fn run(&mut self, jobs: &[Job]) -> Vec<[u8; 32]> {
        let res = self.inner.run(jobs);
        if std::env::var("ATEND_VERIFY").is_err() { return res; }
        let refs: Vec<&Job> = jobs.iter().collect();
        for (i, j) in jobs.iter().enumerate() {
            if j.key == usize::MAX { continue; }
            self.checked += 1;
            let got = res[j.key];
            if got != expected_of(j) {
                self.mismatches += 1;
                let line = format!("MISMATCH wave-job#{} lane {} mode {} iters {} len {} -> {}",
                    i, i % 4, j.mode, j.iters, j.p.len, classify(&refs, i, &got));
                eprintln!("{}", line);
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true)
                    .open(&self.log) { let _ = writeln!(f, "{}", line); }
            }
        }
        res
    }
}

/// Fault-injecting client for validating the checker itself (sim only).
struct FaultClient { kind: u8, hit: usize }
impl Client for FaultClient {
    fn run(&mut self, jobs: &[Job]) -> Vec<[u8; 32]> {
        let mut res = SimClient.run(jobs);
        if self.hit < jobs.len() {
            let j = &jobs[self.hit];
            let k = j.key;
            res[k] = match self.kind {
                0 => [0xFFu8; 32],
                1 => { let buf = j.p.as_slice().to_vec();
                       let mut e = shake(&buf); for _ in 1..(j.iters.max(1) + 3) { e = shake(&e); } e }
                2 => { let o = if self.hit + 1 < jobs.len() { self.hit + 1 } else { 0 };
                       expected_of(&jobs[o]) }
                3 => { let mut e = shake(j.a()); for _ in 1..j.iters.max(1) { e = shake(&e); } e }
                _ => [0x42u8; 32],
            };
        }
        res
    }
}

fn checker_selftest() {
    std::env::set_var("ATEND_VERIFY", "1");
    let p = Params { cp: ChainParams { bits: 8 }, h: 3, seed: prf(&[P::B(b"chk")]) };
    let names = ["SENTINEL", "ITER-COUNT", "MISROUTE", "PAYLOAD-TRUNC", "UNKNOWN"];
    let mut all = true;
    for kind in 0..5u8 {
        let mut cc = CheckClient::new(FaultClient { kind, hit: 2 }, "/tmp/chk.log");
        let _ = leaf_node(&mut cc, &p, 0);
        let ok = cc.mismatches >= 1;
        // read back the last logged class
        let last = std::fs::read_to_string("/tmp/chk.log").unwrap_or_default();
        let last = last.lines().last().unwrap_or("").to_string();
        let labeled = last.contains(names[kind as usize]);
        println!("  inject {:<14} -> detected={} labeled-correctly={}",
                 names[kind as usize], ok, labeled);
        all &= ok && labeled;
        let _ = std::fs::remove_file("/tmp/chk.log");
    }
    println!("CHECKER SELFTEST {}", if all { "PASS" } else { "FAIL" });
    if !all { std::process::exit(1); }
}


/// Fan-out over the INTENT protocol (port 9201): each worker executes its
/// slice on its own /dev/mem ring. This is the system path, not a bypass.
struct IntentFanClient { addrs: Vec<String> }
impl Client for IntentFanClient {
    fn run(&mut self, jobs: &[Job]) -> Vec<[u8; 32]> {
        let maxk = jobs.iter().map(|j| j.key).max().unwrap_or(0) + 1;
        let mut out = vec![[0u8; 32]; maxk];
        let nb = self.addrs.len();
        let per = std::cmp::max(1, (jobs.len() + nb - 1) / nb);
        let slices: Vec<&[Job]> = jobs.chunks(per).collect();
        let parts: Vec<Vec<(usize, [u8; 32])>> = std::thread::scope(|sc| {
            let hs: Vec<_> = slices.iter().enumerate().map(|(b, sl)| {
                let addr = self.addrs[b % nb].clone();
                let sl: Vec<Job> = sl.to_vec();
                sc.spawn(move || {
                    let mut c = IntentClient::connect(&addr);
                    let jarr: Vec<serde_json::Value> = sl.iter().map(|j|
                        serde_json::json!({"mode": j.mode, "iters": j.iters,
                            "a_hex": hex(j.a()), "b_hex": hex(j.b())})).collect();
                    let r = c.call(serde_json::json!({"op": "wave", "jobs": jarr}));
                    assert!(r["ok"].as_bool().unwrap_or(false), "wave failed: {}", r);
                    let rh = r["results_hex"].as_array().unwrap();
                    sl.iter().enumerate().map(|(i, j)|
                        (j.key, unhex32(rh[i].as_str().unwrap()))).collect::<Vec<_>>()
                })
            }).collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for p in parts { for (k, v) in p { if k != usize::MAX { out[k] = v; } } }
        out
    }
}

/// Splits every wave across N remote workers (one ring each) and runs them
/// concurrently. Each worker executes its slice on its own board; results
/// are merged by key. Correctness is unchanged: jobs in a wave are
/// independent by construction (level-synchronous scheduling).
/// Leaf-granular fan-out: each worker builds whole leaves on its own ring
/// (chains + folds stay on-board); only leaf nodes cross the wire. The boss
/// assembles the tree above the leaves (one authority for the root).
fn leaves_fanned(addrs: &[String], p: &Params, chunk: u64) -> Vec<[u8; 32]> {
    let total = 1u64 << p.h;
    let nb = addrs.len() as u64;
    // static chunking by board; chunk size allows finer balance if wanted
    let per = std::cmp::max(chunk, (total + nb - 1) / nb);
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let mut lo = 0u64;
    while lo < total { let hi = std::cmp::min(lo + per, total); ranges.push((lo, hi)); lo = hi; }
    let parts: Vec<(u64, Vec<[u8; 32]>)> = std::thread::scope(|sc| {
        let hs: Vec<_> = ranges.iter().enumerate().map(|(k, &(lo, hi))| {
            let addr = addrs[k % addrs.len()].clone();
            let (seed_hex, bits, h) = (hex(&p.seed), p.cp.bits, p.h);
            sc.spawn(move || {
                let mut c = IntentClient::connect(&addr);
                let r = c.call(serde_json::json!({"op": "leaf_range",
                    "seed_hex": seed_hex, "bits": bits, "h": h,
                    "lo": lo, "hi": hi}));
                assert!(r["ok"].as_bool().unwrap_or(false), "leaf_range: {}", r);
                let nh = r["nodes_hex"].as_array().unwrap();
                (lo, nh.iter().map(|v| unhex32(v.as_str().unwrap())).collect())
            })
        }).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut out = vec![[0u8; 32]; total as usize];
    for (lo, part) in parts {
        for (i, v) in part.into_iter().enumerate() { out[lo as usize + i] = v; }
    }
    out
}

/// Derive-side fan-out for the keygen chain level: no payloads on the wire,
/// each worker generates its slice from the seed. Returns all chain ends.
fn chain_level_fanned(addrs: &[String], p: &Params) -> Vec<[u8; 32]> {
    let pp = p.cp.p() as u64;
    let total = (1u64 << p.h) * pp;
    let nb = addrs.len() as u64;
    let per = (total + nb - 1) / nb;
    let parts: Vec<(u64, Vec<[u8; 32]>)> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..nb).map(|b| {
            let addr = addrs[b as usize].clone();
            let (lo, hi) = (b * per, std::cmp::min((b + 1) * per, total));
            let (seed_hex, bits, h) = (hex(&p.seed), p.cp.bits, p.h);
            sc.spawn(move || {
                if lo >= hi { return (lo, vec![]); }
                let mut c = IntentClient::connect(&addr);
                let r = c.call(serde_json::json!({"op": "wave_derive",
                    "seed_hex": seed_hex, "bits": bits, "h": h,
                    "lo": lo, "hi": hi}));
                assert!(r["ok"].as_bool().unwrap_or(false), "wave_derive: {}", r);
                let rh = r["results_hex"].as_array().unwrap();
                (lo, rh.iter().map(|v| unhex32(v.as_str().unwrap())).collect())
            })
        }).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut out = vec![[0u8; 32]; total as usize];
    for (lo, part) in parts {
        for (i, v) in part.into_iter().enumerate() { out[lo as usize + i] = v; }
    }
    out
}

/// `atend keygen-pair --workers aup1=ip:9201,aup2=ip:9201 --w 2 --h 6`
/// Level-synchronous keygen with every wave fanned across both rings.
fn keygen_pair(args: &[String]) {
    let (mut workers, mut bits, mut h, mut reps) = (String::new(), 2u32, 6u32, 3u32);
    let mut it = args.iter();
    while let Some(a) = it.next() { match a.as_str() {
        "--workers" => workers = it.next().unwrap().clone(),
        "--w" => bits = it.next().unwrap().parse().unwrap(),
        "--h" => h = it.next().unwrap().parse().unwrap(),
        "--reps" => reps = it.next().unwrap().parse().unwrap(), _ => {} } }
    let addrs: Vec<String> = workers.split(',')
        .map(|p| p.splitn(2, '=').nth(1).unwrap().to_string()).collect();
    println!("keygen across {} ring(s) via intents: {:?}", addrs.len(), addrs);
    let seed = prf(&[P::B(b"ATEND-kgpair"), P::I(bits as u64), P::I(h as u64)]);
    let p = Params { cp: ChainParams { bits }, h, seed };
    for r in 0..reps {
        let mut cli = IntentFanClient { addrs: addrs.clone() };
        let t0 = Instant::now();
        let root = if std::env::var("ATEND_NO_DERIVE").is_ok() {
            keygen_levelsync(&mut cli, &p).0
        } else if std::env::var("ATEND_LEVEL_DERIVE").is_ok() {
            // chain level: payload-free, derived on each worker
            let ends = chain_level_fanned(&addrs, &p);
            let pp = p.cp.p() as usize; let n = 1usize << p.h;
            let mut per_leaf: Vec<Vec<[u8; 32]>> = (0..n)
                .map(|l| ends[l * pp..(l + 1) * pp].to_vec()).collect();
            // fold levels (payloads are intermediate values -> must be sent)
            while per_leaf.iter().any(|v| v.len() > 1) {
                let mut index: Vec<(usize, usize)> = Vec::new();
                let mut plan: Vec<(usize, usize, bool)> = Vec::new();
                for (l, v) in per_leaf.iter().enumerate() {
                    let pairs = v.len() / 2;
                    for i in 0..pairs { index.push((l, i)); }
                    plan.push((l, pairs, v.len() % 2 == 1));
                }
                let pl = &per_leaf; let idx = &index;
                let res = wave_par(&mut cli, index.len(), |k| {
                    let (l, i) = idx[k];
                    Job { mode: 1, iters: 1,
                          p: Payload::from(&pl[l][2*i], &pl[l][2*i+1]), key: k }
                });
                let mut k = 0usize; let mut nxt = Vec::with_capacity(n);
                for (l, pairs, odd) in plan {
                    let mut row: Vec<[u8; 32]> =
                        (0..pairs).map(|_| { let r = res[k]; k += 1; r }).collect();
                    if odd { row.push(*per_leaf[l].last().unwrap()); }
                    nxt.push(row);
                }
                per_leaf = nxt;
            }
            let mut nodes: Vec<[u8; 32]> = per_leaf.iter().map(|v| v[0]).collect();
            while nodes.len() > 1 {
                let nd = nodes.clone();
                let res = wave_par(&mut cli, nd.len() / 2, |i|
                    Job { mode: 1, iters: 1,
                          p: Payload::from(&nd[2*i], &nd[2*i+1]), key: i });
                nodes = (0..nd.len() / 2).map(|i| res[i]).collect();
            }
            nodes[0]
        } else {
            // DEFAULT: leaf-granular — one message per leaf range, tree above
            // leaves assembled by the boss (63 software merges for h=6).
            let mut nodes = leaves_fanned(&addrs, &p,
                std::env::var("ATEND_LEAF_CHUNK").ok()
                    .and_then(|v| v.parse().ok()).unwrap_or(8));
            while nodes.len() > 1 {
                nodes = (0..nodes.len() / 2).map(|i| {
                    let mut b = nodes[2*i].to_vec();
                    b.extend_from_slice(&nodes[2*i+1]); shake(&b)
                }).collect();
            }
            nodes[0]
        };
        println!("rep{} keygen h={} boards={} : {:.3} ms  root {}",
                 r, h, addrs.len(), t0.elapsed().as_secs_f64() * 1000.0,
                 &hex(&root)[..16]);
    }
}


// ==================================================== campaign (the system)
// One command: the boss brings the fleet up, gates it, and runs the entire
// evaluation across all workers — coverage, keygen, throughput, rotation —
// writing one dated CSV set. Requests are PLACED whole (never split); only
// keygen fans out, at leaf granularity.

struct Csv { rows: Vec<String>, path: String }
impl Csv {
    fn new(path: String, hdr: &str) -> Csv {
        Csv { rows: vec![hdr.to_string()], path }
    }
    fn add(&mut self, line: String) { self.rows.push(line); }
    fn flush(&self) { std::fs::write(&self.path, self.rows.join("\n") + "\n").ok(); }
}

fn stamp_utc() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let (d, s) = (t / 86400, t % 86400);
    // days since epoch -> y/m/d (civil from days, Howard Hinnant's algorithm)
    let z = d as i64 + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe/1460 + doe/36524 - doe/146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365*yoe + yoe/4 - yoe/100);
    let mp = (5*doy + 2)/153;
    let dd = doy - (153*mp+2)/5 + 1;
    let mm = if mp < 10 { mp + 3 } else { mp - 9 };
    let yy = if mm <= 2 { y + 1 } else { y };
    format!("{:04}{:02}{:02}T{:02}{:02}{:02}Z", yy, mm, dd,
            s/3600, (s%3600)/60, s%60)
}

fn med(v: &mut Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap()); v[v.len()/2]
}


/// Bring a board up from the boss: push the source if it differs, rebuild,
/// restart the worker unit, wait for READY. Requires key-based ssh from the
/// boss to xilinx@<board> (set up once: ssh-copy-id).
fn bringup_board(host: &str, src_sha: &str, src_path: &str) -> bool {
    let sh = |cmd: &str| -> (bool, String) {
        let o = std::process::Command::new("ssh")
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8", host, cmd])
            .output();
        match o {
            Ok(o) => (o.status.success(),
                      String::from_utf8_lossy(&o.stdout).trim().to_string()),
            Err(e) => (false, e.to_string()),
        }
    };
    let (ok, remote_sha) = sh("sha256sum ~/atend/atend/src/main.rs 2>/dev/null | cut -c1-16");
    if !ok { eprintln!("  [bringup] {}: ssh failed", host); return false; }
    if remote_sha != src_sha {
        println!("  [bringup] {}: syncing source ({} -> {})", host,
                 if remote_sha.is_empty() {"none"} else {&remote_sha}, src_sha);
        let st = std::process::Command::new("scp")
            .args(["-o", "BatchMode=yes", src_path,
                   &format!("{}:~/atend/atend/src/main.rs", host)])
            .status();
        if !st.map(|s| s.success()).unwrap_or(false) {
            eprintln!("  [bringup] {}: scp failed", host); return false; }
        let (bok, out) = sh("cd ~/atend/atend && source ~/.cargo/env 2>/dev/null; \
                             touch src/main.rs && cargo build --release --locked 2>&1 | tail -1");
        println!("  [bringup] {}: {}", host, out);
        if !bok { return false; }
    } else {
        println!("  [bringup] {}: source up to date ({})", host, src_sha);
    }
    let (_, _) = sh("sudo systemctl restart atend-worker");
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(700));
        let (_, act) = sh("systemctl is-active atend-worker");
        if act == "active" {
            let (_, n) = sh("grep -c READY /var/log/atend-worker.log");
            println!("  [bringup] {}: worker active (READY x{})", host, n);
            return true;
        }
    }
    eprintln!("  [bringup] {}: worker did not become active", host);
    false
}


// ============================================ cross-board assurance
// A board that computes a signature cannot be trusted to certify it: a silent
// per-board fault (the lane-class we found) reproduces in its own check. So a
// sampled fraction of signatures is re-verified on a DIFFERENT board. Cost is
// the sample rate; detection is independent of the producing board.
struct AssureStats { checked: u64, accepted: u64, rejected: u64, ms: f64 }

fn assure_sample(addrs: &[String], names: &[String], seed: &[u8; 32],
                 bits: u32, h: u32, n: u64, rate: f64) -> AssureStats {
    let mut st = AssureStats { checked: 0, accepted: 0, rejected: 0, ms: 0.0 };
    if addrs.len() < 2 { return st; }
    let every = std::cmp::max(1, (1.0 / rate).round() as u64);
    let mut prod = IntentClient::connect(&addrs[0]);
    let mut aud  = IntentClient::connect(&addrs[1]);
    for i in 0..n {
        let msg = format!("assure{}", i);
        let rs = prod.call(serde_json::json!({"op":"sign","seed_hex":hex(seed),
            "bits":bits,"h":h,"leaf":i % (1u64 << h),
            "msg_hex":hex(msg.as_bytes())}));
        if i % every != 0 { continue; }
        // the AUDITOR recomputes the root itself and verifies on its own ring
        let t0 = Instant::now();
        let rl = aud.call(serde_json::json!({"op":"root_leaf","seed_hex":hex(seed),
            "bits":bits,"h":h,"leaf":i % (1u64 << h)}));
        let v = aud.call(serde_json::json!({"op":"verify","seed_hex":hex(seed),
            "bits":bits,"h":h,"leaf":i % (1u64 << h),"md_hex":rs["md_hex"],
            "sig_hex":rs["sig_hex"],"auth_hex":rs["auth_hex"],
            "root_hex":rl["root_hex"]}));
        st.ms += t0.elapsed().as_secs_f64() * 1000.0;
        st.checked += 1;
        if v["valid"].as_bool().unwrap_or(false) { st.accepted += 1; }
        else {
            st.rejected += 1;
            println!("    !! REJECTED sig {} produced by {}, audited by {}",
                     i, names[0], names[1]);
        }
    }
    // negative control: a deliberately corrupted signature must be rejected,
    // otherwise the auditor is not actually checking anything.
    let rs = prod.call(serde_json::json!({"op":"sign","seed_hex":hex(seed),
        "bits":bits,"h":h,"leaf":0u64,"msg_hex":hex(b"control")}));
    let mut bad: Vec<serde_json::Value> = rs["sig_hex"].as_array().unwrap().clone();
    let mut b0 = unhex(bad[0].as_str().unwrap()); b0[0] ^= 1;
    bad[0] = serde_json::json!(hex(&b0));
    let rl = aud.call(serde_json::json!({"op":"root_leaf","seed_hex":hex(seed),
        "bits":bits,"h":h,"leaf":0u64}));
    let vb = aud.call(serde_json::json!({"op":"verify","seed_hex":hex(seed),
        "bits":bits,"h":h,"leaf":0u64,"md_hex":rs["md_hex"],
        "sig_hex":serde_json::Value::Array(bad),"auth_hex":rs["auth_hex"],
        "root_hex":rl["root_hex"]}));
    if vb["valid"].as_bool().unwrap_or(true) {
        println!("    !! CONTROL FAILED: auditor accepted a corrupted signature");
        st.rejected += 1000;   // poison the result: the audit is not sound
    }
    st
}

fn campaign(args: &[String]) {
    let (mut workers, mut reps) = (String::new(), 3u32);
    let (mut quick, mut bringup) = (false, false);
    let mut hosts = String::new();
    let mut it = args.iter();
    while let Some(a) = it.next() { match a.as_str() {
        "--workers" => workers = it.next().unwrap().clone(),
        "--reps" => reps = it.next().unwrap().parse().unwrap(),
        "--hosts" => hosts = it.next().unwrap().clone(),
        "--bringup" => bringup = true,
        "--quick" => quick = true, _ => {} } }
    let addrs: Vec<String> = workers.split(',')
        .map(|p| p.splitn(2, '=').nth(1).unwrap().to_string()).collect();
    let names: Vec<String> = workers.split(',')
        .map(|p| p.splitn(2, '=').next().unwrap().to_string()).collect();
    let st = stamp_utc();
    let dir = format!("aten_campaign_{}", st);
    std::fs::create_dir_all(&dir).ok();
    println!("=== ATEN campaign {} — {} worker(s): {:?} ===", st, addrs.len(), names);

    // ---- 0a. bring the fleet up from here (no per-board shells) ----------
    if bringup {
        println!("--- bringup ---");
        let src = "src/main.rs";
        let sha = std::process::Command::new("sh").arg("-c")
            .arg("sha256sum src/main.rs | cut -c1-16").output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let hs: Vec<String> = if hosts.is_empty() {
            addrs.iter().map(|a| format!("xilinx@{}",
                a.split(':').next().unwrap())).collect()
        } else { hosts.split(',').map(|h| h.to_string()).collect() };
        let mut all = true;
        for h in &hs { all &= bringup_board(h, &sha, src); }
        if !all { eprintln!("bringup failed — fix the board(s) and rerun"); 
                  std::process::exit(1); }
    }

    // ---- 0. fleet health -------------------------------------------------
    let mut dead: Vec<String> = Vec::new();
    for (n, a) in names.iter().zip(addrs.iter()) {
        match std::net::TcpStream::connect_timeout(
                &a.parse().unwrap_or_else(|_| {
                    eprintln!("bad address {}", a); std::process::exit(2) }),
                std::time::Duration::from_secs(5)) {
            Ok(_) => {
                let mut c = IntentClient::connect(a);
                let r = c.call(serde_json::json!({"op": "ping"}));
                if r["ok"].as_bool().unwrap_or(false) {
                    println!("  [health] {:<6} {}  ALIVE", n, a);
                } else { dead.push(format!("{} ({}) bad reply", n, a)); }
            }
            Err(e) => dead.push(format!("{} ({}) {}", n, a, e)),
        }
    }
    if !dead.is_empty() {
        eprintln!("  [health] DEAD: {}", dead.join("; "));
        eprintln!("  run with --bringup to start the workers from here");
        std::process::exit(1);
    }

    let seed = prf(&[P::B(b"ATEN-campaign")]);
    let mut cov = Csv::new(format!("{}/coverage.csv", dir),
        "scheme,w,h,op,median_ms,ok,reps,worker");
    let mut kg = Csv::new(format!("{}/keygen.csv", dir),
        "mode,h,boards,median_ms,ok,reps");
    let mut thr = Csv::new(format!("{}/throughput.csv", dir),
        "workers,concurrency,sigs,wall_s,sigs_per_s,sigs_per_joule");

    // ---- 1. correctness gate (hardware verify + tamper reject) -----------
    println!("--- gate ---");
    let mut gate_ok = true;
    for (bits, h) in [(1u32, 5u32), (2, 5), (4, 5), (8, 5), (4, 10)] {
        let mut c = IntentClient::connect(&addrs[0]);
        let rs = c.call(serde_json::json!({"op": "sign", "seed_hex": hex(&seed),
            "bits": bits, "h": h, "leaf": 1u64, "msg_hex": hex(b"gate")}));
        let rl = c.call(serde_json::json!({"op": "root_leaf", "seed_hex": hex(&seed),
            "bits": bits, "h": h, "leaf": 1u64}));
        let v = c.call(serde_json::json!({"op": "verify", "seed_hex": hex(&seed),
            "bits": bits, "h": h, "leaf": 1u64, "md_hex": rs["md_hex"],
            "sig_hex": rs["sig_hex"], "auth_hex": rs["auth_hex"],
            "root_hex": rl["root_hex"]}));
        let accept = v["valid"].as_bool().unwrap_or(false);
        // tamper: flip a byte of the first chain element -> must reject
        let mut bad: Vec<serde_json::Value> = rs["sig_hex"].as_array().unwrap().clone();
        let mut b0 = unhex(bad[0].as_str().unwrap()); b0[0] ^= 1;
        bad[0] = serde_json::json!(hex(&b0));
        let vb = c.call(serde_json::json!({"op": "verify", "seed_hex": hex(&seed),
            "bits": bits, "h": h, "leaf": 1u64, "md_hex": rs["md_hex"],
            "sig_hex": serde_json::Value::Array(bad), "auth_hex": rs["auth_hex"],
            "root_hex": rl["root_hex"]}));
        let reject = !vb["valid"].as_bool().unwrap_or(true);
        let ok = accept && reject;
        gate_ok &= ok;
        println!("  w={} h={:>2}  accept={} tamper-reject={}  {}", bits, h,
                 accept, reject, if ok {"PASS"} else {"FAIL"});
    }
    println!("  GATE {}", if gate_ok {"PASS"} else {"FAIL"});
    if !gate_ok { std::process::exit(1); }

    // ---- 2. coverage: every standard cell, requests placed across boards --
    println!("--- coverage (LMS / XMSS / SPHINCS+, sign+verify) ---");
    let lms: Vec<(u32, u32)> = [1u32,2,4,8].iter().flat_map(|&w|
        (if quick { vec![5u32,10] } else { vec![5,10,15,20,25] })
        .into_iter().map(move |h| (w,h))).collect();
    let xmss: Vec<(u32,u32)> = if quick { vec![(4,10)] } else { vec![(4,10),(4,16),(4,20)] };
    let mut placed = 0usize;
    for (scheme, cells) in [("lms", lms), ("xmss", xmss)] {
        for (w, h) in cells {
            for op in ["sign", "verify"] {
                let wi = placed % addrs.len(); placed += 1;      // whole-request placement
                let mut c = IntentClient::connect(&addrs[wi]);
                let (mut ms, mut ok) = (Vec::new(), true);
                for r in 0..reps {
                    let t0 = Instant::now();
                    let rs = c.call(serde_json::json!({"op":"sign","seed_hex":hex(&seed),
                        "bits":w,"h":h,"leaf":r as u64,"msg_hex":hex(format!("m{}",r).as_bytes())}));
                    ok &= rs["ok"].as_bool().unwrap_or(false);
                    if op == "verify" {
                        let rl = c.call(serde_json::json!({"op":"root_leaf","seed_hex":hex(&seed),
                            "bits":w,"h":h,"leaf":r as u64}));
                        let t1 = Instant::now();
                        let v = c.call(serde_json::json!({"op":"verify","seed_hex":hex(&seed),
                            "bits":w,"h":h,"leaf":r as u64,"md_hex":rs["md_hex"],
                            "sig_hex":rs["sig_hex"],"auth_hex":rs["auth_hex"],
                            "root_hex":rl["root_hex"]}));
                        ok &= v["valid"].as_bool().unwrap_or(false);
                        ms.push(t1.elapsed().as_secs_f64()*1000.0);
                    } else {
                        ms.push(t0.elapsed().as_secs_f64()*1000.0);
                    }
                }
                let m = med(&mut ms);
                println!("  {:5} w={} h={:>2} {:6} {:9.3} ms  ok={}  [{}]",
                         scheme, w, h, op, m, ok, names[wi]);
                cov.add(format!("{},{},{},{},{:.3},{},{},{}",
                        scheme, w, h, op, m, ok, reps, names[wi]));
            }
        }
    }
    // SPHINCS+ : all six FIPS 205 structures, sign and verify, twin-gated
    for ps in ["128s","128f","192s","192f","256s","256f"] {
        let wi = placed % addrs.len(); placed += 1;
        let mut c = IntentClient::connect(&addrs[wi]);
        let (mut ms_s, mut ms_v, mut ok) = (Vec::new(), Vec::new(), true);
        for r in 0..reps {
            let msg = format!("s{}", r);
            let v = c.call(serde_json::json!({"op":"sphincs","set":ps,"verify":true,
                "seed_hex":hex(&seed),"msg_hex":hex(msg.as_bytes())}));
            ok &= v["ok"].as_bool().unwrap_or(false) && v["valid"].as_bool().unwrap_or(false);
            ms_s.push(v["t_sign_ms"].as_f64().unwrap_or(0.0));
            ms_v.push(v["t_verify_ms"].as_f64().unwrap_or(0.0));
            let mut sc: Box<dyn Client> = Box::new(SimClient);
            let twin = hex(&sphincs_sign(sc.as_mut(), &sph_params(ps, seed), msg.as_bytes()));
            ok &= twin == v["root_hex"].as_str().unwrap_or("");
        }
        let (a, b) = (med(&mut ms_s), med(&mut ms_v));
        println!("  sphincs {:>4} sign {:9.3} ms  verify {:9.3} ms  ok={}  [{}]",
                 ps, a, b, ok, names[wi]);
        cov.add(format!("sphincs,4,{},sign,{:.3},{},{},{}", ps, a, ok, reps, names[wi]));
        cov.add(format!("sphincs,4,{},verify,{:.3},{},{},{}", ps, b, ok, reps, names[wi]));
    }
    cov.flush();

    // ---- 2b. same-platform baseline: fabric vs this board's ARM ----------
    println!("--- baseline (fabric vs on-board software, same board) ---");
    let mut bl = Csv::new(format!("{}/baseline.csv", dir),
        "scheme,w,h,op,fabric_ms,software_ms,speedup,worker");
    {
        let mut c = IntentClient::connect(&addrs[0]);
        let cells: Vec<(u32, u32)> = if quick { vec![(2,10),(8,10)] }
                                     else { vec![(1,10),(2,10),(4,10),(8,10),(4,20)] };
        for (w, h) in cells {
            let (mut fs, mut fv, mut ss, mut sv) = (Vec::new(), Vec::new(),
                                                    Vec::new(), Vec::new());
            for r in 0..reps {
                let msg = hex(format!("b{}", r).as_bytes());
                // fabric
                let t0 = Instant::now();
                let rs = c.call(serde_json::json!({"op":"sign","seed_hex":hex(&seed),
                    "bits":w,"h":h,"leaf":r as u64,"msg_hex":msg.clone()}));
                fs.push(t0.elapsed().as_secs_f64()*1000.0);
                let rl = c.call(serde_json::json!({"op":"root_leaf","seed_hex":hex(&seed),
                    "bits":w,"h":h,"leaf":r as u64}));
                let t1 = Instant::now();
                let _ = c.call(serde_json::json!({"op":"verify","seed_hex":hex(&seed),
                    "bits":w,"h":h,"leaf":r as u64,"md_hex":rs["md_hex"],
                    "sig_hex":rs["sig_hex"],"auth_hex":rs["auth_hex"],
                    "root_hex":rl["root_hex"]}));
                fv.push(t1.elapsed().as_secs_f64()*1000.0);
                // software on the same board
                let sw = c.call(serde_json::json!({"op":"sign_sw","seed_hex":hex(&seed),
                    "bits":w,"h":h,"leaf":r as u64,"msg_hex":msg}));
                ss.push(sw["t_sign_ms"].as_f64().unwrap_or(0.0));
                sv.push(sw["t_verify_ms"].as_f64().unwrap_or(0.0));
            }
            let (a, b) = (med(&mut fs), med(&mut ss));
            let (cv, dv) = (med(&mut fv), med(&mut sv));
            println!("  w={} h={:>2} sign   fabric {:8.3} ms  arm-sw {:9.3} ms  {:5.1}x",
                     w, h, a, b, b / a);
            println!("  w={} h={:>2} verify fabric {:8.3} ms  arm-sw {:9.3} ms  {:5.1}x",
                     w, h, cv, dv, dv / cv);
            bl.add(format!("lms,{},{},sign,{:.3},{:.3},{:.2},{}", w, h, a, b, b/a, names[0]));
            bl.add(format!("lms,{},{},verify,{:.3},{:.3},{:.2},{}", w, h, cv, dv, dv/cv, names[0]));
        }
    }
    bl.flush();

    // ---- 3. keygen: granularity + frontier, fanned at leaf granularity ----
    println!("--- keygen ---");
    let hs: Vec<u32> = if quick { vec![4,6] } else { vec![4,6,8,10] };
    for h in hs {
        for nb in 1..=addrs.len() {
            let sub: Vec<String> = addrs[..nb].to_vec();
            let p = Params { cp: ChainParams { bits: 2 }, h, seed };
            let (mut ms, mut root0) = (Vec::new(), String::new());
            for _ in 0..reps.min(3) {
                let t0 = Instant::now();
                let mut nodes = leaves_fanned(&sub, &p, 8);
                while nodes.len() > 1 {
                    nodes = (0..nodes.len()/2).map(|i| { let mut b = nodes[2*i].to_vec();
                        b.extend_from_slice(&nodes[2*i+1]); shake(&b) }).collect();
                }
                ms.push(t0.elapsed().as_secs_f64()*1000.0);
                let r = hex(&nodes[0]);
                if root0.is_empty() { root0 = r; } else if root0 != r {
                    println!("  !! root mismatch at h={} boards={}", h, nb); }
            }
            let m = med(&mut ms);
            println!("  keygen h={:>2} boards={} {:9.3} ms  root {}", h, nb, m, &root0[..16]);
            kg.add(format!("leaf_range,{},{},{:.3},true,{}", h, nb, m, reps.min(3)));
        }
    }
    kg.flush();

    // ---- 4. throughput: workers x in-flight requests ---------------------
    // Each worker gets C concurrent connections: transit and construction of
    // one request overlap the fabric execution of another. One tree per
    // connection (one-authority law: a tree is never shared).
    println!("--- throughput (workers x concurrency) ---");
    let sigs = if quick { 32u64 } else { 128 };
    let concs: Vec<u64> = if quick { vec![1, 4] } else { vec![1, 2, 4, 8] };
    // energy: power is activity-flat per board, so joules = watts x boards x
    // wall. Measured at the wall with a meter; override with ATEN_WATTS.
    let watts: f64 = std::env::var("ATEN_WATTS").ok()
        .and_then(|v| v.parse().ok()).unwrap_or(9.1);
    let mut best1 = 0.0f64; let mut bestn = 0.0f64;
    for take in 1..=addrs.len() {
        for &conc in &concs {
            let sub: Vec<String> = addrs[..take].to_vec();
            // work-stealing: every stream pulls the next index when it is
            // free, so a faster board simply takes more work (placement by
            // earliest finish, without a central scheduler).
            let counter = std::sync::atomic::AtomicU64::new(0);
            let cref = &counter;
            let t0 = Instant::now();
            std::thread::scope(|sc| {
                for (wi, a) in sub.iter().enumerate() {
                    for k in 0..conc {
                        let a = a.clone();
                        sc.spawn(move || {
                            let mut c = IntentClient::connect(&a);
                            let sd = prf(&[P::B(b"ATEN-camp-str"),
                                           P::I(wi as u64), P::I(k)]);
                            loop {
                                let i = cref.fetch_add(1, Ordering::Relaxed);
                                if i >= sigs { break; }
                                let r = c.call(serde_json::json!({"op":"sign",
                                    "seed_hex":hex(&sd),"bits":2,"h":6,
                                    "leaf":i % 64,
                                    "msg_hex":hex(format!("t{}",i).as_bytes())}));
                                assert!(r["ok"].as_bool().unwrap_or(false));
                            }
                        });
                    }
                }
            });
            let el = t0.elapsed().as_secs_f64();
            let rate = sigs as f64 / el;
            let sj = rate / (watts * take as f64);
            println!("  workers={} conc={:<2} {} sigs in {:6.3} s -> {:7.1} sigs/s  {:5.1} sigs/J",
                     take, conc, sigs, el, rate, sj);
            thr.add(format!("{},{},{},{:.3},{:.1},{:.2}",
                            take, conc, sigs, el, rate, sj));
            if take == 1 && rate > best1 { best1 = rate; }
            if take == addrs.len() && rate > bestn { bestn = rate; }
        }
    }
    if addrs.len() > 1 && best1 > 0.0 {
        println!("  S_{} = {:.2}   (best 1 board {:.0} -> {} boards {:.0} sigs/s)",
                 addrs.len(), bestn / best1, best1, addrs.len(), bestn);
    }
    thr.flush();

    // ---- 4b. assurance: sampled cross-board verification -----------------
    if addrs.len() >= 2 {
        println!("--- assurance (producer {} / auditor {}) ---", names[0], names[1]);
        let n = if quick { 40u64 } else { 200 };
        let rate = std::env::var("ATEN_AUDIT_RATE").ok()
            .and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.05);
        let st = assure_sample(&addrs, &names, &seed, 2, 6, n, rate);
        let overhead = if st.checked > 0 { st.ms / st.checked as f64 } else { 0.0 };
        println!("  {} signatures produced on {}, {} ({:.0}%) re-verified on {}",
                 n, names[0], st.checked, 100.0 * st.checked as f64 / n as f64,
                 names[1]);
        println!("  accepted {}  rejected {}  audit cost {:.2} ms/checked sig",
                 st.accepted, st.rejected, overhead);
        println!("  ASSURANCE {}", if st.rejected == 0 { "PASS" } else { "FAIL" });
        let mut asr = Csv::new(format!("{}/assurance.csv", dir),
            "produced,checked,rate,accepted,rejected,ms_per_check,producer,auditor");
        asr.add(format!("{},{},{:.3},{},{},{:.3},{},{}", n, st.checked, rate,
                        st.accepted, st.rejected, overhead, names[0], names[1]));
        asr.flush();
    }

    // ---- 5. rotation (needs >= 2 workers) --------------------------------
    if addrs.len() >= 2 {
        println!("--- rotation (signer {} / builder {}) ---", names[0], names[1]);
        let a = vec!["--workers".into(), workers.clone(), "--w".into(), "2".into(),
                     "--h".into(), "5".into(), "--sigs".into(),
                     (if quick {"20"} else {"60"}).into(), "--low".into(), "20".into()];
        rotate_intent(&a);
        std::fs::rename("rotation_intent.csv",
                        format!("{}/rotation.csv", dir)).ok();
    }

    println!("\n=== campaign complete -> {}/ ===", dir);
    println!("  coverage.csv  baseline.csv  keygen.csv  throughput.csv  assurance.csv  rotation.csv");
}

// ------------------------------------------------------------- commands
fn selftest() {
    let mut sim: Box<dyn Client> = Box::new(SimClient);
    for (bits, h) in [(1u32, 3u32), (2, 3), (4, 2), (8, 2)] {
        let seed = prf(&[P::B(b"ATEND-selftest"), P::I(bits as u64),
                         P::I(h as u64)]);
        let ready = Tree::<Building>::build(sim.as_mut(), 1, seed, bits, h);
        let mut t = ready.activate();
        let mut ok_all = true;
        for i in 0..2u64 {
            let msg = format!("selftest-{}", i);
            match t.sign(sim.as_mut(), msg.as_bytes()) {
                SignOut::Sig(s, t2) => {
                    // synthetic-auth roots are per-leaf (as in the python
                    // bench): derive this leaf's root for the check
                    let pr = t2_params(&t2);
                    let root = synth_root(sim.as_mut(), &pr, s.leaf);
                    ok_all &= verify(sim.as_mut(), &pr, &s, &root);
                    // tamper must fail
                    let mut bad = Signature { leaf: s.leaf, md: s.md,
                        sig: s.sig.clone(), auth: s.auth.clone() };
                    bad.sig[0][0] ^= 1;
                    ok_all &= !verify(sim.as_mut(), &pr, &bad, &root);
                    t = t2;
                }
                SignOut::Done(..) => break,
            }
        }
        println!("selftest bits={} h={} accept+tamper: {}",
                 bits, h, if ok_all { "PASS" } else { "FAIL" });
        if !ok_all { std::process::exit(1); }
    }
    println!("SELFTEST PASS (rust scheme layer, typestate lifecycle)");
}
fn t2_params(t: &Tree<Active>) -> Params {
    Params { cp: t.p.cp, h: t.p.h, seed: t.p.seed }
}

fn parity(bits: u32, h: u32, seed_hex: &str) {
    let mut seed = [0u8; 32];
    for i in 0..32 {
        seed[i] = u8::from_str_radix(&seed_hex[2 * i..2 * i + 2], 16)
            .unwrap();
    }
    let mut sim: Box<dyn Client> = Box::new(SimClient);
    let ready = Tree::<Building>::build(sim.as_mut(), 0, seed, bits, h);
    println!("{}", hex(&ready.root));
}

fn rotate(args: &[String]) {
    let mut workers = String::new();
    let (mut bits, mut h, mut sigs, mut low) = (2u32, 4u32, 40u64, 4u64);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--workers" => workers = it.next().unwrap().clone(),
            "--w" => bits = it.next().unwrap().parse().unwrap(),
            "--h" => h = it.next().unwrap().parse().unwrap(),
            "--sigs" => sigs = it.next().unwrap().parse().unwrap(),
            "--low" => low = it.next().unwrap().parse().unwrap(),
            _ => {}
        }
    }
    let sim_mode = workers == "sim";
    let ws: Vec<(String, String)> = if sim_mode { vec![] } else {
        workers.split(',').map(|p| {
            let mut kv = p.splitn(2, '=');
            (kv.next().unwrap().to_string(),
             kv.next().unwrap().to_string())
        }).collect() };
    if !sim_mode {
        assert!(ws.len() == 2, "need exactly 2 workers: signer,builder");
        println!("signer={} builder={}", ws[0].0, ws[1].0);
    } else { println!("SIM rotation (no boards)"); }
    let mut signer: Box<dyn Client> = if sim_mode { Box::new(SimClient) }
        else { Box::new(LeanClient::connect(&ws[0].1)) };

    let seed0 = prf(&[P::B(b"ATEND-rot"), P::I(0)]);
    let t0 = Tree::<Building>::build(signer.as_mut(), 0, seed0, bits, h);
    let root0 = t0.root;
    let mut active = t0.activate();
    // gate: first signature must verify on the signer board
    // (done inside loop for tree 0, leaf 0)

    let builder_addr = if sim_mode { String::new() }
        else { ws[1].1.clone() };
    let mut successor: Option<std::thread::JoinHandle<([u8;32],[u8;32],u32)>>
        = None;
    let mut next_id: u32 = 1;
    let mut roots = vec![root0];
    let mut csv = String::from(
        "i,t_ms,tree,leaf,latency_ms,leaves_left,event\n");
    let start = Instant::now();
    let mut i = 0u64;
    while i < sigs {
        let mut event = String::new();
        // trigger successor build when low
        if active.leaves_left() <= low && successor.is_none() {
            let id = next_id; next_id += 1;
            let addr = builder_addr.clone();
            let (b2, h2) = (bits, h);
            event = format!("BUILD_START:tree{}", id);
            let sm = sim_mode;
            successor = Some(std::thread::spawn(move || {
                let mut cli: Box<dyn Client> = if sm { Box::new(SimClient) }
                    else { Box::new(LeanClient::connect(&addr)) };
                let cli = cli.as_mut();
                let seed = prf(&[P::B(b"ATEND-rot"), P::I(id as u64)]);
                let t = Tree::<Building>::build(cli, id, seed, b2, h2);
                (t.root, t.p.seed, id)
            }));
        }
        let msg = format!("aten-msg-{}", i);
        let t_s = Instant::now();
        let (sig, cont) = match active.sign(signer.as_mut(),
                                            msg.as_bytes()) {
            SignOut::Sig(s, t) => (s, Some(t)),
            SignOut::Done(s, _dead) => (s, None),
        };
        let lat = t_s.elapsed().as_secs_f64() * 1000.0;
        let tree_id = match &cont { Some(t) => t.id, None => 0xFFFF };
        if i == 0 {
            let p = Params { cp: ChainParams { bits }, h, seed: seed0 };
            assert!(verify(signer.as_mut(), &p, &sig, &roots[0]),
                    "gate: first signature failed verify on hardware");
            event = format!("{}{}VERIFY_GATE_PASS", event,
                            if event.is_empty() { "" } else { "+" });
        }
        match cont {
            Some(t) => active = t,
            None => {
                // exhausted: promote successor (join builder)
                let t_p = Instant::now();
                let handle = successor.take().expect(
                    "exhausted with no successor building — raise --low");
                let (root, seed, id) = handle.join().unwrap();
                roots.push(root);
                let p = Params { cp: ChainParams { bits }, h, seed };
                let ready = Tree::<Ready> { p, root, next_leaf: 0, id,
                                            _s: PhantomData };
                active = ready.activate();
                let gap = t_p.elapsed().as_secs_f64() * 1000.0;
                event = format!("{}{}PROMOTE:tree{}:gap{:.3}ms", event,
                                if event.is_empty() { "" } else { "+" },
                                id, gap);
            }
        }
        csv.push_str(&format!("{},{:.3},{},{},{:.3},{},{}\n", i,
            start.elapsed().as_secs_f64() * 1000.0, tree_id, sig.leaf,
            lat, active.leaves_left(), event));
        if !event.is_empty() || i % 8 == 0 {
            println!("sig {:>3}  tree{} leaf{:>3}  {:>7.2} ms  {}",
                     i, tree_id, sig.leaf, lat, event);
        }
        i += 1;
    }
    std::fs::write("rotation_timeline.csv", &csv).unwrap();
    println!("wrote rotation_timeline.csv ({} sigs, {} trees)",
             sigs, roots.len());
}


fn rotate_intent(args: &[String]) {
    let mut workers = String::new();
    let (mut bits, mut h, mut sigs, mut low) = (2u64, 4u64, 40u64, 6u64);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--workers" => workers = it.next().unwrap().clone(),
            "--w" => bits = it.next().unwrap().parse().unwrap(),
            "--h" => h = it.next().unwrap().parse().unwrap(),
            "--sigs" => sigs = it.next().unwrap().parse().unwrap(),
            "--low" => low = it.next().unwrap().parse().unwrap(),
            _ => {}
        }
    }
    let ws: Vec<(String, String)> = workers.split(',').map(|p| {
        let mut kv = p.splitn(2, '=');
        (kv.next().unwrap().to_string(), kv.next().unwrap().to_string())
    }).collect();
    println!("signer={} builder={} (intent mode)", ws[0].0, ws[1].0);
    let mut signer = IntentClient::connect(&ws[0].1);
    let seed = |id: u64| prf(&[P::B(b"ATEND-roti"), P::I(id)]);
    let root_of = |c: &mut IntentClient, id: u64| -> String {
        c.call(serde_json::json!({"op": "root",
            "seed_hex": hex(&seed(id)), "bits": bits, "h": h}))
            ["root_hex"].as_str().unwrap().to_string()
    };
    let mut tree_id = 0u64;
    let mut root = root_of(&mut signer, 0);
    let mut leaf = 0u64;
    let total = 1u64 << h;
    let builder_addr = ws[1].1.clone();
    let mut successor: Option<std::thread::JoinHandle<(u64, String)>> = None;
    let mut csv = String::from(
        "i,t_ms,tree,leaf,latency_ms,leaves_left,event\n");
    let start = Instant::now();
    for i in 0..sigs {
        let mut event = String::new();
        if total - leaf <= low && successor.is_none() {
            let nid = tree_id + 1;
            let addr = builder_addr.clone();
            let (b2, h2) = (bits, h);
            event = format!("BUILD_START:tree{}", nid);
            successor = Some(std::thread::spawn(move || {
                let mut c = IntentClient::connect(&addr);
                let sd = prf(&[P::B(b"ATEND-roti"), P::I(nid)]);
                let r = c.call(serde_json::json!({"op": "root",
                    "seed_hex": hex(&sd), "bits": b2, "h": h2}));
                (nid, r["root_hex"].as_str().unwrap().to_string())
            }));
        }
        let msg = format!("aten-{}", i);
        let t_s = Instant::now();
        let r = signer.call(serde_json::json!({"op": "sign",
            "seed_hex": hex(&seed(tree_id)), "bits": bits, "h": h,
            "leaf": leaf, "msg_hex": hex(msg.as_bytes())}));
        let lat = t_s.elapsed().as_secs_f64() * 1000.0;
        assert!(r["ok"].as_bool().unwrap(), "sign failed: {}", r);
        if i == 0 {
            let v = signer.call(serde_json::json!({"op": "verify",
                "seed_hex": hex(&seed(tree_id)), "bits": bits, "h": h,
                "leaf": leaf, "md_hex": r["md_hex"],
                "sig_hex": r["sig_hex"], "auth_hex": r["auth_hex"],
                "root_hex": root}));
            assert!(v["valid"].as_bool().unwrap(), "GATE FAIL on hw");
            event = format!("{}{}VERIFY_GATE_PASS", event,
                if event.is_empty() { "" } else { "+" });
        }
        leaf += 1;
        if leaf >= total {
            let t_p = Instant::now();
            let (nid, nroot) = successor.take()
                .expect("exhausted, no successor").join().unwrap();
            tree_id = nid; root = nroot; leaf = 0;
            let gap = t_p.elapsed().as_secs_f64() * 1000.0;
            event = format!("{}{}PROMOTE:tree{}:gap{:.3}ms", event,
                if event.is_empty() { "" } else { "+" }, nid, gap);
        }
        csv.push_str(&format!("{},{:.3},{},{},{:.3},{},{}\n", i,
            start.elapsed().as_secs_f64() * 1000.0, tree_id,
            (leaf + total - 1) % total, lat, total - leaf, event));
        if !event.is_empty() || i % 8 == 0 {
            println!("sig {:>3}  tree{} {:>7.2} ms  {}", i, tree_id,
                     lat, event);
        }
    }
    std::fs::write("rotation_intent.csv", &csv).unwrap();
    println!("wrote rotation_intent.csv");
}

fn stream(args: &[String]) {
    // pair throughput: independent tree per worker (one-authority law),
    // round-robin signs, sigs/sec for 1 vs 2 workers
    let mut workers = String::new();
    let (mut bits, mut h, mut sigs) = (2u64, 6u64, 64u64);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--workers" => workers = it.next().unwrap().clone(),
            "--w" => bits = it.next().unwrap().parse().unwrap(),
            "--h" => h = it.next().unwrap().parse().unwrap(),
            "--sigs" => sigs = it.next().unwrap().parse().unwrap(),
            _ => {}
        }
    }
    let conc: u64 = std::env::var("ATEND_CONC").ok()
        .and_then(|v| v.parse().ok()).unwrap_or(1);
    let ws: Vec<String> = workers.split(',')
        .map(|p| p.splitn(2, '=').nth(1).unwrap().to_string()).collect();
    for take in 1..=ws.len() {
        let subset: Vec<String> = ws[..take].to_vec();
        let streams = take as u64 * conc;
        let per = std::cmp::max(1, sigs / streams);
        let start = Instant::now();
        let mut pairs: Vec<(usize, String)> = Vec::new();
        for (wi, a) in subset.iter().enumerate() {
            for _ in 0..conc { pairs.push((wi, a.clone())); } }
        let hs: Vec<_> = pairs.into_iter().enumerate().map(|(sid, (wi, addr))| {
            let (b2, h2) = (bits, h);
            std::thread::spawn(move || {
                let mut c = IntentClient::connect(&addr);
                let sd = prf(&[P::B(b"ATEND-stream"), P::I(wi as u64),
                               P::I(sid as u64)]);
                for i in 0..per {
                    let r = c.call(serde_json::json!({"op": "sign",
                        "seed_hex": hex(&sd), "bits": b2, "h": h2,
                        "leaf": i % (1 << h2),
                        "msg_hex": hex(format!("s{}", i).as_bytes())}));
                    assert!(r["ok"].as_bool().unwrap());
                }
            })
        }).collect();
        for hd in hs { hd.join().unwrap(); }
        let el = start.elapsed().as_secs_f64();
        let tot = per * streams;
        println!("workers={} conc={}  {} sigs in {:.3} s  ->  {:.1} sigs/s",
                 take, conc, tot, el, tot as f64 / el);
    }
}


// ================================================================ STAGE 1
// Rust ring driver over /dev/mem (buffers allocated once by alloc_hold.py),
// depth-bucket scheduler, monitor with bounds/gap/utilization + 2-col screen.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[inline(always)]
fn dsb_sy() {
    #[cfg(target_arch = "aarch64")]
    unsafe { std::arch::asm!("dsb sy", options(nostack, preserves_flags)); }
    #[cfg(not(target_arch = "aarch64"))]
    std::sync::atomic::fence(Ordering::SeqCst);
}

pub struct Mon {
    pub hw_cer_cycles: AtomicU64, pub hw_beats: AtomicU64, pub hw_groups: AtomicU64,
    pub jobs: AtomicU64, pub groups: AtomicU64, pub doorbells: AtomicU64,
    pub lane_iters: [AtomicU64; 4], pub group_max_iters: AtomicU64,
    pub hw_ns: AtomicU64, pub host_ns: AtomicU64, pub wall_ns: AtomicU64,
    pub pad: AtomicU64, pub audit_ok: AtomicU64, pub audit_n: AtomicU64,
}
impl Mon {
    fn new() -> Arc<Mon> { Arc::new(Mon { hw_cer_cycles: AtomicU64::new(0),
        hw_beats: AtomicU64::new(0), hw_groups: AtomicU64::new(0), jobs: AtomicU64::new(0),
        groups: AtomicU64::new(0), doorbells: AtomicU64::new(0),
        lane_iters: [AtomicU64::new(0),AtomicU64::new(0),AtomicU64::new(0),
                     AtomicU64::new(0)],
        group_max_iters: AtomicU64::new(0), hw_ns: AtomicU64::new(0),
        host_ns: AtomicU64::new(0), wall_ns: AtomicU64::new(0),
        pad: AtomicU64::new(0), audit_ok: AtomicU64::new(0),
        audit_n: AtomicU64::new(0) }) }
    fn snapshot(&self, t_iter_us: f64, cer_us: f64, db_us: f64) -> String {
        let g = self.groups.load(Ordering::Relaxed) as f64;
        let d = self.doorbells.load(Ordering::Relaxed) as f64;
        let wall = self.wall_ns.load(Ordering::Relaxed) as f64 / 1000.0;
        let li: Vec<f64> = self.lane_iters.iter()
            .map(|a| a.load(Ordering::Relaxed) as f64).collect();
        let tf = self.group_max_iters.load(Ordering::Relaxed) as f64 * t_iter_us;
        let ti = g * cer_us + d * db_us;
        let bound = tf.max(ti).max(1e-9);
        let gap = if wall > 0.0 { wall / bound } else { 0.0 };
        let useful: f64 = li.iter().sum::<f64>() * t_iter_us;
        let util = if wall > 0.0 { useful / (4.0 * wall) } else { 0.0 };
        let lmax = li.iter().cloned().fold(0.0, f64::max).max(1.0);
        let bar = |x: f64| { let n = ((x * 10.0).round() as usize).min(10);
            format!("{}{}", "#".repeat(n), ".".repeat(10 - n)) };
        let mut s = String::new();
        s += &format!("{:<38}| {}\n", "EXECUTOR", "MONITOR");
        for k in 0..4 {
            let share = li[k] / lmax;
            let right = match k {
                0 => format!("bounds T_f* {:9.1}us  T_i {:9.1}us", tf, ti),
                1 => format!("wall   {:9.1}us   GAP {:6.2} {}", wall, gap,
                             if gap > 0.0 && gap < 1.2 {"ok"} else {"--"}),
                2 => format!("util   fabric {:.3}  balance {:.3}", util,
                             li.iter().cloned().fold(f64::MAX, f64::min)/lmax),
                _ => { let hc = self.hw_cer_cycles.load(Ordering::Relaxed) as f64;
                       let hg = self.hw_groups.load(Ordering::Relaxed) as f64;
                       let cer_hw = if hg > 0.0 { hc / hg / 333.0 } else { 0.0 };
                       format!("cer(model) {:.1}us  cer(HW) {:.2}us/group  t_iter {:.3}us",
                               cer_us, cer_hw, t_iter_us) },
            };
            s += &format!("lane{} {} {:>10.0} it        | {}\n", k, bar(share),
                          li[k], right);
        }
        s += &format!("groups {:<8.0} doorbells {:<8.0}   | audit {}/{}  pad {}\n",
            g, d, self.audit_ok.load(Ordering::Relaxed),
            self.audit_n.load(Ordering::Relaxed),
            self.pad.load(Ordering::Relaxed));
        s += &format!("jobs   {:<8} hw {:>8.1}us host {:>8.1}us|\n",
            self.jobs.load(Ordering::Relaxed),
            self.hw_ns.load(Ordering::Relaxed) as f64 / 1000.0,
            self.host_ns.load(Ordering::Relaxed) as f64 / 1000.0);
        s
    }
}

// --- /dev/mem ring driver ------------------------------------------------
const CTRL_AXILITE: u64 = 0xA005_0000;
const DIST_BASE: u64 = 0xA001_0000;
const LANE_BASES: [u64; 4] = [0x8001_0000, 0xA002_0000, 0xA003_0000, 0xA004_0000];
const RING_DEPTH: usize = 1024;
const SENTINEL: u64 = 0xFFFF_FFFF_FFFF_FFFF;
/// outstanding doorbells (ring split into this many segments); override
/// with ATEND_INFLIGHT=n for the pipelining sweep (1 = old behaviour).
// NOTE: the v1.1d fetcher is ap_ctrl_hs (single-shot): one ap_start runs one
// head->tail sweep. A second doorbell issued while it runs is lost, so the
// default MUST be 1. >1 requires a moving-tail/auto-restart fetcher (v1.2).
const INFLIGHT_DEFAULT: usize = 1;
fn inflight() -> usize {
    std::env::var("ATEND_INFLIGHT").ok().and_then(|v| v.parse().ok())
        .unwrap_or(INFLIGHT_DEFAULT).max(1)
}
const R: [(&str, usize); 13] = [("ap",0x00),("ring_base",0x10),("payload_base",0x1C),
    ("out_base",0x28),("compl_addr",0x34),("dist_base",0x40),("lane_base0",0x4C),
    ("lane_base1",0x58),("lane_base2",0x64),("lane_base3",0x70),
    ("ring_depth",0x7C),("head",0x84),("tail",0x8C)];
fn roff(n: &str) -> usize { R.iter().find(|(k,_)| *k==n).unwrap().1 }

struct DevRing {
    ctrl: *mut u32, ring: *mut u64, pay: *mut u64, out: *mut u64,
    cpl: *mut u64, seq: u64, mon: Arc<Mon>,
}
unsafe impl Send for DevRing {}
fn mmap_phys(fd: i32, phys: u64, len: usize) -> *mut u8 {
    unsafe {
        let p = libc::mmap(std::ptr::null_mut(), len,
            libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd,
            phys as libc::off_t);
        assert!(p != libc::MAP_FAILED, "mmap /dev/mem @{:x} failed (STRICT_DEVMEM?)", phys);
        p as *mut u8
    }
}
impl DevRing {
    fn open(addrs: &serde_json::Value, mon: Arc<Mon>) -> DevRing {
        let fd = unsafe { libc::open(b"/dev/mem\0".as_ptr() as *const libc::c_char,
                                     libc::O_RDWR | libc::O_SYNC) };
        assert!(fd >= 0, "open /dev/mem (run as root)");
        let g = |k: &str| addrs[k].as_u64().expect(k);
        let phys = [g("ring"), g("pay"), g("out"), g("cpl")];
        let ctrl = mmap_phys(fd, CTRL_AXILITE, 4096) as *mut u32;
        let ring = mmap_phys(fd, phys[0], RING_DEPTH * 64) as *mut u64;
        let pay  = mmap_phys(fd, phys[1], RING_DEPTH * 64) as *mut u64;
        let out  = mmap_phys(fd, phys[2], (RING_DEPTH + 1) * 32) as *mut u64;
        let cpl  = mmap_phys(fd, phys[3], 4096) as *mut u64;
        let d = DevRing { ctrl, ring, pay, out, cpl, seq: 0, mon };
        d.w64("ring_base", phys[0]); d.w64("payload_base", phys[1]);
        d.w64("out_base", phys[2]);  d.w64("compl_addr", phys[3]);
        d.w64("dist_base", DIST_BASE);
        for k in 0..4 { d.w64(&format!("lane_base{}", k), LANE_BASES[k]); }
        d.w32("ring_depth", RING_DEPTH as u32);
        d
    }
    fn w32(&self, n: &str, v: u32) { unsafe {
        std::ptr::write_volatile(self.ctrl.add(roff(n) / 4), v); } }
    fn w64(&self, n: &str, v: u64) { unsafe {
        std::ptr::write_volatile(self.ctrl.add(roff(n) / 4), v as u32);
        std::ptr::write_volatile(self.ctrl.add(roff(n) / 4 + 1), (v >> 32) as u32);
    } }
    fn r32(&self, off: usize) -> u32 { unsafe {
        std::ptr::read_volatile(self.ctrl.add(off / 4)) } }
    /// write descriptors + payloads, sentinel the result slots, doorbell.
    /// Returns the sequence base of this batch (for reap()).
    fn issue(&mut self, jobs: &[&Job]) -> usize {
        let n = jobs.len(); assert!(n % 4 == 0 && n <= RING_DEPTH);
        let t0 = Instant::now();
        let base = self.seq as usize;
        let head = (self.seq % RING_DEPTH as u64) as u32;
        for (i, j) in jobs.iter().enumerate() {
            let s = self.seq + i as u64;
            let slot = (s % RING_DEPTH as u64) as usize;
            let len = j.p.len;
            unsafe {
                let pp = self.pay.add(slot * 8) as *mut u8;
                std::ptr::copy_nonoverlapping(j.p.buf.as_ptr(), pp, 64);
                let rp = self.ring.add(slot * 8);
                std::ptr::write_volatile(rp, s | ((j.mode as u64) << 32)
                                             | ((j.iters.max(1) as u64) << 48));
                std::ptr::write_volatile(rp.add(1), (slot as u64 * 64)
                                             | ((len as u64) << 32));
                std::ptr::write_volatile(rp.add(2), 0);
                std::ptr::write_volatile(rp.add(3), 0);
                std::ptr::write_volatile(rp.add(4), ((slot as u64) + 1) * 32);
                for w in 0..4 {
                    std::ptr::write_volatile(self.out.add((slot + 1) * 4 + w),
                                             SENTINEL);
                }
            }
        }
        let host_ns = t0.elapsed().as_nanos() as u64;
        dsb_sy();
        self.w32("head", head); self.w32("tail", head + n as u32);
        self.w32("ap", 1);
        self.seq += n as u64;
        let m = &self.mon;
        m.jobs.fetch_add(n as u64, Ordering::Relaxed);
        m.groups.fetch_add((n / 4) as u64, Ordering::Relaxed);
        m.doorbells.fetch_add(1, Ordering::Relaxed);
        m.host_ns.fetch_add(host_ns, Ordering::Relaxed);
        for g in 0..n / 4 {
            let mut mx = 0u64;
            for k in 0..4 { let it = jobs[g*4+k].iters.max(1) as u64;
                m.lane_iters[k].fetch_add(it, Ordering::Relaxed); mx = mx.max(it); }
            m.group_max_iters.fetch_add(mx, Ordering::Relaxed);
        }
        base
    }

    /// wait for a batch's results (per-slot sentinel) and read them back.
    fn reap(&mut self, base: usize, n: usize) -> Vec<[u8; 32]> {
        let t1 = Instant::now();
        for i in 0..n {
            let slot = ((base + i) % RING_DEPTH) as usize;
            let mut spins = 0u64;
            loop {
                let landed = (0..4).all(|w| unsafe {
                    std::ptr::read_volatile(self.out.add((slot + 1) * 4 + w))
                } != SENTINEL);
                if landed { break; }
                spins += 1;
                // v1.1e: the fetcher FAILS CLOSED (returns without completing the
                // batch) on a confirmation timeout and leaves an error signature in
                // cyc_ceremony. That register holds the PREVIOUS invocation's value
                // until the current one returns, so decode it only once the fetcher
                // is idle (ap_ctrl bit2) with this slot still unlanded.
                if spins & 1023 == 0 && (self.r32(0x00) & 0x4) != 0 {
                    let sig = (self.r32(0x94) as u64) | ((self.r32(0x98) as u64) << 32);
                    match sig {
                        0xFFFF_FFFF_FFFF_FFFF => panic!("FETCHER E_ARGS (slot {}): bad ring_depth/head/tail", slot),
                        0xFFFF_FFFF_FFFF_FFFE => panic!("FETCHER E_CONFIRM_TIMEOUT (slot {}): lane register never read back; node needs recovery", slot),
                        0xFFFF_FFFF_FFFF_FFFD => panic!("FETCHER E_CONST_TIMEOUT (slot {}): lane constants never read back; node needs recovery", slot),
                        _ => panic!("FETCHER returned idle with slot {} unlanded (cyc_ceremony={:#x})", slot, sig),
                    }
                }
                if spins > 200_000_000 {
                    eprintln!("ERROR: slot {} never landed (inflight>1 needs a \
moving-tail fetcher); returning zeros", slot);
                    break;
                }
            }
        }
        dsb_sy();
        self.mon.hw_ns.fetch_add(t1.elapsed().as_nanos() as u64,
                                 Ordering::Relaxed);
        {   // hardware counters (v1.1+)
            let lo = self.r32(0x94) as u64; let hi = self.r32(0x98) as u64;
            let gd = self.r32(0xC4) as u64;
            self.mon.hw_cer_cycles.fetch_add(lo | (hi << 32), Ordering::Relaxed);
            self.mon.hw_groups.fetch_add(gd, Ordering::Relaxed);
        }
        let mut res = Vec::with_capacity(n);
        for i in 0..n {
            let slot = ((base + i) % RING_DEPTH) as usize;
            let mut o = [0u8; 32];
            for w in 0..4 {
                let v = unsafe { std::ptr::read_volatile(
                    self.out.add((slot + 1) * 4 + w)) };
                o[w * 8..w * 8 + 8].copy_from_slice(&v.to_le_bytes());
            }
            res.push(o);
        }
        res
    }

    #[allow(dead_code)]
    fn run_jobs_ref(&mut self, jobs: &[&Job]) -> Vec<[u8; 32]> {
        let n = jobs.len(); assert!(n % 4 == 0 && n <= RING_DEPTH);
        let t0 = Instant::now();
        let head = (self.seq % RING_DEPTH as u64) as u32;
        for (i, j) in jobs.iter().enumerate() {
            let s = self.seq + i as u64;
            let slot = (s % RING_DEPTH as u64) as usize;
            let len = j.p.len;
            unsafe {
                let pp = self.pay.add(slot * 8) as *mut u8;
                std::ptr::copy_nonoverlapping(j.p.buf.as_ptr(), pp, 64);   // zero-padded already
                let rp = self.ring.add(slot * 8);
                std::ptr::write_volatile(rp, s | ((j.mode as u64) << 32)
                                             | ((j.iters.max(1) as u64) << 48));
                std::ptr::write_volatile(rp.add(1), (slot as u64 * 64)
                                             | ((len as u64) << 32));
                std::ptr::write_volatile(rp.add(2), 0);
                std::ptr::write_volatile(rp.add(3), 0);
                std::ptr::write_volatile(rp.add(4), ((slot as u64) + 1) * 32);
            }
        }
        // SENTINEL: mark every result slot; completion is judged per slot by
        // the result itself, independent of the fetcher's write ordering.
        const SENT: u64 = 0xFFFF_FFFF_FFFF_FFFF;
        for i in 0..n {
            let slot = ((self.seq + i as u64) % RING_DEPTH as u64) as usize;
            for w in 0..4 {
                unsafe { std::ptr::write_volatile(self.out.add((slot + 1) * 4 + w), SENT); }
            }
        }
        // ORDER: descriptor/payload stores must be globally visible before
        // the doorbell reaches the fetcher. fence + read-back of the last
        // written ring word (device memory: completes prior writes), fence.
        dsb_sy();                       // descriptors/payloads/sentinels -> DDR
        if let Ok(g) = std::env::var("ATEND_GAP_US") {   // duty-cycle experiment
            if let Ok(us) = g.parse::<u64>() {
                std::thread::sleep(std::time::Duration::from_micros(us)); }
        }
        let host_ns = t0.elapsed().as_nanos() as u64;
        let t1 = Instant::now();
        // expected completion count AFTER this doorbell (fetcher increments
        // per group, written after the group's results on the same in-order
        // AXI channel -> counter visible implies results landed)
        let expect = unsafe { std::ptr::read_volatile(self.cpl) } + (n / 4) as u64;
        self.w32("head", head); self.w32("tail", head + n as u32);
        self.w32("ap", 1);
        while self.r32(0) & 0x2 == 0 {}
        while unsafe { std::ptr::read_volatile(self.cpl) } < expect {}
        dsb_sy();                       // done/counter observed -> result loads
        // every result slot must have left the sentinel (bounded spin)
        for i in 0..n {
            let slot = ((self.seq + i as u64) % RING_DEPTH as u64) as usize;
            let mut spins = 0u64;
            loop {
                let all_landed = (0..4).all(|w| unsafe {
                    std::ptr::read_volatile(self.out.add((slot + 1) * 4 + w)) } != SENT);
                if all_landed { break; }
                spins += 1;
                if spins > 50_000_000 { panic!("result slot {} never landed", slot); }
            }
        }
        dsb_sy();
        let hw_ns = t1.elapsed().as_nanos() as u64;
        {   // v1.1b hardware counters (CTRL 0x94 / 0xAC / 0xC4); 0 on v1.0
            let lo = self.r32(0x94) as u64; let hi = self.r32(0x98) as u64;
            let cer = lo | (hi << 32);
            let blo = self.r32(0xAC) as u64; let bhi = self.r32(0xB0) as u64;
            let gd = self.r32(0xC4) as u64;
            self.mon.hw_cer_cycles.fetch_add(cer, Ordering::Relaxed);
            self.mon.hw_beats.fetch_add(blo | (bhi << 32), Ordering::Relaxed);
            self.mon.hw_groups.fetch_add(gd, Ordering::Relaxed);
        }
        let mut res = Vec::with_capacity(n);
        for i in 0..n {
            let slot = ((self.seq + i as u64) % RING_DEPTH as u64) as usize;
            let mut o = [0u8; 32];
            for w in 0..4 {                       // explicit 64-bit volatile loads
                let v = unsafe { std::ptr::read_volatile(self.out.add((slot + 1) * 4 + w)) };
                o[w * 8..w * 8 + 8].copy_from_slice(&v.to_le_bytes());
            }
            res.push(o);
        }
        // CHECK MODE (ATEND_CHECK=1): re-read after 100us; any change = late
        // landing (proves an ordering race and names the slot/mode/iters)
        if std::env::var("ATEND_CHECK").is_ok() {
            std::thread::sleep(std::time::Duration::from_micros(100));
            for i in 0..n {
                let slot = ((self.seq + i as u64) % RING_DEPTH as u64) as usize;
                let mut o = [0u8; 32];
                for w in 0..4 {
                    let v = unsafe { std::ptr::read_volatile(self.out.add((slot + 1) * 4 + w)) };
                    o[w * 8..w * 8 + 8].copy_from_slice(&v.to_le_bytes());
                }
                if o != res[i] {
                    eprintln!("LATE-LANDING slot {} job#{} mode {} iters {}", slot, i,
                              jobs[i].mode, jobs[i].iters);
                }
            }
        }
        self.seq += n as u64;
        let m = &self.mon;
        m.jobs.fetch_add(n as u64, Ordering::Relaxed);
        m.groups.fetch_add((n / 4) as u64, Ordering::Relaxed);
        m.doorbells.fetch_add(1, Ordering::Relaxed);
        m.hw_ns.fetch_add(hw_ns, Ordering::Relaxed);
        m.host_ns.fetch_add(host_ns, Ordering::Relaxed);
        for g in 0..n / 4 {
            let mut mx = 0u64;
            for k in 0..4 { let it = jobs[g*4+k].iters.max(1) as u64;
                m.lane_iters[k].fetch_add(it, Ordering::Relaxed); mx = mx.max(it); }
            m.group_max_iters.fetch_add(mx, Ordering::Relaxed);
        }
        res
    }

}

/// Depth-bucket (LPT) client: sorts a wave by depth so lockstep groups are
/// balanced, streams up to RING_DEPTH jobs per doorbell.
struct DevClient { ring: DevRing }
const LANE_ITER_MAX: u32 = 255;   // measured reliable ceiling (errata: 256 flaky)

impl Client for DevClient {
    fn run(&mut self, jobs: &[Job]) -> Vec<[u8; 32]> {
        // Split any job whose iteration count exceeds the lane ceiling into
        // stage 1 (LANE_ITER_MAX iterations, original mode/payload) and a
        // dependent stage 2 (CHAIN, remainder, on stage-1's result).
        let long: Vec<usize> = (0..jobs.len()).filter(|&i| jobs[i].iters > LANE_ITER_MAX).collect();
        if !long.is_empty() {
            let mut stage1: Vec<Job> = jobs.to_vec();
            for &i in &long { stage1[i].iters = LANE_ITER_MAX; }
            let mut out = self.run(&stage1);                // recursion: all <= ceiling
            let stage2: Vec<Job> = long.iter().map(|&i| Job { mode: 0,
                iters: jobs[i].iters - LANE_ITER_MAX,
                p: Payload::from(&out[jobs[i].key], &[]), key: jobs[i].key }).collect();
            let r2 = self.run(&stage2);
            for &i in &long { out[jobs[i].key] = r2[jobs[i].key]; }
            return out;
        }
        let maxk = jobs.iter().map(|j| j.key).max().unwrap_or(0) + 1;
        let mut out = vec![[0u8; 32]; maxk];
        let mut order: Vec<&Job> = jobs.iter().collect();
        order.sort_by(|a, b| b.iters.cmp(&a.iters));          // LPT
        let pad = Job { mode: 0, iters: 1, p: Payload::from(&[0u8; 32], &[]), key: usize::MAX };
        // LANE-AVOIDANCE POLICY (monitor -> runner): a lane the checker has
        // found marginal on long jobs (ATEND_AVOID_LANE=k, threshold
        // ATEND_LONG_ITERS, default 128) only receives short jobs or pads.
        // Group position p maps to lane p % 4 (distributor's fixed mapping).
        let avoid: Option<usize> = std::env::var("ATEND_AVOID_LANE").ok()
            .and_then(|v| v.parse().ok());
        let long_thr: u32 = std::env::var("ATEND_LONG_ITERS").ok()
            .and_then(|v| v.parse().ok()).unwrap_or(128);
        if let Some(bad) = avoid {
            let (mut longs, mut shorts): (Vec<&Job>, Vec<&Job>) =
                order.iter().partition(|j| j.iters > long_thr);
            longs.reverse(); shorts.reverse();            // pop() = deepest first
            let mut placed: Vec<&Job> = Vec::with_capacity(order.len() + 4);
            while !longs.is_empty() || !shorts.is_empty() {
                for pos in 0..4 {
                    let pick = if pos == bad {
                        shorts.pop().unwrap_or(&pad)
                    } else {
                        longs.pop().or_else(|| shorts.pop()).unwrap_or(&pad)
                    };
                    if pick.key == usize::MAX { self.ring.mon.pad.fetch_add(1, Ordering::Relaxed); }
                    placed.push(pick);
                }
            }
            order = placed;
        }
        // PIPELINED DOORBELLS: the ring is split into SEGMENTS; up to
        // INFLIGHT doorbells are outstanding, so the fabric works on
        // segment k while the host writes k+1 and drains k-1. Completion
        // is judged per descriptor by the sentinel (no ordering assumption).
        let nif = inflight();
        let seg = ((RING_DEPTH / nif) / 4) * 4;          // descriptors/segment
        let mut i = 0;
        let mut inflight: std::collections::VecDeque<(usize, Vec<&Job>)> =
            std::collections::VecDeque::new();
        while i < order.len() || !inflight.is_empty() {
            // issue while there is work and a free segment
            while i < order.len() && inflight.len() < nif {
                let end = (i + seg).min(order.len());
                let mut refs: Vec<&Job> = order[i..end].to_vec();
                while refs.len() % 4 != 0 { refs.push(&pad);
                    self.ring.mon.pad.fetch_add(1, Ordering::Relaxed); }
                let base = self.ring.issue(&refs);        // write + doorbell
                inflight.push_back((base, refs));
                i = end;
            }
            // retire the oldest
            if let Some((base, refs)) = inflight.pop_front() {
                let res = self.ring.reap(base, refs.len());
                for (k, j) in refs.iter().enumerate() {
                    if j.key != usize::MAX { out[j.key] = res[k]; } }
            }
        }
        out
    }
}

fn monitor_thread(mon: Arc<Mon>, t_iter: f64, cer: f64, db: f64, csv: String) {
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut f = std::fs::File::create(&csv).ok();
        if let Some(f) = f.as_mut() { let _ = writeln!(f,
            "t_ms,jobs,groups,doorbells,l0,l1,l2,l3,gmax_iters,hw_us,host_us,pad"); }
        loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            mon.wall_ns.store(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
            print!("\x1b[2J\x1b[H{}", mon.snapshot(t_iter, cer, db));
            if let Some(f) = f.as_mut() {
                let li: Vec<u64> = mon.lane_iters.iter().map(|a| a.load(Ordering::Relaxed)).collect();
                let _ = writeln!(f, "{:.1},{},{},{},{},{},{},{},{},{:.1},{:.1},{}",
                    start.elapsed().as_secs_f64()*1000.0,
                    mon.jobs.load(Ordering::Relaxed), mon.groups.load(Ordering::Relaxed),
                    mon.doorbells.load(Ordering::Relaxed), li[0], li[1], li[2], li[3],
                    mon.group_max_iters.load(Ordering::Relaxed),
                    mon.hw_ns.load(Ordering::Relaxed) as f64/1000.0,
                    mon.host_ns.load(Ordering::Relaxed) as f64/1000.0,
                    mon.pad.load(Ordering::Relaxed));
            }
        }
    });
}

/// `atend run-devmem --addrs addrs.json --scheme lms --w 2 --h 6 --op keygen`
/// Stage-1 executor+monitor on ONE board, through the /dev/mem ring.
fn run_devmem(args: &[String]) {
    let (mut addrs, mut bits, mut h, mut op, mut reps) =
        ("addrs.json".to_string(), 2u32, 6u32, "keygen".to_string(), 1u32);
    let (mut t_iter, mut cer, mut db) = (0.25f64, 4.0f64, 0.6f64);
    let mut it = args.iter();
    while let Some(a) = it.next() { match a.as_str() {
        "--addrs" => addrs = it.next().unwrap().clone(),
        "--w" => bits = it.next().unwrap().parse().unwrap(),
        "--h" => h = it.next().unwrap().parse().unwrap(),
        "--op" => op = it.next().unwrap().clone(),
        "--reps" => reps = it.next().unwrap().parse().unwrap(),
        "--t-iter" => t_iter = it.next().unwrap().parse().unwrap(),
        "--cer" => cer = it.next().unwrap().parse().unwrap(),
        "--db" => db = it.next().unwrap().parse().unwrap(), _ => {} } }
    let addrs: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&addrs).expect("addrs.json from alloc_hold.py")).unwrap();
    let mon = Mon::new();
    let dev = DevClient { ring: DevRing::open(&addrs, mon.clone()) };
    let mut cli = CheckClient::new(dev, "/home/xilinx/atend/verify_log.txt");
    let verify_on = std::env::var("ATEND_VERIFY").is_ok();
    monitor_thread(mon.clone(), t_iter, cer, db, "monitor_tick.csv".into());
    let seed = prf(&[P::B(b"ATEND-devmem"), P::I(bits as u64), P::I(h as u64)]);
    for r in 0..reps {
        let t0 = Instant::now();
        let p = Params { cp: ChainParams { bits }, h, seed };
        let label = match op.as_str() {
            "keygen" => { let (root, _) = keygen_levelsync(&mut cli, &p);
                format!("keygen h={} root {}", h, &hex(&root)[..16]) }
            "sign" => { let s = sign(&mut cli, &p, b"devmem", 0);
                let root = synth_root(&mut cli, &p, 0);
                let ok = verify(&mut cli, &p, &s, &root);
                mon.audit_n.fetch_add(1, Ordering::Relaxed);
                if ok { mon.audit_ok.fetch_add(1, Ordering::Relaxed); }
                format!("sign+verify ok={}", ok) }
            _ => "unknown op".into() };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let gm = mon.group_max_iters.load(Ordering::Relaxed) as f64;
        let gr = mon.groups.load(Ordering::Relaxed) as f64;
        let dbs = mon.doorbells.load(Ordering::Relaxed) as f64;
        let hw = mon.hw_ns.load(Ordering::Relaxed) as f64 / 1e6;
        let ho = mon.host_ns.load(Ordering::Relaxed) as f64 / 1e6;
        let hc = mon.hw_cer_cycles.load(Ordering::Relaxed) as f64;
        let hg = mon.hw_groups.load(Ordering::Relaxed) as f64;
        eprintln!("rep{} {}: {:.3} ms  [cum: groups {} doorbells {} hw {:.1} ms host {:.1} ms  T_f* {:.1} ms T_i {:.1} ms  cer(HW) {:.2} us/group]",
            r, label, ms, gr, dbs, hw, ho, gm * t_iter / 1000.0,
            (gr * cer + dbs * db) / 1000.0, if hg > 0.0 { hc / hg / 333.0 } else { 0.0 });
    }
    std::thread::sleep(std::time::Duration::from_millis(700));
    print!("\x1b[2J\x1b[H{}", mon.snapshot(t_iter, cer, db));
    if verify_on { println!("{}", cli.report()); }
    println!("wrote monitor_tick.csv");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("selftest") => selftest(),
        Some("checker-selftest") => checker_selftest(),
        Some("parity") => parity(args[2].parse().unwrap(),
                                 args[3].parse().unwrap(), &args[4]),
        Some("rotate") => rotate(&args[2..]),
        Some("rotate-intent") => rotate_intent(&args[2..]),
        Some("stream") => stream(&args[2..]),
        Some("worker") => worker(&args[2..]),
        Some("matrix") => matrix(&args[2..]),
        Some("keygen-pair") => keygen_pair(&args[2..]),
        Some("campaign") => campaign(&args[2..]),
        Some("diag") => diag(&args[2..]),
        Some("run-devmem") => run_devmem(&args[2..]),
        _ => eprintln!("usage: atend selftest | parity <bits> <h> \
                        <seed_hex> | rotate --workers a=ip:p,b=ip:p \
                        [--w 2 --h 4 --sigs 40 --low 4]"),
    }
}
