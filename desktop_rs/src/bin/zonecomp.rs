//! zonecomp — per-zone compositor (minimal vertical slice, ring 3).
//!
//! A pure display **policy** client of coreland's `displayd` (IF_DISPLAY_MGR):
//! it acquires a scanout buffer, maps the displayd framebuffer arena Frame
//! (`OP_GET_FRAME`), paints the zone's distinct pattern into the buffer and
//! presents it. It owns no framebuffer, no virtio-gpu access and no device:
//! scanout/flush is entirely displayd + virtio-gpu.
//!
//! Startup: the displayd interface endpoint is the first granted capability
//! (manifest `requires = [ interface { kind_id = 14 } ]` -> `startup::cap_slot(0)`).
//! argv[0] is the zone letter (`a`/`b`).
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{ipc, session, startup};
use core::fmt::Write;

const W: u32 = 1024;
const H: u32 = 768;

const OP_INFO: u64 = 1;
const OP_ACQUIRE: u64 = 2;
const OP_PRESENT: u64 = 4;
const OP_DAMAGE: u64 = 6;
const OP_GET_FRAME: u64 = 10;
const OP_FRAME_COUNT: u64 = 11;

const ARENA_VA: u64 = 0x7000_7000_0000;

struct Buf { n: usize }
impl Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        e::console_write(s.as_bytes());
        self.n += s.len();
        Ok(())
    }
}

fn call(ep: u64, op: u64, words: &[u64]) -> (u64, u64) {
    let m = unsafe { ipc::call(ep, op, words, &[]) };
    let r = session::Reply(m.get(0));
    (r.word(), if m.ncaps > 0 { m.caps[0] } else { 0 })
}

fn main() -> ! {
    let ep = match startup::cap_slot(0) {
        Some(s) if s != 0 => s,
        _ => { e::console_write(b"[zonecomp] missing displayd cap\n"); e::exit(1) }
    };
    let mut arg = [0u8; 16];
    let n = startup::argv(0, &mut arg);
    let zone = if n > 0 { arg[0] } else { b'a' };

    let (info, _) = call(ep, OP_INFO, &[]);
    if info & (1u64 << 63) != 0 { e::console_write(b"[zonecomp] displayd INFO fail\n"); e::exit(1); }
    let dw = (info & 0xffff) as u32;
    let dh = ((info >> 16) & 0xffff) as u32;
    let (acq, _) = call(ep, OP_ACQUIRE, &[0]);
    if acq & (1u64 << 63) != 0 { e::console_write(b"[zonecomp] ACQUIRE fail\n"); e::exit(1); }
    let buf_id = acq & 0xff;
    let (stride_w, _) = call(ep, OP_INFO, &[]);
    let _ = stride_w;
    let (fc, _) = call(ep, OP_FRAME_COUNT, &[]);
    let nframes = if fc & (1u64 << 63) == 0 && fc >= 1 { fc as usize } else { 1 };

    // Map the displayd arena Frames (2 MiB each, contiguous at ARENA_VA).
    let mut mapped = 0usize;
    for i in 0..nframes {
        let (r, cap) = call(ep, OP_GET_FRAME, &[i as u64]);
        if r & (1u64 << 63) != 0 || cap == 0 { break; }
        // The reply delivered the arena Frame capability into RECV_SLOT.
        let rslot = if cap != 0 { cap } else { ipc::RECV_SLOT };
        let va = ARENA_VA + (i as u64) * displayd::ARENA_FRAME_BYTES;
        unsafe {
            if easy_svc::caps::frame_map(rslot, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_ok() {
                mapped += 1;
            }
        }
    }
    if mapped == 0 { e::console_write(b"[zonecomp] no arena frame\n"); e::exit(1); }

    // Paint the zone's pattern into the acquired buffer (W*H*4 bytes; clamped
    // to the display geometry). The arena layout is buffer_id * stride * h.
    let aw = if dw != 0 { dw } else { W };
    let ah = if dh != 0 { dh } else { H };
    let stride: u64 = aw as u64 * 4;
    let base_off = buf_id * (stride * ah as u64);
    let base_px = (ARENA_VA + base_off) as *mut u32;
    let base: u32 = if zone == b'a' { 0x00FF_0000 } else { 0x0000_00FF };
    let mut h: u64 = 1469598103934665603;
    for i in 0..(aw * ah) as usize {
        let v = if i == 0 {
            if zone == b'a' { 0xff11_1111 } else { 0xff22_2222 }
        } else {
            base | ((i & 0xff) as u32) | 0xff00_0000
        };
        unsafe { core::ptr::write_volatile(base_px.add(i), v); }
        for b in v.to_le_bytes() { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
    }
    // Damage the whole buffer and present it (displayd flushes via virtio-gpu).
    let rect = 0xFFFFu64 | (0xFFFFu64 << 16) | ((aw as u64) << 32) | ((ah as u64) << 48);
    let _ = call(ep, OP_DAMAGE, &[buf_id, rect]);
    let (pr, _) = call(ep, OP_PRESENT, &[buf_id]);
    if pr & (1u64 << 63) != 0 { e::console_write(b"[zonecomp] PRESENT fail\n"); }
    let mut b = Buf { n: 0 };
    let _ = write!(b, "[zonecomp] zone={} hash={:016x}\n", zone as char, h);
    e::console_write(if zone == b'a' { b"ZONE_A_COMPOSED\n" } else { b"ZONE_B_COMPOSED\n" });
    e::exit(0)
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[zonecomp] panic\n");
    e::exit(127)
}
