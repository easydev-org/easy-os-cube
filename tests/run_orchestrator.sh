#!/usr/bin/env bash
# run_orchestrator.sh — O0/O1 orchestrator E2E on easyos KVM:
#   The launcher grants cube-image to a cube_rs instance and calls the
#   orchestrator session:
#     SOP_ORCH_APPLY (0x130) template: replicas=2 + argv of a short-lived busybox
#         service (`echo REPLICA_UP; sleep 1; echo REPLICA_DOWN; exit 0`)
#     * O0: 2 replicas are spawned and run concurrently
#     * O1: when a replica exits it is restarted (self-heal), so REPLICA_UP /
#         REPLICA_DOWN repeat and the status reports restarts > 0
#     SOP_ORCH_STATUS (0x131) reports desired/running/restarts
#     SOP_ORCH_STOP (0x132) stops all replicas
#   Passes when the serial log shows several REPLICA_UP cycles and the status
#   shows desired=2, running=2, restarts>=2.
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
OUT="${CUBE_OUT:-/tmp/cube_orchestrator}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
IMG="${IMG:-/tmp/oci_busybox/rootfs.img}"
EXPECT="${EXPECT:-ORCH_REPLICAS_OK}"
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/w" "$OUT/embed"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
[ -f "$LIB" ] || { echo "no easyrt rlib"; exit 1; }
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
( cd "$OUT/w/cube" && CUBE_IMAGEFS="$OUT/imagefs" CUBE_LINUXSERVER="$LSRV_BIN" cargo build --release --offline 2>&1 | grep -E "^error" -A8 | head -30 || true )
CUBE_BIN="$OUT/w/cube/target/$TGT/release/cube"
[ -x "$CUBE_BIN" ] || { echo "cube_rs build failed"; exit 1; }

python3 - "$OUT" "$IMG" "$CUBE_BIN" <<'PY'
import sys, os, struct
out, img, cube = sys.argv[1], sys.argv[2], sys.argv[3]
img_b = open(img, "rb").read()
cube_b = open(cube, "rb").read()
# template buffer: [u32 replicas][u32 argc][u32 len][bytes]...
argv = [b"/bin/sh", b"-c", b"echo REPLICA_UP; sleep 1; echo REPLICA_DOWN; exit 0"]
tpl = struct.pack("<II", 2, len(argv))
for a in argv:
    tpl += struct.pack("<I", len(a)) + a
def arr(b): return ",".join(str(x) for x in b)
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use easyrt as e;
const CUBE_ELF: &[u8] = &[@CUBE@];
const ROOTFS_IMG: &[u8] = &[@IMG@];
const TEMPLATE: &[u8] = &[@TPL@];
fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn main() -> ! {
    e::console_write(b"[orch] launcher up\n");
    let frozen_pages: u64 = 64; // 256 KiB stack-ish: cube_rs itself spawns imagefs for each replica
    let _ = frozen_pages;
    let ctl_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let pages = ((ROOTFS_IMG.len() + 4095) / 4096) as u64;
    let rgn = match e::region_create_scatter(pages) { Some(r) => r, None => e::exit(1) };
    let va = match e::region_map(rgn) { Some(v) => v, None => e::exit(1) };
    unsafe { core::ptr::copy_nonoverlapping(ROOTFS_IMG.as_ptr(), va as *mut u8, ROOTFS_IMG.len()); }
    // Stack for cube_rs: it needs more than the default? use spawn_suspended default.
    let cpid = match e::spawn_suspended(CUBE_ELF) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(rgn, cpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"cube-image");
    let _ = e::cap_copy_named(ctl_ep, cpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"cube-ctl");
    if let Some(sp) = e::build_startup_page(&[b"cube"], &[], &[]) { let _ = e::map_into(cpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(cpid);
    let ctl_id = match e::cap_objid(ctl_ep) { Some(x) => x, None => e::exit(1) };
    let rep_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let rep_id = match e::cap_objid(rep_ep) { Some(x) => x, None => e::exit(1) };
    let sess = match e::ClientSession::open(ctl_id, rep_id) { Some(s) => s, None => { e::console_write(b"[orch] open fail\n"); e::exit(1) } };
    let buf = match e::SharedBuffer::create(TEMPLATE.len() + 16) { Some(mut b) => { b.as_mut_slice()[..TEMPLATE.len()].copy_from_slice(TEMPLATE); b }, None => e::exit(1) };
    let r1 = sess.call_buffer(0x130, &[], &buf);
    e::console_write(b"[orch] apply word="); putn(r1); e::console_write(b" (running="); putn(r1 & 0xffff); e::console_write(b" desired="); putn((r1 >> 16) & 0xffff); e::console_write(b" restarts="); putn((r1 >> 32) & 0xffff); e::console_write(b")\n");
    // Let the replicas run a couple of 1s cycles: each replica exits after ~1 s
    // and must be restarted by the orchestrator (O1 self-heal).
    for _ in 0..3 { e::sleep(100); }
    let st = sess.rpc(0x131, 0);
    e::console_write(b"[orch] status word="); putn(st); e::console_write(b" (running="); putn(st & 0xffff); e::console_write(b" desired="); putn((st >> 16) & 0xffff); e::console_write(b" restarts="); putn((st >> 32) & 0xffff); e::console_write(b")\n");
    let running = st & 0xffff;
    let desired = (st >> 16) & 0xffff;
    let restarts = (st >> 32) & 0xffff;
    if !(running == 2 && desired == 2 && restarts >= 2) {
        e::console_write(b"ORCH_STATUS_BAD\n"); e::exit(1);
    }
    e::console_write(b"ORCH_STATUS_OK\n");
    // ---- O2 rollout: apply a v2 template (new command marker) ----
    const TPL2: &[u8] = &[@TPL2@];
    let b2 = match e::SharedBuffer::create(TPL2.len() + 16) { Some(mut b) => { b.as_mut_slice()[..TPL2.len()].copy_from_slice(TPL2); b }, None => e::exit(1) };
    let r2 = sess.call_buffer(0x130, &[], &b2);
    let gen = (r2 >> 48) & 0xffff;
    e::console_write(b"[orch] rollout word="); putn(r2); e::console_write(b" gen="); putn(gen); e::console_write(b"\n");
    for _ in 0..2 { e::sleep(100); }
    let st2 = sess.rpc(0x131, 0);
    let g2 = (st2 >> 48) & 0xffff;
    e::console_write(b"[orch] rollout status="); putn(st2 & 0xffff); putn(0); e::console_write(b" gen="); putn(g2); e::console_write(b"\n");
    let _ = sess.rpc(0x132, 0);
    if gen == 1 && g2 == 1 {
        e::console_write(b"ORCH_ROLLOUT_OK\n");
        e::console_write(b"ORCH_REPLICAS_OK\n");
    } else {
        e::console_write(b"ORCH_ROLLOUT_BAD\n");
    }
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
argv2 = [b"/bin/sh", b"-c", b"echo REPLICA_V2_UP; sleep 5; echo REPLICA_V2_DOWN"]
tpl2 = struct.pack("<II", 2, len(argv2))
for a in argv2:
    tpl2 += struct.pack("<I", len(a)) + a
src = src.replace("@CUBE@", arr(cube_b)).replace("@IMG@", arr(img_b)).replace("@TPL@", arr(tpl)).replace("@TPL2@", arr(tpl2))
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -20 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }
LOG="$OUT/serial.log"
( timeout 110 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 512M -nographic -no-reboot -global virtio-mmio.force-legacy=false -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 ) &
QP=$!
FOUND=0
for _ in $(seq 1 100); do
  sleep 1
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "ORCH_REPLICAS_OK"; then FOUND=1; break; fi
  kill -0 $QP 2>/dev/null || break
done
kill $QP 2>/dev/null || true; pkill -P $QP 2>/dev/null || true; wait $QP 2>/dev/null || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | tail -30
UP=$(tr -d '\000\r' < "$LOG" | grep -c "REPLICA_UP" || true)
DOWN=$(tr -d '\000\r' < "$LOG" | grep -c "REPLICA_DOWN" || true)
echo "replica_up=$UP replica_down=$DOWN"
V2=$(tr -d '\000\r' < "$LOG" | grep -c "REPLICA_V2_UP" || true)
echo "replica_v2_up=$V2"
if [ "$FOUND" = "1" ] && [ "$UP" -ge 4 ] && [ "$DOWN" -ge 2 ] && [ "$V2" -ge 2 ] && tr -d '\000\r' < "$LOG" | grep -q "ORCH_ROLLOUT_OK"; then
  echo "ORCHESTRATOR_PASS"
else
  echo "ORCHESTRATOR_FAIL"; exit 1
fi
