//! cube_rs — easy-cube control plane server (ring 3).
//!
//! A policy client of coreland: it holds no data plane, no device, no
//! allocator and no spawner of its own.
//!
//!   * images: CUBEIMG1 bytes arrive in a request Frame capability (the
//!     caller's `cube-image`/`cube-out` window) and are analysed/packed in
//!     heap memory provided by `easy-alloc`;
//!   * network: registry pull and TLS use coreland's `netstack` (`IF_NET_REQ`)
//!     and `virtio-rng` (`IF_RNG`) through Frame transfers;
//!   * spawning containers / native services / VMs is delegated to the
//!     zone spawner interface (`IF_CUBE_SPAWN`, kind 23) because under the
//!     seL4 ABI only `init` may build child address spaces (coreland issue
//!     #10). When no spawner is granted the runtime returns ENOSYS instead of
//!     re-implementing a loader.
//!
//! Session protocol (`easy_svc::session`, `provides = [ IF_CUBE_CTL ]`):
//!   SOP_VER            0x102 -> 1
//!   SOP_RUN            0x101 word0 = argc, payload Frame = argv bundle
//!   SOP_PULL_SIZE      0x111 payload Frame = pull request -> image length
//!   SOP_PULL           0x110 payload Frame = pull request, reply Frame = image
//!   SOP_BUILD          0x120 payload Frame = build request, reply Frame = image
//!   SOP_ORCH_APPLY     0x130 payload Frame = workload template
//!   SOP_ORCH_STATUS    0x131
//!   SOP_ORCH_STOP      0x132
//!   SOP_ORCH_DETAIL    0x133 / 0x135, SOP_ORCH_DISCOVER 0x134
//!   SOP_SERVICE_INFO   0x103 -> name of the granted spawner (diagnostics)
#![no_std]
#![no_main]
#![allow(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use easyrt as e;
use easy_svc::{caps, ipc, session, startup};
use easy_svc::{Action, Request, Server};

#[path = "registry.rs"]
mod registry;
#[path = "builder.rs"]
mod builder;
#[path = "roots.rs"]
mod roots;
#[path = "tls.rs"]
mod tls;
#[path = "net.rs"]
mod net;
#[path = "time.rs"]
mod time;
#[path = "spawn.rs"]
mod spawn;
#[path = "service.rs"]
mod service;


// ring/rustls randomness: RDRAND-backed custom getrandom provider.
getrandom::register_custom_getrandom!(crate::tls::fill_random);

pub use service::IF_CUBE_CTL;
/// Interface kind of the zone spawner (init/zone manager; coreland issue #10).
pub const IF_CUBE_SPAWN: u16 = 23;



pub const SOP_RUN: u32 = 0x101;
pub const SOP_VER: u32 = 0x102;
pub const SOP_PULL_SIZE: u32 = 0x111;
pub const SOP_PULL: u32 = 0x110;
pub const SOP_BUILD: u32 = 0x120;
pub const SOP_ORCH_APPLY: u32 = 0x130;
pub const SOP_ORCH_STATUS: u32 = 0x131;
pub const SOP_ORCH_STOP: u32 = 0x132;
pub const SOP_ORCH_DETAIL: u32 = 0x133;
pub const SOP_ORCH_DISCOVER: u32 = 0x134;
pub const SOP_ORCH_DETAIL2: u32 = 0x135;

/// Fixed VA where this server maps the request's data Frame.
const REQ_FRAME_VA: u64 = 0x7000_C000_0000;

// ---- orchestrator state (policy only) ----
struct Replica {
    pub id: u64,
    pub restarts: u32,
    pub exited: bool,
    pub zone: u8,
}
struct Zone {
    name: Vec<u8>,
    caps: u64,
    mem_limit: u32,
}
struct Workload {
    desired: u32,
    argv: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
    replicas: Vec<Replica>,
    generation: u32,
    req_caps: u64,
    quota_mem: u32,
    quota_max: u32,
    max_restarts: u32,
    quota_rejected: u32,
    unhealthy: u32,
    name: Vec<u8>,
}

static mut ZONES: Option<Vec<Zone>> = None;
static mut WORKLOADS: Option<Vec<Workload>> = None;

fn zones() -> &'static mut Vec<Zone> {
    unsafe {
        if ZONES.is_none() {
            ZONES = Some(alloc::vec![
                Zone { name: b"zone-a".to_vec(), caps: 0b11, mem_limit: 64 },
                Zone { name: b"zone-b".to_vec(), caps: 0b11, mem_limit: 64 },
                Zone { name: b"zone-c".to_vec(), caps: 0b01, mem_limit: 8 },
            ]);
        }
        ZONES.as_mut().unwrap()
    }
}
fn workloads() -> &'static mut Vec<Workload> {
    unsafe {
        if WORKLOADS.is_none() { WORKLOADS = Some(Vec::new()); }
        WORKLOADS.as_mut().unwrap()
    }
}

fn place_zone(w: &Workload, replica_index: usize) -> Option<u8> {
    let zs = zones();
    let n = zs.len();
    if n == 0 { return None; }
    for k in 0..n {
        let zi = (replica_index + k) % n;
        let z = &zs[zi];
        if w.req_caps != 0 && (z.caps & w.req_caps) != w.req_caps { continue; }
        if z.mem_limit != 0 {
            let used: u32 = w.replicas.iter().filter(|r| !r.exited && r.zone as usize == zi).count() as u32
                * core::cmp::max(w.quota_mem, 1);
            if used + core::cmp::max(w.quota_mem, 1) > z.mem_limit { continue; }
        }
        return Some(zi as u8);
    }
    None
}

fn reconcile(w: &mut Workload, allow_restart: bool) -> u32 {
    // Reap replicas the spawner reports as gone.
    for r in w.replicas.iter_mut() {
        if !r.exited && r.id != 0 && !spawn::alive(r.id) {
            r.exited = true;
            let _ = spawn::kill(r.id);
        }
    }
    if w.max_restarts != 0 {
        w.unhealthy = w.replicas.iter()
            .filter(|r| r.exited && r.restarts >= w.max_restarts).count() as u32;
    }
    let mut live = 0u32;
    for r in w.replicas.iter() { if !r.exited { live += 1; } }
    if allow_restart {
        let mut guard = 0u32;
        while live < w.desired && guard < 64 {
            guard += 1;
            if w.quota_max != 0 && live >= w.quota_max {
                if w.quota_rejected == 0 { w.quota_rejected = 1; }
                break;
            }
            let zi = match place_zone(w, live as usize) {
                Some(z) => z,
                None => { if w.quota_rejected == 0 { w.quota_rejected = 1; } break; }
            };
            let slot = w.replicas.iter().position(|r| r.exited && !(w.max_restarts != 0 && r.restarts >= w.max_restarts));
            match spawn::run(&w.argv, &w.env) {
                Some(id) => {
                    if let Some(si) = slot {
                        let r = &mut w.replicas[si];
                        r.id = id; r.exited = false; r.restarts += 1; r.zone = zi;
                    } else {
                        w.replicas.push(Replica { id, restarts: 0, exited: false, zone: zi });
                    }
                    live += 1;
                }
                None => break,
            }
        }
    }
    live
}

/// The single session server: all cube_ctl ops, with payload frames mapped
/// for the duration of the handler.
struct CubeServer { ep: u64 }

impl CubeServer {
    fn with_req_frame<R>(&self, req: &Request, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let cap = req.cap(0);
        if cap == 0 { return None; }
        let va = unsafe { ipc::map_recv_frame(cap, REQ_FRAME_VA, e::CAP_READ_WRITE) }?;
        let len = (req.word(1) as usize).clamp(1, 4 << 20);
        let data = unsafe { core::slice::from_raw_parts(va as *const u8, len) };
        let r = f(data);
        unsafe { let _ = e::frame_unmap(cap); }
        Some(r)
    }

    fn with_vec_frame<R>(&self, req: &Request, f: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
        let cap = req.cap(0);
        if cap == 0 { return None; }
        let va = unsafe { ipc::map_recv_frame(cap, REQ_FRAME_VA, e::CAP_READ_WRITE) }?;
        let len = (req.word(1) as usize).clamp(1, 4 << 20);
        let data = unsafe { core::slice::from_raw_parts_mut(va as *mut u8, len) };
        let r = f(data);
        unsafe { let _ = e::frame_unmap(cap); }
        Some(r)
    }

    fn handle_op(&mut self, req: &Request) -> Result<u64, u32> {
        match req.op {
            SOP_VER => Ok(1),
            SOP_BUILD => match self.with_vec_frame(req, |d| builder::build_handle(d)) {
                Some(Ok(n)) => Ok(n),
                Some(Err(code)) => Err(code),
                None => Err(19),
            },
            SOP_PULL_SIZE | SOP_PULL => {
                match self.with_vec_frame(req, |d| registry::registry_handle(req.op, d)) {
                    Some(r) => r,
                    None => Err(19),
                }
            }
            SOP_RUN => {
                let argv = match self.with_req_frame(req, |d| parse_argv(d)) {
                    Some(Some(v)) => v,
                    Some(None) => return Err(22),
                    None => return Err(19),
                };
                // Delegate the container launch to the zone spawner.
                match spawn::run_container(argv) {
                    Some(code) => Ok(code),
                    None => Err(38),
                }
            }
            SOP_ORCH_APPLY => {
                let buf = match self.with_req_frame(req, |d| d.to_vec()) { Some(b) => b, None => return Err(19) };
                orch_apply(&buf).ok_or(22u32)
            }
            SOP_ORCH_STATUS => Ok(orch_status()),
            SOP_ORCH_STOP => Ok(orch_stop()),
            SOP_ORCH_DETAIL => Ok(orch_status_detail()),
            SOP_ORCH_DETAIL2 => Ok(orch_status_detail2()),
            SOP_ORCH_DISCOVER => {
                let mut name = match self.with_req_frame(req, |d| d.to_vec()) { Some(b) => b, None => return Err(19) };
                while name.last() == Some(&0) { name.pop(); }
                Ok(orch_discover(&name))
            }
            _ => Err(38),
        }
    }
}

impl Server for CubeServer {
    fn handle(&mut self, req: Request) -> Action {
        let r = self.handle_op(&req);
        Action::Reply(session::reply_result(r))
    }
}

fn parse_argv(buf: &[u8]) -> Option<Vec<Vec<u8>>> {
    if buf.len() < 4 { return None; }
    let argc = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if argc == 0 || argc > 256 { return None; }
    let mut out = Vec::new();
    let mut p = 4usize;
    for _ in 0..argc {
        if p + 4 > buf.len() { return None; }
        let l = u32::from_le_bytes([buf[p], buf[p + 1], buf[p + 2], buf[p + 3]]) as usize;
        p += 4;
        if p + l > buf.len() { return None; }
        out.push(buf[p..p + l].to_vec());
        p += l;
    }
    Some(out)
}

fn parse_template(buf: &[u8]) -> Option<(u32, Vec<Vec<u8>>, Vec<Vec<u8>>)> {
    if buf.len() < 8 { return None; }
    let reps = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if reps > 64 { return None; }
    let argc = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    if argc == 0 || argc > 128 { return None; }
    let mut out = Vec::new();
    let mut p = 8usize;
    for _ in 0..argc {
        if p + 4 > buf.len() { return None; }
        let l = u32::from_le_bytes([buf[p], buf[p+1], buf[p+2], buf[p+3]]) as usize;
        p += 4;
        if p + l > buf.len() { return None; }
        out.push(buf[p..p+l].to_vec());
        p += l;
    }
    let mut env = Vec::new();
    if p + 4 <= buf.len() {
        let nenv = u32::from_le_bytes([buf[p], buf[p+1], buf[p+2], buf[p+3]]) as usize;
        if nenv > 64 { return None; }
        p += 4;
        for _ in 0..nenv {
            if p + 4 > buf.len() { return None; }
            let l = u32::from_le_bytes([buf[p], buf[p+1], buf[p+2], buf[p+3]]) as usize;
            p += 4;
            if p + l > buf.len() { return None; }
            env.push(buf[p..p+l].to_vec());
            p += l;
        }
    }
    Some((reps, out, env))
}
fn env_u32(env: &[Vec<u8>], key: &[u8]) -> u32 {
    for e in env {
        if e.starts_with(key) && e.len() > key.len() && e[key.len()] == b'=' {
            let v = &e[key.len()+1..];
            let mut n = 0u32;
            for &c in v { if c.is_ascii_digit() { n = n.saturating_mul(10).saturating_add((c - b'0') as u32); } }
            return n;
        }
    }
    0
}
fn env_u64(env: &[Vec<u8>], key: &[u8]) -> u64 {
    for e in env {
        if e.starts_with(key) && e.len() > key.len() && e[key.len()] == b'=' {
            let v = &e[key.len()+1..];
            let mut n = 0u64;
            for &c in v {
                let d = if c >= b'0' && c <= b'9' { (c - b'0') as u64 }
                    else if c >= b'a' && c <= b'f' { (c - b'a' + 10) as u64 }
                    else if c >= b'A' && c <= b'F' { (c - b'A' + 10) as u64 }
                    else { break };
                n = n.wrapping_mul(16).wrapping_add(d);
            }
            return n;
        }
    }
    0
}
fn env_bytes(env: &[Vec<u8>], key: &[u8]) -> Vec<u8> {
    for e in env {
        if e.starts_with(key) && e.len() > key.len() && e[key.len()] == b'=' { return e[key.len()+1..].to_vec(); }
    }
    Vec::new()
}

fn orch_pack(desired: u32, running: u32, restarts: u32) -> u64 {
    (running as u64 & 0xffff) | ((desired as u64 & 0xffff) << 16) | ((restarts as u64 & 0xffff) << 32)
}

fn orch_apply(buf: &[u8]) -> Option<u64> {
    let (desired, argv, env) = parse_template(buf)?;
    let req_caps = env_u64(&env, b"CUBE_REQ_CAPS");
    let quota_mem = env_u32(&env, b"CUBE_QUOTA_MEM");
    let quota_max = env_u32(&env, b"CUBE_MAX_REPLICAS");
    let max_restarts = env_u32(&env, b"CUBE_MAX_RESTARTS");
    let name = env_bytes(&env, b"CUBE_NAME");
    let ws = workloads();
    if let Some(w) = ws.first_mut() {
        let rotation = w.argv != argv || w.env != env;
        w.desired = desired;
        w.req_caps = req_caps; w.quota_mem = quota_mem; w.quota_max = quota_max;
        w.max_restarts = max_restarts; w.name = name.clone();
        w.quota_rejected = 0; w.unhealthy = 0;
        w.env = env;
        if rotation {
            for r in w.replicas.iter_mut() {
                if !r.exited {
                    let _ = spawn::kill(r.id);
                    r.exited = true; r.id = 0;
                }
            }
            w.argv = argv;
            w.generation += 1;
            w.quota_rejected = 0; w.unhealthy = 0;
        }
        let mut live = 0u32;
        for r in w.replicas.iter_mut() {
            if !r.exited {
                if live >= desired {
                    let _ = spawn::kill(r.id);
                    r.exited = true; r.id = 0;
                } else { live += 1; }
            }
        }
        let n = reconcile(w, true);
        let restarts: u32 = w.replicas.iter().map(|r| r.restarts).sum();
        return Some(orch_pack(w.desired, n, restarts) | ((w.generation as u64) << 48));
    }
    let mut w = Workload { desired, argv, env, replicas: Vec::new(), generation: 0, req_caps, quota_mem, quota_max, max_restarts, quota_rejected: 0, unhealthy: 0, name };
    let n = reconcile(&mut w, true);
    let restarts: u32 = w.replicas.iter().map(|r| r.restarts).sum();
    ws.push(w);
    Some(orch_pack(desired, n, restarts))
}

fn orch_status() -> u64 {
    let ws = workloads();
    if let Some(w) = ws.first_mut() {
        let n = reconcile(w, false);
        let restarts: u32 = w.replicas.iter().map(|r| r.restarts).sum();
        return orch_pack(w.desired, n, restarts) | ((w.generation as u64) << 48);
    }
    0
}

fn orch_status_detail() -> u64 {
    let ws = workloads();
    if let Some(w) = ws.first_mut() {
        let n = reconcile(w, false);
        let restarts: u32 = w.replicas.iter().map(|r| r.restarts).sum();
        return (n as u64 & 0xffff)
            | ((w.desired as u64 & 0xffff) << 16)
            | ((restarts as u64 & 0xffff) << 32)
            | ((w.generation as u64 & 0xffff) << 48);
    }
    0
}
fn orch_status_detail2() -> u64 {
    let ws = workloads();
    if let Some(w) = ws.first_mut() {
        let _ = reconcile(w, false);
        let za = w.replicas.iter().filter(|r| !r.exited && r.zone == 0).count() as u64;
        let zb = w.replicas.iter().filter(|r| !r.exited && r.zone == 1).count() as u64;
        return (w.quota_rejected as u64 & 0xffff)
            | ((w.unhealthy as u64 & 0xffff) << 16)
            | ((za & 0xffff) << 32)
            | ((zb & 0xffff) << 48);
    }
    0
}
fn orch_discover(name: &[u8]) -> u64 {
    for w in workloads().iter() {
        if w.name == name {
            return w.replicas.iter().filter(|r| !r.exited && spawn::alive(r.id)).count() as u64;
        }
    }
    0
}
fn orch_stop() -> u64 {
    for w in workloads().iter_mut() {
        for r in w.replicas.iter_mut() {
            if !r.exited {
                let _ = spawn::kill(r.id);
                r.exited = true; r.id = 0;
            }
        }
    }
    0
}

fn main() -> ! {
    // Grant order is declared in service.rs (see manifest `requires`):
    //   0 OwnEndpoint, 1 OwnReply, 2 IF_NET_REQ (netstack), 3 IF_RNG,
    //   4 IF_TIMER, 5 IF_CUBE_SPAWN, 6 IF_MEMMGR, 7 untyped(20).
    let mut ep = 0u64;
    let mut rep = 0u64;
    let mut net_ep = 0u64;
    let mut rng_ep = 0u64;
    let mut timer_ep = 0u64;
    let mut spawn_ep = 0u64;
    let mut mem_ep = 0u64;
    let mut pt_ut = 0u64;
    let n = startup::header().map(|(_, _, n)| n).unwrap_or(0);
    for i in 0..n.min(startup::MAX_CAPS) {
        let slot = match startup::cap_slot(i) { Some(s) if s != 0 => s, _ => continue };
        match i {
            0 => ep = slot,
            1 => rep = slot,
            2 => net_ep = slot,
            3 => rng_ep = slot,
            4 => timer_ep = slot,
            5 => spawn_ep = slot,
            6 => mem_ep = slot,
            7 => pt_ut = slot,
            _ => {}
        }
    }
    if ep == 0 || rep == 0 {
        e::console_write(b"[cube] missing own endpoint/reply\n");
        e::exit(1);
    }
    // Heap: static 64 KiB unless memmgr + a page-table untyped were granted.
    if mem_ep != 0 && pt_ut != 0 {
        easy_alloc::init_memmgr(mem_ep, pt_ut);
    } else {
        easy_alloc::init_static();
    }
    tls::init(net_ep, rng_ep);
    time::init(timer_ep);
    spawn::init(spawn_ep);
    let srv = CubeServer { ep };
    session::serve(ep, rep, srv)
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[cube] panic\n");
    e::exit(127)
}
