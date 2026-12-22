#!/usr/bin/env bash
# run_phase2_registry.sh — Phase 2a E2E: in-guest OCI pull over HTTP + run.
#
# Host side: a tiny registry-v2 mirror on 10.0.2.2:18080 (QEMU slirp) serving
#   /v2/                                       (probe)
#   /v2/<repo>/manifests/<ref>                 (index + linux/amd64 manifest)
#   /v2/<repo>/blobs/<digest>                  (config + gzipped layer)
# from a previously imported OCI image (e.g. /tmp/oci_busybox).
#
# TLS / real registry: set REG_REPO=library/busybox and CUBE_PULL_REQ to lines
# "endpoint / optional proxy=ip:port / repo:tag". A China mirror such as
# https://docker.m.daocloud.io:443 (or https://docker.1ms.run:443) works
# without a proxy and is much faster than Docker Hub from here:
#   CUBE_PULL_REQ=$'https://docker.m.daocloud.io:443\n@REPO@:latest\n'
#
# Guest (easyos KVM): launcher spawns netstack_rs (virtio-net), wires the TCP
# terminal endpoints to cube_rs, grants it a `cube-out` SharedRegion and opens
# a registry session: SOP_PULL_SIZE then SOP_PULL. cube_rs fetches the
# manifest/config/layer, gunzips, applies whiteouts, adds /etc/cube/*, packs
# CUBEIMG1 into cube-out; the launcher then hands that region to cube_rs as
# `cube-image` and calls SOP_RUN to execute the image's command (sh -c ...).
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
SERVERS="${SERVERS:-/root/easy-os-userland/build/deps/easy-os-servers}"
TGT=x86_64-unknown-none
OUT="${CUBE_OUT:-/tmp/cube_phase2_registry}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
SRC_IMG="${SRC_IMG:-/tmp/oci_busybox}"
TINY_IMG="${TINY_IMG:-0}"
PORT="${REG_PORT:-$(python3 -c "import socket;s=socket.socket();s.bind(('127.0.0.1',0));print(s.getsockname()[1]);s.close()")}"
REPO="${REG_REPO:-library/testimg}"
EXPECT="${EXPECT:-CUBE_PULL_RUN_OK}"
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/embed" "$OUT/w"

echo "[1/4] building easyrt"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
[ -f "$LIB" ] || { echo "no easyrt rlib"; exit 1; }

echo "[1b/4] building netstack_rs with the current easyrt"
NB="$OUT/w/netstack"; mkdir -p "$NB/src" "$NB/.cargo" "$NB/manifest/src"
cp "$SERVERS/netstack_rs/src/main.rs" "$NB/src/"
# Reuse of the single legacy TCP terminal for a second connection: abort the
# previous socket before connect and vary the ephemeral source port so a
# TIME_WAIT on the fixed 49152 does not reject the next connect().
python3 - "$NB/src/main.rs" <<'PYEOF'
import sys
p = sys.argv[1]
s = open(p).read()
old = "        let local = smoltcp::wire::IpListenEndpoint { addr: None, port: 49152 };\n        s.connect(cx, remote, local).is_ok()"
new = "        if s.state() != TcpState::Closed { s.abort(); }\n        static mut OPEN_SEQ: u16 = 0;\n        let lp = unsafe { OPEN_SEQ = OPEN_SEQ.wrapping_add(1); 49152u16 + (OPEN_SEQ & 0x3ff) };\n        let local = smoltcp::wire::IpListenEndpoint { addr: None, port: lp };\n        s.connect(cx, remote, local).is_ok()"
if old in s:
    s = s.replace(old, new)

    open(p, "w").write(s)
    print("patched netstack")
else:
    print("netstack pattern not found")
s = open(p).read()
# Larger socket buffers: 8 KiB is easily filled while the guest is busy with TLS
# crypto, advertising a zero window and stalling long CDN downloads.
s = s.replace("const TCP_BUF: usize = 8192;", "const TCP_BUF: usize = 16384;")
open(p, "w").write(s)
PYEOF
cp /root/easy-os-userland/manifest/src/lib.rs "$NB/manifest/src/"
cat > "$NB/manifest/Cargo.toml" <<EOF
[package]
name = "manifest"
version = "0.1.0"
edition = "2021"
EOF
cat > "$NB/Cargo.toml" <<CEOF
[package]
name = "netstack"
version = "0.1.0"
edition = "2021"
[[bin]]
name = "netstack"
path = "src/main.rs"
[dependencies]
easyrt = { path = "$EASYRT" }
manifest = { path = "manifest" }
smoltcp = { git = "https://github.com/smoltcp-rs/smoltcp.git", tag = "v0.11.0", default-features = false, features = ["medium-ethernet","medium-ip","proto-ipv4","socket-udp","socket-tcp","socket-icmp"] }
[profile.release]
opt-level = 2
CEOF
cat > "$NB/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
( cd "$NB" && cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
[ -x "$NB/target/$TGT/release/netstack" ] || { echo "netstack build failed"; exit 1; }

echo "[2/4] building cube_rs (with registry) + imagefs_rs + linuxserver"
build_rs() { # <src-dir> <out> <name>
  local src="$1" out="$2" name="$3"
  local d="$OUT/w/$name"; mkdir -p "$d/src" "$d/.cargo"
  cp "$S/$src"/*.rs "$d/src/"
  local toml_deps='easyrt = { path = "'"$EASYRT"'" }'
  if [ "$name" = "cube" ]; then
    toml_deps="$toml_deps"$'\n'"miniz_oxide = { git = \"https://github.com/Frommi/miniz_oxide.git\", tag = \"0.8.9\", default-features = false, features = [\"with-alloc\"] }"$'\n'"rustls = { version = \"0.23.46\", default-features = false, features = [\"ring\", \"tls12\"] }"$'\n'"ring = { version = \"0.17.14\", features = [\"less-safe-getrandom-custom-or-rdrand\"] }"$'\n'"getrandom = { version = \"0.2.17\", features = [\"custom\"] }"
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
$toml_deps
[profile.release]
opt-level = 2
CEOF
  if [ "$name" = "cube" ]; then
    printf '\n[patch.crates-io]\nring = { path = "%s/third_party/ring" }\n' "$S" >> "$d/Cargo.toml"
  fi
  cat > "$d/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
  if [ "$name" = "cube" ]; then
    cat > "$d/build.rs" <<'CEOF'
use std::io::Write;
fn arr(b: &[u8]) -> String { format!("&[{}]", b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",")) }
fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let mut f = std::fs::File::create(format!("{}/cube_embed.rs", out)).unwrap();
    let empty: &[u8] = &[];
    writeln!(f, "pub static IMAGEFS_ELF: &[u8] = {};", arr(empty)).unwrap();
    writeln!(f, "pub static LINUXSERVER_ELF: &[u8] = {};", arr(empty)).unwrap();
    writeln!(f, "pub static VMM_ELF: &[u8] = {};", arr(empty)).unwrap();
}
CEOF
  fi
  ( cd "$d" && cargo build --release --offline 2>&1 | grep -E "^error" -A8 | head -30 || true )
  cp "$d/target/$TGT/release/$name" "$out"
}
# cube_rs uses build.rs embeds; for this test it needs imagefs/linuxserver too:
# build those first, then cube_rs with them embedded (same as phase 1).
mkdir -p "$OUT/w/imagefs/src"
cp "$S/imagefs_rs/src/main.rs" "$OUT/w/imagefs/src/"
( cd "$OUT/w/imagefs" && cat > Cargo.toml <<CEOF
[package]
name = "imagefs"
version = "0.1.0"
edition = "2021"
[[bin]]
name = "imagefs"
path = "src/main.rs"
[dependencies]
easyrt = { path = "$EASYRT" }
[profile.release]
opt-level = 2
CEOF
mkdir -p .cargo && cp "$OUT/w/imagefs/Cargo.toml" /dev/null; cat > .cargo/config.toml <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
[ -x "$OUT/w/imagefs/target/$TGT/release/imagefs" ] || { echo "imagefs build failed"; exit 1; }
mkdir -p "$OUT/w/lsrv/src" "$OUT/w/lsrv/.cargo"
cp "$LSRV_SRC/src/main.rs" "$LSRV_SRC/src/vfs.rs" "$LSRV_SRC/src/common.rs" "$LSRV_SRC/build.rs" "$OUT/w/lsrv/"
mkdir -p "$OUT/w/lsrv/vdso" "$OUT/w/lsrv/fastlib"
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
path = "main.rs"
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
[ -x "$OUT/w/lsrv/target/$TGT/release/linuxserver" ] || { echo "linuxserver build failed"; exit 1; }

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
[patch.crates-io]
ring = { path = "$S/third_party/ring" }
CEOF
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
( cd "$OUT/w/cube" && CUBE_BUILD_UNIX="$(date -u +%s)" CUBE_IMAGEFS="$OUT/w/imagefs/target/$TGT/release/imagefs" CUBE_LINUXSERVER="$OUT/w/lsrv/target/$TGT/release/linuxserver" cargo build --release --offline 2>&1 | grep -E "^error" -A8 | head -30 || true )
[ -x "$OUT/w/cube/target/$TGT/release/cube" ] || { echo "cube_rs build failed"; exit 1; }

# Build rngd (ring-3 virtio-rng driver service; optional, harmless if absent).
mkdir -p "$OUT/w/rngd/src" "$OUT/w/rngd/.cargo"
cp "$S/rngd/src/main.rs" "$OUT/w/rngd/src/"
cat > "$OUT/w/rngd/Cargo.toml" <<CEOF
[package]
name = "rngd"
version = "0.1.0"
edition = "2021"
[[bin]]
name = "rngd"
path = "src/main.rs"
[dependencies]
easyrt = { path = "$EASYRT" }
[profile.release]
opt-level = 2
CEOF
cat > "$OUT/w/rngd/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
( cd "$OUT/w/rngd" && cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
[ -x "$OUT/w/rngd/target/$TGT/release/rngd" ] || { echo "rngd build failed"; exit 1; }

# Build faultmon (fault supervisor: logs fault kind/addr/rip/err and replies).
mkdir -p "$OUT/w/faultmon/src" "$OUT/w/faultmon/.cargo"
cat > "$OUT/w/faultmon/src/main.rs" <<'EOF'
#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;
fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn putx(v: u64) { e::console_write(b"0x"); let mut started = false; for i in (0..16).rev() { let d = ((v >> (i * 4)) & 0xf) as u8; if d != 0 || started || i == 0 { started = true; e::console_put(if d < 10 { b'0' + d } else { b'a' + d - 10 }); } } }
#[no_mangle]
pub extern "C" fn main() -> ! {
    let ep = match e::endpoint_named(b"cube-fault") { Some(x) => x, None => e::exit(1) };
    e::console_write(b"[faultmon] up\n");
    let mut seen = 0u64;
    loop {
        let mut w = [0u64; 4];
        let n = e::recvv(ep, &mut w);
        if n == 0 { continue; }
        seen += 1;
        if seen <= 8 {
            e::console_write(b"[faultmon] kind="); putn(w[0]);
            e::console_write(b" addr="); putx(w[1]);
            e::console_write(b" rip="); putx(w[2]);
            e::console_write(b" err="); putx(w[3]);
            e::console_write(b" badge="); putn(e::msg_badge());
            e::console_write(b"\n");
        }
        let _ = e::reply(0);
    }
}
e::easy_entry!(main);
EOF
cat > "$OUT/w/faultmon/Cargo.toml" <<CEOF
[package]
name = "faultmon"
version = "0.1.0"
edition = "2021"
[[bin]]
name = "faultmon"
path = "src/main.rs"
[dependencies]
easyrt = { path = "$EASYRT" }
[profile.release]
opt-level = 2
CEOF
cat > "$OUT/w/faultmon/.cargo/config.toml" <<'CEOF'
[build]
target = "x86_64-unknown-none"
[target.x86_64-unknown-none]
rustflags = ["-C","panic=abort","-C","relocation-model=pic","-C","opt-level=2","-C","debuginfo=0","-C","link-arg=-nostdlib","-C","link-arg=-static","-C","link-arg=-no-pie","-C","link-arg=--image-base=0x8000000000","-C","link-arg=--build-id=none"]
CEOF
( cd "$OUT/w/faultmon" && cargo build --release --offline 2>&1 | grep -E "^error" -A6 | head -20 || true )
[ -x "$OUT/w/faultmon/target/$TGT/release/faultmon" ] || { echo "faultmon build failed"; exit 1; }

if [ "$TINY_IMG" = "1" ]; then
  # Synthetic tiny image: a static /hello ELF + dirs, packaged as a gzipped tar layer.
  TI="$OUT/tinyimg"; mkdir -p "$TI/root"
  cat > "$OUT/hello.c" <<'CEOF'
static long sc3(long n,long a,long b,long c){long r;__asm__ volatile("syscall":"=a"(r):"a"(n),"D"(a),"S"(b),"d"(c):"rcx","r11","memory");return r;}
static long sc6(long n,long a,long b,long c,long d,long e,long f){long r;register long r10 __asm__("r10")=d;register long r8 __asm__("r8")=e;register long r9 __asm__("r9")=f;__asm__ volatile("syscall":"=a"(r):"a"(n),"D"(a),"S"(b),"d"(c),"r"(r10),"r"(r8),"r"(r9):"rcx","r11","memory");return r;}
static long sl(const char*s){long n=0;while(s[n])n++;return n;}
void _start(void){
  sc3(83,(long)"/tmp",0755,0);
  long fd=sc6(257,-100,(long)"/tmp/w",0x241,0644,0,0);
  if(fd>=0){ sc3(1,fd,(long)"hi\n",3); sc3(3,fd,0,0); }
  sc3(1,1,(long)"CUBE_PULL_RUN_OK\n",17);
  sc3(60,0,0,0); for(;;){}
}
CEOF
  gcc -static -nostdlib -no-pie -O2 -fno-builtin -fno-stack-protector -Wl,-Ttext-segment=0x8000000000 -Wl,-e,_start -o "$TI/root/hello" "$OUT/hello.c"
  mkdir -p "$TI/root/bin" "$TI/root/etc" "$TI/root/tmp"
  ( cd "$TI/root" && tar -cf "$TI/layer.tar" hello bin etc tmp && gzip -c "$TI/layer.tar" > "$TI/layer0.tar" )
  cat > "$TI/config.json" <<'CEOF'
{"architecture":"amd64","os":"linux","config":{"Entrypoint":["/hello"],"Env":["PATH=/bin"]}}
CEOF
  SRC_IMG="$TI"
fi

echo "[3/4] starting host registry mirror + building launcher"
python3 - "$OUT" "$SRC_IMG" "$REPO" "$PORT" <<'PY'
import sys, os, hashlib, json, base64
out, src, repo, port = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
cfg = open(os.path.join(src, "config.json"), "rb").read()
layer = open(os.path.join(src, "layer0.tar"), "rb").read()
def digest(b): return "sha256:" + hashlib.sha256(b).hexdigest()
cd, ld = digest(cfg), digest(layer)
man = {
  "schemaVersion": 2,
  "mediaType": "application/vnd.oci.image.manifest.v1+json",
  "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": cd, "size": len(cfg)},
  "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": ld, "size": len(layer)}],
}
idx = {"schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json",
       "manifests": [{"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": digest(json.dumps(man,separators=(",",":")).encode()), "size": len(json.dumps(man,separators=(",",":")).encode()),
                      "platform": {"architecture": "amd64", "os": "linux"}}]}
mb = json.dumps(man, separators=(",",":")).encode()
ib = json.dumps(idx, separators=(",",":")).encode()
blobs = {cd: cfg, ld: layer, digest(mb): mb}
open(os.path.join(out, "reg_map.json"), "w").write(json.dumps({"repo": repo, "port": port, "man": man, "idx": idx, "cd": cd, "ld": ld}))
src_py = os.path.join(out, "registry_host.py")
open(src_py, "w").write(r'''
import sys, json, http.server, socketserver, os
out, repo = sys.argv[1], sys.argv[2]
M = json.load(open(os.path.join(out, "reg_map.json")))
man_b = json.dumps(M["man"], separators=(",",":")).encode()
idx_b = json.dumps(M["idx"], separators=(",",":")).encode()
cfg = open(os.path.join(M.get("src","/tmp/oci_busybox"), "config.json"), "rb").read()
layer = open(os.path.join(M.get("src","/tmp/oci_busybox"), "layer0.tar"), "rb").read()
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        p = self.path
        if p == "/v2/" or p == "/v2":
            body = b"{}"; ct = "application/json"
        elif "/manifests/" in p:
            if p.endswith("/latest") or p.endswith("/amd64"):
                if M.get("want_index"): body, ct = idx_b, "application/vnd.oci.image.index.v1+json"
                else: body, ct = man_b, "application/vnd.oci.image.manifest.v1+json"
            elif p.rsplit("/",1)[1] == M["idx"]["manifests"][0]["digest"]:
                body, ct = man_b, "application/vnd.oci.image.manifest.v1+json"
            else:
                self.send_response(404); self.end_headers(); return
        elif "/blobs/" in p:
            d = p.rsplit("/",1)[1]
            if d == M["cd"]: body, ct = cfg, "application/octet-stream"
            elif d == M["ld"]: body, ct = layer, "application/octet-stream"
            else:
                self.send_response(404); self.end_headers(); return
        else:
            self.send_response(404); self.end_headers(); return
        self.send_response(200)
        self.send_header("Content-Type", ct)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Docker-Distribution-Api-Version", "registry/2.0")
        self.end_headers()
        self.wfile.write(body)
class D(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def handle(self):
        try:
            hdr = self.rfile.read(2)
            if len(hdr) < 2: return
            ln = int.from_bytes(hdr, "big")
            q = self.rfile.read(ln)
            # answer: echo header with 1 answer, copy question, A 10.0.2.2
            tid = q[0:2]; flags = b"\x81\x80"
            qd = q[4:6]
            # find end of question name
            i = 12
            while i < len(q) and q[i] != 0:
                i += 1 + q[i]
            i += 1 + 4
            question = q[12:i]
            ans = b"\xc0\x0c" + b"\x00\x01\x00\x01" + b"\x00\x00\x00\x3c" + b"\x00\x04" + bytes([10,0,2,2])
            resp = tid + flags + qd + b"\x00\x01\x00\x00\x00\x00" + question + ans
            self.wfile.write(len(resp).to_bytes(2, "big") + resp)
        except Exception:
            pass
class T(socketserver.TCPServer):
    allow_reuse_address = True
    def get_request(self):
        sock, addr = super().get_request()
        return sock, addr
import threading
dsrv = socketserver.TCPServer(("127.0.0.1", M["port"] + 1000), D)
dsrv.allow_reuse_address = True
threading.Thread(target=dsrv.serve_forever, daemon=True).start()
socketserver.TCPServer.allow_reuse_address = True
srv = socketserver.TCPServer(("127.0.0.1", M["port"]), H)
srv.serve_forever()
''')
PY
python3 - "$OUT" "$SRC_IMG" <<'PY'
import sys, os, json
out, src = sys.argv[1], sys.argv[2]
m = json.load(open(os.path.join(out, "reg_map.json"))); m["src"] = src
m["want_index"] = True
json.dump(m, open(os.path.join(out, "reg_map.json"), "w"))
PY
python3 "$OUT/registry_host.py" "$OUT" "$REPO" > "$OUT/host.log" 2>&1 &
HP=$!
RHP=""
if [ -n "${QEMU_HOST:-}" ]; then
  # QEMU runs in another container/pod: its slirp 10.0.2.2 is that pod's loopback,
  # so run the registry mirror there too.
  export KUBECONFIG="${KUBECONFIG:-/root/.kube/config}"
  # Per-test pod scratch dir so concurrent runs never share files or processes.
  QDIR="/tmp/qtest_$QTEST_ID"
  timeout 30 kubectl -n sandbox exec "$QEMU_HOST" -- mkdir -p "$QDIR" >/dev/null 2>&1
  timeout 30 kubectl -n sandbox cp "$OUT/registry_host.py" "$QEMU_HOST:$QDIR/registry_host.py" >/dev/null 2>&1
  timeout 30 kubectl -n sandbox cp "$OUT/reg_map.json" "$QEMU_HOST:$QDIR/reg_map.json" >/dev/null 2>&1
  rm -rf "$OUT/qsrc"; mkdir -p "$OUT/qsrc/root"
  cp "$SRC_IMG/config.json" "$SRC_IMG"/layer*.tar "$OUT/qsrc/root/" 2>/dev/null || true
  timeout 30 kubectl -n sandbox exec "$QEMU_HOST" -- rm -rf "$QDIR/root" >/dev/null 2>&1 || true
  timeout 60 kubectl -n sandbox cp "$OUT/qsrc/root" "$QEMU_HOST:$QDIR/root" >/dev/null 2>&1
  timeout 30 kubectl -n sandbox exec "$QEMU_HOST" -- python3 -c "import json,sys; q=sys.argv[1]; m=json.load(open(q+'/reg_map.json')); m['src']=q+'/root'; json.dump(m, open(q+'/reg_map.json','w'))" "$QDIR" >/dev/null 2>&1
  timeout 60 kubectl -n sandbox exec "$QEMU_HOST" -- bash -c 'cd "$1" && (setsid bash -c "echo \$\$ > \"$1/pid\"; exec python3 registry_host.py \"$1\" library/testimg" </dev/null > "$1/host.log" 2>&1 &) ; sleep 0.3; cat "$1/pid"' -- "$QDIR" > "$OUT/rhp.txt" 2>&1 || true
  RHP="$(tr -dc '0-9' < "$OUT/rhp.txt")"
  sleep 1
fi
sleep 1

if [ "${TINY_IMG:-0}" = "1" ]; then
  RUN_ARGS=(/hello)
else
  RUN_ARGS=(/bin/sh -c "echo hi > /tmp/w; cat /tmp/w; echo CUBE_PULL_RUN_OK")
fi
[ "$#" -gt 0 ] && RUN_ARGS=("$@")
python3 - "$OUT" "$REPO" "$PORT" "${RUN_ARGS[@]}" <<'PY'
import sys, os, json, struct
out, repo, port = sys.argv[1], sys.argv[2], int(sys.argv[3])
run_args = sys.argv[4:]
def arr(b): return ",".join(str(x) for x in b)
cube = open(os.path.join(out, "w/cube/target/x86_64-unknown-none/release/cube"), "rb").read()
netstack = open(os.path.join(out, "w/netstack/target/x86_64-unknown-none/release/netstack"), "rb").read()
rngd = open(os.path.join(out, "w/rngd/target/x86_64-unknown-none/release/rngd"), "rb").read()
faultmon = open(os.path.join(out, "w/faultmon/target/x86_64-unknown-none/release/faultmon"), "rb").read()
boot_unix = os.environ.get("CUBE_BOOT_UNIX") or str(int(__import__("time").time()))
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;
const CUBE_ELF: &[u8] = &[CUBE];
const NETSTACK_ELF: &[u8] = &[NETSTACK];
const RNGD_ELF: &[u8] = &[RNGD];
const FAULTMON_ELF: &[u8] = &[FAULTMON];
const BOOT_UNIX: &[u8] = b"CUBE_BOOT_UNIX=@BOOTUNIX@";
const PORT: u64 = @PORT@;
const REPO: &[u8] = b"@REPO@";
const RUN_BUNDLE: &[u8] = &[@RUNBUNDLE@];
fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn fnv(d: &[u8]) -> u64 { let mut h: u64 = 1469598103934665603; for &x in d { h ^= x as u64; h = h.wrapping_mul(1099511628211); } h }
static mut RNG_REQ: usize = usize::MAX;
static mut RNG_REP: usize = usize::MAX;
fn main() -> ! {
    e::console_write(b"[p2] launcher up\n");
    // ---- netstack ----
    let npid = match e::spawn_suspended_chunks(NETSTACK_ELF, 1) { Some(p) => p, None => e::exit(1) };
    if let Some(sp) = e::build_startup_page(&[b"netstack"], &[], &[]) { let _ = e::map_into(npid as usize, sp, e::STARTUP_VA); }
    let mut dev_slot = usize::MAX;
    let mut i = 0u64;
    while i < 32 {
        if let Some(dev) = e::platform_device(i) {
            if let Some(v) = e::device_map(dev) {
                let magic = unsafe { core::ptr::read_volatile(v as *const u32) };
                if magic == 0x7472_6976 {
                    let id = unsafe { core::ptr::read_volatile((v + 8) as *const u32) };
                    if id == 1 { dev_slot = dev; }
                }
            }
        }
        i += 1;
    }
    if dev_slot == usize::MAX { e::console_write(b"[p2] no net dev\n"); e::exit(1); }
    let _ = e::cap_copy_named(dev_slot, npid as usize, e::CAP_READ | e::CAP_WRITE, b"net-device");
    // ---- rngd (ring-3 virtio-rng service; virtio-mmio device id 4) ----
    let mut rng_dev = usize::MAX;
    let mut i = 0u64;
    while i < 32 {
        if let Some(dev) = e::platform_device(i) {
            if let Some(v) = e::device_map(dev) {
                if unsafe { core::ptr::read_volatile(v as *const u32) } == 0x7472_6976 {
                    if unsafe { core::ptr::read_volatile((v + 8) as *const u32) } == 4 { rng_dev = dev; }
                }
            }
        }
        i += 1;
    }
    if rng_dev != usize::MAX {
        let rpid = match e::spawn_suspended_chunks(RNGD_ELF, 1) { Some(p) => p, None => e::exit(1) };
        let _ = e::cap_copy_named(rng_dev, rpid as usize, e::CAP_READ | e::CAP_WRITE, b"rng-device");
        if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
            let _ = e::cap_copy_named(q, rpid as usize, e::CAP_READ | e::CAP_WRITE, b"rng-queue");
        }
        let rreq = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
        let rrep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
        let _ = e::cap_copy_named(rreq, rpid as usize, e::CAP_RECV, b"rng-req-recv");
        let _ = e::cap_copy_named(rrep, rpid as usize, e::CAP_SEND, b"rng-rep-send");
        if let Some(sp) = e::build_startup_page(&[b"rngd"], &[], &[]) { let _ = e::map_into(rpid as usize, sp, e::STARTUP_VA); }
        let _ = e::start_task(rpid);
        unsafe { RNG_REQ = rreq; RNG_REP = rrep; }
        e::console_write(b"[p2] rngd started\n");
    } else {
        e::console_write(b"[p2] no virtio-rng device\n");
    }
    for k in 0..4u64 {
        if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
            let mut nm = [0u8; 20]; let pre = b"scratch-page-rw.";
            nm[..pre.len()].copy_from_slice(pre); nm[pre.len()] = b'0' + k as u8;
            let _ = e::cap_copy_named(q, npid as usize, e::CAP_READ | e::CAP_WRITE, &nm[..pre.len() + 1]);
        }
    }
    let nreq = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let nrep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    e::console_write(b"[p2] ep nreq="); putn(nreq as u64); e::console_write(b" nrep="); putn(nrep as u64);
    e::console_write(b" idreq="); putn(e::cap_objid(nreq).unwrap_or(0)); e::console_write(b" idrep="); putn(e::cap_objid(nrep).unwrap_or(0)); e::console_write(b"\n");
    let _ = e::cap_copy_named(nreq, npid as usize, e::CAP_RECV, b"tcp-req-recv");
    let _ = e::cap_copy_named(nrep, npid as usize, e::CAP_SEND, b"tcp-rep-send");
    let _ = e::start_task(npid);
    e::console_write(b"[p2] netstack started\n");
    // ---- output region (8 MiB) for the pulled image ----
    let out_pages: u64 = 2048;
    let out_rgn = match e::region_create_scatter(out_pages) { Some(r) => r, None => { e::console_write(b"[p2] out rgn fail\n"); e::exit(1) } };
    // ---- cube_rs ----
    let ctl = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let ctl2 = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let cpid = match e::spawn_suspended(CUBE_ELF) { Some(p) => p, None => e::exit(1) };
    if unsafe { RNG_REQ } != usize::MAX {
        let rq = unsafe { RNG_REQ }; let rp = unsafe { RNG_REP };
        let g3 = e::cap_copy_named(rq, cpid as usize, e::CAP_SEND, b"rng-req-send");
        let g4 = e::cap_copy_named(rp, cpid as usize, e::CAP_RECV, b"rng-rep-recv");
        e::console_write(b"[p2] rng grant="); putn(if g3.is_some() {1} else {0}); putn(if g4.is_some() {1} else {0}); e::console_write(b"\n");
    }
    let g1 = e::cap_copy_named(nreq, cpid as usize, e::CAP_SEND, b"tcp-req-send");
    let g2 = e::cap_copy_named(nrep, cpid as usize, e::CAP_RECV, b"tcp-rep-recv");
    e::console_write(b"[p2] grant tcp-req-send="); putn(if g1.is_some() {1} else {0}); e::console_write(b" tcp-rep-recv="); putn(if g2.is_some() {1} else {0});
    e::console_write(b" nreq="); putn(nreq as u64); e::console_write(b" nrep="); putn(nrep as u64);
    e::console_write(b" idreq="); putn(e::cap_objid(nreq).unwrap_or(0)); e::console_write(b" idrep="); putn(e::cap_objid(nrep).unwrap_or(0));
    e::console_write(b" npid="); putn(npid as u64);
    e::console_write(b" nkind="); putn(e::cap_slot_named(0, b"tcp-req-recv").map(|_| 1).unwrap_or(0));
    e::console_write(b" ckind="); putn(if e::cap_slot_named(0, b"tcp-req-send").is_some() { 1 } else { 0 });
    e::console_write(b"\n");
    let _ = e::cap_copy_named(ctl, cpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"cube-ctl");
    let _ = e::cap_copy_named(out_rgn, cpid as usize, e::CAP_READ | e::CAP_WRITE, b"cube-out");
    let _ = e::cap_copy_named(ctl2, cpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"cube-ctl");
    if let Some(sp) = e::build_startup_page(&[b"cube"], &[BOOT_UNIX], &[]) { let _ = e::map_into(cpid as usize, sp, e::STARTUP_VA); }
    // fault supervisor for cube
    let fep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(x) => x, None => e::exit(1) };
    let fpid = match e::spawn_suspended_chunks(FAULTMON_ELF, 1) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(fep, fpid as usize, e::CAP_RECV, b"cube-fault");
    if let Some(sp) = e::build_startup_page(&[b"faultmon"], &[], &[]) { let _ = e::map_into(fpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(fpid);
    if !e::set_fault_endpoint(cpid, Some(fep)) { e::console_write(b"[p2] fault ep fail\n"); }
    let _ = e::start_task(cpid);
    e::console_write(b"[p2] cube started\n");
    e::sleep(250);
    // ---- registry session: pull ----
    let ctl_id = e::cap_objid(ctl).unwrap_or(0);
    let rep_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let rep_id = e::cap_objid(rep_ep).unwrap_or(0);
    let sess = match e::ClientSession::open(ctl_id, rep_id) { Some(s) => s, None => { e::console_write(b"[p2] open fail\n"); e::exit(1) } };
    let buf = match e::SharedBuffer::create(512) { Some(mut b) => { let req: &[u8] = b"@PULLREQ@"; b.as_mut_slice()[..req.len()].copy_from_slice(req); b }, None => e::exit(1) };
    let sz = sess.call_buffer(0x111, &[], &buf);
    e::console_write(b"[p2] pull size="); putn(sz); e::console_write(b"\n");
    if sz == 0 || sz & (1u64 << 63) != 0 || sz > out_pages * 4096 { e::console_write(b"[p2] PULL_SIZE_FAIL\n"); e::exit(1); }
    let got = sess.call_buffer(0x110, &[], &buf);
    e::console_write(b"[p2] pull got="); putn(got); e::console_write(b"\n");
    if got != sz { e::console_write(b"[p2] PULL_FAIL\n"); e::exit(1); }
    // hash the image for the host to compare
    let va = match e::region_map(out_rgn) { Some(v) => v, None => e::exit(1) };
    let img = unsafe { core::slice::from_raw_parts(va as *const u8, sz as usize) };
    e::console_write(b"[p2] image fnv="); putn(fnv(img)); e::console_write(b" len="); putn(img.len() as u64); e::console_write(b"\n");
    // ---- run the pulled image with the runtime session (second session on ctl2) ----
    // cube_rs reads cube-image at startup; give it a fresh cube-image by running in a
    // second cube_rs instance whose `cube-image` cap is out_rgn.
    let cpid2 = match e::spawn_suspended(CUBE_ELF) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(out_rgn, cpid2 as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"cube-image");
    let _ = e::cap_copy_named(ctl2, cpid2 as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"cube-ctl");
    if let Some(sp) = e::build_startup_page(&[b"cube"], &[], &[]) { let _ = e::map_into(cpid2 as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(cpid2);
    e::sleep(100);
    let ctl2_id = e::cap_objid(ctl2).unwrap_or(0);
    let rep2_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let rep2_id = e::cap_objid(rep2_ep).unwrap_or(0);
    let rsess = match e::ClientSession::open(ctl2_id, rep2_id) { Some(s) => s, None => { e::console_write(b"[p2] run open fail\n"); e::exit(1) } };
    // argv bundle: /bin/sh -c "echo hi > /tmp/w; cat /tmp/w; echo CUBE_PULL_RUN_OK"
    let nb = RUN_BUNDLE;
    let abuf = match e::SharedBuffer::create(nb.len() + 16) { Some(mut b) => { b.as_mut_slice()[..nb.len()].copy_from_slice(nb); b }, None => e::exit(1) };
    let code = rsess.call_buffer(0x101, &[], &abuf);
    e::console_write(b"[p2] run word="); putn(code); e::console_write(b"\n");
    if code & (1u64 << 63) != 0 || code != 0 { e::console_write(b"[p2] RUN_FAIL\n"); e::exit(1); }
    e::console_write(b"CUBE_PULL_RUN_OK\n");
    e::exit(0)
}
extern crate alloc;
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
src = src.replace("[CUBE]", "[" + arr(cube) + "]").replace("[NETSTACK]", "[" + arr(netstack) + "]").replace("@PORT@", str(port)).replace("@REPO@", repo)
pull_req = os.environ.get("CUBE_PULL_REQ")
if pull_req:
    pull_req = pull_req.replace("@REPO@", repo).replace("\\", "\\\\").replace("\n", "\\n")
else:
    pull_req = "10.0.2.2:%d\\ndns=10.0.2.2:%d\\nhost=registry.test\\n%s:latest\\n" % (port, port + 1000, repo)
src = src.replace("@PULLREQ@", pull_req)
# HTTPS test mode: launcher trusts the build epoch baked into cube_rs; the test
# registry runs with a real TLS certificate (see CUBE_REG_TLS in the script).
bundle = struct.pack("<I", len(run_args))
for a in run_args:
    ab = a.encode(); bundle += struct.pack("<I", len(ab)) + ab
src = src.replace("@RUNBUNDLE@", ",".join(str(x) for x in bundle))
src = src.replace("[RNGD]", "[" + arr(rngd) + "]").replace("[FAULTMON]", "[" + arr(faultmon) + "]").replace("@BOOTUNIX@", boot_unix)
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -30 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }

LOG="$OUT/serial.log"
# The guest launcher exits after the run but the microkernel keeps spinning, so
# watch the serial log and stop QEMU as soon as the marker (or failure) appears.
( timeout 300 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
  -device virtio-rng-device \
  -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 ) &
QP=$!
FOUND=0
for _ in $(seq 1 300); do
  sleep 1
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "CUBE_PULL_RUN_OK"; then FOUND=1; break; fi
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "RUN_FAIL\|PULL_SIZE_FAIL\|PULL_FAIL"; then break; fi
  kill -0 $QP 2>/dev/null || break
done
kill $QP 2>/dev/null || true
pkill -P $QP 2>/dev/null || true
wait $QP 2>/dev/null || true
kill -9 $HP 2>/dev/null || true
if [ -n "${QEMU_HOST:-}" ] && [ -n "${RHP:-}" ]; then
  # Stop only this run's registry mirror by PID (no pkill of other tests' hosts).
  timeout 20 kubectl -n sandbox exec "$QEMU_HOST" -- bash -c 'kill -9 "$1" 2>/dev/null; true' -- "$RHP" >/dev/null 2>&1 || true
fi
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | tail -20
if [ "$FOUND" = "1" ]; then
  case "${CUBE_PULL_REQ:-}" in
    https://*) echo "PHASE2_REGISTRY_TLS_PASS" ;;
    *) echo "PHASE2_REGISTRY_PASS" ;;
  esac
else
  echo "PHASE2_REGISTRY_FAIL"; exit 1
fi
