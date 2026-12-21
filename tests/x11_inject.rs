//! x11_inject — ring-3 event injector for a zone's virtual evdev devices.
//!
//! Maps the zone's `input-page` SharedPage (filled by the launcher with magic
//! and ring capacity) and appends Linux `input_event` records for the virtual
//! keyboard (dev 0) and mouse (dev 1) rings. The zone's linuxserver turns
//! these records into reads on /dev/input/event0 and /dev/input/event1, which
//! the guest's real Xorg evdev driver consumes.
//!
//! Page layout (shared with linuxserver):
//!   0   u32 magic 0x494E5054 ("INPT")
//!   4   u32 ring capacity (records)
//!   8   u32 kbd head,   12 u32 kbd tail
//!   16  u32 mouse head, 20 u32 mouse tail
//!   24  u32 stop flag (launcher sets 1 when the test is done)
//!   128..  kbd records [cap * 24], then mouse records [cap * 24]
//! record = input_event { u64 sec, u64 usec, u16 type, u16 code, i32 value }
//!
//! Injection pattern (repeated until stop or ~150 s):
//!   keyboard: KEY_A (30) press + release
//!   mouse:    REL_X +24, REL_Y +12, BTN_LEFT press + release
//! Each record is followed by an EV_SYN so Xorg processes it.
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
const KEY_A: u16 = 30;
const KEY_B: u16 = 48;
const BTN_LEFT: u16 = 0x110;

struct Ring { va: usize, cap: usize, base: usize, head_off: usize, tail_off: usize }

impl Ring {
    fn push(&mut self, ty: u16, code: u16, value: i32) -> bool {
        unsafe {
            let head = core::ptr::read_volatile((self.va + self.head_off) as *const u32);
            let tail = core::ptr::read_volatile((self.va + self.tail_off) as *const u32);
            if head.wrapping_sub(tail) as usize >= self.cap { return false; }
            let off = self.base + (head as usize % self.cap) * REC;
            let p = (self.va + off) as *mut u8;
            // timestamp: seconds since the epoch in the guest clock (not critical)
            core::ptr::write_volatile((self.va + off) as *mut u64, 1704067200u64);
            core::ptr::write_volatile((self.va + off + 8) as *mut u64, 0u64);
            core::ptr::write_volatile((self.va + off + 16) as *mut u16, ty);
            core::ptr::write_volatile((self.va + off + 18) as *mut u16, code);
            core::ptr::write_volatile((self.va + off + 20) as *mut i32, value);
            let _ = p;
            core::ptr::write_volatile((self.va + self.head_off) as *mut u32, head.wrapping_add(1));
            true
        }
    }
    fn sync_event(&mut self) { let _ = self.push(EV_SYN, 0, 0); }
}

fn main() -> ! {
    let slot = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"input-page") {
        Some(s) => s, None => e::exit(1),
    };
    let va = match e::map_shared(slot) { Some(v) => v, None => e::exit(1) };
    let rd = |o: usize| unsafe { core::ptr::read_volatile((va + o) as *const u32) };
    if rd(0) != MAGIC { e::console_write(b"[inj] bad magic\n"); e::exit(1); }
    let cap = rd(4) as usize;
    if cap == 0 || HDR + cap * REC * 2 > 4096 { e::console_write(b"[inj] bad cap\n"); e::exit(1); }
    let mut kbd = Ring { va, cap, base: HDR, head_off: 8, tail_off: 12 };
    let mut mouse = Ring { va, cap, base: HDR + cap * REC, head_off: 16, tail_off: 20 };
    // Optional argv[1] selects the key this zone's injector emits: "b" => KEY_B
    // (48), anything else => KEY_A (30). Lets a test verify that each zone's
    // X server only sees its own input page.
    let mut key: u16 = KEY_A;
    let mut tmp = [0u8; 8];
    if e::startup_arg_count() > 1 {
        let n = e::startup_argv(1, &mut tmp);
        if n > 0 && tmp[0] == b'b' { key = KEY_B; }
    }
    e::console_write(b"[inj] injector up key=");
    e::console_put(b'a' + (key == KEY_B) as u8);
    e::console_write(b"\n");
    // Wait a bit so Xorg's fbdev/evdev init has opened the devices.
    e::sleep(300);
    let mut rounds: u32 = 0;
    loop {
        if rd(24) != 0 { break; }
        // keyboard: selected key down + up
        let _ = kbd.push(EV_KEY, key, 1); kbd.sync_event();
        let _ = kbd.push(EV_KEY, key, 0); kbd.sync_event();
        // mouse: move right/down into the window, then left click
        let _ = mouse.push(EV_REL, REL_X, 24); mouse.sync_event();
        let _ = mouse.push(EV_REL, REL_Y, 12); mouse.sync_event();
        let _ = mouse.push(EV_KEY, BTN_LEFT, 1); mouse.sync_event();
        let _ = mouse.push(EV_KEY, BTN_LEFT, 0); mouse.sync_event();
        rounds += 1;
        if rounds > 2000 { break; } // ~1000 s safety bound (sleep(50) = 500 ms)
        e::sleep(50);
    }
    e::console_write(b"[inj] done rounds=");
    let mut b = [0u8; 12]; let mut n = 0usize; let mut v = rounds;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    for i in 0..n { e::console_put(b[n - 1 - i]); }
    e::console_write(b"\n");
    e::exit(0)
}
e::easy_entry!(main);
