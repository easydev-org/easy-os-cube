//! gpud — generic virtio-gpu backend service (ring 3, no kernel changes).
//!
//! The ONLY task that touches the virtio-gpu device (Device cap `gpu-device`,
//! control virtqueue page `gpu-queue`). It knows nothing about zones: it owns
//! numeric resources (2D resources with a SharedRegion backing) and the single
//! host scanout. Any display front-end (e.g. `displaysrv`) drives it over the
//! `gpud-req-recv` / `gpud-rep-send` endpoint pair.
//!
//! Protocol (request word via send/send_cap; reply word via gpud-rep-send):
//!   word = OP_CREATE | (res_id << 8) | (w << 16) | (h << 32), plus a
//!          SharedRegion cap (the backing pixels)          -> reply 1/0
//!   word = OP_SCANOUT | (res_id << 8)                      -> bind+present, 1/0
//!   word = OP_QUERY                                        -> visible res id
//!   word = OP_INFO                                         -> w | h<<16
//!   word = OP_UNREF  | (res_id << 8)                       -> 1/0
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
const CMD_RESOURCE_UNREF: u32 = 0x0102;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const FORMAT_B8G8R8A8_UNORM: u32 = 1;
const DESC_FLAG_NEXT: u16 = 1;
const DESC_FLAG_WRITE: u16 = 2;

const OP_CREATE: u64 = 1;
const OP_SCANOUT: u64 = 2;
const OP_QUERY: u64 = 3;
const OP_INFO: u64 = 4;
const OP_UNREF: u64 = 5;
const OP_CREATE_PAGES: u64 = 6; // res_id | w<<8 | h<<20 | zone_letter<<40 (pages named fb-zone-<c>[.N])

const MAX_RES: usize = 32;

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
    /// Size in bytes of the queue page/region (4 KiB for the legacy SharedPage
    /// queue, larger when the launcher grants a SharedRegion so a 1024x768
    /// framebuffer's 768-entry backing list fits in one command).
    qlen: usize,
}

impl Gpu {
    fn setup() -> Option<Gpu> {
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
        if dev == usize::MAX { e::console_write(b"[gpud] no virtio-gpu device\n"); return None; }
        let base = e::device_map(dev)?;
        // Prefer the named queue granted by init (SharedRegion or SharedPage);
        // fall back to the first SharedPage.
        let (qslot, qregion) = if let Some(s) = e::cap_slot_named(e::CAP_REGION, b"gpu-queue") {
            (s, true)
        } else if let Some(s) = e::cap_slot_named(e::CAP_SHAREDPAGE, b"gpu-queue") {
            (s, false)
        } else {
            (e::find_shared_page()?, false)
        };
        // Queue physical addresses: the legacy SharedPage is one contiguous
        // frame; a SharedRegion may be scattered (each frame allocated
        // separately), so resolve the physical frame of each used page.
        let (qva, qlen, qpage0, qcmd_p, qresp_p) = if qregion {
            let pages = e::region_pages(qslot);
            let va = e::region_map(qslot)?;
            let len = pages * 4096;
            let (cmd_off, resp_off) = if len >= 4096 + 32768 + 256 { (4096usize, 4096usize + 32768usize) } else { (256usize, 2208usize) };
            let base0 = e::region_frame(qslot, 0);
            if base0 == 0 || base0 == u64::MAX { return None; }
            let cf = e::region_frame(qslot, cmd_off / 4096);
            let rf = e::region_frame(qslot, resp_off / 4096);
            if cf == 0 || cf == u64::MAX || rf == 0 || rf == u64::MAX { return None; }
            (va, len, base0, cf + (cmd_off % 4096) as u64, rf + (resp_off % 4096) as u64)
        } else {
            let phys = e::shared_phys(qslot);
            let va = e::map_shared(qslot)?;
            (va, 4096, phys, phys + 256, phys + 2208)
        };
        let qphys = qpage0;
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
        // Layout: desc@0, avail@128, used@2048. cmd_v/resp_v are CPU VAs in
        // the (contiguous) region mapping; cmd_p/resp_p are the corresponding
        // device-visible physical addresses resolved above.
        let cmd_v = qva + (if qlen >= 4096 + 32768 + 256 { 4096usize } else { 256usize });
        let resp_v = qva + (if qlen >= 4096 + 32768 + 256 { 4096usize + 32768usize } else { 2208usize });
        Some(Gpu { base, qva, qnum, last_used: 0, cmd_v, cmd_p: qcmd_p, resp_v, resp_p: qresp_p, qlen })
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

    /// Attach a list of SharedPage caps named `fb-zone-<letter>` (page 0),
    /// `fb-zone-<letter>.1`, ... as the backing of `res_id` (zero-copy: the
    /// pages the compositor and the guest's /dev/fb0 write are the GPU backing).
    fn attach_named_pages(&mut self, res_id: u32, letter: u8, w: u32, h: u32) -> bool {
        let need = (w as usize * h as usize * 4 + 4095) / 4096;
        let max_pages = if self.qlen >= 65536 { 2047 } else { 110 };
        if need == 0 || need > max_pages { return false; }
        let cmd_len = (32 + 16 * need) as u32;
        out(self.cmd_v, 0, CMD_RESOURCE_ATTACH_BACKING);
        out(self.cmd_v, 4, 0);
        out(self.cmd_v, 8, cmd_len);
        out(self.cmd_v, 12, 0); out(self.cmd_v, 16, 0); out(self.cmd_v, 20, 0);
        out(self.cmd_v, 24, res_id);
        out(self.cmd_v, 28, need as u32);
        let mut o = 32usize;
        for p in 0..need {
            let mut nm = [0u8; 24];
            nm[..8].copy_from_slice(b"fb-zone-");
            let mut nl = 9usize;
            nm[8] = letter;
            if p > 0 {
                nm[nl] = b'.'; nl += 1;
                let mut v = p as u32; let mut d = [0u8; 8]; let mut dn = 0usize;
                while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; }
                for k in (0..dn).rev() { nm[nl] = d[k]; nl += 1; }
            }
            let Some(slot) = e::cap_slot_named(e::CAP_SHAREDPAGE, &nm[..nl]) else { return false };
            let pa = e::shared_phys(slot);
            if pa == 0 || pa == u64::MAX { return false; }
            out64(self.cmd_v, o, pa);
            out(self.cmd_v, o + 8, 4096);
            out(self.cmd_v, o + 12, 0);
            o += 16;
        }
        self.ctrl(cmd_len, 24) == Some(RESP_OK_NODATA)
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

    /// Attach a SharedRegion cap (scatter or contiguous) as the backing of
    /// `res_id`: one mem_entry per page (QEMU accepts multi-entry backings).
    fn attach_region(&mut self, res_id: u32, slot: usize, w: u32, h: u32) -> bool {
        let pages = e::region_pages(slot);
        let need = (w as usize * h as usize * 4 + 4095) / 4096;
        if pages < need || need == 0 { return false; }
        let max_pages = if self.qlen >= 65536 { 2047 } else { 110 };
        if need > max_pages { return false; }
        let cmd_len = (32 + 16 * need) as u32;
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
        out(self.cmd_v, 40, 0);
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

    fn unref(&mut self, res_id: u32) -> bool {
        out(self.cmd_v, 0, CMD_RESOURCE_UNREF);
        out(self.cmd_v, 4, 0);
        out(self.cmd_v, 8, 28);
        out(self.cmd_v, 12, 0); out(self.cmd_v, 16, 0); out(self.cmd_v, 20, 0);
        out(self.cmd_v, 24, res_id);
        self.ctrl(28, 24) == Some(RESP_OK_NODATA)
    }
}

struct Res { id: u32, w: u32, h: u32, live: bool }

#[no_mangle]
pub extern "C" fn main() -> ! {
    let mut gpu = match Gpu::setup() { Some(g) => g, None => { e::console_write(b"[gpud] gpu setup fail\n"); e::exit(1); } };
    // Host scanout info (for information / clients).
    out(gpu.cmd_v, 0, CMD_GET_DISPLAY_INFO);
    let mut hw = 0u32; let mut hh = 0u32;
    if gpu.ctrl(24, 408) == Some(RESP_OK_DISPLAY_INFO) {
        hw = unsafe { core::ptr::read_volatile((gpu.resp_v + 24 + 8) as *const u32) };
        hh = unsafe { core::ptr::read_volatile((gpu.resp_v + 24 + 12) as *const u32) };
    }
    e::console_write(b"[gpud] up host="); putn(hw as u64); e::console_write(b"x"); putn(hh as u64); e::console_write(b"\n");

    let req_ep = e::endpoint_named(b"gpud-req-recv").unwrap_or(u64::MAX);
    let rep_ep = e::endpoint_named(b"gpud-rep-send").unwrap_or(u64::MAX);
    if req_ep == u64::MAX || rep_ep == u64::MAX { e::console_write(b"[gpud] no endpoints\n"); e::exit(1); }
    e::console_write(b"GPUD_READY\n");

    let mut res: [Res; MAX_RES] = core::array::from_fn(|i| Res { id: (i + 1) as u32, w: 0, h: 0, live: false });
    let mut cur_res: u32 = 0;
    let mut cur_w: u32 = 0; let mut cur_h: u32 = 0;
    loop {
        let word = e::recv(req_ep);
        if word == u64::MAX { break; }
        let op = word & 0xff;
        let res_id = ((word >> 8) & 0xff) as u32;
        let w = ((word >> 16) & 0xffff) as u32;
        let h = ((word >> 32) & 0xffff) as u32;
        match op {
            OP_CREATE => {
                if res_id == 0 || res_id as usize > MAX_RES || w == 0 || h == 0 { e::send(rep_ep, 0); continue; }
                let slot = e::last_cap_slot();
                if slot < 0 { e::console_write(b"[gpud] create without region cap\n"); e::send(rep_ep, 0); continue; }
                let slot = slot as usize;
                let ok_c = gpu.create_2d(res_id, w, h);
                let ok_a = if ok_c { gpu.attach_region(res_id, slot, w, h) } else { false };
                e::console_write(b"[gpud] res="); putn(res_id as u64);
                e::console_write(b" "); putn(w as u64); e::console_write(b"x"); putn(h as u64);
                e::console_write(b" create="); putn(if ok_c {1} else {0});
                e::console_write(b" attach="); putn(if ok_a {1} else {0});
                e::console_write(b"\n");
                if ok_c && ok_a { res[res_id as usize - 1] = Res { id: res_id, w, h, live: true }; e::send(rep_ep, 1); }
                else { if ok_c { let _ = gpu.unref(res_id); } e::send(rep_ep, 0); }
            }
            OP_SCANOUT => {
                if res_id == 0 || res_id as usize > MAX_RES || !res[res_id as usize - 1].live { e::send(rep_ep, 0); continue; }
                let r = &res[res_id as usize - 1];
                let s = gpu.set_scanout(r.id, r.w, r.h);
                let p = if s { gpu.present(r.id, r.w, r.h) } else { false };
                e::console_write(b"[gpud] scanout res="); putn(r.id as u64);
                e::console_write(b" set="); putn(if s {1} else {0});
                e::console_write(b" present="); putn(if p {1} else {0});
                e::console_write(b"\n");
                if s && p { cur_res = r.id; cur_w = r.w; cur_h = r.h; e::send(rep_ep, 1); } else { e::send(rep_ep, 0); }
            }
            OP_QUERY => { e::send(rep_ep, cur_res as u64); }
            OP_INFO => { e::send(rep_ep, (cur_w as u64) | ((cur_h as u64) << 16) | ((hw as u64) << 32) | ((hh as u64) << 48)); }
            OP_CREATE_PAGES => {
                let res_id = ((word >> 8) & 0xff) as u32;
                let w = ((word >> 16) & 0xfff) as u32;
                let h = ((word >> 28) & 0xfff) as u32;
                let letter = ((word >> 40) & 0xff) as u8;
                if res_id == 0 || res_id as usize > MAX_RES || w == 0 || h == 0 { e::send(rep_ep, 0); continue; }
                let ok_c = gpu.create_2d(res_id, w, h);
                let ok_a = if ok_c { gpu.attach_named_pages(res_id, letter, w, h) } else { false };
                e::console_write(b"[gpud] res="); putn(res_id as u64);
                e::console_write(b" "); putn(w as u64); e::console_write(b"x"); putn(h as u64);
                e::console_write(b" pages create="); putn(if ok_c {1} else {0});
                e::console_write(b" attach="); putn(if ok_a {1} else {0});
                e::console_write(b"\n");
                if ok_c && ok_a { res[res_id as usize - 1] = Res { id: res_id, w, h, live: true }; e::send(rep_ep, 1); }
                else { if ok_c { let _ = gpu.unref(res_id); } e::send(rep_ep, 0); }
            }
            OP_UNREF => {
                if res_id == 0 || res_id as usize > MAX_RES { e::send(rep_ep, 0); continue; }
                let ok = if res[res_id as usize - 1].live { gpu.unref(res_id) } else { false };
                if ok { res[res_id as usize - 1].live = false; if cur_res == res_id { cur_res = 0; } e::send(rep_ep, 1); } else { e::send(rep_ep, 0); }
            }
            _ => { e::send(rep_ep, 0); }
        }
    }
    e::exit(0)
}
e::easy_entry!(main);
