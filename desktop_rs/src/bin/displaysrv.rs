//! displaysrv — ring-3 display server for per-zone desktops (plan A).
//!
//! Holds the ONLY virtio-gpu Device capability and the control virtqueue.
//! Every zone has its own private framebuffer SharedRegion (`fb-zone-<id>`);
//! the server creates one virtio-gpu 2D resource per zone, attaches the
//! region's pages as the resource backing, and switches the single host
//! scanout between resources (SET_SCANOUT — no pixel copy / zero-copy switch).
//! Only the visible zone's resource is transferred+flushed to the host.
//!
//! Startup argv: [W, H, zone_letter...]; for each zone letter `c` the cap
//! `fb-zone-<c>` (READ) must be granted.
//! Client protocol (endpoints `display-req-recv` / `display-rep-send`):
//!   send word = zone index (0..N)   -> switch scanout to that zone, reply = res id
//!   send word = 0xFFFF              -> reply = currently visible res id (0 = none)
//! Server-side only; no kernel changes.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;

const R_MAGIC: usize = 0x000;
const R_VERSION: usize = 0x004;
const R_DEVICE_ID: usize = 0x008;
const R_STATUS: usize = 0x070;
const R_QNOTIFY: usize = 0x050;
const R_ISTATUS: usize = 0x060;
const R_IACK: usize = 0x064;
const R_QSEL: usize = 0x030;
const R_QNUMMAX: usize = 0x034;
const R_QNUM: usize = 0x038;
const R_QREADY: usize = 0x044;
const R_DEVFEA: usize = 0x010;
const R_DRVFEA: usize = 0x020;
const R_FEATSEL_DEV: usize = 0x014;
const R_FEATSEL_DRV: usize = 0x024;
const R_QDESC_LO: usize = 0x080;
const R_QDESC_HI: usize = 0x084;
const R_QDRV_LO: usize = 0x090;
const R_QDRV_HI: usize = 0x094;
const R_QDEV_LO: usize = 0x0a0;
const R_QDEV_HI: usize = 0x0a4;

const S_ACK: u32 = 1;
const S_DRIVER: u32 = 2;
const S_OK: u32 = 4;
const S_FEATURES_OK: u32 = 8;

const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const RESP_OK_NODATA: u32 = 0x1100;
const FORMAT_B8G8R8A8_UNORM: u32 = 1;
const DESC_FLAG_NEXT: u16 = 1;
const DESC_FLAG_WRITE: u16 = 2;

const MAX_ZONES: usize = 8;

#[inline]
fn rd(base: usize, off: usize) -> u32 { unsafe { core::ptr::read_volatile((base + off) as *const u32) } }
#[inline]
fn wr(base: usize, off: usize, v: u32) { unsafe { core::ptr::write_volatile((base + off) as *mut u32, v) } }
#[inline]
fn out(base: usize, off: usize, v: u32) { unsafe { core::ptr::write_volatile((base + off) as *mut u32, v) } }
#[inline]
fn out64(base: usize, off: usize, v: u64) { unsafe { core::ptr::write_volatile((base + off) as *mut u64, v) } }

fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }

#[repr(C)]
struct Desc { addr: u64, len: u32, flags: u16, next: u16 }

struct Gpu {
    base: usize,
    qva: usize,
    qnum: u16,
    last_used: u16,
    cmd_v: usize,
    cmd_p: u64,
    resp_v: usize,
    resp_p: u64,
}

impl Gpu {
    fn setup() -> Option<Gpu> {
        // Discover the virtio-gpu device (device id 16) among platform devices.
        let mut dev = usize::MAX;
        let mut i = 0u64;
        while i < 32 {
            if let Some(d) = e::platform_device(i) {
                if let Some(v) = e::device_map(d) {
                    if rd(v, R_MAGIC) == 0x7472_6976 && rd(v, R_VERSION) >= 2 && rd(v, R_DEVICE_ID) == 16 { dev = d; break; }
                }
            }
            i += 1;
        }
        if dev == usize::MAX { e::console_write(b"[displaysrv] no virtio-gpu device\n"); return None; }
        let base = e::device_map(dev)?;
        let qslot = e::cap_slot_named(e::CAP_SHAREDPAGE, b"gpu-queue")?;
        let qphys = e::shared_phys(qslot);
        let qva = e::map_shared(qslot)?;
        wr(base, R_STATUS, 0);
        wr(base, R_STATUS, S_ACK);
        wr(base, R_STATUS, S_ACK | S_DRIVER);
        wr(base, R_FEATSEL_DEV, 0); let _ = rd(base, R_DEVFEA);
        wr(base, R_FEATSEL_DEV, 1); let _ = rd(base, R_DEVFEA);
        wr(base, R_FEATSEL_DRV, 0); wr(base, R_DRVFEA, 0);
        wr(base, R_FEATSEL_DRV, 1); wr(base, R_DRVFEA, 1);
        wr(base, R_STATUS, S_ACK | S_DRIVER | S_FEATURES_OK);
        if rd(base, R_STATUS) & S_FEATURES_OK == 0 { return None; }
        wr(base, R_QSEL, 0);
        let qmax = rd(base, R_QNUMMAX);
        if qmax == 0 { return None; }
        let qnum = if qmax < 8 { qmax as u16 } else { 8 };
        wr(base, R_QNUM, qnum as u32);
        let dp = qphys; let ap = qphys + 128; let up = qphys + 2048;
        wr(base, R_QDESC_LO, dp as u32); wr(base, R_QDESC_HI, (dp >> 32) as u32);
        wr(base, R_QDRV_LO, ap as u32); wr(base, R_QDRV_HI, (ap >> 32) as u32);
        wr(base, R_QDEV_LO, up as u32); wr(base, R_QDEV_HI, (up >> 32) as u32);
        wr(base, R_QREADY, 1);
        wr(base, R_STATUS, S_ACK | S_DRIVER | S_FEATURES_OK | S_OK);
        // Layout inside the 4 KiB queue page: desc@0 (8*16=128), avail@128,
        // used@2048 (up to ~132 bytes for 8 entries), cmd@256 (up to ~1900
        // bytes for multi-page backing lists), resp@2208.
        Some(Gpu { base, qva, qnum, last_used: 0, cmd_v: qva + 256, cmd_p: qphys + 256, resp_v: qva + 2208, resp_p: qphys + 2208 })
    }

    fn ctrl(&mut self, cmd_len: u32, resp_len: u32) -> Option<u32> {
        let desc = self.qva as *mut Desc;
        unsafe {
            desc.write(Desc { addr: self.cmd_p, len: cmd_len, flags: DESC_FLAG_NEXT, next: 1 });
            desc.add(1).write(Desc { addr: self.resp_p, len: resp_len, flags: DESC_FLAG_WRITE, next: 0 });
        }
        let avail = (self.qva + 128) as *mut u16;
        let idx = unsafe { avail.add(1).read_volatile() };
        unsafe {
            avail.add(2 + (idx % self.qnum) as usize).write_volatile(0);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            avail.add(1).write_volatile(idx.wrapping_add(1));
        }
        wr(self.base, R_QNOTIFY, 0);
        let used = (self.qva + 2048) as *const u16;
        let mut spins: u64 = 0;
        loop {
            let u = unsafe { used.add(1).read_volatile() };
            if u != self.last_used { self.last_used = u; break; }
            spins += 1;
            if spins > 200_000_000 { return None; }
        }
        let isr = rd(self.base, R_ISTATUS);
        wr(self.base, R_IACK, isr);
        Some(unsafe { core::ptr::read_volatile(self.resp_v as *const u32) })
    }

    fn create_2d(&mut self, res_id: u32, w: u32, h: u32) -> bool {
        out(self.cmd_v, 0, CMD_RESOURCE_CREATE_2D);
        out(self.cmd_v, 4, 0);
        out(self.cmd_v, 8, 40);
        out(self.cmd_v, 12, 0); out(self.cmd_v, 16, 0); out(self.cmd_v, 20, 0);
        out(self.cmd_v, 24, res_id);
        out(self.cmd_v, 28, FORMAT_B8G8R8A8_UNORM);
        out(self.cmd_v, 32, w);
        out(self.cmd_v, 36, h);
        self.ctrl(40, 24) == Some(RESP_OK_NODATA)
    }

    /// Attach a scatter SharedRegion (cap slot) as the backing store of `res_id`.
    /// Uses one mem_entry per region page (QEMU accepts multiple backing entries;
    /// the region is frame-scattered, not physically contiguous).
    fn attach_region(&mut self, res_id: u32, slot: usize, w: u32, h: u32) -> bool {
        let pages = e::region_pages(slot);
        let need = (w as usize * h as usize * 4 + 4095) / 4096;
        if pages < need || need == 0 { return false; }
        // cmd buffer capacity: ~1900 bytes = 32 + 16*entries -> max 110 entries
        // (440 KiB framebuffer; enough for 320x240x4 etc.).
        let cmd_len = (24 + 8 + 16 * need) as u32;
        out(self.cmd_v, 0, CMD_RESOURCE_ATTACH_BACKING);
        out(self.cmd_v, 4, 0);
        out(self.cmd_v, 8, cmd_len);
        out(self.cmd_v, 12, 0); out(self.cmd_v, 16, 0); out(self.cmd_v, 20, 0);
        out(self.cmd_v, 24, res_id);
        out(self.cmd_v, 28, need as u32);
        let mut o = 32usize;
        for p in 0..need {
            let pa = e::region_frame(slot, p);
            if pa == 0 || pa == u64::MAX { return false; }
            out64(self.cmd_v, o, pa);
            out(self.cmd_v, o + 8, 4096);
            out(self.cmd_v, o + 12, 0);
            o += 16;
        }
        self.ctrl(cmd_len, 24) == Some(RESP_OK_NODATA)
    }

    fn set_scanout(&mut self, res_id: u32, w: u32, h: u32) -> bool {
        out(self.cmd_v, 0, CMD_SET_SCANOUT);
        out(self.cmd_v, 4, 0);
        out(self.cmd_v, 8, 48);
        out(self.cmd_v, 12, 0); out(self.cmd_v, 16, 0); out(self.cmd_v, 20, 0);
        out(self.cmd_v, 24, 0);
        out(self.cmd_v, 28, 0);
        out(self.cmd_v, 32, w);
        out(self.cmd_v, 36, h);
        out(self.cmd_v, 40, 0); // scanout 0
        out(self.cmd_v, 44, res_id);
        self.ctrl(48, 24) == Some(RESP_OK_NODATA)
    }

    fn present(&mut self, res_id: u32, w: u32, h: u32) -> bool {
        out(self.cmd_v, 0, CMD_TRANSFER_TO_HOST_2D);
        out(self.cmd_v, 4, 0);
        out(self.cmd_v, 8, 56);
        out(self.cmd_v, 12, 0); out(self.cmd_v, 16, 0); out(self.cmd_v, 20, 0);
        out(self.cmd_v, 24, 0);
        out(self.cmd_v, 28, 0);
        out(self.cmd_v, 32, w);
        out(self.cmd_v, 36, h);
        out64(self.cmd_v, 40, 0);
        out(self.cmd_v, 48, res_id);
        if self.ctrl(56, 24) != Some(RESP_OK_NODATA) { return false; }
        out(self.cmd_v, 0, CMD_RESOURCE_FLUSH);
        out(self.cmd_v, 4, 0);
        out(self.cmd_v, 8, 48);
        out(self.cmd_v, 12, 0); out(self.cmd_v, 16, 0); out(self.cmd_v, 20, 0);
        out(self.cmd_v, 24, 0);
        out(self.cmd_v, 28, 0);
        out(self.cmd_v, 32, w);
        out(self.cmd_v, 36, h);
        out(self.cmd_v, 40, res_id);
        out(self.cmd_v, 44, 0);
        self.ctrl(48, 24) == Some(RESP_OK_NODATA)
    }
}

fn hash_region(va: usize, bytes: usize) -> u64 {
    let d = e::slice_at(va, bytes);
    let mut h: u64 = 1469598103934665603;
    for &b in d { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
    h
}

fn parse_num(b: &[u8]) -> u32 {
    let mut v = 0u32;
    for &c in b { if c.is_ascii_digit() { v = v.saturating_mul(10).saturating_add((c - b'0') as u32); } }
    v
}

#[no_mangle]
pub extern "C" fn main() -> ! {
    // Read startup argv FIRST: any region_map later may occupy STARTUP_VA.
    let mut w = 0u32; let mut h = 0u32; let mut zones = 0usize; let mut zone_letters = [0u8; MAX_ZONES];
    {
        let mut tmp = [0u8; 32];
        let n = e::startup_arg_count();
        for i in 0..n {
            let l = e::startup_argv(i, &mut tmp);
            if i == 0 { continue; } // program name
            let v = &tmp[..l];
            if i == 1 { w = parse_num(v); }
            else if i == 2 { h = parse_num(v); }
            else if zones < MAX_ZONES && l > 0 { zone_letters[zones] = v[0]; zones += 1; }
        }
    }
    if w == 0 || h == 0 || zones == 0 { e::console_write(b"[displaysrv] bad argv\n"); e::exit(2); }
    e::console_write(b"[displaysrv] up zones="); putn(zones as u64); e::console_write(b" "); putn(w as u64); e::console_write(b"x"); putn(h as u64); e::console_write(b"\n");

    let mut gpu = match Gpu::setup() { Some(g) => g, None => { e::console_write(b"[displaysrv] gpu setup fail\n"); e::exit(1); } };

    // GET_DISPLAY_INFO: just report the host scanout capability.
    out(gpu.cmd_v, 0, CMD_GET_DISPLAY_INFO);
    match gpu.ctrl(24, 408) {
        Some(0x1101) => {
            let hw = unsafe { core::ptr::read_volatile((gpu.resp_v + 24 + 8) as *const u32) };
            let hh = unsafe { core::ptr::read_volatile((gpu.resp_v + 24 + 12) as *const u32) };
            e::console_write(b"[displaysrv] host scanout="); putn(hw as u64); e::console_write(b"x"); putn(hh as u64); e::console_write(b"\n");
        }
        _ => { e::console_write(b"[displaysrv] display info fail\n"); e::exit(1); }
    }

    // One resource per zone (resource id = zone index + 1).
    let mut res_ids = [0u32; MAX_ZONES];
    let mut regions = [0usize; MAX_ZONES];
    for z in 0..zones {
        let mut name = [0u8; 16];
        let pre = b"fb-zone-";
        let mut nl = 0usize;
        for &c in pre { name[nl] = c; nl += 1; }
        name[nl] = zone_letters[z]; nl += 1;
        let slot = match e::cap_slot_named(e::CAP_REGION, &name[..nl]) {
            Some(s) => s,
            None => { e::console_write(b"[displaysrv] missing "); e::console_write(&name[..nl]); e::console_write(b"\n"); e::exit(1); }
        };
        regions[z] = slot;
        let id = (z + 1) as u32;
        let ok_c = gpu.create_2d(id, w, h);
        let ok_a = if ok_c { gpu.attach_region(id, slot, w, h) } else { false };
        e::console_write(b"[displaysrv] res="); putn(id as u64);
        e::console_write(b" zone="); e::console_put(zone_letters[z]);
        e::console_write(b" create="); putn(if ok_c {1} else {0});
        e::console_write(b" attach="); putn(if ok_a {1} else {0});
        if ok_c {
            let va = e::region_map(slot);
            if let Some(v) = va { e::console_write(b" hash="); let mut x = hash_region(v, (w * h * 4) as usize); for _ in 0..16 { let d = (x >> 60) as u8; e::console_put(if d < 10 { b'0' + d } else { b'a' + d - 10 }); x <<= 4; } }
        }
        e::console_write(b"\n");
        if !ok_c || !ok_a { e::exit(1); }
        res_ids[z] = id;
    }

    // Bind the first zone to scanout 0 and present it.
    let mut cur: usize = 0;
    let ok_s = gpu.set_scanout(res_ids[cur], w, h);
    let ok_p = if ok_s { gpu.present(res_ids[cur], w, h) } else { false };
    e::console_write(b"[displaysrv] show zone="); e::console_put(zone_letters[cur]);
    e::console_write(b" res="); putn(res_ids[cur] as u64);
    e::console_write(b" scanout="); putn(if ok_s {1} else {0});
    e::console_write(b" present="); putn(if ok_p {1} else {0});
    e::console_write(b"\n");
    if !ok_s || !ok_p { e::exit(1); }
    e::console_write(b"DISPLAY_GPU_READY\n");

    let req_ep = e::endpoint_named(b"display-req-recv").unwrap_or(u64::MAX);
    let rep_ep = e::endpoint_named(b"display-rep-send").unwrap_or(u64::MAX);
    if req_ep == u64::MAX || rep_ep == u64::MAX { e::console_write(b"[displaysrv] no endpoints\n"); e::exit(1); }
    loop {
        let cmd = e::recv(req_ep);
        if cmd == u64::MAX { break; }
        if cmd == 0xFFFF {
            e::send(rep_ep, res_ids[cur] as u64);
            continue;
        }
        let z = cmd as usize;
        if z >= zones {
            e::console_write(b"[displaysrv] bad zone="); putn(cmd); e::console_write(b"\n");
            e::send(rep_ep, 0);
            continue;
        }
        if z != cur {
            // Zero-copy switch: just re-bind the scanout to the other resource.
            let s = gpu.set_scanout(res_ids[z], w, h);
            let p = if s { gpu.present(res_ids[z], w, h) } else { false };
            e::console_write(b"[displaysrv] switch zone="); e::console_put(zone_letters[z]);
            e::console_write(b" res="); putn(res_ids[z] as u64);
            e::console_write(b" scanout="); putn(if s {1} else {0});
            e::console_write(b" present="); putn(if p {1} else {0});
            e::console_write(b"\n");
            if !s || !p { e::send(rep_ep, 0); continue; }
            cur = z;
        }
        e::send(rep_ep, res_ids[cur] as u64);
    }
    e::exit(0)
}
e::easy_entry!(main);
