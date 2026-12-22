#!/usr/bin/env bash
# run_phase0_linux.sh — Phase 0 E2E on base-linux (native, no VM) [WIP, disabled]:
#   builds imagefs_rs + a no-embed linuxserver for linux-gnu, packs an external
#   Debian rootfs into CUBEIMG1, builds the launcher embedding both + the image,
#   runs it and checks the guest command output.
set -eu
# WIP: base-linux is not a regression gate yet (see easy-os-easyrt issue #4).
# Require an explicit opt-in so the native test is never used for regression.
if [ "${EASY_BASELINUX_ALLOW_WIP:-0}" != "1" ]; then
  echo "[phase0-linux] WIP: base-linux native test disabled (set EASY_BASELINUX_ALLOW_WIP=1 to run deliberately); use the VM regressions instead."
  exit 0
fi
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
# linuxserver lives in the unixulator repository (developed in parallel).
for cand in "${LSRV_SRC:-}" /root/unixulator /root/cube3/unixulator "$S/../unixulator" "$S/.."; do
  if [ -f "$cand/src/main.rs" ] && [ -f "$cand/build.rs" ]; then LSRV_SRC="$cand"; break; fi
done
LSRV_SRC="${LSRV_SRC:?set LSRV_SRC to the unixulator repository (contains linuxserver src/main.rs)}"
REALROOT="${REALROOT:-/tmp/realroot}"
EASYRT="${EASYRT:-/root/easy-os-userland/build/deps/easy-os-easyrt}"
OUT="${CUBE_OUT:-/tmp/cube_phase0_linux}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
CMDS="${*:-}"
export PATH="$HOME/.cargo/bin:$PATH"
TGT=x86_64-unknown-linux-gnu
rm -rf "$OUT"; mkdir -p "$OUT/rootfs" "$OUT/embed"

echo "[1/5] building easyrt ($TGT)"
( cd "$EASYRT" && RUSTFLAGS="-C panic=abort -C opt-level=2" cargo build --target $TGT --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
[ -f "$LIB" ] || { echo "no easyrt lib"; exit 1; }

echo "[2/5] building imagefs_rs + linuxserver"
# imagefs
mkdir -p "$OUT/imgfs"; cp "$S/imagefs_rs/src/main.rs" "$OUT/imgfs/main.rs"
rustc --edition 2021 --target $TGT -O -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C linker=cc \
  --extern easyrt="$LIB" -o "$OUT/imagefs" "$OUT/imgfs/main.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
[ -x "$OUT/imagefs" ] || { echo "imagefs build failed"; exit 1; }
# linuxserver without embedded rootfs (uses /etc/cube/cmd)
mkdir -p "$OUT/lsrv/src" "$OUT/lsrv/.cargo"
cp "$LSRV_SRC/build.rs" "$OUT/lsrv/build.rs"
cp "$LSRV_SRC/src/main.rs" "$LSRV_SRC/src/vfs.rs" "$LSRV_SRC/src/common.rs" "$OUT/lsrv/src/"
mkdir -p "$OUT/lsrv/vdso" "$OUT/lsrv/fastlib"
cp "$LSRV_SRC/vdso/"* "$OUT/lsrv/vdso/" 2>/dev/null || true
cp "$LSRV_SRC/fastlib/"* "$OUT/lsrv/fastlib/" 2>/dev/null || true
cat > "$OUT/lsrv/Cargo.toml" <<CEOF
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
cat > "$OUT/lsrv/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-linux-gnu"
[target.x86_64-unknown-linux-gnu]
rustflags = ["-C","panic=abort","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","opt-level=2"]
CEOF
( cd "$OUT/lsrv" && LSRV_PROG=/bin/sh LSRV_ARGV=/dev/null LSRV_FILES="" LSRV_DIRS="" cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
LSO="$OUT/lsrv/target/$TGT/release/linuxserver"
[ -x "$LSO" ] || { echo "linuxserver build failed"; exit 1; }

echo "[3/5] building external rootfs test image"
# command: dash -c '...' using the minimal Debian file set
CMD="${CUBE_CMD:-/bin/dash -c 'echo CUBE_E2E_OK; echo written > /tmp/w; cat /tmp/w; jq -n 1+1'}"
python3 "$HERE/rootfs_min.py" "$REALROOT" "$OUT/rootfs" bin/dash bin/cat usr/bin/jq
printf '%s' "$CMD" | python3 -c 'import sys; a=sys.stdin.read().split("\0"); print(len(a))' >/dev/null
# argv for /etc/cube/cmd: split the command line naively (test commands only)
python3 - "$CMD" "$OUT/rootfs/etc/cube/cmd" <<'PY'
import sys, os
cmd = sys.argv[1]
out = sys.argv[2]
os.makedirs(os.path.dirname(out), exist_ok=True)
# CUBE_CMD supports simple single-quoted shell segments: /bin/dash -c '<script>'
parts = cmd.split(" -c ", 1)
if len(parts) == 2:
    argv = parts[0].split() + ["-c", parts[1].strip().strip("'")]
else:
    argv = cmd.split()
open(out, "wb").write(b"".join(a.encode() + b"\0" for a in argv))
open(os.path.join(os.path.dirname(out), "workdir"), "w").write("/")
PY
python3 "$S/tools/cubepack.py" "$OUT/rootfs" "$OUT/rootfs.img"

echo "[4/5] building launcher"
python3 - "$OUT/imagefs" "$OUT/embed/imagefs_img.rs" IMAGEFS_ELF <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
python3 - "$LSO" "$OUT/embed/lsrv_img.rs" LINUXSERVER_ELF <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
python3 - "$OUT/rootfs.img" "$OUT/embed/rootfs_img.rs" ROOTFS_IMG <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
cp "$S/tests/zone_linux_rootfs.rs" "$OUT/launch.rs"
# include the three embed files via include! paths
sed -i 's#include!(concat!(env!("OUT_DIR"), "/zone_embed.rs"));#include!("embed/imagefs_img.rs");\ninclude!("embed/lsrv_img.rs");\ninclude!("embed/rootfs_img.rs");#' "$OUT/launch.rs"
# linuxserver is a task that must live in its own process with its own heap; the
# microkernel spawns it as a separate ELF, so on base-linux embed it via the
# launcher's spawn (easyrt linux::spawn_suspended spawns a separate process).
rustc --edition 2021 --target $TGT -O -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C linker=cc \
  --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true

echo "[5/5] running launcher"
set +e
timeout 30 "$OUT/launch" > "$OUT/run.log" 2>&1
RC=$?
set -e
tr -d '\000' < "$OUT/run.log" | tail -40
echo "launch rc=$RC"
if tr -d '\000' < "$OUT/run.log" | grep -q "CUBE_E2E_OK"; then
  echo "PHASE0_LINUX_PASS"
else
  echo "PHASE0_LINUX_FAIL"; exit 1
fi
