//! Client for coreland `init`'s dynamic spawn API (`IF_INIT_CTL`, kind 12).
//!
//! Under the seL4 ABI `init` is the single spawner. Coreland `16030f6`
//! (issue #10/#15) provides `OP_SPAWN`/`OP_WAIT`/`OP_KILL`/`OP_EXIT`; a
//! manifest service can be spawned with per-instance argv/env carried in a
//! single 4 KiB startup-strings Frame (`SPAWN_HAS_STARTUP`), which works with
//! seL4's single receive slot (manifest mode has no image Frame cap, so the
//! lone cap0 is the startup Frame).

use alloc::vec::Vec;
use easy_svc::initctl;
use easy_svc::session;
use easy_svc::{ipc, service};
use easyrt as e;

static mut CTL_EP: u64 = 0;
/// Fixed aligned VA where the startup-strings Frame is mapped for filling.
const STARTUP_VA: u64 = 0x7000_C000_0000;

pub fn init(ep: u64) {
    unsafe { CTL_EP = ep; }
}

pub fn enabled() -> bool {
    unsafe { CTL_EP != 0 }
}

fn call(op: u32, words: &[u64], caps: &[u64]) -> Option<u64> {
    let ep = unsafe { CTL_EP };
    if ep == 0 { return None; }
    let m = unsafe { ipc::call(ep, op as u64, words, caps) };
    let r = session::Reply(m.get(0));
    if r.is_err() { None } else { Some(r.value()) }
}

/// NUL-join an argv/env vector into `out` (init splits on NUL).
fn join_nul(items: &[Vec<u8>], out: &mut Vec<u8>) -> bool {
    for it in items {
        if it.contains(&0) { return false; }
        out.extend_from_slice(it);
        out.push(0);
    }
    true
}

/// Spawn a service from the boot manifest by name; returns its dynamic pid.
pub fn spawn_manifest(name: &[u8]) -> Option<u64> {
    let nh = initctl::name_hash(name) as u64;
    let caps = [service::CAP_OWN_EP, service::CAP_OWN_REPLY];
    let w = initctl::spawn_words(initctl::SPAWN_FROM_MANIFEST, 0, nh, 100, 100, 100, &caps);
    call(initctl::OP_SPAWN, &w, &[]).filter(|&pid| pid != 0)
}

/// Spawn a manifest service with explicit argv/env via the startup-strings
/// Frame (`SPAWN_HAS_STARTUP`, coreland issue #15).
pub fn spawn_with_startup(name: &[u8], argv: &[Vec<u8>], env: &[Vec<u8>]) -> Option<u64> {
    let mut av = Vec::new();
    let mut ev = Vec::new();
    if !join_nul(argv, &mut av) || !join_nul(env, &mut ev) { return None; }
    let cap = unsafe { easy_svc::caps::create_frame().ok()? };
    if unsafe { easy_svc::caps::frame_map(cap, e::SELF_VSPACE, STARTUP_VA, e::CAP_READ_WRITE, 0) }.is_err() {
        let _ = unsafe { easy_svc::caps::delete(cap) };
        return None;
    }
    let page = unsafe { core::slice::from_raw_parts_mut(STARTUP_VA as *mut u8, 4096) };
    let n = initctl::encode_startup_strings(page, &av, &ev);
    let _ = unsafe { e::frame_unmap(cap) };
    if n == 0 {
        let _ = unsafe { easy_svc::caps::delete(cap) };
        return None;
    }
    let nh = initctl::name_hash(name) as u64;
    let caps = [service::CAP_OWN_EP, service::CAP_OWN_REPLY];
    let w = initctl::spawn_words(
        initctl::SPAWN_FROM_MANIFEST | initctl::SPAWN_HAS_STARTUP,
        0, nh, 100, 100, 100, &caps);
    let r = call(initctl::OP_SPAWN, &w, &[cap]);
    let _ = unsafe { easy_svc::caps::delete(cap) };
    r.filter(|&pid| pid != 0)
}

/// Spawn a replica task (container server) with the workload argv/env.
pub fn run(argv: &[Vec<u8>], env: &[Vec<u8>]) -> Option<u64> {
    if argv.is_empty() && env.is_empty() {
        spawn_manifest(b"linuxserver")
    } else {
        spawn_with_startup(b"linuxserver", argv, env).or_else(|| spawn_manifest(b"linuxserver"))
    }
}

/// Run a one-shot container and return its exit status.
pub fn run_container(argv: Vec<Vec<u8>>) -> Option<u64> {
    let pid = spawn_with_startup(b"linuxserver", &argv, &[])
        .or_else(|| spawn_manifest(b"linuxserver"))?;
    wait_exit(pid);
    let _ = call(initctl::OP_KILL, &[pid], &[]);
    Some(0)
}

/// True while the dynamic pid is still running (`OP_WAIT == 0`).
pub fn alive(handle: u64) -> bool {
    handle != 0 && call(initctl::OP_WAIT, &[handle], &[]) == Some(0)
}

/// Block until the dynamic pid exits (`OP_WAIT == 1`).
pub fn wait_exit(handle: u64) -> bool {
    if handle == 0 { return false; }
    loop {
        match call(initctl::OP_WAIT, &[handle], &[]) {
            Some(0) => { easyrt::safe::yield_now(); }
            Some(_) => return true,
            None => return false,
        }
    }
}

pub fn kill(handle: u64) -> bool {
    handle != 0 && call(initctl::OP_KILL, &[handle], &[]).is_some()
}

pub fn version() -> Option<u64> {
    call(initctl::OP_PING, &[], &[])
}
