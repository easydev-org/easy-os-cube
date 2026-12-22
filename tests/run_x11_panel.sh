#!/usr/bin/env bash
# run_x11_panel.sh — real tint2 panel (taskbar) E2E on an Openbox desktop in a
# zone's private framebuffer (128x96).
#
# Packs the real tint2 binary + its libraries + a minimal 128x96 config into
# the self-contained rootfs, starts it alongside Openbox, and verifies that the
# panel itself renders and that clicking its taskbar items switches the active
# window between two real X clients (tint2 sends _NET_ACTIVE_WINDOW, Openbox
# focuses the window). All input is injected externally through input-page ->
# /dev/input/event0/1 -> Xorg's real evdev driver (no XTEST).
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
OUT="${CUBE_OUT:-/tmp/cube_x11_panel}"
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
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/minj" "$S/tests/x11_panel_inject.rs" 2>&1 | grep -E "^error" -A6 | head -20 || true
[ -x "$OUT/minj" ] || { echo "panel injector build failed"; exit 1; }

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

# Openbox + libs + locale + theme + fonts (same self-contained recipe as the
# openbox tests), with a titlebar that has Maximize + Close buttons and the
# standard Alt+Tab / Alt+F4 / Alt+F10 keybindings.
mkdir -p "$OUT/rootfs/usr/bin" "$OUT/rootfs/etc/X11" "$OUT/rootfs/etc/fonts" "$OUT/rootfs/etc/xdg"
cp /usr/bin/openbox "$OUT/rootfs/usr/bin/openbox"
python3 - "$OUT/rootfs" <<'PYDEPS'
import subprocess, re, os, shutil, sys
dst = sys.argv[1]
libs = set()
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
# Real tint2 panel binary + its shared libs (Xcomposite/Xdamage are the only
# ones not already pulled in by openbox) + a deterministic 128x96 config.
# The self-contained test fetches tint2 from Ubuntu's archive if it is not
# already unpacked under /tmp/tint2x (no pre-built binary is committed).
if [ ! -x /tmp/tint2x/usr/bin/tint2 ]; then
  mkdir -p /tmp/tint2x
  ( cd /tmp && apt-get download tint2 >/dev/null 2>&1 || true )
  T2DEB="$(ls -t /tmp/tint2_*.deb 2>/dev/null | head -1 || true)"
  if [ -z "$T2DEB" ]; then echo "tint2 package not available"; exit 1; fi
  dpkg-deb -x "$T2DEB" /tmp/tint2x
fi
cp /tmp/tint2x/usr/bin/tint2 "$OUT/rootfs/usr/bin/tint2"
python3 - "$OUT/rootfs" <<'PYTINT'
import subprocess, re, os, shutil, sys
dst = sys.argv[1]
libs = set()
s = subprocess.check_output(["ldd", "/tmp/tint2x/usr/bin/tint2"], text=True)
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
print("tint2 libs:", len(libs))
PYTINT
mkdir -p "$OUT/rootfs/etc/xdg/tint2"
# Minimal 128x96 tint2 config (panel at the top with taskbar items only).
cat > "$OUT/rootfs/etc/xdg/tint2/tint2rc" <<'T2RC'
rounded = 0
border_width = 0
border_sides = TBLR
background_color = #000000 60
border_color = #000000 30
background_color_hover = #000000 60
border_color_hover = #000000 30
background_color_pressed = #000000 60
border_color_pressed = #000000 30
rounded = 0
border_width = 1
border_sides = TBLR
background_color = #777777 20
border_color = #777777 30
background_color_hover = #aaaaaa 22
border_color_hover = #eaeaea 44
background_color_pressed = #555555 4
border_color_pressed = #eaeaea 44
rounded = 0
border_width = 1
border_sides = TBLR
background_color = #777777 20
border_color = #ffffff 40
background_color_hover = #aaaaaa 22
border_color_hover = #eaeaea 44
background_color_pressed = #555555 4
border_color_pressed = #eaeaea 44
rounded = 0
border_width = 1
border_sides = TBLR
background_color = #aa4400 100
border_color = #aa7733 100
background_color_hover = #cc7700 100
border_color_hover = #aa7733 100
background_color_pressed = #555555 4
border_color_pressed = #aa7733 100
rounded = 1
border_width = 1
border_sides = TBLR
background_color = #222222 100
border_color = #333333 100
background_color_hover = #ffffaa 100
border_color_hover = #000000 100
background_color_pressed = #ffffaa 100
border_color_pressed = #000000 100
panel_items = T
panel_position = top center horizontal
panel_size = 128 14
panel_margin = 0 0
panel_padding = 2 0
panel_background_id = 1
wm_menu = 0
taskbar_mode = single_desktop
taskbar_padding = 1 1 1
task_icon = 0
task_text = 1
task_maximum_size = 60 12
task_padding = 1 0
task_font = DejaVu Sans 4
task_font_color = #ffffff 100
task_active_font_color = #ffff00 100
task_background_id = 2
task_active_background_id = 3
systray_padding = 0 0 2
time1_format =
time2_format =
battery = 0
tooltip = 0
separator = 0
T2RC
# tint2 looks for an icon theme; point it at the packaged default icon.
mkdir -p "$OUT/rootfs/usr/share/icons/hicolor/48x48/apps"
cp /tmp/tint2x/usr/share/tint2/default_icon.png "$OUT/rootfs/usr/share/icons/hicolor/48x48/apps/tint2.png" 2>/dev/null || true
mkdir -p "$OUT/rootfs/usr/share/X11"
cp -r /usr/share/X11/locale "$OUT/rootfs/usr/share/X11/locale"
mkdir -p "$OUT/rootfs/usr/share/themes"
cp -r /usr/share/themes/Clearlooks "$OUT/rootfs/usr/share/themes/Clearlooks" 2>/dev/null || true
cp -r /usr/share/themes/Default "$OUT/rootfs/usr/share/themes/Default" 2>/dev/null || true
cp -r /etc/fonts/* "$OUT/rootfs/etc/fonts/" 2>/dev/null || true
mkdir -p "$OUT/rootfs/usr/share/fonts/truetype/dejavu"
for f in DejaVuSans.ttf DejaVuSans-Bold.ttf DejaVuSans-Oblique.ttf DejaVuSans-BoldOblique.ttf DejaVuSansMono.ttf DejaVuSansMono-Bold.ttf; do
  [ -e "/usr/share/fonts/truetype/dejavu/$f" ] && cp "/usr/share/fonts/truetype/dejavu/$f" "$OUT/rootfs/usr/share/fonts/truetype/dejavu/"
done
cp -r /etc/xdg/openbox "$OUT/rootfs/etc/xdg/openbox"
cat > "$OUT/rootfs/etc/xdg/openbox/rc.xml" <<'OBRC'
<?xml version="1.0" encoding="UTF-8"?>
<openbox_config xmlns="http://openbox.org/3.4/rc">
  <theme><name>Clearlooks</name><titleLayout>MC</titleLayout><font place="ActiveWindow"><name>DejaVu Sans</name><size>4</size></font><font place="InactiveWindow"><name>DejaVu Sans</name><size>4</size></font></theme>
  <desktops><number>1</number></desktops>
  <resize><drawContents>yes</drawContents></resize>
  <focus><focusNew>yes</focusNew><followMouse>no</followMouse></focus>
  <placement><policy>Smart</policy></placement>
  <keyboard>
    <keybind key="A-Tab"><action name="NextWindow"><finalactions><action name="Focus"/><action name="Raise"/></finalactions></action></keybind>
    <keybind key="A-F4"><action name="Close"/></keybind>
    <keybind key="A-F10"><action name="ToggleMaximize"/></keybind>
  </keyboard>
  <mouse>
    <dragThreshold>1</dragThreshold>
    <context name="Titlebar">
      <mousebind button="Left" action="Drag"><action name="Move"/></mousebind>
    </context>
  </mouse>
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
    if let Some(sp) = e::build_startup_page(&[b"minj"], &[], &[]) { let _ = e::map_into(ipid as usize, sp, e::STARTUP_VA); }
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
    let wenv = b"FB0_W=128"; let henv = b"FB0_H=96"; let eev = b"X11_EVDEV=1"; let wm = b"X11_WM=/usr/bin/openbox"; let wma = b"X11_WM_ARGS=--sm-disable"; let mm = b"X11_MULTI=1"; let pn = b"X11_PANEL=/usr/bin/tint2"; let pa = b"X11_PANEL_ARGS=-c /etc/xdg/tint2/tint2rc";
    if let Some(sp) = e::build_startup_page(&[b"linuxserver"], &[wenv, henv, eev, wm, wma, mm, pn, pa], &[]) { let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA); }
    let _ = e::start_task(lpid);
    let code = e::wait(lpid);
    e::console_write(b"[multi] guest exit="); putn(code as u64); e::console_write(b"\n");
    let ok = code == 0;
    if ok { e::console_write(b"X11_PANEL_OK\n"); e::exit(0); }
    e::console_write(b"X11_PANEL_FAIL\n"); e::exit(1)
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
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "X11_PANEL_OK"; then FOUND=1; break; fi
  if tr -d '\000\r' < "$LOG" 2>/dev/null | grep -q "X11_PANEL_FAIL"; then break; fi
  kill -0 $QP 2>/dev/null || break
done
kill $QP 2>/dev/null || true; pkill -P $QP 2>/dev/null || true; wait $QP 2>/dev/null || true
tr -d '\000\r' < "$LOG" | grep -vE "^\[mk\]" | grep -aE "^\[multi\]|^\[minj\]|XLAUNCH_(READY|CLIENT|DONE|WM|PANEL)|XOPEN|INIT |FOCUS |GEOM |FRAME |CLOSED |X11_PANEL|XLAUNCH_PANEL|FAIL|segv" | tail -80
# The guest launcher verified the real-WM behaviours from the client's event
# log (both windows managed, titlebar click focus, drag move, Alt+Tab focus
# cycle, Alt+F10 maximize, Alt+F4 WM_DELETE_WINDOW close) and returned 0 only
# if all passed; X11_PANEL_OK is printed only after that.
if [ "$FOUND" = "1" ]; then echo "X11_PANEL_PASS"; else echo "X11_PANEL_FAIL"; exit 1; fi
