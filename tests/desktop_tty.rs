// desktop_tty — guest launcher for the multi-zone 1024x768 desktop test.
//
// Spawns N zones (default 5: a=i3, b=openbox, c=xfwm4, d=sway, e=labwc), each
// with its own 768-page framebuffer (`fb-zone-<letter>[.N]`, 1024x768x4 = 3 MiB)
// that is at the same time:
//   1) the zone's /dev/fb0 (zero-copy SharedPages granted as `fb0-buf[.N]`),
//   2) the virtio-gpu resource backing (resolved by gpud by name),
//   3) selectable on the single host scanout via displaysrv SET_SCANOUT.
// One linuxserver per zone runs the real Linux desktop (Xorg + WM / wlroots
// headless compositor + real clients). The launcher waits until every zone's
// framebuffer shows its zone colour, then continuously cycles the host scanout
// through the zones (TTY switching) while the host captures QMP screendumps.
#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use easyrt as e;

const IMAGEFS: &[u8] = include_bytes!("@IMAGEFS@");
const LSVR: &[u8] = include_bytes!("@LSVR@");
const ROOTFS_IMG: &[u8] = include_bytes!("@ROOTFS@");
const GPUD: &[u8] = include_bytes!("@GPUD@");
const DISPLAYSRV: &[u8] = include_bytes!("@DISPLAYSRV@");
const ZONES: &[u8] = b"@ZONES@";
const NZ: usize = @NZ@;
const W: usize = 1024;
const H: usize = 768;
const NPAGES: usize = 768;
const QPAGES: u64 = 17; // 68 KiB virtio-gpu control queue region

fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn pname(zone: u8, idx: usize, out: &mut [u8; 24]) -> usize {
    out[..8].copy_from_slice(b"fb-zone-"); out[8] = zone;
    let mut nl = 9usize;
    if idx > 0 { out[nl] = b'.'; nl += 1; let mut v = idx; let mut d = [0u8; 8]; let mut dn = 0usize; while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; } for k in (0..dn).rev() { out[nl] = d[k]; nl += 1; } }
    nl
}
fn bname(idx: usize, out: &mut [u8; 24]) -> usize {
    out[..7].copy_from_slice(b"fb0-buf");
    let mut nl = 7usize;
    if idx > 0 { out[nl] = b'.'; nl += 1; let mut v = idx; let mut d = [0u8; 8]; let mut dn = 0usize; while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; } for k in (0..dn).rev() { out[nl] = d[k]; nl += 1; } }
    nl
}
/// (background, foreground) colour pair per zone (XRGB8888 low 24 bits).
fn zone_colors(z: u8) -> (u32, u32) {
    match z {
        b'a' => (0x00ff00, 0xff0000),
        b'b' => (0x0000ff, 0xffffff),
        b'c' => (0xff00ff, 0x00ffff),
        b'd' => (0x00ffff, 0xffff00),
        b'e' => (0xffff00, 0x0000ff),
        b'f' => (0xff8000, 0x0040ff),
        _ => (0xffffff, 0x000000),
    }
}
/// Per-zone guest environment (stored in static tables so slices are 'static).
fn zone_env(z: u8) -> &'static [&'static [u8]] {
    match z {
        b'a' => &[
            b"FB0_W=1024", b"FB0_H=768", b"ZONE_ID=a", b"X11_EVDEV=1",
            b"X11_WM=/usr/bin/i3", b"X11_WM_ARGS=-c /etc/i3/config",
            b"X11_KEEP=1", b"X11_BG=00ff00", b"X11_FG=ff0000",
        ],
        b'b' => &[
            b"FB0_W=1024", b"FB0_H=768", b"ZONE_ID=b", b"X11_EVDEV=1",
            b"X11_WM=/usr/bin/openbox", b"X11_WM_ARGS=--sm-disable",
            b"X11_KEEP=1", b"X11_BG=0000ff", b"X11_FG=ffffff",
        ],
        b'c' => &[
            b"FB0_W=1024", b"FB0_H=768", b"ZONE_ID=c", b"X11_EVDEV=1",
            b"X11_WM=/tmp/xfwm_launch", b"X11_WM_ARGS=",
            b"X11_KEEP=1", b"X11_BG=ff00ff", b"X11_FG=00ffff",
        ],
        b'd' => &[
            b"FB0_W=1024", b"FB0_H=768", b"ZONE_ID=d",
            b"XDG_RUNTIME_DIR=/tmp/wlrun", b"WLR_BACKENDS=headless", b"WLR_RENDERER=pixman",
            b"WLR_LIBINPUT_NO_DEVICES=1", b"WLR_HEADLESS_OUTPUTS=1",
            b"WAYLAND_LAUNCHER=1", b"WAYLAND_COMPOSITOR=/usr/bin/sway",
            b"WAYLAND_COMPOSITOR_ARGS=--unsupported-gpu -c /etc/sway/config",
            b"WAYLAND_CLIENT=/tmp/wlscreencopy", b"WAYLAND_KEEP=1",
            b"WL_BG=00ffff", b"WL_FG=ffff00",
        ],
        b'e' => &[
            b"FB0_W=1024", b"FB0_H=768", b"ZONE_ID=e",
            b"XDG_RUNTIME_DIR=/tmp/wlrun", b"WLR_BACKENDS=headless", b"WLR_RENDERER=pixman",
            b"WLR_LIBINPUT_NO_DEVICES=1", b"WLR_HEADLESS_OUTPUTS=1",
            b"WAYLAND_LAUNCHER=1", b"WAYLAND_COMPOSITOR=/usr/bin/labwc",
            b"WAYLAND_COMPOSITOR_ARGS=-c /etc/labwc/rc.xml",
            b"WAYLAND_CLIENT=/tmp/wlscreencopy", b"WAYLAND_KEEP=1",
            b"WAYLAND_SETMODE=--output HEADLESS-1 --custom-mode 1024x768",
            b"WL_BG=ffff00", b"WL_FG=0000ff",
        ],
        b'f' => &[
            b"FB0_W=1024", b"FB0_H=768", b"ZONE_ID=f", b"X11_EVDEV=1",
            b"X11_WM=/tmp/xfce_launch", b"X11_WM_ARGS=",
            b"X11_XFCE=1", b"X11_KEEP=1", b"X11_BG=ff8000", b"X11_FG=0040ff", b"XLAUNCH_ECHO_LOGS=1",
            b"XFCE_CHECK_TIMEOUT=420",
        ],
        _ => &[],
    }
}
// The launcher's own SharedPage cap slots (per zone, NPAGES each). The pages
// are also granted to gpud/displaysrv by name, but the launcher keeps these
// slots to grant per-zone fb0 pages and to scan readiness.
static mut PAGE_SLOTS: Option<alloc::vec::Vec<usize>> = None;

/// Scan a zone's framebuffer pages for its background and foreground colours.
fn scan_zone(zi: usize, bg: u32, fg: u32) -> (bool, bool) {
    let mut hb = false; let mut hf = false;
    for p in 0..NPAGES {
        let slot = match unsafe { PAGE_SLOTS.as_ref().and_then(|v| v.get(zi * NPAGES + p).copied()) } { Some(s) => s, None => break };
        let va = match e::map_shared(slot) { Some(v) => v, None => continue };
        let d = e::slice_at(va, 4096);
        let mut i = 0usize;
        while i + 4 <= 4096 {
            let px = u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]) & 0xffffff;
            if px == bg { hb = true; }
            if px == fg { hf = true; }
            if hb && hf { return (true, true); }
            i += 4;
        }
    }
    (hb, hf)
}

fn main() -> ! {
    e::console_write(b"[tty] launcher up zones="); e::console_write(ZONES); e::console_write(b" 1024x768\n");
    // gpud + displaysrv serve all zones (one 1024x768 resource per zone).
    let gpu_dev = {
        let mut found = usize::MAX; let mut i = 0u64;
        while i < 32 {
            if let Some(dev) = e::platform_device(i) {
                if let Some(v) = e::device_map(dev) {
                    let magic = unsafe { core::ptr::read_volatile(v as *const u32) };
                    let id = unsafe { core::ptr::read_volatile((v + 8) as *const u32) };
                    if magic == 0x7472_6976 && id == 16 { found = dev; break; }
                }
            }
            i += 1;
        }
        found
    };
    if gpu_dev == usize::MAX { e::console_write(b"[tty] no virtio-gpu\n"); e::exit(1); }

    // Per-zone private framebuffers: 768 SharedPages each (1024x768x4).
    let gpid = match e::spawn_suspended(GPUD) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(gpu_dev, gpid as usize, e::CAP_READ | e::CAP_WRITE, b"gpu-device");
    // Large control queue (SharedRegion) so a 768-entry scatter backing list
    // fits in a single virtio-gpu ATTACH_BACKING command.
    if let Some(q) = e::region_create_scatter(QPAGES) {
        let _ = e::cap_copy_named(q, gpid as usize, e::CAP_READ | e::CAP_WRITE, b"gpu-queue");
    } else { e::console_write(b"[tty] gpu-queue region alloc failed\n"); e::exit(1); }

    let greq = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let grep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let _ = e::cap_copy_named(greq, gpid as usize, e::CAP_RECV, b"gpud-req-recv");
    let _ = e::cap_copy_named(grep, gpid as usize, e::CAP_SEND, b"gpud-rep-send");

    let dpid = match e::spawn_suspended(DISPLAYSRV) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(greq, dpid as usize, e::CAP_SEND, b"gpud-req-send");
    let _ = e::cap_copy_named(grep, dpid as usize, e::CAP_RECV, b"gpud-rep-recv");
    let dreq = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let drep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let _ = e::cap_copy_named(dreq, dpid as usize, e::CAP_RECV, b"display-req-recv");
    let _ = e::cap_copy_named(drep, dpid as usize, e::CAP_SEND, b"display-rep-send");

    // Create the framebuffer pages and grant them to gpud (read, for the
    // virtio-gpu backing) and displaysrv (page 0 only, for zone detection).
    // The launcher keeps every page cap to grant per-zone fb0 pages and to
    // scan readiness.
    let mut pslots: alloc::vec::Vec<usize> = alloc::vec::Vec::with_capacity(NZ * NPAGES);
    for zi in 0..NZ {
        let letter = ZONES[zi];
        for p in 0..NPAGES {
            let sp = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) { Some(s) => s, None => { e::console_write(b"[tty] shared page alloc fail\n"); e::exit(1); } };
            pslots.push(sp);
            let mut nm = [0u8; 24]; let nl = pname(letter, p, &mut nm);
            let _ = e::cap_copy_named(sp, gpid as usize, e::CAP_READ, &nm[..nl]);
            if p == 0 { let _ = e::cap_copy_named(sp, dpid as usize, e::CAP_READ, &nm[..nl]); }
        }
        e::console_write(b"[tty] pages zone="); e::console_put(letter); e::console_write(b" n="); putn(NPAGES as u64); e::console_write(b"\n");
    }
    unsafe { PAGE_SLOTS = Some(pslots); }

    if let Some(sp) = e::build_startup_page(&[b"gpud"], &[], &[]) { let _ = e::map_into(gpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(gpid);
    // displaysrv argv: [virtio-gpu, W, H, zone letters...]
    {
        let mut av: [&[u8]; 9] = [b"displaysrv", b"virtio-gpu", b"1024", b"768", b"a", b"b", b"c", b"d", b"e"];
        let mut refs: alloc::vec::Vec<&[u8]> = alloc::vec::Vec::new();
        refs.push(b"displaysrv"); refs.push(b"virtio-gpu"); refs.push(b"1024"); refs.push(b"768");
        for zi in 0..NZ { refs.push(&ZONES[zi..zi + 1]); }
        let _ = &mut av;
        if let Some(sp) = e::build_startup_page(&refs, &[], &[]) { let _ = e::map_into(dpid as usize, sp, e::STARTUP_VA); }
    }
    let _ = e::start_task(dpid);
    e::sleep(80); // let gpud create all 1024x768 resources

    // imagefs serves the shared rootfs image from a SharedRegion. A large
    // image may be passed as a kernel boot payload (loaded by QEMU's loader
    // device) instead of being embedded in this ELF: then ROOTFS_IMG is empty
    // and the kernel already placed the image in a SharedRegion cap.
    let rgn = if ROOTFS_IMG.is_empty() {
        match e::boot_payload() {
            Some((slot, size)) => { e::console_write(b"[tty] payload region bytes="); putn(size); e::console_write(b"\n"); slot }
            None => { e::console_write(b"[tty] no rootfs payload\n"); e::exit(1); }
        }
    } else {
        let pages_img = ((ROOTFS_IMG.len() + 4095) / 4096) as u64;
        let r = match e::region_create_scatter(pages_img) { Some(r) => r, None => { e::console_write(b"[tty] image region fail\n"); e::exit(1); } };
        let va = match e::region_map(r) { Some(v) => v, None => { e::console_write(b"[tty] image map fail\n"); e::exit(1); } };
        unsafe { core::ptr::copy_nonoverlapping(ROOTFS_IMG.as_ptr(), va as *mut u8, ROOTFS_IMG.len()); }
        r
    };
    let fs_open = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let fpid = match e::spawn_suspended(IMAGEFS) { Some(p) => p, None => { e::console_write(b"[tty] spawn imagefs FAIL\n"); e::exit(1); } };
    let _ = e::cap_copy_named(rgn, fpid as usize, e::CAP_READ | e::CAP_WRITE, b"cube-image");
    let _ = e::cap_copy_named(fs_open, fpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"fs-open");
    if let Some(sp) = e::build_startup_page(&[b"imagefs"], &[], &[]) { let _ = e::map_into(fpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(fpid);
    e::sleep(20);

    // One linuxserver per zone: its own /dev/fb0 pages, its own input page
    // (valid empty ring; no injector is spawned for the desktop test), its own
    // startup env selecting the real desktop stack.
    for zi in 0..NZ {
        let letter = ZONES[zi];
        let ipage = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
        if let Some(iva) = e::map_shared(ipage) {
            let mut b = e::slice_at_mut(iva, 4096);
            for x in b.iter_mut() { *x = 0; }
            b[0..4].copy_from_slice(&0x494E_5054u32.to_le_bytes());
            b[4..8].copy_from_slice(&64u32.to_le_bytes());
        }
        let lpid = match e::spawn_suspended(LSVR) { Some(p) => p, None => { e::console_write(b"[tty] spawn lsrv FAIL z="); e::console_put(letter); e::console_write(b"\n"); e::exit(1); } };
        let _ = e::cap_copy_named(fs_open, lpid as usize, e::CAP_SEND, b"fs-open-send");
        let _ = e::cap_copy_named(ipage, lpid as usize, e::CAP_READ | e::CAP_WRITE, b"input-page");
        for p in 0..NPAGES {
            let slot = match unsafe { PAGE_SLOTS.as_ref().and_then(|v| v.get(zi * NPAGES + p).copied()) } { Some(s) => s, None => e::exit(1) };
            let mut bn = [0u8; 24]; let bnl = bname(p, &mut bn);
            let _ = e::cap_copy_named(slot, lpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, &bn[..bnl]);
        }
        let env = zone_env(letter);
        let mut ok_sp = false;
        if let Some(sp) = e::build_startup_page(&[b"linuxserver"], env, &[]) { ok_sp = e::map_into(lpid as usize, sp, e::STARTUP_VA).is_some(); }
        let started = e::start_task(lpid);
        e::console_write(b"[tty] started zone="); e::console_put(letter); e::console_write(b" t="); putn(lpid as u64);
        e::console_write(b" sp="); putn(if ok_sp {1} else {0}); e::console_write(b" st="); putn(if started {1} else {0}); e::console_write(b"\n");
    }

    // Wait until every zone's framebuffer shows its zone colours (or timeout).
    let mut ready = [false; 8];
    let mut ticks: u64 = 0;
    loop {
        let mut all = true;
        for zi in 0..NZ {
            if ready[zi] { continue; }
            let letter = ZONES[zi];
            let (bg, fg) = zone_colors(letter);
            let (hb, hf) = scan_zone(zi, bg, fg);
            if hb && hf {
                ready[zi] = true;
                e::console_write(b"[tty] ready z="); e::console_put(letter); e::console_write(b"\n");
            } else { all = false; }
        }
        if all { break; }
        if ticks % 15 == 0 {
            e::console_write(b"[tty] wait t="); putn(ticks);
            for zi in 0..NZ {
                e::console_write(b" "); e::console_put(ZONES[zi]); e::console_put(b'=');
                let (bg, fg) = zone_colors(ZONES[zi]);
                let (hb, hf) = scan_zone(zi, bg, fg);
                putn(if hb {1} else {0}); putn(if hf {1} else {0});
            }
            e::console_write(b"\n");
        }
        if ticks >= 900 { // 900 s safety (5 zones share 2 vCPUs; Xfce cold start)
            e::console_write(b"[tty] ready_timeout\n");
            break;
        }
        e::sleep(100); // 1 s
        ticks += 1;
    }
    e::console_write(b"[tty] all_ready\n");

    let dreq_id = e::cap_objid(dreq).unwrap_or(0);
    let drep_id = e::cap_objid(drep).unwrap_or(0);
    let mut round: u64 = 0;
    loop {
        for zi in 0..NZ {
            let letter = ZONES[zi];
            e::send(dreq_id, zi as u64);
            let r = e::recv(drep_id);
            e::console_write(b"[tty] show z="); e::console_put(letter);
            e::console_write(b" res="); putn(r);
            e::console_write(b" round="); putn(round);
            e::console_write(b"\n");
            e::sleep(350); // 3.5 s dwell per zone
        }
        e::console_write(b"[tty] cycle="); putn(round); e::console_write(b"\n");
        round += 1;
    }
}

struct Bump;
static mut HEAP: [u8; 4 << 20] = [0; 4 << 20];
static NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
unsafe impl core::alloc::GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        let base = core::ptr::addr_of_mut!(HEAP) as *mut u8;
        let cur = NEXT.load(core::sync::atomic::Ordering::Relaxed);
        let aligned = (cur + layout.align() - 1) & !(layout.align() - 1);
        let end = aligned + layout.size();
        if end > (4 << 20) { return core::ptr::null_mut(); }
        NEXT.store(end, core::sync::atomic::Ordering::Relaxed);
        base.add(aligned)
    }
    unsafe fn dealloc(&self, _p: *mut u8, _l: core::alloc::Layout) {}
}
#[global_allocator]
static ALLOC: Bump = Bump;
e::easy_entry!(main);
