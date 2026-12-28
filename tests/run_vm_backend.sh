#!/usr/bin/env bash
# run_vm_backend.sh — VM runtime backend E2E on easyos KVM:
#   Zonefile with OS generic / RUNTIME vm / KERNEL /boot/gk / INITRD /boot/initrd.
#   The builder packs the guest kernel blob into the image; cube_rs SOP_RUN
#   dispatches runtime=vm to the ring-3 vmm_rs backend (embedded as CUBE_VMM),
#   which stages the kernel at GPA 0x100000, enters VMX and runs the guest.
#   Passes when the guest's COM1 output "VM_GUEST_OK" appears.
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
OUT="${CUBE_OUT:-/tmp/cube_vm_backend}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
EXPECT="${EXPECT:-VM_GUEST_OK}"
VMM_SRC="${VMM_SRC:-${EASYRT%/easyrt}/easy-os-servers/vmm_rs/src/main.rs}"
MANIFEST_SRC="${MANIFEST_SRC:-/root/easy-os-userland/manifest/src/lib.rs}"
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/w" "$OUT/embed"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
[ -f "$LIB" ] || { echo "no easyrt rlib"; exit 1; }
# Guest kernel blob: flat binary linked at 0x100000.
gcc -c -nostdlib -o "$OUT/vm_guest.o" "$S/tests/vm_guest.S" 2>&1 | head -5
ld -Ttext=0x100000 --oformat binary -o "$OUT/vm_guest.bin" "$OUT/vm_guest.o" 2>&1 | head -5
ls -la "$OUT/vm_guest.bin"
# Build vmm_rs (embedded as CUBE_VMM) from the easyos servers tree if present.
VMM_BIN=""
if [ -f "$VMM_SRC" ]; then
  mkdir -p "$OUT/w/vmm/src" "$OUT/w/vmm/.cargo" "$OUT/w/vmm/manifest/src"
  cp "$VMM_SRC" "$OUT/w/vmm/src/main.rs"
  cp "${MANIFEST_SRC:?MANIFEST_SRC required with VMM_SRC}" "$OUT/w/vmm/manifest/src/lib.rs"
  cat > "$OUT/w/vmm/manifest/Cargo.toml" <<EOF
[package]
name = "manifest"
version = "0.1.0"
edition = "2021"
EOF
  cat > "$OUT/w/vmm/Cargo.toml" <<CEOF
[package]
name = "vmm"
version = "0.1.0"
edition = "2021"
[[bin]]
name = "vmm"
path = "src/main.rs"
[dependencies]
easyrt = { path = "$EASYRT" }
manifest = { path = "manifest" }
[profile.release]
opt-level = 2
CEOF
  cat > "$OUT/w/vmm/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
  ( cd "$OUT/w/vmm" && cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
  VMM_BIN="$OUT/w/vmm/target/$TGT/release/vmm"
fi
build_simple() {
  local d="$OUT/w/$1" src="$2" out="$3"
  mkdir -p "$d/src" "$d/.cargo"; cp "$src" "$d/src/main.rs"
  cat > "$d/Cargo.toml" <<CEOF
[package]
name = "$1"
version = "0.1.0"
edition = "2021"
[[bin]]
name = "$1"
path = "src/main.rs"
[dependencies]
easyrt = { path = "$EASYRT" }
[profile.release]
opt-level = 2
CEOF
  cat > "$d/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
  ( cd "$d" && cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
  cp "$d/target/$TGT/release/$1" "$out"
}
# imagefs_rs is retired: use coreland fs-image
cp /disks/work/easy-os-coreland/target/x86_64-unknown-none/release/fs-image "$OUT/imagefs" 2>/dev/null || true
[ -x "$OUT/imagefs" ] || { echo "imagefs build failed"; exit 1; }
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
( cd "$OUT/w/lsrv" && LSRV_PROG=/bin/sh LSRV_ARGV=/dev/null LSRV_FILES="" LSRV_DIRS="" cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
LSRV_BIN="$OUT/w/lsrv/target/$TGT/release/linuxserver"
[ -x "$LSRV_BIN" ] || { echo "linuxserver build failed"; exit 1; }
mkdir -p "$OUT/w/cube/src" "$OUT/w/cube/.cargo"
cp "$S/cube_rs/src/"*.rs "$OUT/w/cube/src/"
cat > "$OUT/w/cube/Cargo.toml" <<CEOF
[package]
name = "cube"
version = "0.1.0"
edition = "2021"
[[bin]]
name = "cube"
path = "src/main.rs"
[dependencies]
easyrt = { path = "$EASYRT" }
miniz_oxide = { git = "https://github.com/Frommi/miniz_oxide.git", tag = "0.8.9", default-features = false, features = ["with-alloc"] }
rustls = { version = "0.23.46", default-features = false, features = ["ring", "tls12"] }
ring = { version = "0.17.14", features = ["less-safe-getrandom-custom-or-rdrand"] }
getrandom = { version = "0.2.17", features = ["custom"] }
[profile.release]
opt-level = 2
CEOF
if [ "$(grep -c 'name = "cube"' "$OUT/w/cube/Cargo.toml" 2>/dev/null || echo 0)" != "0" ] && [ "$(basename "$OUT/w/cube")" != "ctl" ]; then
  printf '\n[patch.crates-io]\nring = { path = "%s/third_party/ring" }\n' "$S" >> "$OUT/w/cube/Cargo.toml"
fi
cat > "$OUT/w/cube/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
cat > "$OUT/w/cube/build.rs" <<'CEOF'
use std::io::Write;
fn arr(b: &[u8]) -> String { format!("&[{}]", b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",")) }
fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let mut f = std::fs::File::create(format!("{}/cube_embed.rs", out)).unwrap();
    let im = std::fs::read(std::env::var("CUBE_IMAGEFS").unwrap()).unwrap();
    let ls = std::fs::read(std::env::var("CUBE_LINUXSERVER").unwrap()).unwrap();
    writeln!(f, "pub static IMAGEFS_ELF: &[u8] = {};", arr(&im)).unwrap();
    writeln!(f, "pub static LINUXSERVER_ELF: &[u8] = {};", arr(&ls)).unwrap();
    let vm = std::env::var("CUBE_VMM").ok().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
    writeln!(f, "pub static VMM_ELF: &[u8] = {};", arr(&vm)).unwrap();
}
CEOF
( cd "$OUT/w/cube" && CUBE_IMAGEFS="$OUT/imagefs" CUBE_LINUXSERVER="$LSRV_BIN" CUBE_VMM="$VMM_BIN" cargo build --release --offline 2>&1 | grep -E "^error" -A8 | head -30 || true )
CUBE_BIN="$OUT/w/cube/target/$TGT/release/cube"
[ -x "$CUBE_BIN" ] || { echo "cube_rs build failed"; exit 1; }

python3 - "$OUT" "$CUBE_BIN" <<'PY'
import sys, os, struct
out, cube = sys.argv[1], sys.argv[2]
def cubeimg(entries):
    items = [("/", 1, 0o040755, b"")] + entries
    n = len(items); tbl = 32; po = (tbl + n*24 + 7) & ~7
    paths = bytearray(); offs = []
    for p, k, m, d in items:
        pb = p.encode(); offs.append((po + len(paths), len(pb))); paths += pb
    do = (po + len(paths) + 7) & ~7
    data = bytearray(); d_off = []
    for p, k, m, d in items: d_off.append(do + len(data)); data += d
    img = bytearray(struct.pack("<8sIIIIQ", b"CUBEIMG1", n, tbl, do, 0, 0))
    for i, (p, k, m, d) in enumerate(items):
        img += struct.pack("<IIBBBBIII", offs[i][0], offs[i][1], k, 0, 0, 0, m, len(d), d_off[i])
    img += b"\0" * (po - len(img)); img += paths; img += b"\0" * (do - len(img)); img += data
    return bytes(img)
gk = open(os.path.join(out, "vm_guest.bin"), "rb").read()
ctx = cubeimg([("/boot", 1, 0o040755, b""), ("/boot/gk", 0, 0o100644, gk)])
open(os.path.join(out, "ctx.bin"), "wb").write(ctx)
zf = b"""ZONEFILE 0.1
OS generic
RUNTIME vm
ARCH amd64
COPY boot/gk /boot/gk
KERNEL /boot/gk
KERNEL_ARGS console=ttyS0
""".rstrip()
open(os.path.join(out, "Zonefile"), "wb").write(zf)
def arr(b): return ",".join(str(x) for x in b)
cube_b = open(cube, "rb").read()
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use easyrt as e;
const CUBE_ELF: &[u8] = &[@CUBE@];
const CTX_IMG: &[u8] = &[@CTX@];
const ZONEFILE: &[u8] = &[@ZF@];
fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn main() -> ! {
    e::console_write(b"[vm] launcher up\n");
    let out_pages: u64 = 2048;
    let out_rgn = match e::region_create_scatter(out_pages) { Some(r) => r, None => e::exit(1) };
    let up_pages: u64 = 256;
    let up_rgn = match e::region_create_scatter(up_pages) { Some(r) => r, None => e::exit(1) };
    let ctl = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let cpid = match e::spawn_suspended(CUBE_ELF) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(ctl, cpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"cube-ctl");
    let _ = e::cap_copy_named(out_rgn, cpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"cube-out");
    let _ = e::cap_copy_named(up_rgn, cpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"cube-upper");
    if let Some(sp) = e::build_startup_page(&[b"cube"], &[], &[]) { let _ = e::map_into(cpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(cpid);
    let ctl_id = e::cap_objid(ctl).unwrap_or(0);
    let rep_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let rep_id = e::cap_objid(rep_ep).unwrap_or(0);
    let sess = match e::ClientSession::open(ctl_id, rep_id) { Some(s) => s, None => { e::console_write(b"[vm] open fail\n"); e::exit(1) } };
    let need = 8 + 4 + ((CTX_IMG.len() + 7) & !7) + ZONEFILE.len() + 64;
    let buf = match e::SharedBuffer::create(need) { Some(mut b) => {
        let s = b.as_mut_slice();
        s[0..4].copy_from_slice(&0u32.to_le_bytes());
        s[8..12].copy_from_slice(&(CTX_IMG.len() as u32).to_le_bytes());
        s[12..12+CTX_IMG.len()].copy_from_slice(CTX_IMG);
        let mut o = 12 + ((CTX_IMG.len() + 7) & !7);
        s[o..o+ZONEFILE.len()].copy_from_slice(ZONEFILE);
        b
    }, None => e::exit(1) };
    let w = sess.call_buffer(0x120, &[], &buf);
    e::console_write(b"[vm] build word="); putn(w); e::console_write(b"\n");
    if w & (1u64 << 63) != 0 { e::console_write(b"[vm] BUILD_FAIL\n"); e::exit(1); }
    let ctl2 = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let cpid2 = match e::spawn_suspended(CUBE_ELF) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(ctl2, cpid2 as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"cube-ctl");
    let _ = e::cap_copy_named(out_rgn, cpid2 as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"cube-image");
    if let Some(sp) = e::build_startup_page(&[b"cube"], &[], &[]) { let _ = e::map_into(cpid2 as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(cpid2);
    e::sleep(30);
    let ctl2_id = e::cap_objid(ctl2).unwrap_or(0);
    let rep2_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let rep2_id = e::cap_objid(rep2_ep).unwrap_or(0);
    let rsess = match e::ClientSession::open(ctl2_id, rep2_id) { Some(s) => s, None => { e::console_write(b"[vm] run open fail\n"); e::exit(1) } };
    let a: [&[u8]; 1] = [b"zone"];
    let mut nb = alloc::vec::Vec::new();
    nb.extend_from_slice(&(a.len() as u32).to_le_bytes());
    for x in a.iter() { nb.extend_from_slice(&(x.len() as u32).to_le_bytes()); nb.extend_from_slice(x); }
    let abuf = match e::SharedBuffer::create(nb.len() + 16) { Some(mut b) => { b.as_mut_slice()[..nb.len()].copy_from_slice(&nb); b }, None => e::exit(1) };
    let code = rsess.call_buffer(0x101, &[], &abuf);
    e::console_write(b"[vm] run word="); putn(code); e::console_write(b"\n");
    if code & (1u64 << 63) != 0 { e::console_write(b"[vm] RUN_FAIL\n"); e::exit(1); }
    e::console_write(b"VM_BACKEND_OK\n");
    e::exit(0)
}
struct Bump;
static mut HEAP: [u8; 8 << 20] = [0; 8 << 20];
static NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
unsafe impl core::alloc::GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        let base = core::ptr::addr_of_mut!(HEAP) as *mut u8;
        let cur = NEXT.load(core::sync::atomic::Ordering::Relaxed);
        let aligned = (cur + layout.align() - 1) & !(layout.align() - 1);
        let end = aligned + layout.size();
        if end > (8 << 20) { return core::ptr::null_mut(); }
        NEXT.store(end, core::sync::atomic::Ordering::Relaxed);
        base.add(aligned)
    }
    unsafe fn dealloc(&self, _p: *mut u8, _l: core::alloc::Layout) {}
}
#[global_allocator]
static ALLOC: Bump = Bump;
e::easy_entry!(main);
'''
src = src.replace("@CUBE@", arr(cube_b)).replace("@CTX@", arr(ctx)).replace("@ZF@", arr(zf))
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -20 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }
LOG="$OUT/serial.log"
( timeout 110 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host,+vmx -smp 2 -m 512M -nographic -no-reboot -global virtio-mmio.force-legacy=false -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 ) &
QP=$!
FOUND=0
for _ in $(seq 1 100); do
  sleep 1
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "$EXPECT"; then FOUND=1; break; fi
  grep -q "RUN_FAIL\|BUILD_FAIL" "$LOG" 2>/dev/null && break
  kill -0 $QP 2>/dev/null || break
done
kill $QP 2>/dev/null || true; pkill -P $QP 2>/dev/null || true; wait $QP 2>/dev/null || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | tail -25
if [ "$FOUND" = "1" ]; then
  echo "VM_BACKEND_PASS"
else
  echo "VM_BACKEND_FAIL"; exit 1
fi
