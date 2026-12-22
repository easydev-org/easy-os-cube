#!/usr/bin/env bash
# run_x11_openbox.sh — X11 desktop session with the Openbox window manager inside
# a zone's private framebuffer.
#
# Same zero-copy chain as run_x11_fb0.sh (12 SharedPages fb-zone-a[.N] are the
# guest's /dev/fb0, the virtio-gpu resource backing and the scanout). The guest
# runs a real Xorg (fbdev) + a real window manager (Openbox, with fontconfig,
# libXft/pango/cairo) + an X11 client; the keyboard/mouse are driven ONLY by the
# external evdev injector (input-page ->
# /dev/input/event0/1 -> Xorg evdev driver; X11_NO_XTEST=1, no XTEST).
#
# Passes when the client window is actually managed by Openbox (reparented:
# WM_MANAGED=1), external evdev key/button events reach the managed window,
# X11_DEMO_OK + FB0_PIXELS_OK are printed, and the launcher observes the painted
# pixels in the zone framebuffer SharedPages.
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
XROOT="${XROOT:-/tmp/xchroot}"
TGT=x86_64-unknown-none
OUT="${CUBE_OUT:-/tmp/cube_x11_openbox}"
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
export PATH="$HOME/.cargo/bin:$PATH"
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/w" "$OUT/rootfs"
( cd "$EASYRT" && RUSTFLAGS="$CFLAGS" cargo build --target $TGT --release --offline 2>&1 | grep -E "^error" -A5 && exit 1 || true )
LIB="$EASYRT/target/$TGT/release/libeasyrt.rlib"
[ -f "$LIB" ] || LIB="$EASYRT/target/$TGT/debug/libeasyrt.rlib"
[ -f "$LIB" ] || { echo "no easyrt rlib"; exit 1; }
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/imagefs" "$S/imagefs_rs/src/main.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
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
( cd "$OUT/w/lsrv" && LSRV_PROG=/bin/sh LSRV_ARGV=/dev/null LSRV_FILES="" LSRV_DIRS="" cargo build --release --offline 2>&1 | grep -E "^error" -A8 | head -30 || true )
lsrv="$OUT/w/lsrv/target/$TGT/release/linuxserver"
[ -x "$lsrv" ] || { echo "linuxserver build failed"; exit 1; }
for b in gpud displaysrv; do
  rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/$b" "$S/desktop_rs/src/bin/$b.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
  [ -x "$OUT/$b" ] || { echo "$b build failed"; exit 1; }
done
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/inject" "$S/tests/x11_inject.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
[ -x "$OUT/inject" ] || { echo "injector build failed"; exit 1; }

gcc -O2 -o "$OUT/x11demo" "$S/tests/x11demo.c" -lXtst -lX11
gcc -O2 -o "$OUT/x11_launcher" "$S/tests/x11_launcher.c"

( cd "$XROOT" && tar cf - --exclude=./sys --exclude=./proc --exclude=./dev --exclude=./tmp/.X11-unix --exclude=./tmp/xorg.log* . ) | ( cd "$OUT/rootfs" && tar xf - )
mkdir -p "$OUT/rootfs/tmp" "$OUT/rootfs/etc/cube" "$OUT/rootfs/var/lib/xkb" "$OUT/rootfs/tmp/.X11-unix"
# Ensure the evdev Xorg input driver and its libs are present in the rootfs.
mkdir -p "$OUT/rootfs/usr/lib/xorg/modules/input" "$OUT/rootfs/usr/lib/x86_64-linux-gnu" "$OUT/rootfs/etc/X11"
[ -e "$OUT/rootfs/usr/lib/xorg/modules/input/evdev_drv.so" ] || cp /usr/lib/xorg/modules/input/evdev_drv.so "$OUT/rootfs/usr/lib/xorg/modules/input/"
for l in libevdev.so.2 libmtdev.so.1 libudev.so.1; do
  [ -e "$OUT/rootfs/usr/lib/x86_64-linux-gnu/$l" ] || cp "/usr/lib/x86_64-linux-gnu/$l" "$OUT/rootfs/usr/lib/x86_64-linux-gnu/"
done
# Deterministic Xorg config: fbdev on /dev/fb0 + real evdev kbd/pointer on
# the guest's virtual /dev/input/event0/1.
cat > "$OUT/rootfs/etc/X11/xorg.conf" <<'XEOF'
Section "Device"
    Identifier "fb0"
    Driver "fbdev"
    Option "fbdev" "/dev/fb0"
EndSection
Section "Screen"
    Identifier "screen0"
    Device "fb0"
    Monitor "mon0"
    DefaultDepth 24
    SubSection "Display"
        Depth 24
        Modes "128x96"
    EndSubSection
EndSection
Section "Monitor"
    Identifier "mon0"
    HorizSync 1-100
    VertRefresh 1-100
EndSection
Section "InputDevice"
    Identifier "kbd0"
    Driver "evdev"
    Option "Device" "/dev/input/event0"
EndSection
Section "InputDevice"
    Identifier "mouse0"
    Driver "evdev"
    Option "Device" "/dev/input/event1"
EndSection
Section "ServerFlags"
    Option "AutoAddDevices" "false"
    Option "AutoEnableDevices" "false"
EndSection
Section "ServerLayout"
    Identifier "layout0"
    Screen "screen0"
    InputDevice "mouse0" "CorePointer"
    InputDevice "kbd0" "CoreKeyboard"
EndSection
XEOF

# Window manager: Openbox + all its shared-library deps + fontconfig + fonts
# + its config. Self-contained: copied from the host into the guest rootfs.
mkdir -p "$OUT/rootfs/usr/bin" "$OUT/rootfs/etc/X11" "$OUT/rootfs/etc/fonts" "$OUT/rootfs/etc/xdg"
cp /usr/bin/openbox "$OUT/rootfs/usr/bin/openbox"
python3 - "$OUT/rootfs" <<'PYDEPS'
import subprocess, re, os, shutil, sys
dst = sys.argv[1]
libs = set()
seenv = dict(os.environ)
for b in ["/usr/bin/openbox"]:
    s = subprocess.check_output(["ldd", b], text=True)
    for l in s.splitlines():
        m = re.search(r"=>\s+(/\S+)", l) or re.match(r"\s*(/\S+)", l)
        if m: libs.add(m.group(1))
for f in sorted(libs):
    if f.startswith("/lib64/"):
        out = os.path.join(dst, "usr/lib/x86_64-linux-gnu", os.path.basename(f))
    else:
        out = os.path.join(dst, f.lstrip("/"))
    if not os.path.exists(out):
        os.makedirs(os.path.dirname(out), exist_ok=True)
        try: shutil.copy2(f, out)
        except OSError: pass
print("openbox libs:", len(libs))
PYDEPS
# X11 locale data + an openbox theme (openbox calls XSupportsLocale /
# XSetLocaleModifiers and loads its theme from /usr/share/themes).
mkdir -p "$OUT/rootfs/usr/share/X11"
cp -r /usr/share/X11/locale "$OUT/rootfs/usr/share/X11/locale"
mkdir -p "$OUT/rootfs/usr/share/themes"
cp -r /usr/share/themes/Clearlooks "$OUT/rootfs/usr/share/themes/Clearlooks" 2>/dev/null || true
cp -r /usr/share/themes/Default "$OUT/rootfs/usr/share/themes/Default" 2>/dev/null || true
# fontconfig config + DejaVu sans (openbox uses pango/Xft fonts)
cp -r /etc/fonts/* "$OUT/rootfs/etc/fonts/" 2>/dev/null || true
mkdir -p "$OUT/rootfs/usr/share/fonts/truetype/dejavu"
for f in DejaVuSans.ttf DejaVuSans-Bold.ttf DejaVuSans-Oblique.ttf DejaVuSans-BoldOblique.ttf DejaVuSansMono.ttf DejaVuSansMono-Bold.ttf; do
  [ -e "/usr/share/fonts/truetype/dejavu/$f" ] && cp "/usr/share/fonts/truetype/dejavu/$f" "$OUT/rootfs/usr/share/fonts/truetype/dejavu/"
done
cp -r /etc/xdg/openbox "$OUT/rootfs/etc/xdg/openbox"
# Keep a minimal, deterministic openbox rc.xml (tiny window decorations, 1 px
# border, no icon manager) so the 128x96 zone screen stays usable.
cat > "$OUT/rootfs/etc/xdg/openbox/rc.xml" <<'OBRC'
<?xml version="1.0" encoding="UTF-8"?>
<openbox_config xmlns="http://openbox.org/3.4/rc">
  <theme><name>Clearlooks</name><titleLayout></titleLayout><font place="ActiveWindow"><name>DejaVu Sans</name><size>4</size></font><font place="InactiveWindow"><name>DejaVu Sans</name><size>4</size></font></theme>
  <desktops><number>1</number></desktops>
  <resize><drawContents>yes</drawContents></resize>
  <focus><focusNew>yes</focusNew><followMouse>no</followMouse></focus>
  <placement><policy>Smart</policy></placement>
  <applications/>
</openbox_config>
OBRC
cat > "$OUT/rootfs/etc/fonts/fonts.conf" <<'FCONF'
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>/usr/share/fonts</dir>
  <cachedir>/tmp/fontcache</cachedir>
  <match target="pattern"><test name="family"><string>sans</string></test><edit name="family" mode="assign" binding="strong"><string>DejaVu Sans</string></edit></match>
</fontconfig>
FCONF

cp "$OUT/x11demo" "$OUT/x11_launcher" "$OUT/rootfs/tmp/"
chmod 755 "$OUT/rootfs/tmp/x11demo" "$OUT/rootfs/tmp/x11_launcher"
printf '/tmp/x11_launcher\0/tmp/x11demo\0' > "$OUT/rootfs/etc/cube/cmd"
printf '/\n' > "$OUT/rootfs/etc/cube/workdir"
python3 "$S/tools/cubepack.py" "$OUT/rootfs" "$OUT/rootfs.img"

python3 - "$OUT" "$lsrv" "$OUT/imagefs" <<'PY'
import sys, os
out, lsrv, imagefs = sys.argv[1], sys.argv[2], sys.argv[3]
src = r'''#![no_std]
#![no_main]
#![allow(unsafe_code)]
extern crate alloc;
use easyrt as e;
const IMAGEFS: &[u8] = include_bytes!("@IMAGEFS@");
const LSVR: &[u8] = include_bytes!("@LSVR@");
const ROOTFS_IMG: &[u8] = include_bytes!("@ROOTFS@");
const GPUD: &[u8] = include_bytes!("@GPUD@");
const DISPLAYSRV: &[u8] = include_bytes!("@DISPLAYSRV@");
const INJECT: &[u8] = include_bytes!("@INJECT@");
const W: usize = 128;
const H: usize = 96;
const NPAGES: usize = 12;
const INPUT_MAGIC: u32 = 0x494E_5054;
fn putn(mut v: u64) { let mut b = [0u8; 20]; let mut n = 0usize; if v == 0 { b[0] = b'0'; n = 1; } while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; } for i in 0..n { e::console_put(b[n - 1 - i]); } }
fn putx(v: u64) { e::console_write(b"0x"); let mut st = false; for i in (0..16).rev() { let d = ((v >> (i*4)) & 0xf) as u8; if d != 0 || st || i == 0 { st = true; e::console_put(if d < 10 { b'0' + d } else { b'a' + d - 10 }); } } }
fn pname(zone: u8, idx: usize, out: &mut [u8; 24]) -> usize {
    out[..8].copy_from_slice(b"fb-zone-"); out[8] = zone;
    let mut nl = 9usize;
    if idx > 0 { out[nl] = b'.'; nl += 1; let mut v = idx; let mut d = [0u8; 8]; let mut dn = 0usize; while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; } for k in (0..dn).rev() { out[nl] = d[k]; nl += 1; } }
    nl
}
fn main() -> ! {
    e::console_write(b"[ev] launcher up\n");
    let mut pages = [usize::MAX; NPAGES];
    for p in 0..NPAGES {
        let sp = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
        pages[p] = sp;
        if let Some(va) = e::map_shared(sp) { for b in e::slice_at_mut(va, 4096).iter_mut() { *b = 0; } }
    }
    // Shared input ring page: the external injector writes events, linuxserver reads.
    let ipage = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let iva = match e::map_shared(ipage) { Some(v) => v, None => e::exit(1) };
    {
        let mut b = e::slice_at_mut(iva, 4096);
        for x in b.iter_mut() { *x = 0; }
        b[0..4].copy_from_slice(&INPUT_MAGIC.to_le_bytes());
        b[4..8].copy_from_slice(&64u32.to_le_bytes()); // ring capacity (records)
    }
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
    if gpu_dev == usize::MAX { e::console_write(b"[ev] no virtio-gpu\n"); e::exit(1); }
    let gpid = match e::spawn_suspended_chunks(GPUD, 1) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(gpu_dev, gpid as usize, e::CAP_READ | e::CAP_WRITE, b"gpu-device");
    if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
        let _ = e::cap_copy_named(q, gpid as usize, e::CAP_READ | e::CAP_WRITE, b"gpu-queue");
    }
    for p in 0..NPAGES {
        let mut nm = [0u8; 24]; let nl = pname(b'a', p, &mut nm);
        let _ = e::cap_copy_named(pages[p], gpid as usize, e::CAP_READ, &nm[..nl]);
    }
    let greq = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let grep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let _ = e::cap_copy_named(greq, gpid as usize, e::CAP_RECV, b"gpud-req-recv");
    let _ = e::cap_copy_named(grep, gpid as usize, e::CAP_SEND, b"gpud-rep-send");
    if let Some(sp) = e::build_startup_page(&[b"gpud"], &[], &[]) { let _ = e::map_into(gpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(gpid);
    e::sleep(20);
    let dpid = match e::spawn_suspended_chunks(DISPLAYSRV, 1) { Some(p) => p, None => e::exit(1) };
    for p in 0..NPAGES {
        let mut nm = [0u8; 24]; let nl = pname(b'a', p, &mut nm);
        let _ = e::cap_copy_named(pages[p], dpid as usize, e::CAP_READ, &nm[..nl]);
    }
    let _ = e::cap_copy_named(greq, dpid as usize, e::CAP_SEND, b"gpud-req-send");
    let _ = e::cap_copy_named(grep, dpid as usize, e::CAP_RECV, b"gpud-rep-recv");
    let dreq = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let drep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let _ = e::cap_copy_named(dreq, dpid as usize, e::CAP_RECV, b"display-req-recv");
    let _ = e::cap_copy_named(drep, dpid as usize, e::CAP_SEND, b"display-rep-send");
    let bn = b"virtio-gpu"; let wb = b"128"; let hb = b"96"; let la = b"a";
    if let Some(sp) = e::build_startup_page(&[b"displaysrv", bn, wb, hb, la], &[], &[]) { let _ = e::map_into(dpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(dpid);
    e::sleep(30);

    let pages_img = ((ROOTFS_IMG.len() + 4095) / 4096) as u64;
    let rgn = match e::region_create_scatter(pages_img) { Some(r) => r, None => e::exit(1) };
    let va = match e::region_map(rgn) { Some(v) => v, None => e::exit(1) };
    unsafe { core::ptr::copy_nonoverlapping(ROOTFS_IMG.as_ptr(), va as *mut u8, ROOTFS_IMG.len()); }
    let fs_open = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let fpid = match e::spawn_suspended_chunks(IMAGEFS, 1) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(rgn, fpid as usize, e::CAP_READ | e::CAP_WRITE, b"cube-image");
    let _ = e::cap_copy_named(fs_open, fpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"fs-open");
    if let Some(sp) = e::build_startup_page(&[b"imagefs"], &[], &[]) { let _ = e::map_into(fpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(fpid);
    e::sleep(10);

    // External input injector task (reads no devices; writes the shared ring).
    let ipid = match e::spawn_suspended_chunks(INJECT, 1) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(ipage, ipid as usize, e::CAP_READ | e::CAP_WRITE, b"input-page");
    if let Some(sp) = e::build_startup_page(&[b"inject"], &[], &[]) { let _ = e::map_into(ipid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(ipid);

    let lpid = match e::spawn_suspended(LSVR) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(fs_open, lpid as usize, e::CAP_SEND, b"fs-open-send");
    let _ = e::cap_copy_named(ipage, lpid as usize, e::CAP_READ | e::CAP_WRITE, b"input-page");
    for p in 0..NPAGES {
        let mut nm = [0u8; 16]; nm[..7].copy_from_slice(b"fb0-buf");
        let mut nl = 7usize;
        if p > 0 { nm[nl] = b'.'; nl += 1; nm[nl] = b'0' + p as u8; nl += 1; }
        let _ = e::cap_copy_named(pages[p], lpid as usize, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, &nm[..nl]);
    }
    let wenv = b"FB0_W=128"; let henv = b"FB0_H=96"; let eev = b"X11_EVDEV=1"; let wm = b"X11_WM=/usr/bin/openbox"; let wma = b"X11_WM_ARGS=--sm-disable";
    if let Some(sp) = e::build_startup_page(&[b"linuxserver"], &[wenv, henv, eev, wm, wma], &[]) { let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(lpid);
    let code = e::wait(lpid);
    // Ask the injector to stop.
    { let mut b = e::slice_at_mut(iva, 4096); b[24..28].copy_from_slice(&1u32.to_le_bytes()); }
    let _ = e::wait(ipid);
    e::console_write(b"[ev] guest exit="); putn(code as u64); e::console_write(b"\n");

    // The WM may place/decorate the client at any origin; the client itself
    // already verified the exact pixels via /dev/fb0. Here just confirm the
    // zone SharedPages contain both the client background (green) and the
    // painted rect (red).
    let mut has_bg = false; let mut has_fg = false;
    for p in 0..NPAGES {
        if let Some(v) = e::map_shared(pages[p]) {
            let d = e::slice_at(v, 4096);
            let mut i = 0usize;
            while i + 4 <= 4096 {
                let px = u32::from_le_bytes([d[i], d[i+1], d[i+2], d[i+3]]) & 0xffffff;
                if px == 0x00ff00 { has_bg = true; }
                if px == 0xff0000 { has_fg = true; }
                i += 4;
            }
        }
    }
    e::console_write(b"[ev] zone fb green="); putn(has_bg as u64);
    e::console_write(b" red="); putn(has_fg as u64); e::console_write(b"\n");
    let ok = code == 0 && has_bg && has_fg;
    if ok { e::console_write(b"X11_OB_OK\n"); e::exit(0); }
    e::console_write(b"X11_OB_FAIL\n"); e::exit(1)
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
src = (src.replace("@IMAGEFS@", imagefs).replace("@LSVR@", lsrv)
          .replace("@ROOTFS@", os.path.join(out, "rootfs.img"))
          .replace("@GPUD@", os.path.join(out, "gpud"))
          .replace("@DISPLAYSRV@", os.path.join(out, "displaysrv"))
          .replace("@INJECT@", os.path.join(out, "inject")))
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -30 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }
LOG="$OUT/serial.log"
( timeout 280 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 512M -nographic -no-reboot -global virtio-mmio.force-legacy=false -device virtio-gpu-device -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 ) &
QP=$!
FOUND=0
for _ in $(seq 1 270); do
  sleep 1
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "X11_OB_OK" && tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "WM_MANAGED=1" && tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "X11_DEMO_OK"; then FOUND=1; break; fi
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "X11_OB_FAIL"; then break; fi
  kill -0 $QP 2>/dev/null || break
done
kill $QP 2>/dev/null || true; pkill -P $QP 2>/dev/null || true; wait $QP 2>/dev/null || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | grep -aE "^\[wm\]|^\[inj\]|XLAUNCH_(READY|CLIENT|DONE|WM)|XOPEN|FB0_PIXELS|X11_DEMO|GOT_|EVENTS|PIXEL=|XTEST|FAIL|X11_WM|segv|WM_MANAGED|ORIGIN|X11_DEMO" | tail -60
if [ "$FOUND" = "1" ]; then echo "X11_OB_PASS"; else echo "X11_OB_FAIL"; exit 1; fi
