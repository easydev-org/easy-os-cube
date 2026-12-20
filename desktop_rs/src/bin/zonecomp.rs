//! zonecomp — per-zone compositor (minimal vertical slice, ring 3).
//!
//! Each zone gets its own private framebuffer, either
//!   * a SharedRegion named `fb-zone-<id>` (single contiguous region), or
//!   * a list of SharedPages named `fb-zone-<id>`, `fb-zone-<id>.1`, ... (the
//!     zero-copy form shared with gpud's GPU resource backing and the guest's
//!     /dev/fb0).
//! The compositor paints the zone's distinct pattern and reports the pixel
//! content hash. argv[0] is the zone letter (`a`/`b`).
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

fn page_name(zone: u8, idx: usize, out: &mut [u8; 24]) -> usize {
    out[..8].copy_from_slice(b"fb-zone-");
    out[8] = zone;
    let mut nl = 9usize;
    if idx > 0 {
        out[nl] = b'.'; nl += 1;
        let mut v = idx; let mut d = [0u8; 8]; let mut dn = 0usize;
        while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; }
        for k in (0..dn).rev() { out[nl] = d[k]; nl += 1; }
    }
    nl
}

#[no_mangle]
pub extern "C" fn main() -> ! {
    let mut arg = [0u8; 16];
    let n = e::startup_argv(0, &mut arg);
    let zone = if n > 0 { arg[0] } else { b'a' };
    let mut name = [0u8; 24];
    let nl = page_name(zone, 0, &mut name);
    let base: u32 = if zone == b'a' { 0x00FF_0000 } else { 0x0000_00FF };
    let mut h: u64 = 1469598103934665603;
    if let Some(slot) = e::cap_slot_named(e::CAP_REGION, &name[..nl]) {
        let va = match e::region_map(slot) { Some(v) => v, None => e::exit(1) };
        let px = e::u32_slice_at_mut(va, W * H);
        for (i, p) in px.iter_mut().enumerate() { *p = base | ((i & 0xff) as u32) | 0xff00_0000; }
        px[0] = if zone == b'a' { 0xff11_1111 } else { 0xff22_2222 };
        h = hash(px);
    } else {
        // SharedPage list form: paint page by page in pixel order.
        let total = W * H;
        let mut idx = 0usize;
        let mut p = 0usize;
        let mut cur_va = 0usize;
        while idx < total {
            if idx % 1024 == 0 {
                let pl = page_name(zone, p, &mut name);
                let slot = match e::cap_slot_named(e::CAP_SHAREDPAGE, &name[..pl]) {
                    Some(s) => s,
                    None => { e::console_write(b"[zonecomp] missing framebuffer page\n"); e::exit(1); }
                };
                cur_va = match e::map_shared(slot) { Some(v) => v, None => e::exit(1) };
                p += 1;
            }
            let off = idx % 1024;
            let v = if idx == 0 {
                if zone == b'a' { 0xff11_1111 } else { 0xff22_2222 }
            } else {
                base | ((idx & 0xff) as u32) | 0xff00_0000
            };
            unsafe { core::ptr::write_volatile((cur_va + off * 4) as *mut u32, v); }
            for b in v.to_le_bytes() { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
            idx += 1;
        }
    }
    let mut b = Buf { n: 0 };
    let _ = write!(b, "[zonecomp] zone={} hash={:016x}\n", zone as char, h);
    e::console_write(if zone == b'a' { b"ZONE_A_COMPOSED\n" } else { b"ZONE_B_COMPOSED\n" });
    e::exit(0)
}
e::easy_entry!(main);
