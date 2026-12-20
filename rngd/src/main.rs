//! rngd — ring-3 virtio-rng driver + random-number service (no kernel changes).
//!
//! The launcher (init) grants this task:
//!   * a Device capability named `rng-device` (virtio-mmio, device id 4),
//!   * a SharedPage named `rng-queue` (virtqueue + DMA scratch),
//!   * the request endpoint `rng-req-recv` (RECV) and reply endpoint
//!     `rng-rep-send` (SEND).
//!
//! Client protocol (easyrt `send_cap`/`recv`, like the netstack terminal):
//!   client sends word = len with a SharedBuffer capability attached;
//!   the driver maps the buffer, fills it with `len` random bytes from the
//!   virtio-rng device (using the `rng-queue` DMA scratch) and replies `len`.
//! If no virtio-rng device is present the service stays up and answers 0 (the
//! client falls back to its CPU entropy source).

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

#[inline]
fn rd(base: usize, off: usize) -> u32 {
    unsafe { core::ptr::read_volatile((base + off) as *const u32) }
}
#[inline]
fn wr(base: usize, off: usize, v: u32) {
    unsafe { core::ptr::write_volatile((base + off) as *mut u32, v) }
}

#[repr(C)]
struct Desc { addr: u64, len: u32, flags: u16, next: u16 }

struct Rng {
    base: usize,
    qphys: u64,
    qva: usize,
    qnum: u16,
    last_used: u16,
    data_v: usize,
    data_p: u64,
}

impl Rng {
    fn setup() -> Option<Rng> {
        let dev = e::cap_slot_named(e::CAP_DEVICE, b"rng-device")?;
        let base = e::device_map(dev)?;
        if rd(base, R_MAGIC) != 0x7472_6976 { return None; }
        if rd(base, R_VERSION) < 2 { return None; }
        if rd(base, R_DEVICE_ID) != 4 { return None; } // virtio-rng
        let qslot = e::cap_slot_named(e::CAP_SHAREDPAGE, b"rng-queue")?;
        let qphys = e::shared_phys(qslot);
        let qva = e::map_shared(qslot)?;
        wr(base, R_STATUS, 0);
        wr(base, R_STATUS, S_ACK);
        wr(base, R_STATUS, S_ACK | S_DRIVER);
        wr(base, R_FEATSEL_DEV, 0); let _ = rd(base, R_DEVFEA);
        wr(base, R_FEATSEL_DEV, 1); let _ = rd(base, R_DEVFEA);
        wr(base, R_FEATSEL_DRV, 0); wr(base, R_DRVFEA, 0);
        wr(base, R_FEATSEL_DRV, 1); wr(base, R_DRVFEA, 1); // VIRTIO_F_VERSION_1
        wr(base, R_STATUS, S_ACK | S_DRIVER | S_FEATURES_OK);
        if rd(base, R_STATUS) & S_FEATURES_OK == 0 { return None; }
        wr(base, R_QSEL, 0);
        let qmax = rd(base, R_QNUMMAX);
        if qmax == 0 { return None; }
        let qnum = if qmax < 8 { qmax as u16 } else { 8 };
        wr(base, R_QNUM, qnum as u32);
        let dp = qphys; let ap = qphys + 128; let up = qphys + 2048;
        wr(base, R_QDESC_LO, dp as u32); wr(base, R_QDESC_HI, (dp >> 32) as u32);
        wr(base, R_QDRV_LO, ap as u32);  wr(base, R_QDRV_HI, (ap >> 32) as u32);
        wr(base, R_QDEV_LO, up as u32);  wr(base, R_QDEV_HI, (up >> 32) as u32);
        wr(base, R_QREADY, 1);
        wr(base, R_STATUS, S_ACK | S_DRIVER | S_FEATURES_OK | S_OK);
        Some(Rng { base, qphys, qva, qnum, last_used: 0, data_v: qva + 3072, data_p: qphys + 3072 })
    }

    /// Fill the DMA scratch with up to `max` (<= 1024) bytes from the device.
    fn fill_scratch(&mut self, max: usize) -> usize {
        let n = core::cmp::min(max, 1024);
        let avail = (self.qva + 128) as *mut u16;
        let used = (self.qva + 2048) as *mut u16;
        unsafe {
            let mut spins = 0u64;
            loop {
                let a = avail.add(1).read_volatile();
                let u = used.add(1).read_volatile();
                if a == u { break; }
                spins += 1;
                if spins > 100_000_000 { return 0; }
                core::hint::spin_loop();
            }
            let d = (self.qva as *mut Desc).add(0);
            d.write(Desc { addr: self.data_p, len: n as u32, flags: 2, next: 0 });
            let idx = avail.add(1).read_volatile();
            avail.add(2 + (idx % self.qnum) as usize).write_volatile(0u16);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            avail.add(1).write_volatile(idx.wrapping_add(1));
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        }
        wr(self.base, R_QNOTIFY, 0);
        let mut spins = 0u64;
        while unsafe { used.add(1).read_volatile() } == self.last_used {
            spins += 1;
            if spins > 100_000_000 { return 0; }
            core::hint::spin_loop();
        }
        self.last_used = unsafe { used.add(1).read_volatile() };
        let isr = rd(self.base, R_ISTATUS);
        if isr != 0 { wr(self.base, R_IACK, isr); }
        let ue = (self.qva + 2048 + 4) as *const u32;
        let got = unsafe { ue.add(1).read_volatile() } as usize;
        core::cmp::min(got, n)
    }
}

fn fill_client(rng: &mut Option<Rng>, buf: &mut [u8]) -> bool {
    let mut off = 0usize;
    while off < buf.len() {
        if let Some(r) = rng.as_mut() {
            let n = r.fill_scratch(core::cmp::min(buf.len() - off, 1024));
            if n == 0 { return false; }
            let scratch = unsafe { core::slice::from_raw_parts(r.data_v as *const u8, n) };
            buf[off..off + n].copy_from_slice(scratch);
            off += n;
        } else { return false; }
    }
    true
}

#[no_mangle]
pub extern "C" fn main() -> ! {
    let mut rng = Rng::setup();
    let req_ep = e::endpoint_named(b"rng-req-recv").unwrap_or(u64::MAX);
    let rep_ep = e::endpoint_named(b"rng-rep-send").unwrap_or(u64::MAX);
    if req_ep == u64::MAX || rep_ep == u64::MAX { e::exit(1); }
    loop {
        let w = e::recv(req_ep);
        if w == u64::MAX { break; }
        let len = core::cmp::min(w as usize, 4096);
        let mut ok = false;
        if let Some(mut buf) = e::recv_buffer(len) {
            let s = &mut buf.as_mut_slice()[..len];
            ok = fill_client(&mut rng, s);
        }
        e::send(rep_ep, if ok { len as u64 } else { 0 });
    }
    e::exit(0)
}

e::easy_entry!(main);
