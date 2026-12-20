//! cube_rs — easy-cube control plane server (ring 3).
//!
//! First interface: the `runtime` session. A caller asks cube_rs to run a
//! command inside an already-provisioned OCI rootfs image:
//!
//!   * the image lives in a SharedRegion capability named `cube-image`
//!     (CUBEIMG1, produced by tools/oci_import.py);
//!   * the runtime spawns an easyos fs server (`imagefs_rs`, embedded) that
//!     serves that image over FsSession;
//!   * the runtime spawns `linuxserver` (embedded) in its own task with a
//!     startup page carrying the command argv/env and a fs-open cap;
//!   * it waits for the container task and reports the exit code in the reply.
//!
//! Session protocol (per-client session on the `cube-ctl` OPEN endpoint):
//!   request words: [op, argc, len0..] — see RUN below; argv is sent in a
//!   SharedBuffer cap: [u32 argc][u32 len_i][bytes_i]...
//!   SOP_RUN (0x101): spawn the container, wait, reply exit code (low 32 bits)
//!                    or u64::MAX on spawn failure.
//!   SOP_VER (0x102): protocol version.
//!
//! The control plane holds no data itself: rootfs data stays in imagefs_rs and
//! process state in linuxserver. cube_rs only orchestrates capabilities.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

extern crate alloc;
use easyrt as e;
use alloc::vec::Vec;

#[path = "registry.rs"]
mod registry;
#[path = "builder.rs"]
mod builder;

// Bump allocator for alloc::vec in no_std.
struct Bump;
static mut HEAP: [u8; 32 << 20] = [0; 32 << 20];
static NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
unsafe impl core::alloc::GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        let base = core::ptr::addr_of_mut!(HEAP) as *mut u8;
        let cur = NEXT.load(core::sync::atomic::Ordering::Relaxed);
        let aligned = (cur + layout.align() - 1) & !(layout.align() - 1);
        let end = aligned + layout.size();
        if end > (32 << 20) { return core::ptr::null_mut(); }
        NEXT.store(end, core::sync::atomic::Ordering::Relaxed);
        base.add(aligned)
    }
    unsafe fn dealloc(&self, _p: *mut u8, _l: core::alloc::Layout) {}
}
#[global_allocator]
static ALLOC: Bump = Bump;

include!(concat!(env!("OUT_DIR"), "/cube_embed.rs"));
// (IMAGEFS_ELF / LINUXSERVER_ELF are read by builder::run_step via crate::)

const UP: u64 = 0xC0_C0_01;
const BAD: u64 = 0xC0_C0_FF;
const SOP_RUN: u32 = 0x101;
const SOP_VER: u32 = 0x102;

static mut IMG_REGION: usize = usize::MAX;
static mut FS_OPEN_EP: usize = usize::MAX;

/// Spawn one container task (imagefs_rs + linuxserver) running argv.
/// Returns the exit code, or u64::MAX if the container could not start.
/// Read the image bytes from the runtime's `cube-image` SharedRegion.
fn image_bytes() -> Option<&'static [u8]> {
    let slot = unsafe { IMG_REGION };
    if slot == usize::MAX { return None; }
    let pages = e::region_pages(slot);
    let va = e::region_map(slot)?;
    Some(unsafe { core::slice::from_raw_parts(va as *const u8, (pages as usize) * 4096) })
}

fn run_container(argv: &[Vec<u8>]) -> u64 {
    // Per-run fs OPEN endpoint (a fresh endpoint per container keeps sessions
    // isolated when several containers share the control server).
    let fs_open = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => return u64::MAX,
    };
    // Image shared with imagefs_rs.
    let rgn = unsafe { IMG_REGION };
    if rgn == usize::MAX { return u64::MAX; }
    // Spawn the fs server.
    let fpid = match e::spawn_suspended(IMAGEFS_ELF) { Some(p) => p, None => return u64::MAX };
    let _ = e::cap_copy_named(rgn, fpid as usize, e::CAP_READ | e::CAP_WRITE, b"cube-image");
    let _ = e::cap_copy_named(fs_open, fpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"fs-open");
    if let Some(sp) = e::build_startup_page(&[b"imagefs"], &[], &[]) {
        let _ = e::map_into(fpid as usize, sp, e::STARTUP_VA);
    }
    if !e::start_task(fpid) { return u64::MAX; }
    // Spawn the Linux ABI server with the command in its startup page argv.
    let lpid = match e::spawn_suspended(LINUXSERVER_ELF) { Some(p) => p, None => return u64::MAX };
    let _ = e::cap_copy_named(fs_open, lpid as usize, e::CAP_SEND, b"fs-open-send");
    let args: alloc::vec::Vec<&[u8]> = argv.iter().map(|v| v.as_slice()).collect();
    if let Some(sp) = e::build_startup_page(&args, &[], &[]) {
        let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA);
    }
    if !e::start_task(lpid) { return u64::MAX; }
    let code = e::wait(lpid);
    // Tear the container down (fs server is a child, kill it too).
    let _ = e::task_kill(fpid);
    if code < 0 { u64::MAX } else { code as u64 }
}

/// Native runtime backend (Phase Z): execute easyos ELF services from the image
/// directly, with no ABI translation layer (no linuxserver / imagefs).
///
/// The zone descriptor's SERVICES are loaded from the image tree by path and
/// spawned as easyos tasks (each gets a startup page with its argv). Services
/// are started in declaration order; cube_rs waits for them (persistent ones
/// are kept alive until exit). Returns the exit code of the last non-persistent
/// service (0 if none).
fn run_native(services: &[(Vec<u8>, Vec<Vec<u8>>, bool)]) -> u64 {
    let img = image_bytes().unwrap_or(&[]);
    let tree = match crate::registry::parse_cubeimg(img) { Some(t) => t, None => return u64::MAX };
    if services.is_empty() { e::console_write(b"[cube-run] runtime=native: no services in zonefile\n"); return 0; }
    let mut tids: Vec<usize> = alloc::vec::Vec::new();
    for (name, exec, _persist) in services.iter() {
        if exec.is_empty() { e::console_write(b"[cube-run] native service without EXEC\n"); continue; }
        let path = crate::registry::norm(&exec[0]);
        let &idx = match tree.idx.get(&path) { Some(i) => i, None => { e::console_write(b"[cube-run] native: missing "); e::console_write(&path); e::console_write(b"\n"); continue; } };
        let elf = tree.nodes[idx].data.clone();
        let pid = match e::spawn_suspended(&elf) { Some(p) => p, None => { e::console_write(b"[cube-run] native: spawn failed\n"); continue; } };
        let args: Vec<&[u8]> = exec.iter().map(|v| v.as_slice()).collect();
        if let Some(sp) = e::build_startup_page(&args, &[], &[]) { let _ = e::map_into(pid as usize, sp, e::STARTUP_VA); }
        if !e::start_task(pid) { e::console_write(b"[cube-run] native: start failed\n"); continue; }
        e::console_write(b"[cube-run] native service "); e::console_write(name); e::console_write(b" tid="); { let mut b=[0u8;20]; let mut n=0; let mut v=pid as u64; if v==0 {b[0]=b'0';n=1;} while v>0 {b[n]=b'0'+(v%10) as u8;n+=1;v/=10;} for i in 0..n { e::console_put(b[n-1-i]); } } e::console_write(b"\n");
        tids.push(pid);
    }
    let mut last: i64 = 0;
    for pid in tids { let c = e::wait(pid); if c < 0 { last = -1; } else { last = if last == 0 { c } else { last }; } }
    if last < 0 { u64::MAX } else { last as u64 }
}

/// VM runtime backend (runtime=vm): boot the zonefile's KERNEL (raw 64-bit
/// blob or Linux-style staged image) inside a ring-3 VMM (`vmm_rs`), giving it
/// the guest RAM region and (optionally) the DISK region as capabilities.
///
/// Guest RAM layout written by this backend before starting vmm_rs (the
/// kernel/loader convention vmm_rs reads):
///   0x1000  u64 entry RIP (GPA 0x100000 when the image is a flat blob)
///   0x1020  u64 virtio-mmio base (0xF0000000) when a DISK is present
///   0x1028  u64 disk capacity in 512-byte sectors
///   0x90000 Linux boot_params zero page (ramdisk_image @0x218, size @0x21c)
///   0x100000 kernel image (first byte 0xFC marks "staged, do not overwrite")
///   initrd   after the kernel, page aligned
fn run_vm(zone: &crate::builder::ZoneInfo) -> u64 {
    if VMM_ELF.is_empty() { e::console_write(b"[cube-run] runtime=vm: vmm_rs not embedded (CUBE_VMM)\n"); return u64::MAX - 1; }
    if zone.kernel.is_empty() { e::console_write(b"[cube-run] runtime=vm: no KERNEL in zonefile\n"); return u64::MAX - 1; }
    let img = image_bytes().unwrap_or(&[]);
    let tree = match crate::registry::parse_cubeimg(img) { Some(t) => t, None => return u64::MAX };
    let kpath = crate::registry::norm(&zone.kernel);
    let &ki = match tree.idx.get(&kpath) { Some(i) => i, None => { e::console_write(b"[cube-run] runtime=vm: KERNEL not in image: "); e::console_write(&kpath); e::console_write(b"\n"); return u64::MAX; } };
    let kernel = tree.nodes[ki].data.clone();
    let mut initrd_bytes: Vec<u8> = Vec::new();
    if !zone.initrd.is_empty() {
        let ip = crate::registry::norm(&zone.initrd);
        if let Some(&ii) = tree.idx.get(&ip) { initrd_bytes = tree.nodes[ii].data.as_ref().clone(); }
        else { e::console_write(b"[cube-run] runtime=vm: INITRD not in image\n"); return u64::MAX; }
    }
    let mut disk_bytes: Vec<u8> = Vec::new();
    if !zone.disk.is_empty() && zone.disk != b"rootfs+" {
        let dp = crate::registry::norm(&zone.disk);
        if let Some(&di) = tree.idx.get(&dp) { disk_bytes = tree.nodes[di].data.as_ref().clone(); }
        else { e::console_write(b"[cube-run] runtime=vm: DISK not in image\n"); return u64::MAX; }
    }
    // Guest RAM: 256 MiB scatter region (vmm_rs keeps EPT tables near 0xFF00000).
    let ram_pages: u64 = 256 * 1024 * 1024 / 4096;
    let rgn = match e::region_create_scatter(ram_pages) { Some(r) => r, None => return u64::MAX };
    let rva = match e::region_map(rgn) { Some(v) => v, None => return u64::MAX };
    let ram_len = (ram_pages as usize) * 4096;
    // Clear and stage.
    unsafe {
        core::ptr::write_bytes(rva as *mut u8, 0, ram_len);
        let base = rva as *mut u8;
        let k_gpa: usize = 0x10_0000;
        if kernel.len() + k_gpa < ram_len {
            core::ptr::copy_nonoverlapping(kernel.as_ptr(), base.add(k_gpa), kernel.len());
        }
        let entry: u64 = 0x10_0000;
        core::ptr::write_unaligned((rva + 0x1000) as *mut u64, entry);
        if !initrd_bytes.is_empty() {
            let i_gpa = (k_gpa + kernel.len() + 0xfff) & !0xfff;
            if i_gpa + initrd_bytes.len() < ram_len {
                core::ptr::copy_nonoverlapping(initrd_bytes.as_ptr(), base.add(i_gpa), initrd_bytes.len());
                core::ptr::write_unaligned((rva + 0x90000 + 0x218) as *mut u32, i_gpa as u32);
                core::ptr::write_unaligned((rva + 0x90000 + 0x21c) as *mut u32, initrd_bytes.len() as u32);
            }
        }
        if !disk_bytes.is_empty() {
            core::ptr::write_unaligned((rva + 0x1020) as *mut u64, 0xF000_0000u64);
            core::ptr::write_unaligned((rva + 0x1028) as *mut u64, (disk_bytes.len() / 512) as u64);
        }
    }
    // Disk region (optional): named `disk-region`.
    let disk_rgn = if !disk_bytes.is_empty() {
        let dpages = ((disk_bytes.len() + 4095) / 4096) as u64;
        match e::region_create_scatter(dpages) {
            Some(r) => {
                if let Some(dva) = e::region_map(r) {
                    unsafe { core::ptr::copy_nonoverlapping(disk_bytes.as_ptr(), dva as *mut u8, disk_bytes.len()); }
                }
                Some(r)
            }
            None => return u64::MAX,
        }
    } else { None };
    // Spawn the VMM.
    let vpid = match e::spawn_suspended(VMM_ELF) { Some(p) => p, None => { e::console_write(b"[cube-run] runtime=vm: spawn vmm failed\n"); return u64::MAX; } };
    let _ = e::cap_copy_named(rgn, vpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"guest-ram-region");
    if let Some(dr) = disk_rgn {
        let _ = e::cap_copy_named(dr, vpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"disk-region");
    }
    let args: [&[u8]; 1] = [b"vmm_rs"];
    if let Some(sp) = e::build_startup_page(&args, &[], &[]) { let _ = e::map_into(vpid as usize, sp, e::STARTUP_VA); }
    if !e::start_task(vpid) { return u64::MAX; }
    e::console_write(b"[cube-run] runtime=vm: vmm started tid="); print_u64(vpid as u64); e::console_write(b" kernel="); print_u64(kernel.len() as u64); e::console_write(b"\n");
    let code = e::wait(vpid);
    e::console_write(b"[cube-run] runtime=vm: vmm exited "); print_u64(if code < 0 { 0 } else { code as u64 }); e::console_write(b"\n");
    let _ = e::task_kill(vpid);
    if code < 0 { u64::MAX } else { code as u64 }
}

fn print_u64(mut v: u64) {
    let mut b = [0u8; 20]; let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    for i in 0..n { e::console_put(b[n - 1 - i]); }
}

fn parse_argv(buf: &[u8]) -> Option<alloc::vec::Vec<alloc::vec::Vec<u8>>> {
    // Layout: [u32 argc] then per arg [u32 len][bytes].
    if buf.len() < 4 { return None; }
    let argc = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if argc == 0 || argc > 256 { return None; }
    let mut out = alloc::vec::Vec::new();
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

// ---- orchestrator session (O0: replicas, O1: self-heal) ----
//
// Declarative workload template in a SharedBuffer:
//   [u32 replicas][u32 argc][u32 len_i][bytes_i]...   (argv, when not using the
//   image default command a single "linuxserver" stub is used)
// Ops:
//   SOP_ORCH_APPLY  (0x130): register/replace a workload: parse the template,
//                            converge to the desired replica count (spawn N
//                            containers), reply the number of running replicas.
//   SOP_ORCH_STATUS (0x131): reply [u32 desired][u32 running][u32 restarts]
//                            packed in the low words (u64: desired<<32 | running).
//   SOP_ORCH_STOP   (0x132): stop the workload: kill all replicas, reply 0.
// Reconciliation: every loop pass (a few ms) any replica whose task is no longer
// alive is restarted (O1 self-heal) up to the desired count; restart count is
// tracked and reported. Containers are easyos tasks: each replica is an
// imagefs_rs + linuxserver pair started by `spawn_replica`.
struct Replica {
    fs_tid: usize,   // imagefs task tid (0 = none)
    ls_tid: usize,   // linuxserver task tid (the container process)
    restarts: u32,
    exited: bool,
}
struct Workload {
    desired: u32,
    argv: Vec<Vec<u8>>,
    replicas: Vec<Replica>,
    generation: u32,
    quota_mem_pages: u32, // 0 = unlimited (informational)
}

static mut WORKLOADS: Option<Vec<Workload>> = None;
fn workloads() -> &'static mut Vec<Workload> {
    unsafe { if WORKLOADS.is_none() { WORKLOADS = Some(Vec::new()); } WORKLOADS.as_mut().unwrap() }
}

/// Spawn one replica (imagefs_rs + linuxserver) for workload template argv.
/// Returns the (fs_tid, ls_tid) pair, or None on failure.
fn spawn_replica(argv: &[Vec<u8>]) -> Option<(usize, usize)> {
    let fs_open = e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT)?;
    let rgn = unsafe { IMG_REGION };
    if rgn == usize::MAX { return None; }
    let fpid = e::spawn_suspended(IMAGEFS_ELF)?;
    let _ = e::cap_copy_named(rgn, fpid as usize, e::CAP_READ | e::CAP_WRITE, b"cube-image");
    let _ = e::cap_copy_named(fs_open, fpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"fs-open");
    if let Some(sp) = e::build_startup_page(&[b"imagefs"], &[], &[]) { let _ = e::map_into(fpid as usize, sp, e::STARTUP_VA); }
    if !e::start_task(fpid) { return None; }
    let lpid = e::spawn_suspended(LINUXSERVER_ELF)?;
    let _ = e::cap_copy_named(fs_open, lpid as usize, e::CAP_SEND, b"fs-open-send");
    let args: Vec<&[u8]> = argv.iter().map(|v| v.as_slice()).collect();
    if let Some(sp) = e::build_startup_page(&args, &[], &[]) { let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA); }
    if !e::start_task(lpid) { let _ = e::task_kill(fpid); return None; }
    Some((fpid, lpid))
}

/// Parse an orchestrator template buffer:
///   [u32 replicas][u32 argc][u32 len_i][bytes_i]...
fn parse_template(buf: &[u8]) -> Option<(u32, Vec<Vec<u8>>)> {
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
    Some((reps, out))
}

/// Count running replicas of workload `w`. A replica is running if its
/// linuxserver task is alive (state not DEAD/UNUSED). Dead replicas are reaped
/// (fs task killed) and flagged for restart.
fn reconcile(w: &mut Workload, allow_restart: bool) -> u32 {
    // 1) reap dead replicas and count the living.
    for r in w.replicas.iter_mut() {
        if !r.exited && r.ls_tid != 0 {
            let st = e::task_state(r.ls_tid);
            if st == e::TASK_DEAD || st == e::TASK_UNUSED {
                r.exited = true;
                if r.fs_tid != 0 { let _ = e::task_kill(r.fs_tid); r.fs_tid = 0; }
            }
        }
    }
    let mut live = 0u32;
    for r in w.replicas.iter() { if !r.exited { live += 1; } }
    // 2) (O1 self-heal) if enabled, replace dead replicas up to desired.
    if allow_restart {
        while live < w.desired {
            match spawn_replica(&w.argv) {
                Some((f, l)) => {
                    // find a dead slot to replace, else append
                    if let Some(r) = w.replicas.iter_mut().find(|r| r.exited) {
                        r.fs_tid = f; r.ls_tid = l; r.exited = false; r.restarts += 1;
                    } else {
                        w.replicas.push(Replica { fs_tid: f, ls_tid: l, restarts: 0, exited: false });
                    }
                    live += 1;
                }
                None => break,
            }
        }
    }
    live
}

fn orch_apply(buf: &[u8]) -> Option<u64> {
    let (desired, argv) = parse_template(buf)?;
    // Determine the effective argv: if the caller passed only a stub like
    // "linuxserver" or "zone", keep it (image default command); the runtime
    // dispatch in run_container handles the image's /etc/cube/cmd.
    let ws = workloads();
    if let Some(w) = ws.first_mut() {
        let rotation = w.argv != argv;
        w.desired = desired;
        if rotation {
            // O2 rollout: a new template version -> replace every replica with the
            // new spec (stop old ones, let reconcile start the new generation).
            for r in w.replicas.iter_mut() {
                if !r.exited {
                    let _ = e::task_kill(r.ls_tid);
                    if r.fs_tid != 0 { let _ = e::task_kill(r.fs_tid); }
                    r.exited = true; r.ls_tid = 0; r.fs_tid = 0;
                }
            }
            w.argv = argv;
            w.generation += 1;
        }
        // scale-down: kill extras.
        let mut live = 0u32;
        for r in w.replicas.iter_mut() {
            if !r.exited {
                if live >= desired {
                    let _ = e::task_kill(r.ls_tid);
                    if r.fs_tid != 0 { let _ = e::task_kill(r.fs_tid); r.fs_tid = 0; }
                    r.exited = true; r.ls_tid = 0;
                } else { live += 1; }
            }
        }
        let n = reconcile(w, true);
        let restarts: u32 = w.replicas.iter().map(|r| r.restarts).sum();
        return Some(orch_pack(w.desired, n, restarts) | ((w.generation as u64) << 48));
    }
    let mut w = Workload { desired, argv, replicas: Vec::new(), generation: 0, quota_mem_pages: 0 };
    let n = reconcile(&mut w, true);
    let restarts: u32 = w.replicas.iter().map(|r| r.restarts).sum();
    ws.push(w);
    Some(orch_pack(desired, n, restarts))
}

/// Pack orchestrator status: bits 0..16 running, 16..32 desired, 32..48 restarts.
fn orch_pack(desired: u32, running: u32, restarts: u32) -> u64 {
    (running as u64 & 0xffff) | ((desired as u64 & 0xffff) << 16) | ((restarts as u64 & 0xffff) << 32)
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

fn orch_stop() -> u64 {
    let ws = workloads();
    for w in ws.iter_mut() {
        for r in w.replicas.iter_mut() {
            if !r.exited {
                let _ = e::task_kill(r.ls_tid);
                if r.fs_tid != 0 { let _ = e::task_kill(r.fs_tid); }
                r.exited = true; r.ls_tid = 0;
            }
        }
    }
    0
}

/// Session loop for cube_rs: serves the per-client control sessions on the
/// `cube-ctl` OPEN endpoint, and every pass reconciles all workloads (O1
/// self-heal restart on a short cadence).
fn serve_loop(open_ep: u64) -> ! {
    let mut table = e::SessionTable::new(open_ep);
    loop {
        while table.accept().is_some() {}
        let mut served = false;
        for _ in 0..4 {
            let r = table.poll_req(|req| {
                let srv = &mut CubeServer;
                match srv.handle_request(req) {
                    Ok(v) => Some(v),
                    Err(e) => Some(e::Reply::err(e).word()),
                }
            });
            if r.is_some() { served = true; } else { break; }
        }
        // periodic reconciliation (self-heal)
        for w in workloads().iter_mut() { let _ = reconcile(w, true); }
        if !served { e::sleep(1); }
    }
}

struct CubeServer;

impl CubeServer {
    fn handle_request(&mut self, req: e::Request) -> Result<u64, u32> {
        let r: Result<u64, u32> = match req.op {
            SVC if SVC == SOP_VER => Ok(1),
            SVC if SVC == 0x120 => {
                // Dockerfile builder session: build an image from base + Dockerfile.
                let out_slot = e::cap_slot_named(e::CAP_REGION, b"cube-out")
                    .or_else(|| e::cap_slot_named(e::CAP_SHAREDPAGE, b"cube-out"));
                let up_slot = e::cap_slot_named(e::CAP_REGION, b"cube-upper")
                    .or_else(|| e::cap_slot_named(e::CAP_SHAREDPAGE, b"cube-upper"));
                builder::build_handle(req.data.as_ref().map(|b| b.as_slice()), out_slot, up_slot)
            }
            SVC if SVC == 0x111 || SVC == 0x110 => {
                // registry session: pull an image into the caller's cube-out region
                let out_slot = e::cap_slot_named(e::CAP_REGION, b"cube-out")
                    .or_else(|| e::cap_slot_named(e::CAP_SHAREDPAGE, b"cube-out"));
                registry::registry_handle(req.op, req.data.as_ref().map(|b| b.as_slice()), out_slot)
            }
            SVC if SVC == SOP_RUN => match req.data {
                Some(b) => match parse_argv(b.as_slice()) {
                    Some(argv) => {
                        // Zone descriptor dispatch: read /etc/easy/zone.json from
                        // the image and choose the execution backend.
                        let mut run_argv = argv.clone();
                        let mut backend = 0u8; // 0 = linux
                        let img = image_bytes().unwrap_or(&[]);
                        if let Some(z) = crate::builder::parse_zone_info(img) {
                            let rt = if !z.runtime.is_empty() { z.runtime.clone() }
                                else if z.os == b"easyos" { b"native".to_vec() }
                                else if z.os == b"linux" { b"linux".to_vec() }
                                else { b"vm".to_vec() };
                            if rt == b"vm" { backend = 2; }
                            else if rt == b"native" { backend = 1; }
                            else { backend = 0; }
                            // Linux system container: INIT is the container's
                            // PID 1 (over the image's default /etc/cube/cmd).
                            if backend == 0 && !z.init.is_empty() {
                                let stub = run_argv.len() == 1 && (run_argv[0] == b"linuxserver");
                                if stub { run_argv = alloc::vec![z.init.clone()]; }
                            }
                        }
                        let code = match backend {
                            2 => {
                                let z = crate::builder::parse_zone_info(img).unwrap_or(crate::builder::ZoneInfo { os: Vec::new(), runtime: Vec::new(), init: Vec::new(), kernel: Vec::new(), initrd: Vec::new(), cmdline: Vec::new(), disk: Vec::new(), services: Vec::new() });
                                run_vm(&z)
                            }
                            1 => {
                                let svcs = crate::builder::parse_zone_info(img).map(|z| z.services).unwrap_or_default();
                                run_native(&svcs)
                            }
                            _ => run_container(&run_argv),
                        };
                        if code == u64::MAX { Err(5) } else if code > u64::MAX - 3 { Err(95) } else { Ok(code) }
                    }
                    None => Err(22),
                },
                None => Err(22),
            },
            0x130 => match req.data {
                Some(b) => orch_apply(b.as_slice()).ok_or(22u32),
                None => Err(22),
            },
            0x131 => Ok(orch_status()),
            0x132 => Ok(orch_stop()),
            _ => Err(38),
        };
        r
    }
}

impl e::Server for CubeServer {
    fn handle(&mut self, req: e::Request) -> e::Action {
        let r = self.handle_request(req);
        let rep = match r { Ok(v) => e::Reply::ok(v), Err(er) => e::Reply::err(er) };
        e::Action::Reply(rep.word())
    }
}

fn main() -> ! {
    e::log(UP);
    // Image shared region handed to the runtime (by init / the zone manager).
    // A container-runtime instance gets `cube-image`; a registry-only instance
    // gets `cube-out` instead (and pulls images into it).
    let reg = e::cap_slot_named(e::CAP_REGION, b"cube-image")
        .or_else(|| e::cap_slot_named(e::CAP_SHAREDPAGE, b"cube-image"));
    if let Some(s) = reg { unsafe { IMG_REGION = s } }
    // Control session OPEN endpoint: `cube-ctl` (server side, RECV).
    let ctl = match e::endpoint_named(b"cube-ctl") {
        Some(ep) => ep,
        None => {
            // Standalone boot: mint our own endpoint so a caller can be granted it.
            match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
                Some(slot) => {
                    let _ = e::cap_copy_named(slot, e::self_tid() as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"cube-ctl");
                    e::cap_objid(slot).unwrap_or(0)
                }
                None => { e::log(BAD | (2 << 16)); e::exit(1) }
            }
        }
    };
    serve_loop(ctl)
}

e::easy_entry!(main);
