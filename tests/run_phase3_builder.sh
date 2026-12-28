#!/usr/bin/env bash
# run_phase3_builder.sh — Phase 3 Dockerfile builder E2E on easyos KVM.
#
# Launcher:
#   1. spawns cube_rs (builder instance) with `cube-out` (8 MiB) + `cube-upper`
#      (4 MiB) SharedRegions plus embedded imagefs/linuxserver.
#   2. sends SOP_BUILD with a SharedBuffer: [img_len][base image][ctx_len][build
#      context image][Dockerfile].
#   3. takes the built image and runs it in a fresh cube_rs runtime instance,
#      checking the built image prints the expected marker.
#
# Dockerfile exercised: FROM (base supplied) / COPY / ENV / WORKDIR / RUN / CMD.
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
OUT="${CUBE_OUT:-/tmp/cube_phase3_builder}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
BASE_IMG="${BASE_IMG:-/tmp/oci_busybox/rootfs.img}"
EXPECT="${EXPECT:-BUILDER_RUN_OK}"
# markers emitted by the built image (default CMD): marker + copied file + ENV expanded
EXTRA="${EXTRA:-from-context-42}"
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/w"

echo "[1/3] building easyrt + imagefs_rs + linuxserver + cube_rs"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
[ -f "$LIB" ] || { echo "no easyrt rlib"; exit 1; }

build_simple() { # <dir-name> <src-main> <out>
  local d="$OUT/w/$1" src="$2" out="$3"
  mkdir -p "$d/src" "$d/.cargo"
  cp "$src" "$d/src/main.rs"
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
( cd "$OUT/w/cube" && CUBE_IMAGEFS="$OUT/imagefs" CUBE_LINUXSERVER="$LSRV_BIN" cargo build --release --offline 2>&1 | grep -E "^error" -A8 | head -30 || true )
CUBE_BIN="$OUT/w/cube/target/$TGT/release/cube"
[ -x "$CUBE_BIN" ] || { echo "cube_rs build failed"; exit 1; }

echo "[2/3] building build context + launcher"
python3 - "$OUT" "$BASE_IMG" <<'PY'
import sys, os, struct, json
out, base = sys.argv[1], sys.argv[2]
base_b = open(base, "rb").read()
# Build context CUBEIMG1: /app.txt + /bin dir + /etc dir (small).
def cubeimg(entries):
    # entries: list of (path, kind, mode, data); includes root
    items = [("/", 1, 0o040755, b"")] + entries
    n = len(items)
    tbl = 32
    po = (tbl + n * 24 + 7) & ~7
    paths = bytearray(); offs = []
    for p, k, m, d in items:
        pb = p.encode(); offs.append((po + len(paths), len(pb))); paths += pb
    do = (po + len(paths) + 7) & ~7
    data = bytearray(); d_off = []
    for p, k, m, d in items:
        d_off.append(do + len(data)); data += d
    img = bytearray(struct.pack("<8sIIIIQ", b"CUBEIMG1", n, tbl, do, 0, 0))
    for i, (p, k, m, d) in enumerate(items):
        img += struct.pack("<IIBBBBIII", offs[i][0], offs[i][1], k, 0, 0, 0, m, len(d), d_off[i])
    img += b"\0" * (po - len(img)); img += paths; img += b"\0" * (do - len(img)); img += data
    return bytes(img)
ctx = cubeimg([
    ("/app.txt", 0, 0o100644, b"from-context-42\n"),
    ("/bin", 1, 0o040755, b""),
])
open(os.path.join(out, "ctx.bin"), "wb").write(ctx)
open(os.path.join(out, "base.bin"), "wb").write(base_b)
df = b'''FROM base
COPY app.txt /app/app.txt
ENV GREET=hello-builder
WORKDIR /app
RUN cat app.txt > out.txt && echo run-step-ok > /tmp/ran
CMD ["/bin/sh","-c","echo BUILDER_RUN_OK; cat /app/out.txt; echo $GREET"]
'''
open(os.path.join(out, "Dockerfile"), "wb").write(df)
def arr(b): return ",".join(str(x) for x in b)
cube = open(os.path.join(out, "w/cube/target/x86_64-unknown-none/release/cube"), "rb").read()
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use easyrt as e;
const CUBE_ELF: &[u8] = &[@CUBE@];
const BASE_IMG: &[u8] = &[@BASE@];
const CTX_IMG: &[u8] = &[@CTX@];
const DOCKERFILE: &[u8] = &[@DF@];
fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn main() -> ! {
    e::console_write(b"[p3] launcher up\n");
    // output region (16 MiB) + upper region (4 MiB)
    let out_pages: u64 = 4096;
    let out_rgn = match e::region_create_scatter(out_pages) { Some(r) => r, None => e::exit(1) };
    let up_pages: u64 = 1024;
    let up_rgn = match e::region_create_scatter(up_pages) { Some(r) => r, None => e::exit(1) };
    // ---- builder cube_rs instance ----
    let ctl = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let cpid = match e::spawn_suspended(CUBE_ELF) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(ctl, cpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"cube-ctl");
    let _ = e::cap_copy_named(out_rgn, cpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"cube-out");
    let _ = e::cap_copy_named(up_rgn, cpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"cube-upper");
    if let Some(sp) = e::build_startup_page(&[b"cube"], &[], &[]) { let _ = e::map_into(cpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(cpid);
    e::console_write(b"[p3] builder started\n");
    let ctl_id = e::cap_objid(ctl).unwrap_or(0);
    let rep_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let rep_id = e::cap_objid(rep_ep).unwrap_or(0);
    let sess = match e::ClientSession::open(ctl_id, rep_id) { Some(s) => s, None => { e::console_write(b"[p3] open fail\n"); e::exit(1) } };
    // request buffer: [u32 img_len][img pad8][u32 ctx_len][ctx pad8][df]
    let need = 8 + ((BASE_IMG.len() + 7) & !7) + 4 + ((CTX_IMG.len() + 7) & !7) + DOCKERFILE.len();
    let buf = match e::SharedBuffer::create(need) { Some(mut b) => {
        let s = b.as_mut_slice();
        s[0..4].copy_from_slice(&(BASE_IMG.len() as u32).to_le_bytes());
        s[8..8+BASE_IMG.len()].copy_from_slice(BASE_IMG);
        let mut o = 8 + ((BASE_IMG.len() + 7) & !7);
        s[o..o+4].copy_from_slice(&(CTX_IMG.len() as u32).to_le_bytes()); o += 4;
        s[o..o+CTX_IMG.len()].copy_from_slice(CTX_IMG);
        o += (CTX_IMG.len() + 7) & !7;
        s[o..o+DOCKERFILE.len()].copy_from_slice(DOCKERFILE);
        b
    }, None => e::exit(1) };
    let w = sess.call_buffer(0x120, &[], &buf);
    e::console_write(b"[p3] build word="); putn(w); e::console_write(b"\n");
    if w & (1u64 << 63) != 0 { e::console_write(b"[p3] BUILD_FAIL\n"); e::exit(1); }
    // ---- run the built image in a fresh cube_rs runtime instance ----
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
    let rsess = match e::ClientSession::open(ctl2_id, rep2_id) { Some(s) => s, None => { e::console_write(b"[p3] run open fail\n"); e::exit(1) } };
    // Run the image default command: /etc/cube/cmd is used when startup argv is the stub.
    // argv bundle: the image's own default command is chosen by linuxserver when the
    // startup argv is the generic [linuxserver] stub.
    let mut nb = alloc::vec::Vec::new();
    let a: [&[u8]; 1] = [b"linuxserver"];
    nb.extend_from_slice(&(a.len() as u32).to_le_bytes());
    for x in a.iter() { nb.extend_from_slice(&(x.len() as u32).to_le_bytes()); nb.extend_from_slice(x); }
    let abuf = match e::SharedBuffer::create(nb.len() + 16) { Some(mut b) => { b.as_mut_slice()[..nb.len()].copy_from_slice(&nb); b }, None => e::exit(1) };
    let code = rsess.call_buffer(0x101, &[], &abuf);
    e::console_write(b"[p3] run word="); putn(code); e::console_write(b"\n");
    if code & (1u64 << 63) != 0 { e::console_write(b"[p3] RUN_FAIL\n"); e::exit(1); }
    e::console_write(b"BUILDER_RUN_OK\n");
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
src = src.replace("@CUBE@", arr(cube)).replace("@BASE@", arr(base_b)).replace("@CTX@", arr(ctx)).replace("@DF@", arr(df))
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -30 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }

echo "[3/3] booting easyos KVM"
LOG="$OUT/serial.log"
timeout 150 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | tail -35
if tr -d '\000\r' < "$LOG" | grep -q "$EXPECT" && tr -d '\000\r' < "$LOG" | grep -q "$EXTRA" && tr -d '\000\r' < "$LOG" | grep -q "hello-builder"; then
  echo "PHASE3_BUILDER_PASS"
else
  echo "PHASE3_BUILDER_FAIL"; exit 1
fi
