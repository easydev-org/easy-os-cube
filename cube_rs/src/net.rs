//! TCP/RNG over coreland's typed clients (`easy_svc::net::NetClient`,
//! `easy_svc::rng::RngClient`).
//!
//! `cube_rs` no longer hand-writes netstack opcodes: every connection is a
//! handle on the granted `IF_NET_REQ` endpoint and bulk bytes travel in a
//! 2 MiB Frame the server maps into its own VSpace. Randomness comes from
//! `IF_RNG` (`virtio-rng`).

use easyrt as e;
use easyrt::safe::{Frame, MappedFrame, Untyped};
use easy_svc::net::NetClient;
use easy_svc::rng::RngClient;

/// Fixed 2 MiB aligned VA where this client maps its transfer Frame.
const FRAME_VA: u64 = 0x7000_A000_0000;
/// Second 2 MiB window (aligned) used for the rng buffer.
const RNG_VA: u64 = 0x7000_A020_0000;
const FRAME_BYTES: usize = 2 << 20;

pub struct Tcp {
    client: NetClient,
    map: MappedFrame,
    len: usize,
}

impl Tcp {
    /// Adopt the granted netstack endpoint and map one large Frame used for
    /// bulk reads/writes. Returns `None` when the endpoint is missing or no
    /// Frame can be allocated/mapped.
    pub unsafe fn open(ep: u64) -> Option<Tcp> {
        if ep == 0 { return None; }
        let client = NetClient::from_slot(ep).ok()?;
        let cap = easy_svc::caps::create_large_frame().ok()?;
        let frame = Frame::from_slot(cap).ok()?;
        let ut = Untyped::from_slot_borrowed(easy_svc::caps::boot_untyped()).ok()?;
        let map = match frame.map_self(FRAME_VA, easyrt::safe::Rights::READ_WRITE, &ut) {
            Ok(m) => m,
            Err(_) => return None,
        };
        let len = (2 << 20) as usize;
        Some(Tcp { client, map, len })
    }

    /// Open a TCP connection to `ip` (IPv4 little-endian bytes packed as the
    /// old API's u32) and `port`; waits for the handshake to establish and
    /// returns the socket handle (None on failure/timeout ~15 s).
    pub fn connect(&mut self, ip: u32, port: u16, sleep_ms: &mut dyn FnMut(u32)) -> Option<u64> {
        let oct = ip.to_le_bytes();
        let h = self.client.connect(port, oct).ok()?;
        if h == 0 { return None; }
        let mut tries = 0u32;
        loop {
            if self.client.state(h).ok() == Some(1) { return Some(h as u64); }
            tries += 1;
            if tries > 1500 {
                let _ = self.client.close(h);
                return None;
            }
            sleep_ms(2);
        }
    }

    pub fn state(&self, h: u64) -> u64 { self.client.state(h as u32).unwrap_or(0) }
    pub fn close(&mut self, h: u64) { let _ = self.client.close(h as u32); }
    pub fn shutdown(&mut self, h: u64) { let _ = self.client.shutdown(h as u32); }

    /// Write up to `data.len()` bytes (clamped to the Frame size). Returns the
    /// number of bytes accepted (0 when the send queue is full).
    pub fn write(&mut self, h: u64, data: &[u8]) -> usize {
        let n = core::cmp::min(data.len(), self.len);
        if n == 0 { return 0; }
        self.map.bytes_mut()[..n].copy_from_slice(&data[..n]);
        self.client.write(h as u32, self.map.frame_cap(), n).unwrap_or(0).min(n)
    }

    /// Read up to `out.len()` bytes into `out`. Returns 0 when no data is
    /// available yet.
    pub fn read(&mut self, h: u64, out: &mut [u8]) -> usize {
        let n = core::cmp::min(out.len(), self.len);
        if n == 0 { return 0; }
        let got = self.client.read(h as u32, self.map.frame_cap(), n).unwrap_or(0).min(n);
        out[..got].copy_from_slice(&self.map.bytes()[..got]);
        got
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

/// Fill `dest` from coreland's `virtio-rng` server (`IF_RNG`) through
/// `easy_svc::rng::RngClient`. Returns false when the rng endpoint is absent
/// or the call fails (callers fall back to RDRAND).
pub fn rng_fill(ep: u64, dest: &mut [u8]) -> bool {
    if dest.is_empty() { return true; }
    if ep == 0 { return false; }
    let client = match RngClient::from_slot(ep) { Ok(c) => c, Err(_) => return false };
    let cap = match unsafe { easy_svc::caps::create_large_frame() } { Ok(c) => c, Err(_) => return false };
    let frame = match Frame::from_slot(cap) { Ok(f) => f, Err(_) => return false };
    let ut = match Untyped::from_slot_borrowed(unsafe { easy_svc::caps::boot_untyped() }) {
        Ok(u) => u,
        Err(_) => return false,
    };
    let mut map = match frame.map_self(RNG_VA, easyrt::safe::Rights::READ_WRITE, &ut) {
        Ok(m) => m,
        Err(_) => return false,
    };
    let mut off = 0usize;
    let ok = loop {
        if off >= dest.len() { break true; }
        let want = core::cmp::min(dest.len() - off, FRAME_BYTES);
        match client.read(&mut map, want) {
            Ok(0) | Err(_) => break false,
            Ok(got) => {
                dest[off..off + got].copy_from_slice(&map.bytes()[..got]);
                off += got;
            }
        }
    };
    ok
}
