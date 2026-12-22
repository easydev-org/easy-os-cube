#!/usr/bin/env bash
# run_desktop_zone.sh — per-zone desktop minimal vertical slice on easyos KVM.
#
# Two zones each get a PRIVATE framebuffer region capability (`fb-zone-a`,
# `fb-zone-b`) plus a per-zone compositor (`zonecomp`). A display aggregator
# (`displaymux`) holds read access to both zone framebuffers and one shared
# output framebuffer (`fb-out`), and switches the visible zone by argv. No
# kernel changes: isolation is purely capability-grant based.
# Passes when both zone compositors paint their own pattern and the mux shows
# each zone's pixels (hash match) with distinct output hashes.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
EASYRT="${EASYRT:-/root/easy-os-userland/build/deps/easy-os-easyrt}"
KERNEL="${EASY_KERNEL:-/root/easy-os-kernel}/build/kernel.elf"
TGT=x86_64-unknown-none
OUT="${CUBE_OUT:-/tmp/cube_desktop_zone}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/w"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
[ -f "$LIB" ] || { echo "no easyrt rlib"; exit 1; }
for b in zonecomp displaymux; do
  rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" \
    -o "$OUT/$b" "$S/desktop_rs/src/bin/$b.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
  [ -x "$OUT/$b" ] || { echo "$b build failed"; exit 1; }
done
python3 - "$OUT" <<'PY'
import sys, os
out = sys.argv[1]
def arr(b): return ",".join(str(x) for x in b)
zc = open(os.path.join(out, "zonecomp"), "rb").read()
mx = open(os.path.join(out, "displaymux"), "rb").read()
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use easyrt as e;
const ZONECOMP: &[u8] = &[@ZC@];
const DISPLAYMUX: &[u8] = &[@MX@];
const PAGES: u64 = 3; // 64x48x4 = 12288 bytes = 3 pages
fn main() -> ! {
    e::console_write(b"[desk] launcher up\n");
    let fb_a = match e::region_create_scatter(PAGES) { Some(r) => r, None => e::exit(1) };
    let fb_b = match e::region_create_scatter(PAGES) { Some(r) => r, None => e::exit(1) };
    let fb_out = match e::region_create_scatter(PAGES) { Some(r) => r, None => e::exit(1) };
    // ---- zone a: private framebuffer + its own compositor ----
    let za = match e::spawn_suspended_chunks(ZONECOMP, 1) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(fb_a, za as usize, e::CAP_READ | e::CAP_WRITE, b"fb-zone-a");
    if let Some(sp) = e::build_startup_page(&[b"a"], &[], &[]) { let _ = e::map_into(za as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(za);
    // ---- zone b: private framebuffer + its own compositor ----
    let zb = match e::spawn_suspended_chunks(ZONECOMP, 1) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(fb_b, zb as usize, e::CAP_READ | e::CAP_WRITE, b"fb-zone-b");
    if let Some(sp) = e::build_startup_page(&[b"b"], &[], &[]) { let _ = e::map_into(zb as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(zb);
    let ca = e::wait(za);
    let cb = e::wait(zb);
    e::console_write(b"[desk] compositors exits=\n");
    if ca != 0 || cb != 0 { e::console_write(b"[desk] COMP_FAIL\n"); e::exit(1); }
    // ---- display mux: shows zone a, then switches to zone b ----
    for (name, zv) in [(b"a".as_slice(), b"a"[0]), (b"b".as_slice(), b"b"[0])] {
        let _ = zv;
        let pid = match e::spawn_suspended_chunks(DISPLAYMUX, 1) { Some(p) => p, None => e::exit(1) };
        // read-only access to both zone framebuffers + output framebuffer
        let _ = e::cap_copy_named(fb_a, pid as usize, e::CAP_READ, b"fb-zone-a");
        let _ = e::cap_copy_named(fb_b, pid as usize, e::CAP_READ, b"fb-zone-b");
        let _ = e::cap_copy_named(fb_out, pid as usize, e::CAP_READ | e::CAP_WRITE, b"fb-out");
        if let Some(sp) = e::build_startup_page(&[name], &[], &[]) { let _ = e::map_into(pid as usize, sp, e::STARTUP_VA); }
        let _ = e::start_task(pid);
        let c = e::wait(pid);
        if c != 0 { e::console_write(b"[desk] MUX_FAIL\n"); e::exit(1); }
    }
    e::console_write(b"DESKTOP_ZONE_OK\n");
    e::exit(0)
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
src = src.replace("@ZC@", arr(zc)).replace("@MX@", arr(mx))
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -20 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }
LOG="$OUT/serial.log"
( timeout 100 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 512M -nographic -no-reboot -global virtio-mmio.force-legacy=false -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 ) &
QP=$!
FOUND=0
for _ in $(seq 1 90); do
  sleep 1
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "DESKTOP_ZONE_OK"; then FOUND=1; break; fi
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "COMP_FAIL\|MUX_FAIL"; then break; fi
  kill -0 $QP 2>/dev/null || break
done
kill $QP 2>/dev/null || true; pkill -P $QP 2>/dev/null || true; wait $QP 2>/dev/null || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | tail -22
if [ "$FOUND" = "1" ] && grep -q "ZONE_A_COMPOSED" "$LOG" && grep -q "ZONE_B_COMPOSED" "$LOG" && grep -q "MUX_SHOW_A_OK" "$LOG" && grep -q "MUX_SHOW_B_OK" "$LOG"; then
  HA=$(tr -d '\000\r' < "$LOG" | grep -a "\[zonecomp\] zone=a" | sed 's/.*hash=//' | head -1)
  HB=$(tr -d '\000\r' < "$LOG" | grep -a "\[zonecomp\] zone=b" | sed 's/.*hash=//' | head -1)
  if [ -n "$HA" ] && [ -n "$HB" ] && [ "$HA" != "$HB" ]; then
    echo "DESKTOP_ZONE_PASS"
  else
    echo "DESKTOP_ZONE_FAIL (zone frames not distinct)"; exit 1
  fi
else
  echo "DESKTOP_ZONE_FAIL"; exit 1
fi
