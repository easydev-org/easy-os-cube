#!/usr/bin/env bash
# run_display_gpu.sh — per-zone desktop on the REAL virtio-gpu (plan A) on easyos KVM.
#
#   * Two zones, each with its own private framebuffer SharedRegion
#     (`fb-zone-a`, `fb-zone-b`) painted by its own compositor (`zonecomp`).
#   * One display server (`displaysrv`) holds the ONLY virtio-gpu Device cap:
#     it creates one virtio-gpu 2D resource per zone, attaches the zone region's
#     pages as the resource backing (multi-entry scatter backing), binds the
#     first zone to scanout 0 and switches the single scanout between resources
#     via SET_SCANOUT (zero-copy switch; the host only sees the visible zone).
#   * The launcher (acting as the switcher client) requests show a, show b,
#     query, show a and checks the reply resource ids.
# Passes when the virtio-gpu device accepts all resources+switch and the zones
# stay isolated (per-resource content hashes differ).
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
EASYRT="${EASYRT:-/root/easy-os-userland/build/deps/easy-os-easyrt}"
KERNEL="${EASY_KERNEL:-/root/easy-os-kernel}/build/kernel.elf"
TGT=x86_64-unknown-none
OUT="${CUBE_OUT:-/tmp/cube_display_gpu}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/w"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
[ -f "$LIB" ] || { echo "no easyrt rlib"; exit 1; }
for b in zonecomp gpud displaysrv; do
  rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" \
    -o "$OUT/$b" "$S/desktop_rs/src/bin/$b.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
  [ -x "$OUT/$b" ] || { echo "$b build failed"; exit 1; }
done
python3 - "$OUT" <<'PY'
import sys, os
out = sys.argv[1]
def arr(b): return ",".join(str(x) for x in b)
zc = open(os.path.join(out, "zonecomp"), "rb").read()
ds = open(os.path.join(out, "displaysrv"), "rb").read()
gd = open(os.path.join(out, "gpud"), "rb").read()
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use easyrt as e;
const ZONECOMP: &[u8] = &[@ZC@];
const DISPLAYSRV: &[u8] = &[@DS@];
const GPUD: &[u8] = &[@GD@];
const W: usize = 64;
const H: usize = 48;
const PAGES: u64 = 3;
fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn putx(v: u64) { e::console_write(b"0x"); let mut st = false; for i in (0..16).rev() { let d = ((v >> (i*4)) & 0xf) as u8; if d != 0 || st || i == 0 { st = true; e::console_put(if d < 10 { b'0' + d } else { b'a' + d - 10 }); } } }
fn hash(va: usize) -> u64 { let d = e::slice_at(va, W * H * 4); let mut h: u64 = 1469598103934665603; for &b in d { h ^= b as u64; h = h.wrapping_mul(1099511628211); } h }
fn main() -> ! {
    e::console_write(b"[desk] launcher up\n");
    // 1) per-zone private framebuffers + per-zone compositors
    let fb_a = match e::region_create_scatter(PAGES) { Some(r) => r, None => e::exit(1) };
    let fb_b = match e::region_create_scatter(PAGES) { Some(r) => r, None => e::exit(1) };
    for i in 0..2u8 {
        let fb = if i == 0 { fb_a } else { fb_b };
        let za = match e::spawn_suspended_chunks(ZONECOMP, 1) { Some(p) => p, None => e::exit(1) };
        let mut nm = *b"fb-zone-a"; nm[8] = b'a' + i;
        let _ = e::cap_copy_named(fb, za as usize, e::CAP_READ | e::CAP_WRITE, &nm);
        let arg = [b'a' + i];
        if let Some(sp) = e::build_startup_page(&[&arg], &[], &[]) { let _ = e::map_into(za as usize, sp, e::STARTUP_VA); }
        let _ = e::start_task(za);
        if e::wait(za) != 0 { e::console_write(b"[desk] COMP_FAIL\n"); e::exit(1); }
    }
    // 2) GPU backend (gpud): the ONLY task holding the virtio-gpu device cap
    let gpu_dev = {
        let mut found = usize::MAX;
        let mut i = 0u64;
        while i < 32 {
            if let Some(dev) = e::platform_device(i) {
                if let Some(v) = e::device_map(dev) {
                    let magic = unsafe { core::ptr::read_volatile(v as *const u32) };
                    let id = unsafe { core::ptr::read_volatile((v + 8) as *const u32) };
                    if magic == 0x7472_6976 && id == 16 { found = dev; break; }
                }
            }
            i += 1;
        }
        found
    };
    if gpu_dev == usize::MAX { e::console_write(b"[desk] no virtio-gpu device\n"); e::exit(1); }
    let gpid = match e::spawn_suspended_chunks(GPUD, 1) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(gpu_dev, gpid as usize, e::CAP_READ | e::CAP_WRITE, b"gpu-device");
    if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
        let _ = e::cap_copy_named(q, gpid as usize, e::CAP_READ | e::CAP_WRITE, b"gpu-queue");
    }
    let greq = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let grep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let _ = e::cap_copy_named(greq, gpid as usize, e::CAP_RECV, b"gpud-req-recv");
    let _ = e::cap_copy_named(grep, gpid as usize, e::CAP_SEND, b"gpud-rep-send");
    if let Some(sp) = e::build_startup_page(&[b"gpud"], &[], &[]) { let _ = e::map_into(gpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(gpid);
    e::sleep(20);
    // 3) display front-end: no GPU device; registers zone fbs with gpud
    let dpid = match e::spawn_suspended_chunks(DISPLAYSRV, 1) { Some(p) => p, None => e::exit(1) };
    // displaysrv forwards the region caps to gpud, so it needs GRANT (and only
    // READ: it can pass read-only authority, never write).
    let _ = e::cap_copy_named(fb_a, dpid as usize, e::CAP_READ | e::CAP_GRANT, b"fb-zone-a");
    let _ = e::cap_copy_named(fb_b, dpid as usize, e::CAP_READ | e::CAP_GRANT, b"fb-zone-b");
    let _ = e::cap_copy_named(greq, dpid as usize, e::CAP_SEND, b"gpud-req-send");
    let _ = e::cap_copy_named(grep, dpid as usize, e::CAP_RECV, b"gpud-rep-recv");
    let dreq = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let drep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let _ = e::cap_copy_named(dreq, dpid as usize, e::CAP_RECV, b"display-req-recv");
    let _ = e::cap_copy_named(drep, dpid as usize, e::CAP_SEND, b"display-rep-send");
    let bn = b"virtio-gpu"; let wb = b"64"; let hb = b"48"; let la = b"a"; let lb = b"b";
    if let Some(sp) = e::build_startup_page(&[b"displaysrv", bn, wb, hb, la, lb], &[], &[]) { let _ = e::map_into(dpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(dpid);
    let req_id = match e::cap_objid(dreq) { Some(x) => x, None => e::exit(1) };
    let rep_id = match e::cap_objid(drep) { Some(x) => x, None => e::exit(1) };
    e::sleep(30);
    // 3) switcher client: show a, show b, show a, query
    let mut ok = true;
    let seq: [(u64, &[u8]); 4] = [(0, b"switch a->res1"), (1, b"switch b->res2"), (0, b"switch a->res1"), (0xFFFF, b"query=1")];
    for &(z, label) in seq.iter() {
        e::send(req_id, z);
        let r = e::recv(rep_id);
        e::console_write(b"[desk] "); e::console_write(label); e::console_write(b" -> res="); putn(r); e::console_write(b"\n");
        let want = if z == 1 { 2 } else { 1 };
        if r != want { ok = false; }
    }
    // zone hashes after compositors ran
    let va_a = e::region_map(fb_a).unwrap_or(0);
    let va_b = e::region_map(fb_b).unwrap_or(0);
    let ha = hash(va_a); let hb = hash(va_b);
    e::console_write(b"[desk] zone a hash="); putx(ha); e::console_write(b" b hash="); putx(hb); e::console_write(b"\n");
    if ha == hb { e::console_write(b"[desk] ZONES_NOT_DISTINCT\n"); ok = false; }
    if ok { e::console_write(b"DISPLAY_GPU_OK\n"); e::exit(0); }
    e::console_write(b"DISPLAY_GPU_FAIL\n"); e::exit(1)
}
struct Bump;
static mut HEAP: [u8; 4 << 20] = [0; 4 << 20];
static NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
unsafe impl core::alloc::GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        let base = core::ptr::addr_of_mut!(HEAP) as *mut u8;
        let cur = NEXT.load(core::sync::atomic::Ordering::Relaxed);
        let aligned = (cur + layout.align() - 1) & !(layout.align() - 1);
        let end = aligned + layout.size();
        if end > (4 << 20) { return core::ptr::null_mut(); }
        NEXT.store(end, core::sync::atomic::Ordering::Relaxed);
        base.add(aligned)
    }
    unsafe fn dealloc(&self, _p: *mut u8, _l: core::alloc::Layout) {}
}
#[global_allocator]
static ALLOC: Bump = Bump;
e::easy_entry!(main);
'''
src = src.replace("@ZC@", arr(zc)).replace("@DS@", arr(ds)).replace("@GD@", arr(gd))
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -20 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }
LOG="$OUT/serial.log"
( timeout 100 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 512M -nographic -no-reboot -global virtio-mmio.force-legacy=false -device virtio-gpu-device -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 ) &
QP=$!
FOUND=0
for _ in $(seq 1 90); do
  sleep 1
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "DISPLAY_GPU_OK"; then FOUND=1; break; fi
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "DISPLAY_GPU_FAIL\|COMP_FAIL"; then break; fi
  kill -0 $QP 2>/dev/null || break
done
kill $QP 2>/dev/null || true; pkill -P $QP 2>/dev/null || true; wait $QP 2>/dev/null || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | tail -25
if [ "$FOUND" = "1" ]; then echo "DISPLAY_GPU_PASS"; else echo "DISPLAY_GPU_FAIL"; exit 1; fi
