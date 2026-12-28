#!/usr/bin/env bash
# run_phase1_cube.sh <image.img> <argv0> [args...] — Phase 1 E2E of cube_rs:
# boots easyos KVM with a launcher that creates a SharedRegion for the OCI
# rootfs image, grants it as `cube-image` to cube_rs, opens a `runtime`
# session and calls SOP_RUN with an argv bundle; cube_rs spawns imagefs_rs +
# linuxserver for the container and replies the exit code.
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
EXPECT="${EXPECT:-CUBE_RUNTIME_OK}"
OUT="${CUBE_OUT:-/tmp/cube_phase1_cube}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/embed" "$OUT/w" "$OUT/cuberun"

( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"

build_rs() { # <src> <out> <name> [env LSRV_*...]
  local src="$1" out="$2" name="$3"; shift 3
  local d="$OUT/b_$name"; mkdir -p "$d/src" "$d/.cargo" "$d/vdso" "$d/fastlib"
  case "$src" in /*) cp "$src" "$d/src/main.rs" ;; *) cp "$S/$src" "$d/src/main.rs" ;; esac
  if [ "$name" = "cube" ]; then
    cp "$S/cube_rs/src/"*.rs "$d/src/"
  fi
  if [ "$name" = "linuxserver" ]; then
    cp "$LSRV_SRC/src/vfs.rs" "$LSRV_SRC/src/common.rs" "$d/src/"
    cp "$LSRV_SRC/build.rs" "$d/"
    cp "$LSRV_SRC/vdso/"* "$d/vdso/" 2>/dev/null || true
    cp "$LSRV_SRC/fastlib/"* "$d/fastlib/" 2>/dev/null || true
  fi
  cat > "$d/Cargo.toml" <<CEOF
[package]
name = "$name"
version = "0.1.0"
edition = "2021"
[[bin]]
name = "$name"
path = "src/main.rs"
[dependencies]
easyrt = { path = "$EASYRT" }
$( [ "$name" = "cube" ] && echo 'miniz_oxide = { git = "https://github.com/Frommi/miniz_oxide.git", tag = "0.8.9", default-features = false, features = ["with-alloc"] }
rustls = { version = "0.23.46", default-features = false, features = ["ring", "tls12"] }
ring = { version = "0.17.14", features = ["less-safe-getrandom-custom-or-rdrand"] }
getrandom = { version = "0.2.17", features = ["custom"] }' )
[profile.release]
opt-level = 2
CEOF
  cat > "$d/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
  if [ "$name" = "cube" ]; then
    printf '\n[patch.crates-io]\nring = { path = "%s/third_party/ring" }\n' "$S" >> "$d/Cargo.toml"
    cat > "$d/build.rs" <<'CEOF'
use std::io::Write;
fn arr(b: &[u8]) -> String { format!("&[{}]", b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",")) }
fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let mut f = std::fs::File::create(format!("{}/cube_embed.rs", out)).unwrap();
    writeln!(f, "pub static IMAGEFS_ELF: &[u8] = {};", arr(&std::fs::read(std::env::var("CUBE_IMAGEFS").unwrap()).unwrap())).unwrap();
    writeln!(f, "pub static LINUXSERVER_ELF: &[u8] = {};", arr(&std::fs::read(std::env::var("CUBE_LINUXSERVER").unwrap()).unwrap())).unwrap();
    let vm = std::env::var("CUBE_VMM").ok().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
    writeln!(f, "pub static VMM_ELF: &[u8] = {};", arr(&vm)).unwrap();
}
CEOF
  fi
  ( cd "$d" && env "$@" cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
  cp "$d/target/$TGT/release/$name" "$out"
}

echo "[1/4] building imagefs_rs + linuxserver"
# imagefs_rs is retired: use coreland fs-image
cp /disks/work/easy-os-coreland/target/x86_64-unknown-none/release/fs-image "$OUT/imagefs" 2>/dev/null || true
build_rs "$LSRV_SRC/src/main.rs" "$OUT/linuxserver" linuxserver LSRV_PROG=/bin/sh LSRV_ARGV=/dev/null LSRV_FILES="" LSRV_DIRS=""
[ -x "$OUT/imagefs" ] && [ -x "$OUT/linuxserver" ] || { echo "build failed"; exit 1; }

echo "[2/4] building cube_rs"
build_rs cube_rs/src/main.rs "$OUT/cube" cube CUBE_IMAGEFS="$OUT/imagefs" CUBE_LINUXSERVER="$OUT/linuxserver"
[ -x "$OUT/cube" ] || { echo "cube_rs build failed"; exit 1; }

echo "[3/4] building launcher + argv bundle"
python3 - "$OUT" "$@" <<'PY'
import struct, sys, os
out = sys.argv[1]; argv = sys.argv[2:]
b = struct.pack("<I", len(argv))
for a in argv:
    ab = a.encode(); b += struct.pack("<I", len(ab)) + ab
open(os.path.join(out, "cuberun/argv.bin"), "wb").write(b)
PY
python3 - "$OUT" "$IMG" <<'PY'
import sys, os
out, img = sys.argv[1], sys.argv[2]
def emb(path, name):
    d = open(path, "rb").read()
    return "const %s: &[u8] = &[%s];\n" % (name, ",".join(str(x) for x in d))
open(os.path.join(out, "embed/cube_img.rs"), "w").write(emb(os.path.join(out, "cube"), "CUBE_ELF"))
open(os.path.join(out, "embed/rootfs_img.rs"), "w").write(emb(img, "ROOTFS_IMG"))
open(os.path.join(out, "embed/argv_img.rs"), "w").write(emb(os.path.join(out, "cuberun/argv.bin"), "ARGV_BIN"))
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;
include!("embed/cube_img.rs");
include!("embed/rootfs_img.rs");
include!("embed/argv_img.rs");
fn main() -> ! {
    // Runtime session endpoints: ctl request/reply pair for the caller.
    let ctl_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let rep_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    // Image region handed to cube_rs as `cube-image`.
    let pages = ((ROOTFS_IMG.len() + 4095) / 4096) as u64;
    let rgn = match e::region_create_scatter(pages) { Some(r) => r, None => e::exit(1) };
    let va = match e::region_map(rgn) { Some(v) => v, None => e::exit(1) };
    unsafe { core::ptr::copy_nonoverlapping(ROOTFS_IMG.as_ptr(), va as *mut u8, ROOTFS_IMG.len()); }
    // Spawn cube_rs suspended, wire its capabilities.
    let cpid = match e::spawn_suspended(CUBE_ELF) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(rgn, cpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"cube-image");
    let _ = e::cap_copy_named(ctl_ep, cpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"cube-ctl");
    if let Some(sp) = e::build_startup_page(&[b"cube"], &[], &[]) { let _ = e::map_into(cpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(cpid);
    // Open the runtime session on `cube-ctl`.
    let ctl_id = match e::cap_objid(ctl_ep) { Some(x) => x, None => e::exit(1) };
    let rep_id = match e::cap_objid(rep_ep) { Some(x) => x, None => e::exit(1) };
    let sess = match e::ClientSession::open(ctl_id, rep_id) { Some(s) => s, None => e::exit(1) };
    // Send the argv bundle in a SharedBuffer and call SOP_RUN.
    let buf = match e::SharedBuffer::create(ARGV_BIN.len() + 64) { Some(mut b) => { b.as_mut_slice()[..ARGV_BIN.len()].copy_from_slice(ARGV_BIN); b }, None => e::exit(1) };
    let word = sess.call_buffer(0x101, &[], &buf);
    if word & (1u64 << 63) != 0 {
        e::console_write(b"[cube-run] err "); putn(word & 0xffff_ffff); e::console_write(b"\n");
    } else {
        e::console_write(b"[cube-run] exit="); putn(word); e::console_write(b"\n");
        if word == 0 { e::console_write(b"CUBE_RUNTIME_OK\n"); }
    }
    e::exit(0)
}
fn putn(mut v: u64) {
    let mut b = [0u8; 20]; let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    for i in 0..n { e::console_put(b[n - 1 - i]); }
}
e::easy_entry!(main);
'''
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
[ -x "$OUT/launch" ] || { echo "launcher build failed"; exit 1; }

echo "[4/4] booting easyos KVM"
LOG="$OUT/serial.log"
timeout 60 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 1 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 || true
tr -d '\000\r' < "$LOG" | tail -20
if tr -d '\000\r' < "$LOG" | grep -q "$EXPECT"; then
  echo "PHASE1_CUBE_PASS"
else
  echo "PHASE1_CUBE_FAIL"; exit 1
fi
