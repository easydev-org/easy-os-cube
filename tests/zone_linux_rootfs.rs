//! zone_linux_rootfs.rs — Phase-0 end-to-end test on easyos: one zone (a single
//! task) that hosts BOTH the easyos fs server (`imagefs_rs`, read-only rootfs
//! image held in a SharedRegion) and `linuxserver` (Linux ABI server whose VFS
//! lower layer is that fs server's FsSession).
//!
//! Layout:
//!   * the launcher embeds `imagefs_rs` and `linuxserver` plus the CUBEIMG1
//!     rootfs image (generated from an external Debian rootfs by tools/cubepack.py);
//!   * it creates a SharedRegion holding the image and an endpoint for the
//!     fs server's OPEN session;
//!   * spawns imagefs_rs suspended, grants it `cube-image` + `fs-open`, starts it;
//!   * spawns linuxserver suspended, grants it the same `fs-open` endpoint and a
//!     `cube-rootfs` region; starts it.
//! linuxserver opens an FsSession on the fs server, reads `/etc/cube/cmd`, loads
//! the guest program from the rootfs, releases the session (the fs server is
//! its child task in this test) and runs the command. The command prints a
//! marker through the serial console.
//!
//! Success markers (console): "CUBE_E2E_OK"
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;

include!(concat!(env!("OUT_DIR"), "/zone_embed.rs"));

fn find_ep(name: &[u8]) -> u64 {
    let slot = match e::cap_slot_named(e::CAP_ENDPOINT, name) {
        Some(s) => s,
        None => { e::log(0xCE01); e::exit(1) }
    };
    match e::cap_objid(slot) { Some(x) => x, None => { e::log(0xCE02); e::exit(1) } }
}

fn main() -> ! {
    e::log(0xCE00); // launcher up
    // The kernel gives the root task endpoint caps in a fixed order. We create
    // our own named endpoints and forward them to the children by name.
    let fs_open = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0xCE03); e::exit(1) }
    };
    // Image region.
    let pages = ((ROOTFS_IMG.len() + 4095) / 4096) as u64;
    let rgn = match e::region_create_scatter(pages) { Some(r) => r, None => { e::log(0xCE04); e::exit(1) } };
    let va = match e::region_map(rgn) { Some(v) => v, None => { e::log(0xCE05); e::exit(1) } };
    // SAFETY: single-threaded launcher copying a compile-time image into its region.
    unsafe { core::ptr::copy_nonoverlapping(ROOTFS_IMG.as_ptr(), va as *mut u8, ROOTFS_IMG.len()); }
    e::log(0xCE10); // image region ready

    // Spawn the fs server (imagefs_rs) suspended and wire it.
    let fpid = match e::spawn_suspended(IMAGEFS_ELF) { Some(p) => p, None => { e::log(0xCE06); e::exit(1) } };
    let _ = e::cap_copy_named(rgn, fpid as usize, e::CAP_READ | e::CAP_WRITE, b"cube-image");
    let _ = e::cap_copy_named(fs_open, fpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"fs-open");
    // easyrt's startup_arg_count()/startup_env_count() read the startup page at
    // STARTUP_VA; every spawned easyos task must have one mapped (it carries the
    // parent's argv/env). Map an empty startup page into both children.
    if let Some(sp) = e::build_startup_page(&[b"imagefs"], &[], &[]) { let _ = e::map_into(fpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(fpid);
    e::log(0xCE11);

    // Spawn linuxserver suspended and grant it the fs-open endpoint.
    let lpid = match e::spawn_suspended(LINUXSERVER_ELF) { Some(p) => p, None => { e::log(0xCE07); e::exit(1) } };
    let _ = e::cap_copy_named(fs_open, lpid as usize, e::CAP_SEND, b"fs-open-send");
    if let Some(sp) = e::build_startup_page(&[b"linuxserver"], &[], &[]) { let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(lpid);
    e::log(0xCE12);
    // Wait for linuxserver to exit (the guest program finishes).
    #[cfg(target_os = "linux")]
    let code = e::linux::wait_child(lpid as isize);
    #[cfg(not(target_os = "linux"))]
    let code = e::wait(lpid);
    e::log(0xCE20 | (((code & 0xff) as u64) << 16));
    e::exit(if code == 0 { 0 } else { 1 })
}

e::easy_entry!(main);
