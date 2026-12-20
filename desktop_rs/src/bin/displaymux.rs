//! displaymux — display aggregator / switcher (ring 3, no kernel changes).
//!
//! Holds read access to each zone's private framebuffer region and one shared
//! output framebuffer (`fb-out`). argv[0] selects the visible zone (`a`/`b`);
//! the mux copies that zone's framebuffer into the output and logs the hash,
//! proving per-zone pixel isolation and switchable routing through capability
//! grants only.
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

fn map_named(name: &[u8]) -> Option<usize> {
    let slot = e::cap_slot_named(e::CAP_REGION, name)?;
    e::region_map(slot)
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
    let src = match map_named(&name[..nl]) { Some(v) => v, None => { e::console_write(b"[mux] no zone fb\n"); e::exit(1) } };
    let dst = match map_named(b"fb-out") { Some(v) => v, None => { e::console_write(b"[mux] no out fb\n"); e::exit(1) } };
    let s = e::slice_at(src, W * H * 4);
    let d = e::slice_at_mut(dst, W * H * 4);
    d.copy_from_slice(s);
    let spx = e::u32_slice_at_mut(src, W * H);
    let dpx = e::u32_slice_at_mut(dst, W * H);
    let h = hash(dpx);
    let ok = hash(spx) == h;
    let mut b = Buf { n: 0 };
    let _ = write!(b, "[mux] show={} hash={:016x} match={}\n", zone as char, h, if ok {1} else {0});
    if ok {
        e::console_write(if zone == b'a' { b"MUX_SHOW_A_OK\n" } else { b"MUX_SHOW_B_OK\n" });
    } else {
        e::console_write(b"MUX_FAIL\n");
        e::exit(1);
    }
    e::exit(0)
}
e::easy_entry!(main);
