#!/usr/bin/env bash
# run_phase1_image.sh <image.img> <argv0> [args...] — boot easyos KVM with
# imagefs_rs serving <image.img> (an imported OCI rootfs) and linuxserver
# running the given command from the image (external rootfs, not embedded).
# Env: EXPECT (substring expected in serial output), EASY_KERNEL, EASYRT.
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
IMG="${1:?image}"; shift
ARGV=("$@")
OUT="${CUBE_OUT:-/tmp/cube_phase1_run}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
EXPECT="${EXPECT:-CUBE_E2E_OK}"
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/embed" "$OUT/w"

( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"

rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/imagefs" "$S/imagefs_rs/src/main.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
[ -x "$OUT/imagefs" ] || { echo "imagefs build failed"; exit 1; }

cp "$LSRV_SRC/build.rs" "$OUT/w/build.rs"
cp "$LSRV_SRC/src/main.rs" "$LSRV_SRC/src/vfs.rs" "$LSRV_SRC/src/common.rs" "$OUT/w/"
mkdir -p "$OUT/w/vdso" "$OUT/w/fastlib" "$OUT/w/.cargo"
cp "$LSRV_SRC/vdso/"* "$OUT/w/vdso/" 2>/dev/null || true
cp "$LSRV_SRC/fastlib/"* "$OUT/w/fastlib/" 2>/dev/null || true
cat > "$OUT/w/Cargo.toml" <<CEOF
[package]
name = "linuxserver"
version = "0.1.0"
edition = "2021"
build = "build.rs"
[[bin]]
name = "linuxserver"
path = "main.rs"
[dependencies]
easyrt = { path = "$EASYRT" }
[profile.release]
opt-level = 2
CEOF
cat > "$OUT/w/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
# command override for linuxserver (NUL-separated argv)
: > "$OUT/cmd"; for a in "${ARGV[@]}"; do printf '%s\0' "$a" >> "$OUT/cmd"; done
( cd "$OUT/w" && LSRV_PROG=/bin/sh LSRV_ARGV=/dev/null LSRV_FILES="" LSRV_DIRS="" LSRV_CMD="$OUT/cmd" cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
LSO="$OUT/w/target/$TGT/release/linuxserver"
[ -x "$LSO" ] || { echo "linuxserver build failed"; exit 1; }

python3 - "$OUT/imagefs" "$IMG" "$OUT/launch.rs" <<'PY'
import sys
fs=open(sys.argv[1],"rb").read(); img=open(sys.argv[2],"rb").read()
src='''#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;
include!("embed/IMAGEFS_ELF.rs");
include!("embed/LINUXSERVER_ELF.rs");
include!("embed/ROOTFS_IMG.rs");
fn main() -> ! {
    let fs_open = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let pages = ((ROOTFS_IMG.len() + 4095) / 4096) as u64;
    let rgn = match e::region_create_scatter(pages) { Some(r) => r, None => e::exit(1) };
    let va = match e::region_map(rgn) { Some(v) => v, None => e::exit(1) };
    // SAFETY: single-threaded launcher copying the compile-time image into its region.
    unsafe { core::ptr::copy_nonoverlapping(ROOTFS_IMG.as_ptr(), va as *mut u8, ROOTFS_IMG.len()); }
    let fpid = match e::spawn_suspended_chunks(IMAGEFS_ELF, 1) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(rgn, fpid as usize, e::CAP_READ | e::CAP_WRITE, b"cube-image");
    let _ = e::cap_copy_named(fs_open, fpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"fs-open");
    if let Some(sp) = e::build_startup_page(&[b"imagefs"], &[], &[]) { let _ = e::map_into(fpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(fpid);
    let lpid = match e::spawn_suspended(LINUXSERVER_ELF) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(fs_open, lpid as usize, e::CAP_SEND, b"fs-open-send");
    if let Some(sp) = e::build_startup_page(&[b"linuxserver"], &[], &[]) { let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(lpid);
    let code = e::wait(lpid);
    e::exit(if code == 0 { 0 } else { 1 })
}
e::easy_entry!(main);
'''
open(sys.argv[3],"w").write(src)
PY
mkdir -p "$OUT/embed"
for pair in "$OUT/imagefs IMAGEFS_ELF" "$LSO LINUXSERVER_ELF" "$IMG ROOTFS_IMG"; do
  set -- $pair
  python3 - "$1" "$OUT/embed/$2.rs" "$2" <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
done
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
[ -x "$OUT/launch" ] || { echo "launcher build failed"; exit 1; }

LOG="$OUT/serial.log"
timeout 60 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 1 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 || true
tr -d '\000\r' < "$LOG" | tail -20
if tr -d '\000\r' < "$LOG" | grep -q "$EXPECT"; then
  echo "PHASE1_IMAGE_PASS"
else
  echo "PHASE1_IMAGE_FAIL"; exit 1
fi
