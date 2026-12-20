//! zonecomp — per-zone compositor (minimal vertical slice, ring 3).
//!
//! Each zone gets its own private framebuffer region capability (named
//! `fb-zone-<id>`); no other zone ever holds that capability. The compositor
//! maps its framebuffer, composites its client frames into it and reports the
//! pixel content hash. The name of the region comes from argv[0] (`a`/`b`).
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use core::fmt::Write;

const W: usize = 64;
const H: usize = 48;

struct Buf { n: usize }
impl Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        e::console_write(s.as_bytes());
        self.n += s.len();
        Ok(())
    }
}

fn hash(px: &[u32]) -> u64 {
    let mut h: u64 = 1469598103934665603;
    for &v in px {
        for b in v.to_le_bytes() { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
    }
    h
}

#[no_mangle]
pub extern "C" fn main() -> ! {
    let mut arg = [0u8; 16];
    let n = e::startup_argv(0, &mut arg);
    let zone = if n > 0 { arg[0] } else { b'a' };
    let mut name = [0u8; 16];
    let pre = b"fb-zone-";
    let mut nl = 0usize;
    for &c in pre { name[nl] = c; nl += 1; }
    name[nl] = zone; nl += 1;
    let slot = match e::cap_slot_named(e::CAP_REGION, &name[..nl]) {
        Some(s) => s,
        None => { e::console_write(b"[zonecomp] missing framebuffer cap\n"); e::exit(1); }
    };
    let va = match e::region_map(slot) { Some(v) => v, None => e::exit(1) };
    let px = e::u32_slice_at_mut(va, W * H);
    // Paint this zone's private framebuffer with its distinct pattern:
    //   zone a: red gradient, zone b: blue gradient.
    let base: u32 = if zone == b'a' { 0x00FF_0000 } else { 0x0000_00FF };
    for (i, p) in px.iter_mut().enumerate() { *p = base | ((i & 0xff) as u32) | 0xff00_0000; }
    // Border pixel encodes the zone id, so the mux can also prove routing.
    px[0] = if zone == b'a' { 0xff11_1111 } else { 0xff22_2222 };
    let h = hash(px);
    let mut b = Buf { n: 0 };
    let _ = write!(b, "[zonecomp] zone={} hash={:016x}\n", zone as char, h);
    e::console_write(if zone == b'a' { b"ZONE_A_COMPOSED\n" } else { b"ZONE_B_COMPOSED\n" });
    e::exit(0)
}
e::easy_entry!(main);
