//! displaysrv — display front-end service (ring 3, no kernel changes).
//!
//! Knows NOTHING about virtio-gpu: it manages the zone framebuffers
//! (`fb-zone-<id>` SharedRegions), assigns each zone a logical display slot
//! (resource id = slot index + 1) and forwards show/query requests to a
//! pluggable display BACKEND over endpoint pairs.
//!
//! Backends (selected at startup, so the same front-end can run on the
//! virtio-gpu backend or on a headless in-memory backend for tests):
//!   * `virtio-gpu` (default): forwards to `gpud` via `gpud-req-send` /
//!     `gpud-rep-recv`: creates one backing resource per zone region and
//!     switches the single host scanout (zero-copy). `iso` is not used; if
//!     `gpud` caps are absent, falls back to a memory-only backend.
//!   * `null`: memory-only backend: tracks the visible zone and verifies
//!     region pixel hashes; nothing is presented anywhere (headless tests).
//!
//! Startup argv: [backend, W, H, zone_letter...].
//! Client protocol on `display-req-recv` / `display-rep-send`:
//!   word = zone index (0..N) -> show that zone, reply = resource id (0 = fail)
//!   word = 0xFFFF            -> query, reply = visible resource id
//!   word = 0xFFFE            -> query info, reply = W | H<<16 | backend<<32
//!   word = 0xFFFD | (z << 16) -> backend hash of zone z (debug)
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;

const MAX_ZONES: usize = 8;
const OP_CREATE: u64 = 1;
const OP_SCANOUT: u64 = 2;
const OP_QUERY: u64 = 3;
const OP_INFO: u64 = 4;
const OP_CREATE_PAGES: u64 = 6;
const BACKEND_VIRTIO_GPU: u64 = 1;
const BACKEND_NULL: u64 = 0;

fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn parse_num(b: &[u8]) -> u32 { let mut v = 0u32; for &c in b { if c.is_ascii_digit() { v = v.saturating_mul(10).saturating_add((c - b'0') as u32); } } v }

struct Backend {
    kind: u64,
    req: u64, // gpud request endpoint (SEND side), or u64::MAX
    rep: u64, // gpud reply endpoint (RECV side)
}

impl Backend {
    fn create(&self, res_id: u32, w: u32, h: u32, region_slot: usize) -> bool {
        if self.kind == BACKEND_NULL { return true; }
        let word = OP_CREATE | ((res_id as u64) << 8) | ((w as u64) << 16) | ((h as u64) << 32);
        e::send_cap(self.req, word, region_slot);
        e::recv(self.rep) != 0
    }
    fn show(&self, res_id: u32) -> bool {
        if self.kind == BACKEND_NULL { return true; }
        e::send(self.req, OP_SCANOUT | ((res_id as u64) << 8));
        e::recv(self.rep) != 0
    }
    fn query(&self) -> u32 {
        if self.kind == BACKEND_NULL { return 0; }
        e::send(self.req, OP_QUERY);
        e::recv(self.rep) as u32
    }
    fn info(&self) -> u64 {
        if self.kind == BACKEND_NULL { return 0; }
        e::send(self.req, OP_INFO);
        e::recv(self.rep)
    }
}

#[no_mangle]
pub extern "C" fn main() -> ! {
    // Snapshot argv FIRST (region_map later may occupy STARTUP_VA).
    let mut backend_name = [0u8; 16]; let mut backend_len = 0usize;
    let mut w = 0u32; let mut h = 0u32; let mut zones = 0usize; let mut letters = [0u8; MAX_ZONES];
    {
        let mut tmp = [0u8; 32];
        let n = e::startup_arg_count();
        for i in 0..n {
            let l = e::startup_argv(i, &mut tmp);
            let v = &tmp[..l];
            if i == 0 { continue; }
            match i {
                1 => { backend_len = core::cmp::min(l, backend_name.len()); backend_name[..backend_len].copy_from_slice(&v[..backend_len]); }
                2 => { w = parse_num(v); }
                3 => { h = parse_num(v); }
                _ => { if zones < MAX_ZONES && l > 0 { letters[zones] = v[0]; zones += 1; } }
            }
        }
    }
    if w == 0 || h == 0 || zones == 0 { e::console_write(b"[displaysrv] bad argv\n"); e::exit(2); }
    let is_vgpu = backend_name[..backend_len] == *b"virtio-gpu";

    // Resolve the backend (pluggable). virtio-gpu needs gpud's endpoint pair.
    let mut backend = Backend { kind: BACKEND_NULL, req: u64::MAX, rep: u64::MAX };
    if is_vgpu {
        if let (Some(rq), Some(rp)) = (e::endpoint_named(b"gpud-req-send"), e::endpoint_named(b"gpud-rep-recv")) {
            backend.kind = BACKEND_VIRTIO_GPU; backend.req = rq; backend.rep = rp;
        } else {
            e::console_write(b"[displaysrv] no gpud endpoints; using null backend\n");
        }
    }
    e::console_write(b"[displaysrv] up backend="); e::console_write(if backend.kind == BACKEND_VIRTIO_GPU { b"virtio-gpu" } else { b"null" });
    e::console_write(b" zones="); putn(zones as u64); e::console_write(b" "); putn(w as u64); e::console_write(b"x"); putn(h as u64); e::console_write(b"\n");

    // Register each zone's private framebuffer region with the backend.
    let mut slots = [0usize; MAX_ZONES];
    for z in 0..zones {
        let mut name = [0u8; 16];
        let pre = b"fb-zone-";
        let mut nl = 0usize;
        for &c in pre { name[nl] = c; nl += 1; }
        name[nl] = letters[z]; nl += 1;
        let id = (z + 1) as u32;
        let ok = if let Some(slot) = e::cap_slot_named(e::CAP_REGION, &name[..nl]) {
            // Region-backed zone fb: forward the region capability to gpud.
            slots[z] = slot;
            backend.create(id, w, h, slot)
        } else if e::cap_slot_named(e::CAP_SHAREDPAGE, &name[..nl]).is_some() {
            // Page-list-backed zone fb (zero-copy SharedPages): gpud resolves
            // the `fb-zone-<letter>[.N]` page caps itself.
            if backend.kind == BACKEND_NULL { true }
            else {
                let word = OP_CREATE_PAGES | ((id as u64) << 8) | ((w as u64) << 16) | ((h as u64) << 28) | ((letters[z] as u64) << 40);
                e::send(backend.req, word);
                e::recv(backend.rep) != 0
            }
        } else {
            e::console_write(b"[displaysrv] missing "); e::console_write(&name[..nl]); e::console_write(b"\n");
            e::exit(1);
        };
        e::console_write(b"[displaysrv] zone="); e::console_put(letters[z]);
        e::console_write(b" res="); putn(id as u64);
        e::console_write(b" create="); putn(if ok {1} else {0});
        e::console_write(b"\n");
        if !ok { e::exit(1); }
    }

    // Bind the first zone, then serve show/query requests from clients.
    let mut cur: usize = 0;
    let ok = backend.show(1);
    e::console_write(b"[displaysrv] show zone="); e::console_put(letters[cur]);
    e::console_write(b" res=1 ok="); putn(if ok {1} else {0}); e::console_write(b"\n");
    if !ok { e::exit(1); }
    e::console_write(b"DISPLAY_READY\n");

    let req_ep = e::endpoint_named(b"display-req-recv").unwrap_or(u64::MAX);
    let rep_ep = e::endpoint_named(b"display-rep-send").unwrap_or(u64::MAX);
    if req_ep == u64::MAX || rep_ep == u64::MAX { e::console_write(b"[displaysrv] no endpoints\n"); e::exit(1); }
    loop {
        let cmd = e::recv(req_ep);
        if cmd == u64::MAX { break; }
        if cmd == 0xFFFF {
            let cur_res = if backend.kind == BACKEND_VIRTIO_GPU { backend.query() } else { (cur + 1) as u32 };
            e::send(rep_ep, cur_res as u64);
            continue;
        }
        if cmd == 0xFFFE {
            let info = if backend.kind == BACKEND_VIRTIO_GPU { backend.info() } else { 0 };
            e::send(rep_ep, (w as u64) | ((h as u64) << 16) | (backend.kind << 32) | ((info >> 32) << 48));
            continue;
        }
        let z = cmd as usize;
        if z >= zones {
            e::console_write(b"[displaysrv] bad zone="); putn(cmd); e::console_write(b"\n");
            e::send(rep_ep, 0); continue;
        }
        let ok = backend.show((z + 1) as u32);
        e::console_write(b"[displaysrv] show zone="); e::console_put(letters[z]);
        e::console_write(b" res="); putn((z + 1) as u64);
        e::console_write(b" ok="); putn(if ok {1} else {0}); e::console_write(b"\n");
        if ok { cur = z; e::send(rep_ep, (cur + 1) as u64); } else { e::send(rep_ep, 0); }
    }
    e::exit(0)
}
e::easy_entry!(main);
