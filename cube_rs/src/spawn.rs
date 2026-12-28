//! Client for the zone spawner interface (`IF_CUBE_SPAWN`, kind 23).
//!
//! Under the seL4 ABI only a service that owns a child's address space can
//! start a task (`init` is the single spawner). `cube_rs` therefore keeps no
//! loader: container/replica/service launches are forwarded to the granted
//! spawner endpoint with a Frame payload:
//!
//! ```text
//! OP_RUN        (1): [u32 argc][u32 len_i][bytes_i]... (in Frame) -> handle / 0
//! OP_RUN_CONTAINER (2): same payload + word0 argv bundle -> container exit code
//! OP_ALIVE      (3): word0 = handle -> 1 alive, 0 gone
//! OP_KILL       (4): word0 = handle -> 0
//! OP_INFO       (5): -> spawner interface version
//! ```
//!
//! Until coreland exposes dynamic spawn (issue #10) no service provides
//! kind 23, so `enabled()` is false and the runtime reports ENOSYS.

use easy_svc::{caps, ipc, session};
use easyrt as e;

const OP_RUN: u32 = 1;
const OP_RUN_CONTAINER: u32 = 2;
const OP_ALIVE: u32 = 3;
const OP_KILL: u32 = 4;
const OP_INFO: u32 = 5;

const FRAME_VA: u64 = 0x7000_D000_0000;
const FRAME_BYTES: usize = 2 << 20;

static mut SPAWN_EP: u64 = 0;

pub fn init(ep: u64) {
    unsafe { SPAWN_EP = ep; }
}

pub fn enabled() -> bool {
    unsafe { SPAWN_EP != 0 }
}

fn call(op: u32, words: &[u64], payload: Option<&[u8]>) -> Option<u64> {
    let ep = unsafe { SPAWN_EP };
    if ep == 0 { return None; }
    let mut cap_arr = [0u64; 1];
    let cap;
    let caps_arr: &[u64] = match payload {
        Some(data) => {
            let c = unsafe { caps::create_frame() }.ok()?;
            if unsafe { caps::frame_map(c, e::SELF_VSPACE, FRAME_VA, e::CAP_READ_WRITE, 0) }.is_err() {
                let _ = unsafe { caps::delete(c) };
                return None;
            }
            let n = core::cmp::min(data.len(), 4096);
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), FRAME_VA as *mut u8, n); }
            cap_arr[0] = c;
            cap = c;
            &cap_arr
        }
        None => { cap = 0; &[] }
    };
    let m = unsafe { ipc::call(ep, op as u64, words, caps_arr) };
    if cap != 0 {
        unsafe { let _ = e::frame_unmap(cap); }
        let _ = unsafe { caps::delete(cap) };
    }
    let r = session::Reply(m.get(0));
    if r.is_err() { None } else { Some(r.value()) }
}

fn encode_argv(argv: &[Vec<u8>]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&(argv.len() as u32).to_le_bytes());
    for a in argv { b.extend_from_slice(&(a.len() as u32).to_le_bytes()); b.extend_from_slice(a); }
    b
}
use alloc::vec::Vec;

/// Start a replica/container task and return its handle (0 on failure).
pub fn run(argv: &[Vec<u8>], _env: &[Vec<u8>]) -> Option<u64> {
    let b = encode_argv(argv);
    call(OP_RUN, &[argv.len() as u64], Some(&b)).filter(|&h| h != 0)
}

/// Run a one-shot container to completion and return its exit code.
pub fn run_container(argv: Vec<Vec<u8>>) -> Option<u64> {
    let b = encode_argv(&argv);
    call(OP_RUN_CONTAINER, &[argv.len() as u64], Some(&b))
}

pub fn alive(handle: u64) -> bool {
    handle != 0 && call(OP_ALIVE, &[handle], None).unwrap_or(0) != 0
}

pub fn kill(handle: u64) -> bool {
    handle != 0 && call(OP_KILL, &[handle], None).is_some()
}

pub fn version() -> Option<u64> {
    call(OP_INFO, &[], None)
}
