#!/usr/bin/env bash
# run_phase0_easyos.sh — Phase 0 E2E on easyos (QEMU/KVM): one zone = launcher
# task + imagefs_rs (fs server, image in a SharedRegion) + linuxserver (Linux
# ABI server whose VFS lower is imagefs's FsSession). Rootfs is an external
# Debian squashfs/rootfs packed into CUBEIMG1 (NOT compiled into linuxserver).
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
# linuxserver lives in the unixulator repository (developed in parallel).
for cand in "${LSRV_SRC:-}" /root/unixulator /root/cube3/unixulator "$S/../unixulator" "$S/.."; do
  if [ -f "$cand/src/main.rs" ] && [ -f "$cand/build.rs" ]; then LSRV_SRC="$cand"; break; fi
done
LSRV_SRC="${LSRV_SRC:?set LSRV_SRC to the unixulator repository (contains linuxserver src/main.rs)}"
REALROOT="${REALROOT:-/tmp/realroot}"
EASYRT="${EASYRT:-/root/easy-os-userland/build/deps/easy-os-easyrt}"
KERNEL="${EASY_KERNEL:-/root/easy-os-kernel}/build/kernel.elf"
OUT="${CUBE_OUT:-/tmp/cube_phase0_easyos}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
TGT=x86_64-unknown-none
export PATH="$HOME/.cargo/bin:$PATH"
rm -rf "$OUT"; mkdir -p "$OUT/rootfs" "$OUT/embed" "$OUT/w"

CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"

echo "[1/4] building easyrt ($TGT)"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"

echo "[2/4] building imagefs_rs + linuxserver ($TGT)"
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
( cd "$OUT/w" && LSRV_PROG=/bin/sh LSRV_ARGV=/dev/null LSRV_FILES="" LSRV_DIRS="" cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
LSO="$OUT/w/target/$TGT/release/linuxserver"
[ -x "$LSO" ] || { echo "linuxserver build failed"; exit 1; }

echo "[3/4] packing external rootfs (dash/cat/jq) + building launcher"
CMD="${CUBE_CMD:-/bin/dash -c 'echo CUBE_E2E_OK; echo hi > /tmp/w; cat /tmp/w; jq -n 1+1'}"
python3 "$HERE/rootfs_min.py" "$REALROOT" "$OUT/rootfs" bin/dash bin/cat usr/bin/jq usr/bin/rg usr/bin/gzip
python3 - "$CMD" "$OUT/rootfs/etc/cube/cmd" <<'PY'
import sys, os
cmd = sys.argv[1]
out = sys.argv[2]
os.makedirs(os.path.dirname(out), exist_ok=True)
parts = cmd.split(" -c ", 1)
argv = parts[0].split() + ["-c", parts[1].strip().strip("'")] if len(parts) == 2 else cmd.split()
open(out, "wb").write(b"".join(a.encode() + b"\0" for a in argv))
open(os.path.join(os.path.dirname(out), "workdir"), "w").write("/")
PY
mkdir -p "$OUT/rootfs/data"
python3 -c "open('$OUT/rootfs/data/t.txt','w').write('NEEDLE\n'*1000)"
python3 "$S/tools/cubepack.py" "$OUT/rootfs" "$OUT/rootfs.img"

for pair in "$OUT/imagefs IMAGEFS_ELF" "$LSO LINUXSERVER_ELF" "$OUT/rootfs.img ROOTFS_IMG"; do
  set -- $pair
  python3 - "$1" "$OUT/embed/$2.rs" "$2" <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
done
cp "$S/tests/zone_linux_rootfs.rs" "$OUT/launch.rs"
sed -i 's#include!(concat!(env!("OUT_DIR"), "/zone_embed.rs"));#include!("embed/IMAGEFS_ELF.rs");\ninclude!("embed/LINUXSERVER_ELF.rs");\ninclude!("embed/ROOTFS_IMG.rs");#' "$OUT/launch.rs"
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
[ -x "$OUT/launch" ] || { echo "launcher build failed"; exit 1; }

echo "[4/4] booting easyos KVM with the launcher"
LOG="$OUT/serial.log"
timeout 60 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 1 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 || true
tr -d '\000\r' < "$LOG" | tail -25
if tr -d '\000\r' < "$LOG" | grep -q "CUBE_E2E_OK"; then
  echo "PHASE0_EASYOS_PASS"
else
  echo "PHASE0_EASYOS_FAIL"; exit 1
fi
