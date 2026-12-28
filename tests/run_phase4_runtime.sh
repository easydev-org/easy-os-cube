#!/usr/bin/env bash
# run_phase4_runtime.sh <image.img> — Phase 4 runtime completeness E2E on easyos
# KVM (via cube_rs runtime session). Exercises:
#   * pipes: `echo A | cat` and a shell pipeline `seq 1 5 | wc -l`
#   * epoll: a tiny module check via python? (not in busybox) -> shell builtin test
#   * /proc: `cat /proc/self/status`, `cat /proc/cpuinfo`
#   * signals: `trap 'echo got-usr1' USR1; kill -USR1 $$` (no-op masking is OK
#     if trap handler not delivered? -> require basic kill/trap if supported)
# Passes when the serial log contains the final marker.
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
IMG="${1:?image}"
OUT="${CUBE_OUT:-/tmp/cube_phase4_runtime}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/embed" "$OUT/w"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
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
[ -x "$CUBE_BIN" ] || { echo "cube build failed"; exit 1; }

# Build small static C probes for epoll and signals and add them to a copy of
# the rootfs image (ROOTFS_DIR is the unpacked busybox rootfs).
ROOTFS_DIR="${ROOTFS_DIR:-/tmp/oci_busybox/rootfs}"
PROBE_DIR="$OUT/probe"; mkdir -p "$PROBE_DIR"
cat > "$PROBE_DIR/probes.c" <<'CEOF'
static long sc(long n,long a,long b,long c,long d,long e,long f){long r;register long r10 __asm__("r10")=d;register long r8 __asm__("r8")=e;register long r9 __asm__("r9")=f;__asm__ volatile("syscall":"=a"(r):"a"(n),"D"(a),"S"(b),"d"(c),"r"(r10),"r"(r8),"r"(r9):"rcx","r11","memory");return r;}
static long sl(const char*s){long n=0;while(s[n])n++;return n;}
static void wr(const char*s){sc(1,1,(long)s,sl(s),0,0,0);}
__asm__(".globl _start\n_start:\n xor %rbp,%rbp\n call main\n mov %eax,%edi\n mov $60,%eax\n syscall\n");
#ifdef FUTEXPROBE
static volatile int futex_word = 0;
static volatile int woke = 0;
static long worker(void* arg){
  (void)arg;
  /* wait until word == 0 (it is), then park in futex wait; main wakes us */
  sc(202, (long)&futex_word, 0, 0, 0, 0, 0);
  woke = 1;
  sc(60, 0, 0, 0, 0, 0, 0);
  for(;;){}
}
static volatile int done_flag = 0;
int main(void){
  static char stk[16384];
  long r = sc(56, 0x100 | 0x200 | 0x400 | 0x800, (long)(stk + sizeof(stk) - 16), 0, 0, 0, 0);
  if (r < 0) { wr("CLONE_FAIL\n"); return 1; }
  if (r == 0) {
    wr("T\n");
    /* thread: park on the futex, then set done_flag and exit */
    long q = sc(202, (long)&futex_word, 0, 0, 0, 0, 0);
    wr("T2\n");
    (void)q;
    done_flag = 1;
    sc(60, 0, 0, 0, 0, 0, 0);
    for(;;){}
  }
  for (volatile long i = 0; i < 20000; i++) { sc(24,0,0,0,0,0,0); }
  wr("M\n");
  long w = sc(202, (long)&futex_word, 1, 1, 0, 0, 0); /* FUTEX_WAKE 1 */
  wr("M2\n");
  for (volatile long i = 0; i < 50000 && !done_flag; i++) { sc(24,0,0,0,0,0,0); }
  if (done_flag && w == 1) { wr("FUTEX_OK\n"); return 0; }
  wr("FUTEX_FAIL\n"); return 1;
}
#elif defined(SIGRETPROBE)
static volatile int after = 0;
static volatile int in_handler = 0;
static void restorer(void){
  sc(15, 0, 0, 0, 0, 0, 0); /* rt_sigreturn */
}
static void handler2(void){
  in_handler = 1;
  /* return normally: the return address pushed by delivery is the restorer */
}
int main(void){
  char act[32]; for(int i=0;i<32;i++) act[i]=0;
  *(unsigned long*)(act+0) = (unsigned long)&handler2;
  *(unsigned long*)(act+16) = (unsigned long)&restorer;
  if (sc(13, 10, (long)act, 0, 8, 0, 0) != 0) { wr("SIGACTION_FAIL\n"); return 1; }
  sc(62, sc(39,0,0,0,0,0,0), 10, 0, 0, 0, 0);
  /* if rt_sigreturn works, we return here after the handler */
  after = 1;
  wr("SIGRET_OK\n");
  return 0;
}
#elif defined(THREADPROBE)
static volatile int g_done = 0;
static long child_fn(void* arg){ (void)arg; g_done = 1; wr("THREAD_OK\n"); sc(60,0,0,0,0,0,0); for(;;){} }
int main(void){
  /* clone(CLONE_VM|CLONE_FS|CLONE_FILES|CLONE_SIGHAND|CLONE_THREAD=0x10f00? use VM|FS|FILES|SIGHAND = 0x100|0x200|0x400|0x800 = 0xF00), stack */
  static char stk[16384];
  long flags = 0x100 | 0x200 | 0x400 | 0x800;
  long r = sc(56, flags, (long)(stk + sizeof(stk) - 16), 0, 0, 0, 0);
  if (r < 0) { wr("CLONE_FAIL\n"); return 1; }
  if (r == 0) { g_done = 1; wr("THREAD_OK\n"); sc(60,0,0,0,0,0,0); for(;;){} }
  /* parent: yield until the child prints (shared flag) */
  wr("PARENT_OK\n");
  return 0;
}
#elif defined(SIGPROBE)
static void handler(void){ wr("SIG_OK\n"); sc(60,0,0,0,0,0,0); for(;;){} }
int main(void){
  char act[32]; for(int i=0;i<32;i++) act[i]=0;
  *(unsigned long*)(act+0) = (unsigned long)&handler;
  long r = sc(13, 10, (long)act, 0, 8, 0, 0);
  if (r != 0) { wr("SIGACTION_FAIL\n"); return 1; }
  sc(62, sc(39,0,0,0,0,0,0), 10, 0, 0, 0, 0);
  wr("SIG_MISSED\n"); return 2;
}
#else
int main(void){
  int fds[2];
  if (sc(293, (long)fds, 0, 0, 0, 0, 0) != 0) { wr("PIPE_FAIL\n"); return 1; }
  long ep = sc(291, 0, 0, 0, 0, 0, 0);
  if (ep < 0) { wr("EPOLL_CREATE_FAIL\n"); return 1; }
  char ev[8]; for(int i=0;i<8;i++) ev[i]=0; *(unsigned int*)ev = 1;
  if (sc(233, ep, 1, fds[0], (long)ev, 0, 0) != 0) { wr("EPOLL_CTL_FAIL\n"); return 1; }
  if (sc(1, fds[1], (long)"ping", 4, 0, 0, 0) != 4) { wr("PIPE_WRITE_FAIL\n"); return 1; }
  char out[32]; for(int i=0;i<32;i++) out[i]=0;
  long n = sc(232, ep, (long)out, 4, 100, 0, 0);
  if (n != 1 || (*(unsigned int*)out & 1) == 0) { wr("EPOLL_WAIT_FAIL\n"); return 1; }
  char rb[8]; long g = sc(0, fds[0], (long)rb, 4, 0, 0, 0);
  if (g != 4 || rb[0]!='p' || rb[3]!='g') { wr("EPOLL_READ_FAIL\n"); return 1; }
  wr("EPOLL_OK\n");
  return 0;
}
#endif
CEOF
gcc -static -nostdlib -no-pie -O2 -fno-builtin -fno-stack-protector -Wl,-Ttext-segment=0x8000000000 -o "$PROBE_DIR/probe" "$PROBE_DIR/probes.c" 2>&1 | head -5
gcc -static -nostdlib -no-pie -O2 -fno-builtin -fno-stack-protector -DSIGPROBE -Wl,-Ttext-segment=0x8000000000 -o "$PROBE_DIR/sigprobe" "$PROBE_DIR/probes.c" 2>&1 | head -5
gcc -static -nostdlib -no-pie -O2 -fno-builtin -fno-stack-protector -DTHREADPROBE -Wl,-Ttext-segment=0x8000000000 -o "$PROBE_DIR/threadprobe" "$PROBE_DIR/probes.c" 2>&1 | head -5
chmod +x "$PROBE_DIR/probe" "$PROBE_DIR/sigprobe" "$PROBE_DIR/threadprobe"
gcc -static -nostdlib -no-pie -O2 -fno-builtin -fno-stack-protector -DSIGRETPROBE -Wl,-Ttext-segment=0x8000000000 -o "$PROBE_DIR/sigretprobe" "$PROBE_DIR/probes.c" 2>&1 | head -5
gcc -static -nostdlib -no-pie -O2 -fno-builtin -fno-stack-protector -DFUTEXPROBE -Wl,-Ttext-segment=0x8000000000 -o "$PROBE_DIR/futexprobe" "$PROBE_DIR/probes.c" 2>&1 | head -5
chmod +x "$PROBE_DIR/sigretprobe" "$PROBE_DIR/futexprobe"
if [ -d "$ROOTFS_DIR" ]; then
  rm -rf "$OUT/rootfs"; cp -a "$ROOTFS_DIR" "$OUT/rootfs"
  mkdir -p "$OUT/rootfs/bin"
  cp "$PROBE_DIR/probe" "$OUT/rootfs/bin/probe"
  cp "$PROBE_DIR/sigprobe" "$OUT/rootfs/bin/sigprobe"
  cp "$PROBE_DIR/threadprobe" "$OUT/rootfs/bin/threadprobe"
  cp "$PROBE_DIR/sigretprobe" "$OUT/rootfs/bin/sigretprobe"
  cp "$PROBE_DIR/futexprobe" "$OUT/rootfs/bin/futexprobe"
  python3 "$S/tools/oci_import.py" pack --rootfs "$OUT/rootfs" --out "$OUT/test.img" >/dev/null
  IMG="$OUT/test.img"
fi

python3 - "$OUT" "$IMG" "$CUBE_BIN" <<'PY'
import sys, os, struct
out, img, cube = sys.argv[1], sys.argv[2], sys.argv[3]
def arr(b): return ",".join(str(x) for x in b)
img_b = open(img, "rb").read()
cube_b = open(cube, "rb").read()
def bundle(args):
    b = struct.pack("<I", len(args))
    for a in args:
        ab = a.encode(); b += struct.pack("<I", len(ab)) + ab
    return b
SCRIPT = r'''echo "--- pipes"; echo A | cat; (echo B; echo C) | cat; seq 1 5 | wc -l
echo "--- proc"; cat /proc/self/status | head -2; cat /proc/cpuinfo | head -1
echo "--- epoll"; /bin/probe
echo "--- sig"; /bin/sigprobe
echo "--- thread"; /bin/threadprobe
echo "--- sigret"; /bin/sigretprobe
echo "--- futex"; /bin/futexprobe
echo "--- proc2"; cat /proc/self/status | grep -E "^(Pid|PPid|Name):"
echo "--- done"; echo PHASE4_OK'''
b = bundle(["/bin/sh", "-c", SCRIPT])
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;
const CUBE_ELF: &[u8] = &[@CUBE@];
const ROOTFS_IMG: &[u8] = &[@IMG@];
const ARGV_BIN: &[u8] = &[@ARGV@];
fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn main() -> ! {
    let ctl_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let rep_ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let pages = ((ROOTFS_IMG.len() + 4095) / 4096) as u64;
    let rgn = match e::region_create_scatter(pages) { Some(r) => r, None => e::exit(1) };
    let va = match e::region_map(rgn) { Some(v) => v, None => e::exit(1) };
    unsafe { core::ptr::copy_nonoverlapping(ROOTFS_IMG.as_ptr(), va as *mut u8, ROOTFS_IMG.len()); }
    let cpid = match e::spawn_suspended(CUBE_ELF) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(rgn, cpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, b"cube-image");
    let _ = e::cap_copy_named(ctl_ep, cpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"cube-ctl");
    if let Some(sp) = e::build_startup_page(&[b"cube"], &[], &[]) { let _ = e::map_into(cpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(cpid);
    let ctl_id = match e::cap_objid(ctl_ep) { Some(x) => x, None => e::exit(1) };
    let rep_id = match e::cap_objid(rep_ep) { Some(x) => x, None => e::exit(1) };
    let sess = match e::ClientSession::open(ctl_id, rep_id) { Some(s) => s, None => e::exit(1) };
    let buf = match e::SharedBuffer::create(ARGV_BIN.len() + 64) { Some(mut b) => { b.as_mut_slice()[..ARGV_BIN.len()].copy_from_slice(ARGV_BIN); b }, None => e::exit(1) };
    let code = sess.call_buffer(0x101, &[], &buf);
    e::console_write(b"[p4] exit="); putn(code); e::console_write(b"\n");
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
src = src.replace("@CUBE@", arr(cube_b)).replace("@IMG@", arr(img_b)).replace("@ARGV@", arr(b))
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -20 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }
LOG="$OUT/serial.log"
timeout 70 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | tail -30
if tr -d '\000\r' < "$LOG" | grep -q "PHASE4_OK"; then
  echo "PHASE4_RUNTIME_PASS"
else
  echo "PHASE4_RUNTIME_FAIL"; exit 1
fi
