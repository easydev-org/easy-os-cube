//! cubectl — ring-3 CLI client for cube_rs (IF kind 22, `cube-ctl`).
//!
//! Speaks the easy-svc session protocol: every request is a Call with
//! `label = SOP_*`, inline words (`word0 = arg`), and the payload buffer in
//! one Frame capability (`easy_svc::caps::create_frame` mapped at
//! `BUF_VA`). Replies are the standard one-word envelope.
//!
//!   cubectl ver
//!   cubectl run <argv...>               -> SOP_RUN (0x101)
//!   cubectl apply <replicas> <argv...>  -> SOP_ORCH_APPLY (0x130)
//!   cubectl status | status-detail | stop
//!   cubectl discover <name>
#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use alloc::vec::Vec;
use easyrt as e;
use easy_svc::{caps, ipc, session, startup};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[cubectl] panic\n");
    e::exit(127)
}

const SOP_RUN: u32 = 0x101;
const SOP_VER: u32 = 0x102;
const SOP_ORCH_APPLY: u32 = 0x130;
const SOP_ORCH_STATUS: u32 = 0x131;
const SOP_ORCH_STOP: u32 = 0x132;
const SOP_ORCH_DETAIL: u32 = 0x133;
const SOP_ORCH_DISCOVER: u32 = 0x134;
const SOP_ORCH_DETAIL2: u32 = 0x135;
/// Well-known interface kind cube_rs provides (manifest `provides`).
pub const IF_CUBE_CTL: u16 = 22;

const BUF_VA: u64 = 0x7000_B000_0000;
const BUF_LEN: usize = 64 << 10;

fn putn(mut v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    for i in 0..n { e::console_put(b[n - 1 - i]); }
}

struct Caller {
    ep: u64,
    cap: u64,
    va: *mut u8,
}

impl Caller {
    fn rpc(&self, op: u32, words: &[u64]) -> u64 {
        let m = unsafe { ipc::call(self.ep, op as u64, words, &[]) };
        session::Reply(m.get(0)).word()
    }
    fn rpc_buf(&self, op: u32, words: &[u64], data: &[u8]) -> u64 {
        let n = core::cmp::min(data.len(), BUF_LEN);
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.va, n); }
        let m = unsafe { ipc::call(self.ep, op as u64, words, &[self.cap]) };
        session::Reply(m.get(0)).word()
    }
}

fn main() -> ! {
    easy_alloc::init_static();
    let mut argv: Vec<Vec<u8>> = Vec::new();
    for i in 0..64 {
        let mut tmp = [0u8; 256];
        let n = startup::argv(i, &mut tmp);
        if n == 0 { break; }
        argv.push(tmp[..n].to_vec());
    }
    if argv.len() < 2 {
        e::console_write(b"usage: cubectl run|ver|apply|status|stop|pull ...\n");
        e::exit(2);
    }
    // The endpoint is granted by init as the IF_CUBE_CTL startup cap.
    let ep = match startup::cap_slot(0) {
        Some(s) if s != 0 => s,
        _ => { e::console_write(b"cubectl: no cube-ctl endpoint\n"); e::exit(1) }
    };
    // The caller only sends small control buffers; map a fresh 4 KiB Frame.
    let cap = match unsafe { caps::create_frame() } { Ok(c) => c, Err(_) => { e::exit(1) } };
    if unsafe { caps::frame_map(cap, e::SELF_VSPACE, BUF_VA, e::CAP_READ_WRITE, 0) }.is_err() {
        e::console_write(b"cubectl: map failed\n");
        e::exit(1);
    }
    let caller = Caller { ep, cap, va: BUF_VA as *mut u8 };
    let cmd = argv[1].as_slice();
    let r: u64 = if cmd == b"ver" {
        caller.rpc(SOP_VER, &[])
    } else if cmd == b"status" {
        caller.rpc(SOP_ORCH_STATUS, &[])
    } else if cmd == b"stop" {
        caller.rpc(SOP_ORCH_STOP, &[])
    } else if cmd == b"status-detail" {
        let d = caller.rpc(SOP_ORCH_DETAIL, &[]);
        let d2 = caller.rpc(SOP_ORCH_DETAIL2, &[]);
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
        caller.rpc_buf(SOP_ORCH_DISCOVER, &[], name)
    } else if cmd == b"run" {
        let args = &argv[2..];
        let mut b = Vec::new();
        b.extend_from_slice(&(args.len() as u32).to_le_bytes());
        for a in args { b.extend_from_slice(&(a.len() as u32).to_le_bytes()); b.extend_from_slice(a); }
        caller.rpc_buf(SOP_RUN, &[], &b)
    } else if cmd == b"apply" {
        let reps: u32 = core::str::from_utf8(argv.get(2).map(|v| v.as_slice()).unwrap_or(b""))
            .ok().and_then(|s| s.parse().ok()).unwrap_or(1);
        let args = if argv.len() > 3 { &argv[3..] } else { &[][..] };
        let mut b = Vec::new();
        b.extend_from_slice(&reps.to_le_bytes());
        b.extend_from_slice(&(args.len() as u32).to_le_bytes());
        for a in args { b.extend_from_slice(&(a.len() as u32).to_le_bytes()); b.extend_from_slice(a); }
        caller.rpc_buf(SOP_ORCH_APPLY, &[], &b)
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
