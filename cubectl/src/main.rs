//! cubectl — ring-3 CLI client for cube_rs (opens `cube-ctl` and speaks the
//! SOP_* protocol). Minimal argv-driven command set:
//!   cubectl run <argv...>          -> SOP_RUN (0x101)
//!   cubectl ver                    -> SOP_VER (0x102)
//!   cubectl pull <ip:port> <repo:tag> -> SOP_PULL_SIZE + SOP_PULL (0x111/0x110)
//!   cubectl apply <replicas> <argv...> -> SOP_ORCH_APPLY (0x130)
//!   cubectl status                 -> SOP_ORCH_STATUS (0x131)
//!   cubectl stop                   -> SOP_ORCH_STOP (0x132)
//!   cubectl status-detail          -> O3 detail (0x133 + 0x135)
//!   cubectl discover <name>        -> service discovery, running replicas (0x134)
//! The caller (init/zonemgr) grants `cube-ctl` and, for pull/run/build, the
//! `cube-image`/`cube-out` regions and `cube-upper`.
#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use alloc::vec::Vec;
use easyrt as e;

// Bump allocator for alloc::vec (cubectl only builds small request buffers).
struct Bump;
static mut HEAP: [u8; 64 << 10] = [0; 64 << 10];
static NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
unsafe impl core::alloc::GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        let base = core::ptr::addr_of_mut!(HEAP) as *mut u8;
        let cur = NEXT.load(core::sync::atomic::Ordering::Relaxed);
        let aligned = (cur + layout.align() - 1) & !(layout.align() - 1);
        let end = aligned + layout.size();
        if end > (64 << 10) { return core::ptr::null_mut(); }
        NEXT.store(end, core::sync::atomic::Ordering::Relaxed);
        base.add(aligned)
    }
    unsafe fn dealloc(&self, _p: *mut u8, _l: core::alloc::Layout) {}
}
#[global_allocator]
static ALLOC: Bump = Bump;

const SOP_RUN: u32 = 0x101;
const SOP_VER: u32 = 0x102;
const SOP_ORCH_APPLY: u32 = 0x130;
const SOP_ORCH_STATUS: u32 = 0x131;
const SOP_ORCH_STOP: u32 = 0x132;
const SOP_ORCH_DETAIL: u32 = 0x133;
const SOP_ORCH_DISCOVER: u32 = 0x134;
const SOP_ORCH_DETAIL2: u32 = 0x135;

fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }

fn main() -> ! {
    let mut argv: Vec<Vec<u8>> = Vec::new();
    for i in 0..e::startup_arg_count() {
        let mut tmp = [0u8; 256];
        let n = e::startup_argv(i, &mut tmp);
        if n > 0 { argv.push(tmp[..n].to_vec()); }
    }
    if argv.len() < 2 {
        e::console_write(b"usage: cubectl run|ver|apply|status|stop|pull ...\n");
        e::exit(2);
    }
    let ctl_id = match e::endpoint_named(b"cube-ctl") { Some(x) => x, None => { e::console_write(b"cubectl: no cube-ctl endpoint\n"); e::exit(1) } };
    let rep_slot = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let rep_id = match e::cap_objid(rep_slot) { Some(x) => x, None => e::exit(1) };
    let sess = match e::ClientSession::open(ctl_id, rep_id) { Some(s) => s, None => { e::console_write(b"cubectl: session open failed\n"); e::exit(1) } };
    let cmd = argv[1].as_slice();
    let r: u64 = if cmd == b"ver" {
        sess.rpc(SOP_VER, 0)
    } else if cmd == b"status" {
        sess.rpc(SOP_ORCH_STATUS, 0)
    } else if cmd == b"stop" {
        sess.rpc(SOP_ORCH_STOP, 0)
    } else if cmd == b"status-detail" {
        let d = sess.rpc(SOP_ORCH_DETAIL, 0);
        let d2 = sess.rpc(SOP_ORCH_DETAIL2, 0);
        e::console_write(b"cubectl: running="); putn(d & 0xffff);
        e::console_write(b" desired="); putn((d >> 16) & 0xffff);
        e::console_write(b" restarts="); putn((d >> 32) & 0xffff);
        e::console_write(b" gen="); putn((d >> 48) & 0xffff);
        e::console_write(b" quota_rejected="); putn(d2 & 0xffff);
        e::console_write(b" unhealthy="); putn((d2 >> 16) & 0xffff);
        e::console_write(b" zone_a="); putn((d2 >> 32) & 0xffff);
        e::console_write(b" zone_b="); putn((d2 >> 48) & 0xffff);
        e::console_write(b"\n");
        d & 0xffff
    } else if cmd == b"discover" {
        let name = argv.get(2).map(|v| v.as_slice()).unwrap_or(b"");
        match e::SharedBuffer::create(name.len().max(1) + 1) {
            Some(mut buf) => {
                buf.as_mut_slice()[..name.len()].copy_from_slice(name);
                sess.call_buffer(SOP_ORCH_DISCOVER, &[], &buf)
            }
            None => { e::console_write(b"cubectl: out of memory\n"); e::exit(1) }
        }
    } else if cmd == b"run" {
        let mut b = Vec::new();
        let args = &argv[2..];
        b.extend_from_slice(&(args.len() as u32).to_le_bytes());
        for a in args { b.extend_from_slice(&(a.len() as u32).to_le_bytes()); b.extend_from_slice(a); }
        match e::SharedBuffer::create(b.len() + 16) {
            Some(mut buf) => { buf.as_mut_slice()[..b.len()].copy_from_slice(&b); sess.call_buffer(SOP_RUN, &[], &buf) }
            None => { e::console_write(b"cubectl: out of memory\n"); e::exit(1) }
        }
    } else if cmd == b"apply" {
        let reps: u32 = core::str::from_utf8(&argv[2]).ok().and_then(|s| s.parse().ok()).unwrap_or(1);
        let args = &argv[3..];
        let mut b = Vec::new();
        b.extend_from_slice(&reps.to_le_bytes());
        b.extend_from_slice(&(args.len() as u32).to_le_bytes());
        for a in args { b.extend_from_slice(&(a.len() as u32).to_le_bytes()); b.extend_from_slice(a); }
        match e::SharedBuffer::create(b.len() + 16) {
            Some(mut buf) => { buf.as_mut_slice()[..b.len()].copy_from_slice(&b); sess.call_buffer(SOP_ORCH_APPLY, &[], &buf) }
            None => { e::console_write(b"cubectl: out of memory\n"); e::exit(1) }
        }
    } else {
        e::console_write(b"cubectl: unknown command\n");
        e::exit(2);
    };
    e::console_write(b"cubectl: reply=");
    putn(r & 0xffff);
    if cmd == b"discover" { e::console_write(b" replicas="); putn(r); }
    if cmd == b"status" || cmd == b"apply" {
        e::console_write(b" running="); putn(r & 0xffff);
        e::console_write(b" desired="); putn((r >> 16) & 0xffff);
        e::console_write(b" restarts="); putn((r >> 32) & 0xffff);
        e::console_write(b" gen="); putn((r >> 48) & 0xffff);
    }
    e::console_write(b"\n");
    if r & (1u64 << 63) != 0 { e::exit(1); }
    e::exit(0)
}

e::easy_entry!(main);
