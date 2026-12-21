//! x11_multi_inject — scripted ring-3 evdev event injector for the multi-window
//! E2E test.
//!
//! Waits until the client's two windows are visible in the zone framebuffer
//! (granted as watch-buf[.N], red + blue pixels), then plays a scripted list
//! of steps from the startup argv:
//!   sleep:<ticks>          wait <ticks> (100 Hz)
//!   move:<x>,<y>           absolute pointer move (clamp to 0,0 then +x,+y)
//!   click                  left button down + up
//!   drag:<x1>,<y1>:<x2>,<y2>  move to start, press, move to end, release
//!   key:<combo>            e.g. alt+tab, alt+F10, alt+F4 (press all, release)
//!
//! Input events go through the zone's `input-page` SharedPage exactly like
//! x11_inject.rs: the zone's linuxserver turns them into /dev/input/event0/1
//! reads consumed by Xorg's real evdev driver (no XTEST).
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

// Linux evdev key codes (Xorg adds 8 for X keycodes).
const KEY_LEFTALT: u16 = 56;
const KEY_TAB: u16 = 15;
const KEY_F4: u16 = 62;
const KEY_F10: u16 = 68;
const KEY_LEFTCTRL: u16 = 29;
const KEY_LEFTSHIFT: u16 = 42;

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
        // Split large deltas into small records so Xorg's evdev driver never
        // clamps a single event; each record gets its own EV_SYN.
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
    fn key(&mut self, code: u16, down: bool) { self.push(EV_KEY, code, if down { 1 } else { 0 }); self.sync(); }
}

fn parse_num(s: &[u8]) -> i32 {
    let mut i = 0usize; let mut neg = false; let mut v = 0i32;
    if i < s.len() && s[i] == b'-' { neg = true; i += 1; }
    while i < s.len() && s[i].is_ascii_digit() { v = v * 10 + (s[i] - b'0') as i32; i += 1; }
    if neg { -v } else { v }
}

/// Parse "x,y" into (x,y).
fn parse_xy(s: &[u8]) -> Option<(i32, i32)> {
    let mut comma = None;
    for (i, &c) in s.iter().enumerate() { if c == b',' { comma = Some(i); break; } }
    let c = comma?;
    Some((parse_num(&s[..c]), parse_num(&s[c + 1..])))
}

fn key_code(name: &[u8]) -> Option<u16> {
    if name == b"alt" { Some(KEY_LEFTALT) }
    else if name == b"ctrl" { Some(KEY_LEFTCTRL) }
    else if name == b"shift" { Some(KEY_LEFTSHIFT) }
    else if name == b"tab" { Some(KEY_TAB) }
    else if name == b"F4" { Some(KEY_F4) }
    else if name == b"F10" { Some(KEY_F10) }
    else { None }
}

fn split_combo(s: &[u8], out: &mut [u16; 4]) -> usize {
    let mut n = 0usize;
    let mut start = 0usize;
    for i in 0..=s.len() {
        if i == s.len() || s[i] == b'+' {
            if let Some(k) = key_code(&s[start..i]) { if n < 4 { out[n] = k; n += 1; } }
            start = i + 1;
        }
    }
    n
}

fn main() -> ! {
    let slot = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"input-page") {
        Some(s) => s, None => e::exit(1),
    };
    let va = match e::map_shared(slot) { Some(v) => v, None => e::exit(1) };
    let rd = |o: usize| unsafe { core::ptr::read_volatile((va + o) as *const u32) };
    if rd(0) != MAGIC { e::console_write(b"[minj] bad magic\n"); e::exit(1); }
    let cap = rd(4) as usize;
    if cap == 0 || HDR + cap * REC * 2 > 4096 { e::console_write(b"[minj] bad cap\n"); e::exit(1); }
    let mut kbd = Ring { va, cap, base: HDR, head_off: 8, tail_off: 12 };
    let mut mouse = Ring { va, cap, base: HDR + cap * REC, head_off: 16, tail_off: 20 };

    // Map the zone framebuffer watch pages (granted as watch-buf[.N]).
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

    // Wait until the client's two windows (red + blue) are painted.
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
    e::console_write(b"[minj] windows visible red=");
    e::console_put(b'0' + seen_red as u8);
    e::console_write(b" blue=");
    e::console_put(b'0' + seen_blue as u8);
    e::console_write(b"\n");
    if !(seen_red && seen_blue) { e::console_write(b"[minj] timeout waiting for windows\n"); e::exit(1); }
    e::sleep(40); // let the WM finish focus/geometry settle

    // Execute the script from startup argv[1..].
    let mut tmp = [0u8; 96];
    let argc = e::startup_arg_count();
    let mut steps = 0usize;
    for ai in 1..argc {
        let n = e::startup_argv(ai, &mut tmp);
        if n == 0 { continue; }
        let s = &tmp[..n];
        steps += 1;
        if let Some(rest) = s.strip_prefix(b"sleep:") {
            let t = parse_num(rest).max(0) as u64;
            e::sleep(t);
        } else if let Some(rest) = s.strip_prefix(b"move:") {
            if let Some((x, y)) = parse_xy(rest) {
                mouse.rel(-2000, -2000);
                mouse.rel(x, y);
            }
        } else if s == b"click" {
            mouse.btn(true); e::sleep(3); mouse.btn(false);
        } else if let Some(rest) = s.strip_prefix(b"drag:") {
            // "x1,y1:x2,y2"
            let mut colon = None;
            for (i, &c) in rest.iter().enumerate() { if c == b':' { colon = Some(i); break; } }
            if let Some(c) = colon {
                if let (Some((x1, y1)), Some((x2, y2))) = (parse_xy(&rest[..c]), parse_xy(&rest[c + 1..])) {
                    mouse.rel(-2000, -2000);
                    mouse.rel(x1, y1);
                    e::sleep(15);
                    mouse.btn(true);
                    e::sleep(10);
                    mouse.rel(x2 - x1, y2 - y1);
                    e::sleep(15);
                    mouse.btn(false);
                }
            }
        } else if let Some(rest) = s.strip_prefix(b"key:") {
            let mut codes = [0u16; 4];
            let k = split_combo(rest, &mut codes);
            for i in 0..k { kbd.key(codes[i], true); e::sleep(2); }
            e::sleep(6);
            for i in (0..k).rev() { kbd.key(codes[i], false); e::sleep(2); }
        }
        e::sleep(25); // 250 ms settle between steps
    }
    e::console_write(b"[minj] done steps=");
    let mut b = [0u8; 12]; let mut n = 0usize; let mut v = steps;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    for i in 0..n { e::console_put(b[n - 1 - i]); }
    e::console_write(b"\n");
    e::exit(0)
}
e::easy_entry!(main);
