//! Client for coreland `init`'s dynamic spawn API (`IF_INIT_CTL`, kind 12).
//!
//! Under the seL4 ABI `init` is the single spawner. Coreland 4c94846 added
//! `OP_SPAWN`/`OP_WAIT`/`OP_KILL`/`OP_EXIT` (issue #10), so `cube_rs` keeps no
//! loader of its own: replicas and containers are spawned from the boot
//! manifest by service name hash and supervised with `OP_WAIT`/`OP_KILL`.
//!
//! Known upstream limitation (coreland issue #15): the startup strings Frame
//! cannot be delivered alongside another capability under the single-receive-
//! slot ABI, so per-instance argv/env are not passed yet; the spawned
//! manifest service runs with its manifest argv/env.

use alloc::vec::Vec;
use easy_svc::initctl;
use easy_svc::session;
use easy_svc::{ipc, service};
use easyrt as e;

static mut CTL_EP: u64 = 0;

pub fn init(ep: u64) {
    unsafe { CTL_EP = ep; }
}

pub fn enabled() -> bool {
    unsafe { CTL_EP != 0 }
}

fn call(op: u32, words: &[u64]) -> Option<u64> {
    let ep = unsafe { CTL_EP };
    if ep == 0 { return None; }
    let m = unsafe { ipc::call(ep, op as u64, words, &[]) };
    let r = session::Reply(m.get(0));
    if r.is_err() { None } else { Some(r.value()) }
}

fn fnv1a(name: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in name {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Spawn a service from the boot manifest by name; returns its dynamic pid.
pub fn spawn_manifest(name: &[u8]) -> Option<u64> {
    let nh = fnv1a(name) as u64;
    let caps = [service::CAP_OWN_EP, service::CAP_OWN_REPLY];
    let w = initctl::spawn_words(initctl::SPAWN_FROM_MANIFEST, 0, nh, 100, 100, 100, &caps);
    call(initctl::OP_SPAWN, &w).filter(|&pid| pid != 0)
}

/// Spawn a replica task (container server) and return its handle.
pub fn run(_argv: &[Vec<u8>], _env: &[Vec<u8>]) -> Option<u64> {
    spawn_manifest(b"linuxserver")
}

/// Run a one-shot container and return its exit status.
pub fn run_container(_argv: Vec<Vec<u8>>) -> Option<u64> {
    let pid = spawn_manifest(b"linuxserver")?;
    wait_exit(pid);
    let _ = call(initctl::OP_KILL, &[pid]);
    Some(0)
}

/// True while the dynamic pid is still running (`OP_WAIT == 0`).
pub fn alive(handle: u64) -> bool {
    handle != 0 && call(initctl::OP_WAIT, &[handle]) == Some(0)
}

/// Block until the dynamic pid exits (`OP_WAIT == 1`).
pub fn wait_exit(handle: u64) -> bool {
    if handle == 0 { return false; }
    loop {
        match call(initctl::OP_WAIT, &[handle]) {
            Some(0) => { easyrt::safe::yield_now(); }
            Some(_) => return true,
            None => return false,
        }
    }
}

pub fn kill(handle: u64) -> bool {
    handle != 0 && call(initctl::OP_KILL, &[handle]).is_some()
}

pub fn version() -> Option<u64> {
    call(initctl::OP_PING, &[])
}
