#!/usr/bin/env bash
# run_fb0_display.sh — full zero-copy per-zone desktop vertical slice:
#   SharedPages (fb-zone-a[.N]) are simultaneously:
#     1) the zone compositor's framebuffer (zonecomp paints the zone pattern),
#     2) the guest's /dev/fb0 (linuxserver maps the pages into the guest via
#        TCB_MAP_INTO; fb0probe paints pixels through mmap),
#     3) the virtio-gpu resource backing (gpud attaches the same physical
#        pages; displaysrv switches scanout between zone a and b resources).
#   No pixels are copied between layers: after the guest exits, the region/page
#   hash and pixel 0 must show exactly what fb0probe wrote.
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
OUT="${CUBE_OUT:-/tmp/cube_fb0_display}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/w"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
[ -f "$LIB" ] || { echo "no easyrt rlib"; exit 1; }
gcc -static -nostdlib -no-pie -O2 -fno-builtin -fno-stack-protector -Wl,-Ttext-segment=0x8000000000 -Wl,-e,_start -o "$OUT/fb0probe" "$S/tests/fb0_probe.c"
for b in zonecomp gpud displaysrv; do
  rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" \
    -o "$OUT/$b" "$S/desktop_rs/src/bin/$b.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
  [ -x "$OUT/$b" ] || { echo "$b build failed"; exit 1; }
done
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
printf '/\0' > "$OUT/workdir"
( cd "$OUT/w/lsrv" && LSRV_PROG=/bin/fb0probe LSRV_ARGV="$OUT/w/lsrv/argv.bin" LSRV_FILES="/bin/fb0probe=$OUT/fb0probe;/etc/cube/workdir=$OUT/workdir" LSRV_DIRS="/;/bin;/etc;/etc/cube;/tmp;/dev" LSRV_GUEST_ELF="$OUT/fb0probe" cargo build --release --offline 2>&1 | grep -E "^error" -A8 | head -30 || true )
lsrv="$OUT/w/lsrv/target/$TGT/release/linuxserver"
[ -x "$lsrv" ] || { echo "linuxserver build failed"; exit 1; }
python3 - "$OUT" "$lsrv" <<'PY'
import sys, os
out, lsrv = sys.argv[1], sys.argv[2]
def arr(b): return ",".join(str(x) for x in b)
ls = open(lsrv, "rb").read()
zc = open(os.path.join(out, "zonecomp"), "rb").read()
gd = open(os.path.join(out, "gpud"), "rb").read()
ds = open(os.path.join(out, "displaysrv"), "rb").read()
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use easyrt as e;
const LSVR: &[u8] = &[@LS@];
const ZONECOMP: &[u8] = &[@ZC@];
const GPUD: &[u8] = &[@GD@];
const DISPLAYSRV: &[u8] = &[@DS@];
const W: usize = 64;
const H: usize = 48;
fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn putx(v: u64) { e::console_write(b"0x"); let mut st = false; for i in (0..16).rev() { let d = ((v >> (i*4)) & 0xf) as u8; if d != 0 || st || i == 0 { st = true; e::console_put(if d < 10 { b'0' + d } else { b'a' + d - 10 }); } } }
fn pname(zone: u8, idx: usize, out: &mut [u8; 24]) -> usize {
    out[..8].copy_from_slice(b"fb-zone-"); out[8] = zone;
    let mut nl = 9usize;
    if idx > 0 { out[nl] = b'.'; nl += 1; let mut v = idx; let mut d = [0u8; 8]; let mut dn = 0usize; while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; } for k in (0..dn).rev() { out[nl] = d[k]; nl += 1; } }
    nl
}
fn main() -> ! {
    e::console_write(b"[fbd] launcher up\n");
    // Create 3 SharedPages per zone and name them fb-zone-<c>[.N].
    let mut pages = [[usize::MAX; 3]; 2];
    for z in 0..2usize {
        for p in 0..3usize {
            let sp = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
            pages[z][p] = sp;
            if let Some(va) = e::map_shared(sp) { for b in e::slice_at_mut(va, 4096).iter_mut() { *b = 0; } }
        }
    }
    // 1) zone compositors paint each zone's SharedPage framebuffer.
    for z in 0..2usize {
        let letter = b'a' + z as u8;
        let zpid = match e::spawn_suspended_chunks(ZONECOMP, 1) { Some(p) => p, None => e::exit(1) };
        for p in 0..3usize {
            let mut nm = [0u8; 24]; let nl = pname(letter, p, &mut nm);
            let _ = e::cap_copy_named(pages[z][p], zpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, &nm[..nl]);
        }
        let arg = [letter];
        if let Some(sp) = e::build_startup_page(&[&arg], &[], &[]) { let _ = e::map_into(zpid as usize, sp, e::STARTUP_VA); }
        let _ = e::start_task(zpid);
        if e::wait(zpid) != 0 { e::console_write(b"[fbd] COMP_FAIL\n"); e::exit(1); }
    }
    // 2) gpud (only task with the GPU device) + displaysrv front-end.
    let gpu_dev = {
        let mut found = usize::MAX; let mut i = 0u64;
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
    if gpu_dev == usize::MAX { e::console_write(b"[fbd] no virtio-gpu\n"); e::exit(1); }
    let gpid = match e::spawn_suspended_chunks(GPUD, 1) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(gpu_dev, gpid as usize, e::CAP_READ | e::CAP_WRITE, b"gpu-device");
    if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
        let _ = e::cap_copy_named(q, gpid as usize, e::CAP_READ | e::CAP_WRITE, b"gpu-queue");
    }
    // Give gpud READ on every zone SharedPage so it can resolve them by name
    // (fb-zone-<letter>[.N]) when building resource backings.
    for z in 0..2usize {
        let letter = b'a' + z as u8;
        for p in 0..3usize {
            let mut nm = [0u8; 24]; let nl = pname(letter, p, &mut nm);
            let _ = e::cap_copy_named(pages[z][p], gpid as usize, e::CAP_READ, &nm[..nl]);
        }
    }
    let greq = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let grep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let _ = e::cap_copy_named(greq, gpid as usize, e::CAP_RECV, b"gpud-req-recv");
    let _ = e::cap_copy_named(grep, gpid as usize, e::CAP_SEND, b"gpud-rep-send");
    if let Some(sp) = e::build_startup_page(&[b"gpud"], &[], &[]) { let _ = e::map_into(gpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(gpid);
    e::sleep(20);
    let dpid = match e::spawn_suspended_chunks(DISPLAYSRV, 1) { Some(p) => p, None => e::exit(1) };
    for z in 0..2usize {
        let letter = b'a' + z as u8;
        for p in 0..3usize {
            let mut nm = [0u8; 24]; let nl = pname(letter, p, &mut nm);
            let _ = e::cap_copy_named(pages[z][p], dpid as usize, e::CAP_READ, &nm[..nl]);
        }
    }
    let _ = e::cap_copy_named(greq, dpid as usize, e::CAP_SEND, b"gpud-req-send");
    let _ = e::cap_copy_named(grep, dpid as usize, e::CAP_RECV, b"gpud-rep-recv");
    let dreq = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let drep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let _ = e::cap_copy_named(dreq, dpid as usize, e::CAP_RECV, b"display-req-recv");
    let _ = e::cap_copy_named(drep, dpid as usize, e::CAP_SEND, b"display-rep-send");
    let bn = b"virtio-gpu"; let wb = b"64"; let hb = b"48"; let la = b"a"; let lb = b"b";
    if let Some(sp) = e::build_startup_page(&[b"displaysrv", bn, wb, hb, la, lb], &[], &[]) { let _ = e::map_into(dpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(dpid);
    let req_id = e::cap_objid(dreq).unwrap_or(0);
    let rep_id = e::cap_objid(drep).unwrap_or(0);
    e::sleep(30);
    e::console_write(b"[fbd] 30 ticks\n");
    // 3) guest via linuxserver: /dev/fb0 = zone a's SharedPages (same pages!),
    //    fb0probe mmaps and paints them, overwriting zonecomp's pattern.
    e::console_write(b"[fbd] spawning lsrv\n");
    let lpid = match e::spawn_suspended(LSVR) { Some(p) => p, None => { e::console_write(b"[fbd] lsrv spawn fail\n"); e::exit(1) } };
    for p in 0..3usize {
        let mut nm = [0u8; 16]; nm[..7].copy_from_slice(b"fb0-buf");
        let mut nl = 7usize;
        if p > 0 { nm[nl] = b'.'; nl += 1; nm[nl] = b'0' + p as u8; nl += 1; }
        let _ = e::cap_copy_named(pages[0][p], lpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, &nm[..nl]);
    }
    let wenv = b"FB0_W=64"; let henv = b"FB0_H=48";
    if let Some(sp) = e::build_startup_page(&[b"linuxserver"], &[wenv, henv], &[]) { let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(lpid);
    let code = e::wait(lpid);
    e::console_write(b"[fbd] guest exit="); putn(code as u64); e::console_write(b"\n");
    // 4) check the shared pages: pixel 0 must be what the guest wrote (0xff123456),
    //    i.e. guest -> /dev/fb0 -> same SharedPages -> GPU resource backing.
    let va0 = match e::map_shared(pages[0][0]) { Some(v) => v, None => e::exit(1) };
    let d = e::slice_at(va0, 16);
    let px0 = u32::from_le_bytes([d[0], d[1], d[2], d[3]]);
    let mut h: u64 = 1469598103934665603;
    for p in 0..3usize {
        if let Some(va) = e::map_shared(pages[0][p]) {
            for &b in e::slice_at(va, 4096) { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
        }
    }
    e::console_write(b"[fbd] shared page px0="); putx(px0 as u64); e::console_write(b" hash="); putx(h); e::console_write(b"\n");
    // switch scanout and confirm the GPU sees the resources created from pages
    let mut ok = code == 0 && px0 == 0xff12_3456;
    for &(z, label) in [(0u64, b"show a" as &[u8]), (1, b"show b"), (0, b"show a")].iter() {
        e::send(req_id, z);
        let r = e::recv(rep_id);
        e::console_write(b"[fbd] "); e::console_write(label); e::console_write(b" -> res="); putn(r); e::console_write(b"\n");
        if r != z + 1 { ok = false; }
    }
    if ok { e::console_write(b"FB0_DISPLAY_OK\n"); e::exit(0); }
    e::console_write(b"FB0_DISPLAY_FAIL\n"); e::exit(1)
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
src = src.replace("@LS@", arr(ls)).replace("@ZC@", arr(zc)).replace("@GD@", arr(gd)).replace("@DS@", arr(ds))
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -20 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }
LOG="$OUT/serial.log"
( timeout 110 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 512M -nographic -no-reboot -global virtio-mmio.force-legacy=false -device virtio-gpu-device -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 ) &
QP=$!
FOUND=0
for _ in $(seq 1 100); do
  sleep 1
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "FB0_DISPLAY_OK"; then FOUND=1; break; fi
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "FB0_DISPLAY_FAIL\|COMP_FAIL"; then break; fi
  kill -0 $QP 2>/dev/null || break
done
kill $QP 2>/dev/null || true; pkill -P $QP 2>/dev/null || true; wait $QP 2>/dev/null || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | tail -35
if [ "$FOUND" = "1" ]; then echo "FB0_DISPLAY_PASS"; else echo "FB0_DISPLAY_FAIL"; exit 1; fi
