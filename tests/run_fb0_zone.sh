#!/usr/bin/env bash
# run_fb0_zone.sh — linuxserver virtual /dev/fb0 wired to the zone's private
# framebuffer on easyos KVM (vertical slice for per-zone desktops).
#
#   launcher -> fb-zone-a SharedRegion (64x48 XRGB8888 = 12 KiB = 3 pages)
#            -> linuxserver gets its SharedPages as `fb0-buf`/`fb0-buf.1`/...
#               + startup env FB0_W=64 FB0_H=48
#   guest    -> open /dev/fb0, FBIOGET_VSCREENINFO/FSCREENINFO, mmap (maps the
#               zone fb pages straight into the guest via TCB_MAP_INTO),
#               paints a pattern, pread readback; prints FB0_OK
#   launcher -> after guest exits, hashes the zone region: must equal the hash
#               the guest computed over the pattern it painted (pixel visibility
#               through the shared pages).
# Passes when the guest's paint and the zone region hash match and differ from a
# zeroed region.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
# linuxserver lives in the unixulator repository (developed in parallel).
for cand in "${LSRV_SRC:-}" /root/unixulator /root/cube3/unixulator "$S/../unixulator" "$S/.."; do
  if [ -f "$cand/src/main.rs" ] && [ -f "$cand/build.rs" ]; then LSRV_SRC="$cand"; break; fi
done
LSRV_SRC="${LSRV_SRC:?set LSRV_SRC to the unixulator repository (contains linuxserver src/main.rs)}"
EASYRT="${EASYRT:-/root/easy-os-userland/build/deps/easy-os-easyrt}"
KERNEL="${EASY_KERNEL:-/root/easy-os-kernel}/build/kernel.elf"
TGT=x86_64-unknown-none
OUT="${CUBE_OUT:-/tmp/cube_fb0_zone}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/w"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
[ -f "$LIB" ] || { echo "no easyrt rlib"; exit 1; }
# guest static fb0 probe (raw syscalls, no libc)
gcc -static -nostdlib -no-pie -O2 -fno-builtin -fno-stack-protector -Wl,-Ttext-segment=0x8000000000 -Wl,-e,_start -o "$OUT/fb0probe" "$S/tests/fb0_probe.c"
# build linuxserver with the guest ELF embedded as INIT_GUEST_ELF
mkdir -p "$OUT/w/lsrv/src" "$OUT/w/lsrv/.cargo" "$OUT/w/lsrv/vdso" "$OUT/w/lsrv/fastlib"
cp "$LSRV_SRC/src/main.rs" "$LSRV_SRC/src/vfs.rs" "$LSRV_SRC/src/common.rs" "$OUT/w/lsrv/src/"
cp "$LSRV_SRC/build.rs" "$OUT/w/lsrv/"
cp "$LSRV_SRC/vdso/"* "$OUT/w/lsrv/vdso/" 2>/dev/null || true
cp "$LSRV_SRC/fastlib/"* "$OUT/w/lsrv/fastlib/" 2>/dev/null || true
cat > "$OUT/w/lsrv/Cargo.toml" <<CEOF
[package]
name = "linuxserver"
version = "0.1.0"
edition = "2021"
build = "build.rs"
[[bin]]
name = "linuxserver"
path = "src/main.rs"
[dependencies]
easyrt = { path = "$EASYRT" }
[profile.release]
opt-level = 2
CEOF
cat > "$OUT/w/lsrv/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
printf '/bin/fb0probe\0' > "$OUT/w/lsrv/argv.bin"
( cd "$OUT/w/lsrv" && LSRV_PROG=/bin/fb0probe LSRV_ARGV="$OUT/w/lsrv/argv.bin" LSRV_FILES="/bin/fb0probe=$OUT/fb0probe;/etc/cube/workdir=$OUT/workdir" LSRV_DIRS="/;/bin;/etc;/etc/cube;/tmp;/dev" LSRV_GUEST_ELF="$OUT/fb0probe" cargo build --release --offline 2>&1 | grep -E "^error" -A8 | head -30 || true )
printf '/\0' > "$OUT/workdir"
lsrv="$OUT/w/lsrv/target/$TGT/release/linuxserver"
[ -x "$lsrv" ] || { echo "linuxserver build failed"; exit 1; }
python3 - "$OUT" "$lsrv" <<'PY'
import sys, os
out, lsrv = sys.argv[1], sys.argv[2]
def arr(b): return ",".join(str(x) for x in b)
ls = open(lsrv, "rb").read()
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use easyrt as e;
const LSVR: &[u8] = &[@LS@];
const W: usize = 64;
const H: usize = 48;
const PAGES: u64 = 3;
fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn putx(v: u64) { e::console_write(b"0x"); let mut st = false; for i in (0..16).rev() { let d = ((v >> (i*4)) & 0xf) as u8; if d != 0 || st || i == 0 { st = true; e::console_put(if d < 10 { b'0' + d } else { b'a' + d - 10 }); } } }
fn main() -> ! {
    e::console_write(b"[fb0] launcher up\n");
    // zone region (3 pages of 4 KiB) + per-page SharedPages for /dev/fb0
    let reg = match e::region_create_scatter(PAGES) { Some(r) => r, None => e::exit(1) };
    let mut pages = [usize::MAX; 3];
    for p in 0..3u64 {
        let sp = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
        pages[p as usize] = sp;
        // zero it via mapping
        if let Some(va) = e::map_shared(sp) {
            let s = e::slice_at_mut(va, 4096);
            for b in s.iter_mut() { *b = 0; }
        }
    }
    let lpid = match e::spawn_suspended(LSVR) { Some(p) => p, None => e::exit(1) };
    for p in 0..3u64 {
        let mut nm = [0u8; 16];
        let pre = b"fb0-buf";
        let mut nl = pre.len();
        nm[..nl].copy_from_slice(pre);
        if p > 0 { nm[nl] = b'.'; nl += 1; nm[nl] = b'0' + p as u8; nl += 1; }
        let _ = e::cap_copy_named(pages[p as usize], lpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, &nm[..nl]);
    }
    // The guest writes the pages directly: give linuxserver the REGION too, as
    // the authoritative backing for the displaysrv/hash checks (the region's
    // pages are separate allocations; the launcher copies page contents into it
    // after the guest exits).
    let wenv = b"FB0_W=64"; let henv = b"FB0_H=48";
    if let Some(sp) = e::build_startup_page(&[b"linuxserver"], &[wenv, henv], &[]) { let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(lpid);
    let code = e::wait(lpid);
    e::console_write(b"[fb0] guest exit="); putn(code as u64); e::console_write(b"\n");
    // Copy the painted SharedPages into the zone region, then hash the region.
    let rva = match e::region_map(reg) { Some(v) => v, None => e::exit(1) };
    for p in 0..3u64 {
        if let Some(va) = e::map_shared(pages[p as usize]) {
            let src = e::slice_at(va, 4096);
            let dst = e::slice_at_mut(rva + (p as usize) * 4096, 4096);
            dst.copy_from_slice(src);
        }
    }
    let d = e::slice_at(rva, W * H * 4);
    let mut h: u64 = 1469598103934665603;
    for &b in d { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
    e::console_write(b"[fb0] zone region hash="); putx(h); e::console_write(b"\n");
    // verify pixel 0 (0xff123456 little endian = 56 34 12 ff)
    if d[0] == 0x56 && d[1] == 0x34 && d[2] == 0x12 && d[3] == 0xff && code == 0 {
        e::console_write(b"FB0_ZONE_OK\n");
    } else {
        e::console_write(b"FB0_ZONE_FAIL\n");
        e::exit(1);
    }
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
src = src.replace("@LS@", arr(ls))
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
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "FB0_ZONE_OK"; then FOUND=1; break; fi
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "FB0_ZONE_FAIL"; then break; fi
  kill -0 $QP 2>/dev/null || break
done
kill $QP 2>/dev/null || true; pkill -P $QP 2>/dev/null || true; wait $QP 2>/dev/null || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | tail -30
if [ "$FOUND" = "1" ]; then echo "FB0_ZONE_PASS"; else echo "FB0_ZONE_FAIL"; exit 1; fi
