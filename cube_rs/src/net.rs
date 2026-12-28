//! TCP/RNG clients over coreland's mechanism services.
//!
//! Replaces the old easyos `easyrt::tcp_*` extension calls and the private
//! `SharedBuffer`: every connection is a handle on the granted `netstack`
//! endpoint (`IF_NET_REQ`) and bulk bytes travel in a Frame capability the
//! server maps into its own VSpace (`easy_svc::ipc::with_recv_frame`). Random
//! bytes come from coreland's `virtio-rng` server (`IF_RNG`, OP_READ 0x40).

use easy_svc::{ipc, net, session};
use easyrt as e;

/// Fixed 2 MiB aligned VA where this client maps its transfer Frame.
const FRAME_VA: u64 = 0x7000_A000_0000;
/// Second 2 MiB window (aligned) used for the rng buffer.
const RNG_VA: u64 = 0x7000_A020_0000;
const FRAME_BYTES: usize = 2 << 20;

pub struct Tcp {
    ep: u64,
    cap: u64,
    va: *mut u8,
    len: usize,
}

impl Tcp {
    /// Adopt the granted netstack endpoint and map one large Frame used for
    /// bulk reads/writes. Returns `None` when the endpoint is missing or no
    /// Frame can be allocated/mapped.
    pub unsafe fn open(ep: u64) -> Option<Tcp> {
        if ep == 0 { return None; }
        let cap = easy_svc::caps::create_large_frame().ok()?;
        if easy_svc::caps::frame_map(cap, e::SELF_VSPACE, FRAME_VA, e::CAP_READ_WRITE, 0).is_err() {
            let _ = easy_svc::caps::delete(cap);
            return None;
        }
        Some(Tcp { ep, cap, va: FRAME_VA as *mut u8, len: FRAME_BYTES })
    }

    fn call(&self, op: u32, words: &[u64], frame: bool) -> Result<u64, u32> {
        let caps: &[u64] = if frame { &[self.cap] } else { &[] };
        let m = unsafe { ipc::call(self.ep, op as u64, words, caps) };
        let r = session::Reply(m.get(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }

    /// Open a TCP connection to `ip` (IPv4 little-endian bytes packed as the
    /// old API's u32) and `port`; waits for the handshake to establish and
    /// returns the socket handle (None on failure/timeout ~15 s).
    pub fn connect(&mut self, ip: u32, port: u16, sleep_ms: &mut dyn FnMut(u32)) -> Option<u64> {
        let h = match self.call(net::OP_CONNECT, &[port as u64, ip as u64], false) {
            Ok(v) if v != 0 => v,
            _ => return None,
        };
        let mut tries = 0u32;
        loop {
            if let Ok(1) = self.call(net::OP_STATE, &[h], false) { return Some(h); }
            tries += 1;
            if tries > 1500 {
                let _ = self.call(net::OP_CLOSE, &[h], false);
                return None;
            }
            sleep_ms(2);
        }
    }

    pub fn state(&self, h: u64) -> u64 { self.call(net::OP_STATE, &[h], false).unwrap_or(0) }
    pub fn close(&mut self, h: u64) { let _ = self.call(net::OP_CLOSE, &[h], false); }
    pub fn shutdown(&mut self, h: u64) { let _ = self.call(net::OP_SHUTDOWN, &[h], false); }

    /// Write up to `data.len()` bytes (clamped to the Frame size). Returns the
    /// number of bytes accepted (0 when the send queue is full).
    pub fn write(&mut self, h: u64, data: &[u8]) -> usize {
        let n = core::cmp::min(data.len(), self.len);
        if n == 0 { return 0; }
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.va, n); }
        match self.call(net::OP_WRITE, &[h, n as u64], true) {
            Ok(v) => (v as usize).min(n),
            Err(_) => 0,
        }
    }

    /// Read up to `out.len()` bytes into `out`. Returns 0 when no data is
    /// available yet.
    pub fn read(&mut self, h: u64, out: &mut [u8]) -> usize {
        let n = core::cmp::min(out.len(), self.len);
        if n == 0 { return 0; }
        match self.call(net::OP_READ, &[h, n as u64], true) {
            Ok(v) => {
                let got = (v as usize).min(n);
                unsafe { core::ptr::copy_nonoverlapping(self.va, out.as_mut_ptr(), got); }
                got
            }
            Err(_) => 0,
        }
    }

    pub fn write_all(&mut self, h: u64, data: &[u8], sleep_ms: &mut dyn FnMut(u32)) -> bool {
        let mut off = 0usize;
        let mut idle = 0u32;
        while off < data.len() {
            let w = self.write(h, &data[off..]);
            if w == 0 {
                idle += 1;
                if idle > 200000 { return false; }
                sleep_ms(1);
            } else {
                off += w;
                idle = 0;
            }
        }
        true
    }
}

/// Fill `dest` from coreland's `virtio-rng` server (`IF_RNG`, OP_READ 0x40)
/// using a dedicated large Frame. Returns false when the rng endpoint is
/// absent or the call fails (callers fall back to RDRAND).
pub fn rng_fill(ep: u64, dest: &mut [u8]) -> bool {
    if dest.is_empty() { return true; }
    if ep == 0 { return false; }
    let cap = match unsafe { easy_svc::caps::create_large_frame() } { Ok(c) => c, Err(_) => return false };
    if unsafe { easy_svc::caps::frame_map(cap, e::SELF_VSPACE, RNG_VA, e::CAP_READ_WRITE, 0) }.is_err() {
        let _ = unsafe { easy_svc::caps::delete(cap) };
        return false;
    }
    let mut off = 0usize;
    let ok = loop {
        if off >= dest.len() { break true; }
        let want = core::cmp::min(dest.len() - off, FRAME_BYTES);
        let m = unsafe { ipc::call(ep, 0x40, &[want as u64], &[cap]) };
        let r = session::Reply(m.get(0));
        if r.is_err() { break false; }
        let got = (r.value() as usize).min(want);
        if got == 0 { break false; }
        unsafe { core::ptr::copy_nonoverlapping(RNG_VA as *const u8, dest.as_mut_ptr().add(off), got); }
        off += got;
    };
    unsafe { let _ = e::frame_unmap(cap); }
    let _ = unsafe { easy_svc::caps::delete(cap) };
    ok
}
