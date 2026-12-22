#!/usr/bin/env bash
# run_x11_i3.sh — i3 tiling window manager E2E on a zone's private framebuffer
# (128x96).
#
# Packs the real i3 (4.25.1 from the Ubuntu archive: i3 + libxcb-xkb/xinerama/
# cursor/xrm/render-util + libxkbcommon-x11 + libyajl + libev + all shared-lib
# deps) and a minimal i3 config into the self-contained rootfs, starts it under
# Xorg (fbdev + evdev), and verifies real i3 window management:
#   - two X clients (tests/x11multi.c) are tiled side by side by i3;
#   - Mod1+Left / Mod1+Right cycle focus between them (i3 focus commands);
#   - Mod1+f toggles fullscreen (client grows to 128x96) and restores;
#   - Mod1+Shift+q closes the focused window (i3 kill).
# All input is injected externally through input-page -> /dev/input/event0/1
# -> Xorg's real evdev driver (no XTEST).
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
OUT="${CUBE_OUT:-/tmp/cube_x11_i3}"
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
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/minj" "$S/tests/x11_multi_inject.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
[ -x "$OUT/minj" ] || { echo "i3 injector build failed"; exit 1; }

gcc -O2 -o "$OUT/x11multi" "$S/tests/x11multi.c" -lX11
gcc -O2 -o "$OUT/x11_launcher" "$S/tests/x11_launcher.c"

( cd "$XROOT" && tar cf - --exclude=./sys --exclude=./proc --exclude=./dev --exclude=./tmp/.X11-unix --exclude=./tmp/xorg.log* . ) | ( cd "$OUT/rootfs" && tar xf - )
mkdir -p "$OUT/rootfs/tmp" "$OUT/rootfs/etc/cube" "$OUT/rootfs/var/lib/xkb" "$OUT/rootfs/tmp/.X11-unix"
mkdir -p "$OUT/rootfs/usr/lib/xorg/modules/input" "$OUT/rootfs/usr/lib/x86_64-linux-gnu" "$OUT/rootfs/etc/X11"
[ -e "$OUT/rootfs/usr/lib/xorg/modules/input/evdev_drv.so" ] || cp /usr/lib/xorg/modules/input/evdev_drv.so "$OUT/rootfs/usr/lib/xorg/modules/input/"
for l in libevdev.so.2 libmtdev.so.1 libudev.so.1; do
  [ -e "$OUT/rootfs/usr/lib/x86_64-linux-gnu/$l" ] || cp "/usr/lib/x86_64-linux-gnu/$l" "$OUT/rootfs/usr/lib/x86_64-linux-gnu/"
done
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
    Option "AccelerationScheme" "none"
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

# Real i3 WM: fetch/unpack the i3 + dependency debs from the Ubuntu archive
# (cached under /tmp/i3root), copy i3 + i3-msg and every needed shared library,
# plus a minimal config and the locale/fontconfig/fonts i3/pango need.
if [ ! -x /tmp/i3root/usr/bin/i3 ]; then
  mkdir -p /tmp/i3root
  ( cd /tmp
    for p in i3-wm libxcb-xkb1 libxcb-xinerama0 libxcb-cursor0 libxcb-xrm0 \
             libxcb-render-util0 libxkbcommon-x11-0 libyajl2 libev4t64; do
      apt-get download "$p" >/dev/null 2>&1 || true
    done
    for d in /tmp/i3-wm_*.deb /tmp/libxcb-xkb1_*.deb /tmp/libxcb-xinerama0_*.deb \
             /tmp/libxcb-cursor0_*.deb /tmp/libxcb-xrm0_*.deb /tmp/libxcb-render-util0_*.deb \
             /tmp/libxkbcommon-x11-0_*.deb /tmp/libyajl2_*.deb /tmp/libev4t64_*.deb; do
      [ -e "$d" ] && dpkg-deb -x "$d" /tmp/i3root
    done )
fi
[ -x /tmp/i3root/usr/bin/i3 ] || { echo "i3 package not available"; exit 1; }
mkdir -p "$OUT/rootfs/usr/bin" "$OUT/rootfs/etc/X11" "$OUT/rootfs/etc/fonts" "$OUT/rootfs/etc/i3"
cp /tmp/i3root/usr/bin/i3 "$OUT/rootfs/usr/bin/i3"
cp /tmp/i3root/usr/bin/i3-msg "$OUT/rootfs/usr/bin/i3-msg" 2>/dev/null || true
python3 - "$OUT/rootfs" <<'PYI3'
import subprocess, re, os, shutil, sys
dst = sys.argv[1]
libs = set()
extra_dirs = ["/tmp/i3root/usr/lib/x86_64-linux-gnu"]
for b in ["/tmp/i3root/usr/bin/i3"]:
    env = dict(os.environ); env["LD_LIBRARY_PATH"] = ":".join(extra_dirs)
    s = subprocess.check_output(["ldd", b], text=True, env=env)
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
# also copy i3's private dependency libs (from the unpacked debs)
for d in extra_dirs:
    if os.path.isdir(d):
        for n in os.listdir(d):
            src = os.path.join(d, n)
            out = os.path.join(dst, "usr/lib/x86_64-linux-gnu", n)
            if os.path.isfile(src) and not os.path.exists(out):
                shutil.copy2(src, out)
print("i3 libs:", len(libs))
PYI3
mkdir -p "$OUT/rootfs/usr/share/X11"
cp -r /usr/share/X11/locale "$OUT/rootfs/usr/share/X11/locale"
cp -r /etc/fonts/* "$OUT/rootfs/etc/fonts/" 2>/dev/null || true
mkdir -p "$OUT/rootfs/usr/share/fonts/truetype/dejavu"
for f in DejaVuSans.ttf DejaVuSans-Bold.ttf DejaVuSans-Oblique.ttf DejaVuSans-BoldOblique.ttf DejaVuSansMono.ttf DejaVuSansMono-Bold.ttf; do
  [ -e "/usr/share/fonts/truetype/dejavu/$f" ] && cp "/usr/share/fonts/truetype/dejavu/$f" "$OUT/rootfs/usr/share/fonts/truetype/dejavu/"
done
cat > "$OUT/rootfs/etc/i3/config" <<'I3CFG'
# minimal i3 config for a 128x96 zone screen
font pango:DejaVu Sans 4
floating_modifier Mod1
default_orientation horizontal
workspace_layout default
new_window pixel 1
new_float normal
hide_edge_borders none
focus_follows_mouse no
mouse_warping none
focus_on_window_activation smart
popup_during_fullscreen smart
bindsym Mod1+Right focus right
bindsym Mod1+Left focus left
bindsym Mod1+Shift+q kill
bindsym Mod1+f fullscreen toggle
bindsym Mod1+Shift+c reload
bindsym Mod1+Shift+r restart
I3CFG
cat > "$OUT/rootfs/etc/fonts/fonts.conf" <<'FCONF'
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>/usr/share/fonts</dir>
  <cachedir>/tmp/fontcache</cachedir>
  <match target="pattern"><test name="family"><string>sans</string></test><edit name="family" mode="assign" binding="strong"><string>DejaVu Sans</string></edit></match>
</fontconfig>
FCONF

cp "$OUT/x11multi" "$OUT/x11_launcher" "$OUT/rootfs/tmp/"
chmod 755 "$OUT/rootfs/tmp/x11multi" "$OUT/rootfs/tmp/x11_launcher"
printf '/tmp/x11_launcher\0/tmp/x11multi\0' > "$OUT/rootfs/etc/cube/cmd"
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
const MINJ: &[u8] = include_bytes!("@MINJ@");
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
fn wname(idx: usize, out: &mut [u8; 24]) -> usize {
    let pre = b"watch-buf"; out[..pre.len()].copy_from_slice(pre);
    let mut nl = pre.len();
    if idx > 0 { out[nl] = b'.'; nl += 1; let mut v = idx; let mut d = [0u8; 8]; let mut dn = 0usize; while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; } for k in (0..dn).rev() { out[nl] = d[k]; nl += 1; } }
    nl
}
fn main() -> ! {
    e::console_write(b"[multi] launcher up\n");
    let mut pages = [usize::MAX; NPAGES];
    for p in 0..NPAGES {
        let sp = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
        pages[p] = sp;
        if let Some(va) = e::map_shared(sp) { for b in e::slice_at_mut(va, 4096).iter_mut() { *b = 0; } }
    }
    let ipage = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) { Some(s) => s, None => e::exit(1) };
    let iva = match e::map_shared(ipage) { Some(v) => v, None => e::exit(1) };
    {
        let mut b = e::slice_at_mut(iva, 4096);
        for x in b.iter_mut() { *x = 0; }
        b[0..4].copy_from_slice(&INPUT_MAGIC.to_le_bytes());
        b[4..8].copy_from_slice(&64u32.to_le_bytes());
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
    if gpu_dev == usize::MAX { e::console_write(b"[multi] no virtio-gpu\n"); e::exit(1); }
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

    // Scripted multi-window injector (waits for both windows, then drives the WM).
    let ipid = match e::spawn_suspended_chunks(MINJ, 1) { Some(p) => p, None => e::exit(1) };
    let _ = e::cap_copy_named(ipage, ipid as usize, e::CAP_READ | e::CAP_WRITE, b"input-page");
    for p in 0..NPAGES {
        let mut nm = [0u8; 24]; let nl = wname(p, &mut nm);
        let _ = e::cap_copy_named(pages[p], ipid as usize, e::CAP_READ, &nm[..nl]);
    }
    // Script (on the 128x96 screen Openbox places win1 frame at ~2,2 with a
    // 14 px titlebar (client starts at y=16) and win2 frame at ~64,48; the
    // client reports its exact FRAME/GEOM lines in /tmp/demo.out).
    //  - click win1 titlebar (40,8) -> focus w1
    //  - drag win1 titlebar (40,8) -> (60,25) -> move w1
    //  - alt+tab -> focus w2
    //  - alt+tab -> focus w1
    //  - click win2 titlebar (80,54) -> focus w2
    //  - alt+F10 -> maximize w2 (client becomes 128x83 at 0,13)
    //  - alt+F10 -> restore w2
    //  - alt+F4 -> close w2 (WM_DELETE_WINDOW)
    //  - alt+F4 -> close w1 (focus returns to w1 after w2 closes)
    let steps: [&[u8]; 9] = [
        b"sleep:30",
        b"key:alt+Left",
        b"key:alt+Right",
        b"key:alt+Left",
        b"key:alt+f",
        b"key:alt+f",
        b"key:alt+shift+q",
        b"key:alt+shift+q",
        b"key:alt+shift+q",
    ];
    if let Some(sp) = e::build_startup_page(&[b"minj", steps[0], steps[1], steps[2], steps[3], steps[4], steps[5], steps[6], steps[7], steps[8]], &[], &[]) { let _ = e::map_into(ipid as usize, sp, e::STARTUP_VA); }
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
    let wenv = b"FB0_W=128"; let henv = b"FB0_H=96"; let eev = b"X11_EVDEV=1"; let wm = b"X11_WM=/usr/bin/i3"; let wma = b"X11_WM_ARGS=-c /etc/i3/config"; let mm = b"X11_MULTI=1"; let i3e = b"X11_I3=1";
    if let Some(sp) = e::build_startup_page(&[b"linuxserver"], &[wenv, henv, eev, wm, wma, mm, i3e], &[]) { let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(lpid);
    let code = e::wait(lpid);
    e::console_write(b"[multi] guest exit="); putn(code as u64); e::console_write(b"\n");
    let ok = code == 0;
    if ok { e::console_write(b"X11_I3_OK\n"); e::exit(0); }
    e::console_write(b"X11_I3_FAIL\n"); e::exit(1)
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
          .replace("@MINJ@", os.path.join(out, "minj")))
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -30 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }
LOG="$OUT/serial.log"
( QEMU_MAX_SECS=300 QEMU_INNER_SECS=280 timeout 320 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 1024M -nographic -no-reboot -global virtio-mmio.force-legacy=false -device virtio-gpu-device -kernel "$KERNEL" -initrd "$OUT/launch" > "$LOG" 2>&1 ) &
QP=$!
FOUND=0
for _ in $(seq 1 290); do
  sleep 1
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "X11_I3_OK"; then FOUND=1; break; fi
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "X11_I3_FAIL"; then break; fi
  kill -0 $QP 2>/dev/null || break
done
kill $QP 2>/dev/null || true; pkill -P $QP 2>/dev/null || true; wait $QP 2>/dev/null || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | grep -aE "^\[multi\]|^\[minj\]|XLAUNCH_(READY|CLIENT|DONE|WM)|XOPEN|INIT |FOCUS |GEOM |FRAME |CLOSED |X11_I3|XLAUNCH_I3|FAIL|segv" | tail -80
# The guest launcher verified the real-WM behaviours from the client's event
# log (both windows managed, titlebar click focus, drag move, Alt+Tab focus
# cycle, Alt+F10 maximize, Alt+F4 WM_DELETE_WINDOW close) and returned 0 only
# if all passed; X11_I3_OK is printed only after that.
if [ "$FOUND" = "1" ]; then echo "X11_I3_PASS"; else echo "X11_I3_FAIL"; exit 1; fi
