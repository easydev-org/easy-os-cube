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
#[path = "roots.rs"]
mod roots;
#[path = "tls.rs"]
mod tls;

// ring/rustls randomness: RDRAND-backed custom getrandom provider.
getrandom::register_custom_getrandom!(crate::tls::fill_random);

// Free-list allocator for alloc::vec in no_std. The static part of the heap is
// small (2 MiB) so the task's ELF does not force the kernel to allocate a huge
// contiguous .bss; when it is exhausted the heap grows by 16 MiB arenas carved
// from the zone's untyped memory (via region_create_scatter / region_map, the
// same mechanism linuxserver's common allocator uses). Blocks carry a 16-byte
// size header and freed blocks are returned to an address-ordered free list
// (adjacent free blocks are coalesced).
const HEAP_SIZE: usize = 2 << 20;
const HEAP_ARENA_PAGES: u64 = 4096; // 16 MiB growth arena
#[repr(align(16))]
struct Heap([u8; HEAP_SIZE]);
struct HeapAlloc;
static mut HEAP: Heap = Heap([0; HEAP_SIZE]);
const HDR: usize = 16;
#[repr(C)]
struct Blk { size: usize, next: *mut Blk }
static mut FREE_LIST: *mut Blk = core::ptr::null_mut();
const MAX_HEAP_ARENAS: usize = 64;
static mut HEAP_ARENAS: [usize; MAX_HEAP_ARENAS] = [0; MAX_HEAP_ARENAS];
static mut HEAP_ARENA_N: usize = 0;
static LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
fn lock() { while LOCK.swap(true, core::sync::atomic::Ordering::Acquire) { core::hint::spin_loop(); } }
fn unlock() { LOCK.store(false, core::sync::atomic::Ordering::Release); }
/// Add a free block to the address-sorted free list, coalescing neighbours.
unsafe fn heap_add_block(block: *mut u8, size: usize) {
    let mut prev: *mut Blk = core::ptr::null_mut();
    let mut cur = FREE_LIST;
    while !cur.is_null() && (cur as usize) < (block as usize) { prev = cur; cur = (*cur).next; }
    let nb = block as *mut Blk;
    (*nb).size = size;
    (*nb).next = cur;
    if prev.is_null() { FREE_LIST = nb; } else { (*prev).next = nb; }
    if !cur.is_null() && (nb as usize) + (*nb).size == cur as usize {
        (*nb).size += (*cur).size;
        (*nb).next = (*cur).next;
    }
    if !prev.is_null() && (prev as usize) + (*prev).size == nb as usize {
        (*prev).size += (*nb).size;
        (*prev).next = (*nb).next;
    }
}
/// Grow the heap by one 16 MiB untyped-backed arena. Returns false if no memory.
unsafe fn heap_grow() -> bool {
    // NOTE: called with LOCK held, so it must not touch the global allocator
    // (a Vec push here would deadlock on the non-reentrant heap lock).
    if HEAP_ARENA_N >= MAX_HEAP_ARENAS { return false; }
    let rgn = match e::region_create_scatter(HEAP_ARENA_PAGES) { Some(r) => r, None => return false };
    let va = match e::region_map(rgn) { Some(v) => v, None => return false };
    HEAP_ARENAS[HEAP_ARENA_N] = rgn;
    HEAP_ARENA_N += 1;
    heap_add_block(va as *mut u8, (HEAP_ARENA_PAGES as usize) * 4096);
    true
}
unsafe impl core::alloc::GlobalAlloc for HeapAlloc {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        lock();
        let size = (layout.size().max(1) + HDR + 15) & !15;
        let align = layout.align().max(16);
        for _attempt in 0..65 {
            // First fit in free list (blocks are 16-byte aligned; over-align if needed).
            let mut prev: *mut Blk = core::ptr::null_mut();
            let mut cur = FREE_LIST;
            while !cur.is_null() {
                let base = cur as usize;
                let blk_size = (*cur).size;
                let user = (base + HDR + align - 1) & !(align - 1);
                let need_end = user + size;
                if need_end <= base + blk_size {
                    let next = (*cur).next;
                    let mut used = need_end - base;
                    let rem = base + blk_size - need_end;
                    if rem >= 32 {
                        let tail = need_end as *mut Blk;
                        (*tail).size = rem;
                        (*tail).next = next;
                        if prev.is_null() { FREE_LIST = tail; } else { (*prev).next = tail; }
                    } else {
                        used = blk_size;
                        if prev.is_null() { FREE_LIST = next; } else { (*prev).next = next; }
                    }
                    let hdr = (user - HDR) as *mut Blk;
                    // Store the allocated block start/size in the 16-byte header.
                    let h2 = (user - HDR) as *mut usize;
                    *h2 = base;
                    *(h2.add(1)) = used;
                    let _ = hdr;
                    unlock();
                    return user as *mut u8;
                }
                prev = cur;
                cur = (*cur).next;
            }
            // Out of free space: grow with an untyped-backed arena and retry.
            if !heap_grow() { break; }
        }
        unlock();
        core::ptr::null_mut()
    }
    unsafe fn dealloc(&self, p: *mut u8, _layout: core::alloc::Layout) {
        if p.is_null() { return; }
        lock();
        let h2 = p.sub(HDR) as *mut usize;
        let block = *h2 as *mut u8;
        let size = *h2.add(1);
        if size >= 16 { heap_add_block(block, size); }
        unlock();
    }
}
#[global_allocator]
static ALLOC: HeapAlloc = HeapAlloc;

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
    zone: u8,        // placement zone index
}
struct Zone {
    name: Vec<u8>,
    caps: u64,          // capability bitmask available in this zone
    mem_limit: u32,     // quota in 4 KiB pages (0 = unlimited)
}
struct Workload {
    desired: u32,
    argv: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,   // extra env for replicas (CUBE_* keys)
    replicas: Vec<Replica>,
    generation: u32,
    req_caps: u64,       // required capability mask (from CUBE_REQ_CAPS=hex)
    quota_mem: u32,      // per-replica quota pages (from CUBE_QUOTA_MEM=)
    quota_max: u32,      // max replicas allowed by "cluster" quota (CUBE_MAX_REPLICAS=)
    max_restarts: u32,   // health: stop restarting after N restarts (CUBE_MAX_RESTARTS=)
    quota_rejected: u32, // replicas rejected due to quota/caps
    unhealthy: u32,      // replicas that exceeded max_restarts
    name: Vec<u8>,       // service-discovery name (CUBE_NAME=)
}
static mut ZONES: Option<Vec<Zone>> = None;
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
/// Pick a placement zone for a replica: must satisfy req_caps and have free
/// quota (sum of replicas placed there * quota_mem < mem_limit, or unlimited).
/// Round-robin among eligible zones.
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

static mut WORKLOADS: Option<Vec<Workload>> = None;
fn workloads() -> &'static mut Vec<Workload> {
    unsafe { if WORKLOADS.is_none() { WORKLOADS = Some(Vec::new()); } WORKLOADS.as_mut().unwrap() }
}

/// Spawn one replica (imagefs_rs + linuxserver) for workload template argv.
/// Returns the (fs_tid, ls_tid) pair, or None on failure.
fn spawn_replica(argv: &[Vec<u8>], env: &[Vec<u8>]) -> Option<(usize, usize)> {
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
    let envs: Vec<&[u8]> = env.iter().map(|v| v.as_slice()).collect();
    if let Some(sp) = e::build_startup_page(&args, &envs, &[]) { let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA); }
    if !e::start_task(lpid) { let _ = e::task_kill(fpid); return None; }
    Some((fpid, lpid))
}

/// Parse an orchestrator template buffer:
///   [u32 replicas][u32 argc][u32 len_i][bytes_i]...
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
    // Optional env section: [u32 nenv][u32 len][bytes]...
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
    // O3 health: a replica that keeps exiting is restarted up to max_restarts
    // (when set); beyond that it is marked unhealthy and not restarted again.
    if w.max_restarts != 0 {
        w.unhealthy = w.replicas.iter()
            .filter(|r| r.exited && r.restarts >= w.max_restarts).count() as u32;
    }
    let mut live = 0u32;
    for r in w.replicas.iter() { if !r.exited { live += 1; } }
    // 2) (O1 self-heal) if enabled, replace dead replicas up to desired.
    if allow_restart {
        let mut guard = 0u32;
        while live < w.desired && guard < 64 {
            guard += 1;
            // O3 quota: cluster-wide replica cap.
            if w.quota_max != 0 && live >= w.quota_max {
                if w.quota_rejected == 0 { w.quota_rejected = 1; }
                break;
            }
            // O3 placement: pick a zone satisfying required caps and memory quota.
            let zi = match place_zone(w, live as usize) {
                Some(z) => z,
                None => { if w.quota_rejected == 0 { w.quota_rejected = 1; } break; }
            };
            // health: skip slots that already exhausted their restart budget.
            let slot = w.replicas.iter().position(|r| r.exited && !(w.max_restarts != 0 && r.restarts >= w.max_restarts));
            match spawn_replica(&w.argv, &w.env) {
                Some((f, l)) => {
                    if let Some(si) = slot {
                        let r = &mut w.replicas[si];
                        r.fs_tid = f; r.ls_tid = l; r.exited = false; r.restarts += 1; r.zone = zi;
                    } else {
                        w.replicas.push(Replica { fs_tid: f, ls_tid: l, restarts: 0, exited: false, zone: zi });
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
    let (desired, argv, env) = parse_template(buf)?;
    let req_caps = env_u64(&env, b"CUBE_REQ_CAPS");
    let quota_mem = env_u32(&env, b"CUBE_QUOTA_MEM");
    let quota_max = env_u32(&env, b"CUBE_MAX_REPLICAS");
    let max_restarts = env_u32(&env, b"CUBE_MAX_RESTARTS");
    let name = env_bytes(&env, b"CUBE_NAME");
    // Determine the effective argv: if the caller passed only a stub like
    // "linuxserver" or "zone", keep it (image default command); the runtime
    // dispatch in run_container handles the image's /etc/cube/cmd.
    let ws = workloads();
    if let Some(w) = ws.first_mut() {
        let rotation = w.argv != argv || w.env != env;
        w.desired = desired;
        w.req_caps = req_caps; w.quota_mem = quota_mem; w.quota_max = quota_max;
        w.max_restarts = max_restarts; w.name = name.clone();
        w.quota_rejected = 0; w.unhealthy = 0;
        w.env = env;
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
            w.quota_rejected = 0; w.unhealthy = 0;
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
    let mut w = Workload { desired, argv, env, replicas: Vec::new(), generation: 0, req_caps, quota_mem, quota_max, max_restarts, quota_rejected: 0, unhealthy: 0, name };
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

fn orch_status_detail() -> u64 {
    let ws = workloads();
    if let Some(w) = ws.first_mut() {
        let n = reconcile(w, false);
        let restarts: u32 = w.replicas.iter().map(|r| r.restarts).sum();
        let za = w.replicas.iter().filter(|r| !r.exited && r.zone == 0).count() as u64;
        let zb = w.replicas.iter().filter(|r| !r.exited && r.zone == 1).count() as u64;
        let _ = (za, zb);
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
        let n = reconcile(w, false);
        let za = w.replicas.iter().filter(|r| !r.exited && r.zone == 0).count() as u64;
        let zb = w.replicas.iter().filter(|r| !r.exited && r.zone == 1).count() as u64;
        let _ = n;
        return (w.quota_rejected as u64 & 0xffff)
            | ((w.unhealthy as u64 & 0xffff) << 16)
            | ((za & 0xffff) << 32)
            | ((zb & 0xffff) << 48);
    }
    0
}
fn orch_discover(name: &[u8]) -> u64 {
    let ws = workloads();
    for w in ws.iter() {
        if w.name == name {
            let n = w.replicas.iter().filter(|r| !r.exited && e::task_state(r.ls_tid) != e::TASK_DEAD && e::task_state(r.ls_tid) != e::TASK_UNUSED).count();
            return n as u64;
        }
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
                                let z = crate::builder::parse_zone_info(img).unwrap_or(crate::builder::ZoneInfo { os: Vec::new(), runtime: Vec::new(), init: Vec::new(), kernel: Vec::new(), initrd: Vec::new(), cmdline: Vec::new(), disk: Vec::new(), display: Vec::new(), services: Vec::new() });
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
            // O3 detail status: [u16 running][u16 desired][u16 restarts][u16 gen]
            //   [u16 quota_rejected][u16 unhealthy][u16 zone_a][u16 zone_b]
            0x133 => Ok(orch_status_detail()),
            0x135 => Ok(orch_status_detail2()),
            // service discovery: reply running replica count for workload `name`
            0x134 => {
                let mut name = req.data.as_ref().map(|b| b.as_slice().to_vec()).unwrap_or_default();
                while name.last() == Some(&0) { name.pop(); }
                Ok(orch_discover(&name))
            }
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
    unsafe {
        let base = core::ptr::addr_of_mut!(HEAP) as *mut u8;
        let blk = base as *mut Blk;
        (*blk).size = HEAP_SIZE;
        (*blk).next = core::ptr::null_mut();
        FREE_LIST = blk;
    }
    e::log(UP);
    // Snapshot the startup-page env NOW: the first SharedRegion mapped into this
    // task lands at REGION_VA_BASE + 1*256MiB == STARTUP_VA and would clobber
    // the startup page mapping later (e.g. when TLS creates its SharedBuffer).
    crate::tls::capture_startup_env();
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

// Entry: the kernel enters `_start` with rsp = USER_STACK_TOP (16-byte
// aligned), whereas the SysV ABI expects rsp % 16 == 8 at function entry.
// Re-align the stack before calling main so compiler-generated aligned SSE
// spills (movaps) in C/Rust crypto code do not #GP.
#[cfg(target_arch = "x86_64")]
#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe { core::arch::asm!("and rsp, -16", "call {f}", f = sym main, options(noreturn)); }
}
#[cfg(not(target_arch = "x86_64"))]
e::easy_entry!(main);
