//! x11_panel_inject — scripted evdev injector for the tint2 panel E2E test.
//!
//! Waits until the two client windows (red + blue) are visible in the zone
//! framebuffer, then clicks the tint2 taskbar items to switch the active
//! window (the real panel issues _NET_ACTIVE_WINDOW, Openbox focuses the
//! window). Input goes through input-page -> /dev/input/event0/1 -> Xorg's
//! real evdev driver (no XTEST).
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;

const MAGIC: u32 = 0x494E_5054;
const HDR: usize = 128;
const REC: usize = 24;
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const BTN_LEFT: u16 = 0x110;

struct Ring { va: usize, cap: usize, base: usize, head_off: usize, tail_off: usize }

impl Ring {
    fn push(&mut self, ty: u16, code: u16, value: i32) {
        unsafe {
            let head = core::ptr::read_volatile((self.va + self.head_off) as *const u32);
            let tail = core::ptr::read_volatile((self.va + self.tail_off) as *const u32);
            if head.wrapping_sub(tail) as usize >= self.cap { return; }
            let off = self.base + (head as usize % self.cap) * REC;
            core::ptr::write_volatile((self.va + off) as *mut u64, 1704067200u64);
            core::ptr::write_volatile((self.va + off + 8) as *mut u64, 0u64);
            core::ptr::write_volatile((self.va + off + 16) as *mut u16, ty);
            core::ptr::write_volatile((self.va + off + 18) as *mut u16, code);
            core::ptr::write_volatile((self.va + off + 20) as *mut i32, value);
            core::ptr::write_volatile((self.va + self.head_off) as *mut u32, head.wrapping_add(1));
        }
    }
    fn sync(&mut self) { self.push(EV_SYN, 0, 0); }
    fn rel(&mut self, dx: i32, dy: i32) {
        let mut rx = dx; let mut ry = dy;
        while rx != 0 || ry != 0 {
            let sx = if rx > 64 { 64 } else if rx < -64 { -64 } else { rx };
            let sy = if ry > 64 { 64 } else if ry < -64 { -64 } else { ry };
            if sx != 0 { self.push(EV_REL, REL_X, sx); self.sync(); }
            if sy != 0 { self.push(EV_REL, REL_Y, sy); self.sync(); }
            rx -= sx; ry -= sy;
        }
    }
    fn btn(&mut self, down: bool) { self.push(EV_KEY, BTN_LEFT, if down { 1 } else { 0 }); self.sync(); }
}

fn click_at(m: &mut Ring, x: i32, y: i32) {
    m.rel(-2000, -2000);
    m.rel(x, y);
    e::sleep(8);
    m.btn(true);
    e::sleep(4);
    m.btn(false);
}

fn main() -> ! {
    let slot = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"input-page") {
        Some(s) => s, None => e::exit(1),
    };
    let va = match e::map_shared(slot) { Some(v) => v, None => e::exit(1) };
    let rd = |o: usize| unsafe { core::ptr::read_volatile((va + o) as *const u32) };
    if rd(0) != MAGIC { e::console_write(b"[pinj] bad magic\n"); e::exit(1); }
    let cap = rd(4) as usize;
    if cap == 0 || HDR + cap * REC * 2 > 4096 { e::console_write(b"[pinj] bad cap\n"); e::exit(1); }
    let mut mouse = Ring { va, cap, base: HDR + cap * REC, head_off: 16, tail_off: 20 };

    let mut wva = [usize::MAX; 64];
    let mut nw = 0usize;
    for p in 0..64usize {
        let mut nm = [0u8; 24];
        let pre = b"watch-buf";
        let mut nl = 0usize;
        for &c in pre { nm[nl] = c; nl += 1; }
        if p > 0 {
            nm[nl] = b'.'; nl += 1;
            let mut v = p; let mut d = [0u8; 8]; let mut dn = 0usize;
            while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; }
            for k in (0..dn).rev() { nm[nl] = d[k]; nl += 1; }
        }
        match e::cap_slot_named(e::CAP_SHAREDPAGE, &nm[..nl]).and_then(|s| e::map_shared(s)) {
            Some(v) => { wva[nw] = v; nw += 1; }
            None => break,
        }
    }

    let mut seen_red = false; let mut seen_blue = false;
    for _ in 0..3000 {
        if !seen_red || !seen_blue {
            seen_red = false; seen_blue = false;
            for p in 0..nw {
                if wva[p] == usize::MAX { continue; }
                let d = e::slice_at(wva[p], 4096);
                let mut i = 0usize;
                while i + 4 <= 4096 {
                    let px = u32::from_le_bytes([d[i], d[i+1], d[i+2], d[i+3]]) & 0xffffff;
                    if px == 0xff0000 { seen_red = true; }
                    if px == 0x0000ff { seen_blue = true; }
                    i += 4;
                }
            }
        }
        if seen_red && seen_blue { break; }
        e::sleep(10);
    }
    e::console_write(b"[pinj] windows visible red=");
    e::console_put(b'0' + seen_red as u8);
    e::console_write(b" blue=");
    e::console_put(b'0' + seen_blue as u8);
    e::console_write(b"\n");
    if !(seen_red && seen_blue) { e::exit(1); }
    // Let the panel finish populating its taskbar items.
    e::sleep(40);

    // Click the two tint2 taskbar items (left half / right half of the panel
    // on the 128x96 screen), alternating: each click should switch the active
    // window (tint2 -> _NET_ACTIVE_WINDOW -> Openbox focus).
    click_at(&mut mouse, 90, 7);
    e::sleep(30);
    click_at(&mut mouse, 115, 7);
    e::sleep(30);
    click_at(&mut mouse, 90, 7);
    e::sleep(30);
    e::console_write(b"[pinj] done\n");
    e::exit(0)
}
e::easy_entry!(main);
