#!/usr/bin/env bash
# run_desktop_tty.sh — FIVE zones at the standard 1024x768 resolution, each
# running its own private framebuffer and its own real Linux desktop:
#
#   zone a: i3       (X11, Xorg fbdev + real evdev)      green / red
#   zone b: openbox  (X11)                               blue / white
#   zone c: xfwm4    (X11, dbus-daemon + xfconfd)        magenta / cyan
#   zone d: sway     (Wayland, wlroots headless+pixman)  cyan / yellow
#   zone e: labwc    (Wayland, wlroots headless+pixman)  yellow / blue
#
# Every zone owns 768 SharedPages `fb-zone-<letter>[.N]` (1024x768x4 = 3 MiB)
# that are simultaneously the guest's /dev/fb0 (zero-copy, granted as
# fb0-buf[.N]), the virtio-gpu 2D resource backing (bound by name in gpud), and
# selectable on the single host scanout by displaysrv (SET_SCANOUT).
#
# Once all five desktops are ready, the launcher continuously cycles the host
# scanout through the five zones ("TTY switching"). The host reads QMP
# screendumps of the scanout at 1024x768 and checks that:
#   * every zone is eventually visible with its own two colours,
#   * consecutive screenshots change as the scanout switches,
#   * the host resolution is really 1024x768.
#
# QEMU/KVM runs on the remote pod ($QEMU_HOST) via the local qemu shim; QMP is
# driven with a small Python client inside the pod and the PPM dumps are
# checked on the host with Python/PIL (the pod has no PIL).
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
OUT="${CUBE_OUT:-/tmp/cube_desktop_tty}"
# Optional subset of zones for targeted debugging (default: all five).
ZONES="${DESKTOP_ZONES:-abcde}"
NZ=${#ZONES}
QTEST_ID="${QTEST_ID:-$(basename "$OUT" | tr -c 'A-Za-z0-9_-' '_')}"
export QTEST_ID
export PATH="$HOME/.cargo/bin:$PATH"
QEMU_HOST="${QEMU_HOST:-}"
SHOTS="${SHOT_COUNT:-14}"
SHOT_EVERY="${SHOT_EVERY:-1.5}"

# Allow overriding the easyrt checkout (default: the local cube3 tree, which
# has the fixed arithmetic named-slot ranges for large page lists).
for cand in ${EASYRT_OVERRIDE:-} /root/cube3/easy-os-easyrt "$EASYRT"; do
  [ -n "$cand" ] || continue
  if [ -f "$cand/src/lib.rs" ] && grep -q 'fb-zone-' "$cand/src/lib.rs" && grep -q '4096 + z \* 1024' "$cand/src/lib.rs"; then EASYRT="$cand"; break; fi
done
CFLAGS="-C panic=abort -C relocation-model=pic -C opt-level=2 -C debuginfo=0 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
rm -rf "$OUT"; mkdir -p "$OUT/w" "$OUT/rootfs" "$OUT/shots"

echo "== building easyrt / imagefs / linuxserver / desktop services"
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
# Wayland client: xdg-shell toplevel + wlr-screencopy readback (with keep mode).
wayland-scanner client-header /usr/share/wayland-protocols/stable/xdg-shell/xdg-shell.xml "$OUT/xdg-shell-client.h"
wayland-scanner private-code /usr/share/wayland-protocols/stable/xdg-shell/xdg-shell.xml "$OUT/xdg-shell-protocol.c"
wayland-scanner client-header "$S/tests/wlr-screencopy-unstable-v1.xml" "$OUT/wlr-screencopy-client.h"
wayland-scanner private-code "$S/tests/wlr-screencopy-unstable-v1.xml" "$OUT/wlr-screencopy-protocol.c"
gcc -O2 -o "$OUT/wlscreencopy" "$S/tests/wlscreencopy.c" "$OUT/xdg-shell-protocol.c" "$OUT/wlr-screencopy-protocol.c" -I"$OUT" -lwayland-client
gcc -O2 -o "$OUT/x11demo" "$S/tests/x11demo.c" -lXtst -lX11
gcc -O2 -o "$OUT/x11_launcher" "$S/tests/x11_launcher.c"

echo "== packing the shared rootfs (Xorg + 5 real desktops + deps)"
( cd "$XROOT" && tar cf - --exclude=./sys --exclude=./proc --exclude=./dev --exclude=./tmp/.X11-unix --exclude=./tmp/xorg.log* . ) | ( cd "$OUT/rootfs" && tar xf - )
mkdir -p "$OUT/rootfs/tmp" "$OUT/rootfs/etc/cube" "$OUT/rootfs/var/lib/xkb" "$OUT/rootfs/tmp/.X11-unix" "$OUT/rootfs/var/lib/dbus" "$OUT/rootfs/usr/lib/xorg/modules/input" "$OUT/rootfs/usr/lib/x86_64-linux-gnu" "$OUT/rootfs/etc/X11"
[ -e "$OUT/rootfs/usr/lib/xorg/modules/input/evdev_drv.so" ] || cp /usr/lib/xorg/modules/input/evdev_drv.so "$OUT/rootfs/usr/lib/xorg/modules/input/"
for l in libevdev.so.2 libmtdev.so.1 libudev.so.1; do
  [ -e "$OUT/rootfs/usr/lib/x86_64-linux-gnu/$l" ] || cp "/usr/lib/x86_64-linux-gnu/$l" "$OUT/rootfs/usr/lib/x86_64-linux-gnu/"
done
# Standard 1024x768 Xorg config on /dev/fb0 + real evdev kbd/pointer.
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
        Modes "1024x768"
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
# Shared X11 data: locale, themes, fontconfig + DejaVu fonts.
mkdir -p "$OUT/rootfs/usr/share/X11" "$OUT/rootfs/usr/share/themes" "$OUT/rootfs/etc/fonts" "$OUT/rootfs/usr/share/fonts/truetype/dejavu"
cp -r /usr/share/X11/locale "$OUT/rootfs/usr/share/X11/locale"
cp -r /usr/share/themes/Clearlooks "$OUT/rootfs/usr/share/themes/Clearlooks" 2>/dev/null || true
cp -r /usr/share/themes/Default "$OUT/rootfs/usr/share/themes/Default" 2>/dev/null || true
cp -r /etc/fonts/* "$OUT/rootfs/etc/fonts/" 2>/dev/null || true
for f in DejaVuSans.ttf DejaVuSans-Bold.ttf DejaVuSans-Oblique.ttf DejaVuSans-BoldOblique.ttf DejaVuSansMono.ttf DejaVuSansMono-Bold.ttf; do
  [ -e "/usr/share/fonts/truetype/dejavu/$f" ] && cp "/usr/share/fonts/truetype/dejavu/$f" "$OUT/rootfs/usr/share/fonts/truetype/dejavu/"
done
cat > "$OUT/rootfs/etc/fonts/fonts.conf" <<'FCONF'
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>/usr/share/fonts</dir>
  <cachedir>/tmp/fontcache</cachedir>
  <match target="pattern"><test name="family"><string>sans</string></test><edit name="family" mode="assign" binding="strong"><string>DejaVu Sans</string></edit></match>
</fontconfig>
FCONF
# xfwm4 needs a working D-Bus session bus (dbus-daemon + xfconfd) in the guest.
printf 'root:x:0:0:root:/root:/bin/sh\n' > "$OUT/rootfs/etc/passwd"
printf 'root:x:0:\n' > "$OUT/rootfs/etc/group"
head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$OUT/rootfs/var/lib/dbus/machine-id"; echo >> "$OUT/rootfs/var/lib/dbus/machine-id"
cp "$OUT/rootfs/var/lib/dbus/machine-id" "$OUT/rootfs/etc/machine-id"
mkdir -p "$OUT/rootfs/usr/share/dbus-1" "$OUT/rootfs/usr/lib/x86_64-linux-gnu/dbus-1"
cp -r /usr/share/dbus-1/* "$OUT/rootfs/usr/share/dbus-1/" 2>/dev/null || true
cp -r /usr/lib/x86_64-linux-gnu/dbus-1/* "$OUT/rootfs/usr/lib/x86_64-linux-gnu/dbus-1/" 2>/dev/null || true

# Helper: copy a binary and all its needed shared libs (+ extra unpacked lib dirs).
copy_deps() {
  python3 - "$OUT/rootfs" "$@" <<'PYDEPS'
import subprocess, re, os, shutil, sys
dst = sys.argv[1]
bins = sys.argv[2:]
libs = set()
extra_dirs = []
for b in bins:
    env = dict(os.environ)
    ed = []
    for cand in ("/tmp/xfwm4root/usr/lib/x86_64-linux-gnu", "/tmp/i3root/usr/lib/x86_64-linux-gnu",
                 "/tmp/swayroot/usr/lib/x86_64-linux-gnu", "/tmp/labwcroot/usr/lib/x86_64-linux-gnu"):
        ed.append(cand)
    env["LD_LIBRARY_PATH"] = ":".join(ed)
    try:
        s = subprocess.run(["ldd", b], text=True, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
    except Exception:
        continue
    for l in s.splitlines():
        m = re.search(r"=>\s+(/\S+)", l) or re.match(r"\s*(/\S+)", l)
        if m:
            f = m.group(1)
            if not os.path.exists(f) and os.path.exists("/tmp/xfwm4root" + f): f = "/tmp/xfwm4root" + f
            if not os.path.exists(f) and os.path.exists("/tmp/i3root" + f): f = "/tmp/i3root" + f
            if not os.path.exists(f) and os.path.exists("/tmp/swayroot" + f): f = "/tmp/swayroot" + f
            if not os.path.exists(f) and os.path.exists("/tmp/labwcroot" + f): f = "/tmp/labwcroot" + f
            libs.add(f)
for d in ("/tmp/xfwm4root/usr/lib/x86_64-linux-gnu", "/tmp/i3root/usr/lib/x86_64-linux-gnu",
          "/tmp/swayroot/usr/lib/x86_64-linux-gnu", "/tmp/labwcroot/usr/lib/x86_64-linux-gnu"):
    if os.path.isdir(d): extra_dirs.append(d)
for f in sorted(libs):
    if not os.path.exists(f): continue
    if f.startswith("/tmp/xfwm4root/"): f2 = f[len("/tmp/xfwm4root"):]
    elif f.startswith("/tmp/i3root/"): f2 = f[len("/tmp/i3root"):]
    elif f.startswith("/tmp/swayroot/"): f2 = f[len("/tmp/swayroot"):]
    elif f.startswith("/tmp/labwcroot/"): f2 = f[len("/tmp/labwcroot"):]
    else: f2 = f
    if f2.startswith("/lib64/"):
        out = os.path.join(dst, "usr/lib/x86_64-linux-gnu", os.path.basename(f2))
    else:
        out = os.path.join(dst, f2.lstrip("/"))
    if not os.path.exists(out):
        os.makedirs(os.path.dirname(out), exist_ok=True)
        try: shutil.copy2(f, out)
        except OSError: pass
for d in extra_dirs:
    for n in os.listdir(d):
        src = os.path.join(d, n); out = os.path.join(dst, "usr/lib/x86_64-linux-gnu", n)
        if os.path.isfile(src) and not os.path.exists(out): shutil.copy2(src, out)
print("deps for", len(bins), "bins:", len(libs), "libs")
PYDEPS
}

# --- openbox ---
mkdir -p "$OUT/rootfs/usr/bin" "$OUT/rootfs/etc/xdg"
cp /usr/bin/openbox "$OUT/rootfs/usr/bin/openbox"
copy_deps /usr/bin/openbox >/dev/null
cp -r /etc/xdg/openbox "$OUT/rootfs/etc/xdg/openbox"
cat > "$OUT/rootfs/etc/xdg/openbox/rc.xml" <<'OBRC'
<?xml version="1.0" encoding="UTF-8"?>
<openbox_config xmlns="http://openbox.org/3.4/rc">
  <theme><name>Clearlooks</name><titleLayout></titleLayout><font place="ActiveWindow"><name>DejaVu Sans</name><size>7</size></font><font place="InactiveWindow"><name>DejaVu Sans</name><size>7</size></font></theme>
  <desktops><number>1</number></desktops>
  <resize><drawContents>yes</drawContents></resize>
  <focus><focusNew>yes</focusNew><followMouse>no</followMouse></focus>
  <placement><policy>Smart</policy></placement>
  <applications/>
</openbox_config>
OBRC

# --- i3 ---
mkdir -p "$OUT/rootfs/etc/i3"
cp /tmp/i3root/usr/bin/i3 "$OUT/rootfs/usr/bin/i3"
cp /tmp/i3root/usr/bin/i3-msg "$OUT/rootfs/usr/bin/i3-msg" 2>/dev/null || true
copy_deps /tmp/i3root/usr/bin/i3 >/dev/null
cat > "$OUT/rootfs/etc/i3/config" <<'I3CFG'
# minimal i3 config for a 1024x768 zone screen
font pango:DejaVu Sans 7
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
I3CFG

# --- xfwm4 + xfconfd (with dbus-daemon, passwd/group and machine-id above) ---
mkdir -p "$OUT/rootfs/usr/lib/x86_64-linux-gnu/xfce4/xfconf" "$OUT/rootfs/usr/share/xfwm4"
cp /tmp/xfwm4root/usr/bin/xfwm4 "$OUT/rootfs/usr/bin/xfwm4"
cp /tmp/xfwm4root/usr/lib/x86_64-linux-gnu/xfce4/xfconf/xfconfd "$OUT/rootfs/usr/lib/x86_64-linux-gnu/xfce4/xfconf/xfconfd"
cp /usr/bin/dbus-daemon "$OUT/rootfs/usr/bin/dbus-daemon"
cp -r /tmp/xfwm4root/usr/share/xfwm4/* "$OUT/rootfs/usr/share/xfwm4/" 2>/dev/null || true
copy_deps /tmp/xfwm4root/usr/bin/xfwm4 /tmp/xfwm4root/usr/lib/x86_64-linux-gnu/xfce4/xfconf/xfconfd /usr/bin/dbus-daemon >/dev/null
gcc -O2 -o "$OUT/rootfs/tmp/xfwm_launch" "$S/tests/xfwm_launch.c"
chmod 755 "$OUT/rootfs/tmp/xfwm_launch"

# --- real Xfce desktop components (xfce4-panel, xfdesktop, thunar, terminal) ---
# Packages are unpacked once into /tmp/xfcepack/root (apt: xfce4-panel,
# xfce4-terminal, thunar, xfdesktop4, xfce4-settings, xfce4-appfinder and their
# -so dependencies).
if [ ! -x /tmp/xfcepack/root/usr/bin/xfce4-panel ]; then
  mkdir -p /tmp/xfcepack/root && ( cd /tmp && mkdir -p xfce-debs && cd xfce-debs && \
    apt-get download xfce4-panel xfce4-terminal thunar xfdesktop4 xfce4-settings xfce4-appfinder \
      xfce4-power-manager xfce4-notifyd xfce4-screenshooter \
      libxfce4panel-2.0-4 libxfce4util7 libxfce4ui-2-0 libxfce4windowing-0-0 libxfconf-0-3 \
      libgtk-layer-shell0 libexo-2-0 libgarcon-1-0 libgarcon-gtk3-1-0 libnotify4 libthunarx-3-0 \
      libutempter0 libxklavier16 libwnck-3-0 libdisplay-info3 \
      libvte-2.91-0 libyaml-0-2 libexif12 libstartup-notification0 libpango-1.0-0 >/dev/null 2>&1; \
    for d in *.deb; do dpkg-deb -x "$d" /tmp/xfcepack/root; done )
fi
[ -x /tmp/xfcepack/root/usr/bin/xfce4-panel ] || { echo "xfce packages not available"; exit 1; }
mkdir -p "$OUT/rootfs/usr/bin" "$OUT/rootfs/usr/lib/x86_64-linux-gnu" "$OUT/rootfs/usr/share"
for b in xfce4-panel thunar xfce4-terminal xfdesktop; do
  cp "/tmp/xfcepack/root/usr/bin/$b" "$OUT/rootfs/usr/bin/$b"
done
cp -r /tmp/xfcepack/root/usr/lib/x86_64-linux-gnu/. "$OUT/rootfs/usr/lib/x86_64-linux-gnu/" 2>/dev/null || true
cp -r /tmp/xfcepack/root/usr/share/xfce4 "$OUT/rootfs/usr/share/" 2>/dev/null || true
cp -r /tmp/xfcepack/root/usr/share/icons/hicolor "$OUT/rootfs/usr/share/icons/" 2>/dev/null || true
# hicolor's index.theme is what GTK reads to resolve fallback icons such as
# org.xfce.panel.applicationsmenu; without it "the hicolor theme was not found".
cp /usr/share/icons/hicolor/index.theme "$OUT/rootfs/usr/share/icons/hicolor/index.theme" 2>/dev/null || true
# Full Adwaita PNG icon theme (converted from the host theme; glycin decodes PNG
# in-process because the zone runs with SNAP=1 and no bwrap sandbox).
if [ -d /tmp/xfcehost/share/icons/Adwaita ]; then
  mkdir -p "$OUT/rootfs/usr/share/icons"
  cp -r /tmp/xfcehost/share/icons/Adwaita "$OUT/rootfs/usr/share/icons/" 2>/dev/null || true
fi
# Adwaita's index.theme declares Hidden=true / Inherits=AdwaitaLegacy,hicolor;
# GTK's lookup then walks the declared subdirectories only. Keep the standard
# theme available and also copy the host's hicolor icon files for apps that
# ask for hicolor-named icons (panel menu / terminal).
if [ -d /usr/share/icons/hicolor ]; then
  cp -r /usr/share/icons/hicolor "$OUT/rootfs/usr/share/icons/" 2>/dev/null || true
fi
mkdir -p "$OUT/rootfs/usr/share/icons/hicolor/16x16/apps" "$OUT/rootfs/usr/share/icons/hicolor/22x22/apps" "$OUT/rootfs/usr/share/icons/hicolor/24x24/apps" "$OUT/rootfs/usr/share/icons/hicolor/32x32/apps" "$OUT/rootfs/usr/share/icons/hicolor/48x48/apps"
# xfce4-panel's menu icon + common Xfce app icons also ship in /usr/share/pixmaps.
if [ -d /usr/share/pixmaps ]; then
  mkdir -p "$OUT/rootfs/usr/share/pixmaps"
  cp /usr/share/pixmaps/*.png "$OUT/rootfs/usr/share/pixmaps/" 2>/dev/null || true
  cp /usr/share/pixmaps/*.svg "$OUT/rootfs/usr/share/pixmaps/" 2>/dev/null || true
fi
# shared-mime-info: gdk-pixbuf's glycin loader selects its decoder by MIME type,
# which needs the compiled mime.cache (image/png, image/svg+xml, ...).
mkdir -p "$OUT/rootfs/usr/share/mime"
cp -r /usr/share/mime/* "$OUT/rootfs/usr/share/mime/" 2>/dev/null || true
for b in xfce4-panel thunar xfce4-terminal xfdesktop; do
  LD_LIBRARY_PATH="/tmp/xfcepack/root/usr/lib/x86_64-linux-gnu:/tmp/xfwm4root/usr/lib/x86_64-linux-gnu" \
  python3 - "$OUT/rootfs" "/tmp/xfcepack/root/usr/bin/$b" <<'PYXF'
import subprocess, re, os, shutil, sys
dst, b = sys.argv[1], sys.argv[2]
env = dict(os.environ)
env["LD_LIBRARY_PATH"] = "/tmp/xfcepack/root/usr/lib/x86_64-linux-gnu:/tmp/xfwm4root/usr/lib/x86_64-linux-gnu"
s = subprocess.run(["ldd", b], text=True, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
for l in s.splitlines():
    m = re.search(r"=>\s+(/\S+)", l) or re.match(r"\s*(/\S+)", l)
    if not m: continue
    f = m.group(1)
    # A path that names a library already copied into the guest is fine by
    # basename (the guest layout differs from the host's). For libs the host
    # resolves inside /tmp/xfcepack/root keep that path; otherwise look for the
    # soname in /tmp/xfcepack/root first (so Arch-packaged libs win).
    if f.startswith("/usr/lib/x86_64-linux-gnu/") and os.path.exists("/tmp/xfcepack/root" + f):
        f = "/tmp/xfcepack/root" + f
    if not os.path.exists(f): continue
    f2 = f[len("/tmp/xfcepack/root"):] if f.startswith("/tmp/xfcepack/root/") else f
    if f2.startswith("/lib64/"): out2 = os.path.join(dst, "usr/lib/x86_64-linux-gnu", os.path.basename(f2))
    else: out2 = os.path.join(dst, f2.lstrip("/"))
    if not os.path.exists(out2):
        os.makedirs(os.path.dirname(out2), exist_ok=True)
        try: shutil.copy2(f, out2)
        except OSError: pass
PYXF
done
# gdk-pixbuf loaders/PNG/SVG are already in XROOT's Ubuntu userland; make sure
# the host's ubuntu gdk-pixbuf loaders dir exists in the guest too.
[ -d /tmp/xfcepack/root/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0 ] && \
  cp -r /tmp/xfcepack/root/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0 "$OUT/rootfs/usr/lib/x86_64-linux-gnu/" 2>/dev/null || true
# Prefer gdk-pixbuf 2.42 (built-in PNG/JPEG/ICO/TIFF decoders, no glycin sandbox
# threads): the Ubuntu 26.04 2.44 build routes PNG through glycin, whose Rust
# runtime spawns worker threads and hides in its Once/mutex logic under the
# Ring-3 ABI. 2.42 decodes PNG directly in-process.
if [ -d /tmp/gpk242/usr/lib/x86_64-linux-gnu ]; then
  mkdir -p "$OUT/rootfs/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders"
  cp -a /tmp/gpk242/usr/lib/x86_64-linux-gnu/libgdk_pixbuf-2.0.so.0* "$OUT/rootfs/usr/lib/x86_64-linux-gnu/"
  cp -a /tmp/gpk242/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders/*.so "$OUT/rootfs/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders/"
  LD_LIBRARY_PATH="/tmp/gpk242/usr/lib/x86_64-linux-gnu:$OUT/rootfs/usr/lib/x86_64-linux-gnu" \
    /tmp/gpk242/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/gdk-pixbuf-query-loaders \
    "$OUT"/rootfs/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders/*.so \
    > "$OUT/rootfs/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders.cache" 2>/dev/null || true
  for l in libjpeg.so.8 libtiff.so.6 libwebp.so.7 libgif.so.7 libjpeg.so.8.2.2 libtiff.so.6.1.0 libwebp.so.7.1.10 libgif.so.7.2.0; do
    [ -e "/usr/lib/x86_64-linux-gnu/$l" ] && cp -aL "/usr/lib/x86_64-linux-gnu/$l" "$OUT/rootfs/usr/lib/x86_64-linux-gnu/" 2>/dev/null || true
  done
else
# gdk-pixbuf (Ubuntu 26.04) decodes PNG/JPEG/SVG via glycin: include the glycin
# library, its loader binaries + config, and the host loaders.cache. The zone
# sets SNAP=1 so glycin runs its loader in-process (no bwrap sandbox needed).
mkdir -p "$OUT/rootfs/usr/libexec/glycin-loaders/2+" "$OUT/rootfs/usr/share/glycin-loaders/2+/conf.d" \
         "$OUT/rootfs/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders"
cp /usr/lib/x86_64-linux-gnu/libglycin-2.so.0* "$OUT/rootfs/usr/lib/x86_64-linux-gnu/" 2>/dev/null || true
cp /usr/libexec/glycin-loaders/2+/glycin-* "$OUT/rootfs/usr/libexec/glycin-loaders/2+/" 2>/dev/null || true
cp /usr/share/glycin-loaders/2+/conf.d/*.conf "$OUT/rootfs/usr/share/glycin-loaders/2+/conf.d/" 2>/dev/null || true
cp /usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders/*.so "$OUT/rootfs/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders/" 2>/dev/null || true
cp /usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders.cache "$OUT/rootfs/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders.cache" 2>/dev/null || true
for b in /usr/libexec/glycin-loaders/2+/glycin-image-rs /usr/libexec/glycin-loaders/2+/glycin-svg; do
  copy_deps "$b" >/dev/null
done
for b in /usr/lib/x86_64-linux-gnu/libglycin-2.so.0; do copy_deps "$b" >/dev/null; done
fi
gcc -O2 -o "$OUT/rootfs/tmp/xfce_launch" "$S/tests/xfce_launch.c" -lX11
chmod 755 "$OUT/rootfs/tmp/xfce_launch"
# Xfce component data: application .desktop entries and xdg menu definitions
# (xfce4-terminal/xfce4-appfinder look for them in the standard search path).
mkdir -p "$OUT/rootfs/usr/share/applications" "$OUT/rootfs/etc/xdg/menus"
cp /tmp/xfcepack/root/usr/share/applications/*.desktop "$OUT/rootfs/usr/share/applications/" 2>/dev/null || true
cp /tmp/xfwm4root/usr/share/applications/*.desktop "$OUT/rootfs/usr/share/applications/" 2>/dev/null || true
cp /tmp/xfcepack/root/etc/xdg/menus/*.menu "$OUT/rootfs/etc/xdg/menus/" 2>/dev/null || true
cp /tmp/xfwm4root/etc/xdg/menus/*.menu "$OUT/rootfs/etc/xdg/menus/" 2>/dev/null || true
cp -r /tmp/xfcepack/root/usr/share/desktop-directories "$OUT/rootfs/usr/share/" 2>/dev/null || true
cp -r /tmp/xfcepack/root/etc/xdg/xfce4 "$OUT/rootfs/etc/xdg/" 2>/dev/null || true
# xfce4-panel's plugins live in /usr/lib/x86_64-linux-gnu/xfce4/panel
mkdir -p "$OUT/rootfs/usr/lib/x86_64-linux-gnu/xfce4"
cp -r /tmp/xfcepack/root/usr/lib/x86_64-linux-gnu/xfce4/panel "$OUT/rootfs/usr/lib/x86_64-linux-gnu/xfce4/" 2>/dev/null || true
gcc -O2 -o "$OUT/xfce_check" "$S/tests/xfce_check.c" -lX11
cp "$OUT/xfce_check" "$OUT/rootfs/tmp/xfce_check"
chmod 755 "$OUT/rootfs/tmp/xfce_check"

# --- sway ---
mkdir -p "$OUT/rootfs/etc/sway"
cp /tmp/swayroot/usr/bin/sway "$OUT/rootfs/usr/bin/sway"
cp /tmp/swayroot/usr/bin/swaymsg "$OUT/rootfs/usr/bin/swaymsg" 2>/dev/null || true
copy_deps /tmp/swayroot/usr/bin/sway >/dev/null
cat > "$OUT/rootfs/etc/sway/config" <<'SWCFG'
# minimal sway config for a 1024x768 zone headless output
output HEADLESS-1 resolution 1024x768
xwayland disable
SWCFG

# --- labwc ---
mkdir -p "$OUT/rootfs/etc/labwc"
cp /tmp/labwcroot/usr/bin/labwc "$OUT/rootfs/usr/bin/labwc"
cp /tmp/labwcroot/usr/bin/Xwayland "$OUT/rootfs/usr/bin/Xwayland" 2>/dev/null || true
cp /tmp/wlr-randrroot/usr/bin/wlr-randr "$OUT/rootfs/usr/bin/wlr-randr" 2>/dev/null || true
copy_deps /tmp/labwcroot/usr/bin/labwc >/dev/null
# wlr-randr lets labwc's headless output be switched to 1024x768 at runtime.
copy_deps /tmp/wlr-randrroot/usr/bin/wlr-randr >/dev/null
cat > "$OUT/rootfs/etc/labwc/rc.xml" <<'LABCFG'
<?xml version="1.0"?>
<labwc_config>
  <core><gap>0</gap></core>
</labwc_config>
LABCFG

# Wayland protocol libraries needed by the guest client + compositors.
for l in libwayland-client.so.0 libwayland-server.so.0 libwayland-cursor.so.0 libffi.so.8; do
  [ -e "$OUT/rootfs/usr/lib/x86_64-linux-gnu/$l" ] || cp "/usr/lib/x86_64-linux-gnu/$l" "$OUT/rootfs/usr/lib/x86_64-linux-gnu/" 2>/dev/null || true
done

cp "$OUT/x11demo" "$OUT/x11_launcher" "$OUT/wlscreencopy" "$OUT/rootfs/tmp/"
chmod 755 "$OUT/rootfs/tmp/x11demo" "$OUT/rootfs/tmp/x11_launcher" "$OUT/rootfs/tmp/wlscreencopy"
printf '/tmp/x11_launcher\0/tmp/x11demo\0' > "$OUT/rootfs/etc/cube/cmd"
printf '/\n' > "$OUT/rootfs/etc/cube/workdir"
python3 "$S/tools/cubepack.py" "$OUT/rootfs" "$OUT/rootfs.img" | tail -1

echo "== building the guest launcher"
ZONES="$ZONES" python3 - "$OUT" "$S" <<'PY'
import sys, os
out, s = sys.argv[1], sys.argv[2]
src = open(os.path.join(s, "tests", "desktop_tty.rs")).read()
import os as _os
src = src.replace("@ZONES@", _os.environ.get("DESKTOP_ZONES", "abcde")).replace("@NZ@", str(len(_os.environ.get("DESKTOP_ZONES", "abcde"))))
open(os.path.join(out, "launch.rs"), "w").write(src)
PY
# The launcher embeds its payloads via include_bytes!; point them at the build dir.
python3 - "$OUT" "$lsrv" <<'PY'
import sys, os
out, lsrv = sys.argv[1], sys.argv[2]
p = os.path.join(out, "launch.rs")
src = open(p).read()
src = (src.replace("include_bytes!(\"@IMAGEFS@\")", 'include_bytes!("%s/imagefs")' % out)
          .replace("include_bytes!(\"@LSVR@\")", 'include_bytes!("%s")' % lsrv)
          .replace("include_bytes!(\"@ROOTFS@\")", 'include_bytes!("%s/rootfs.img")' % out)
          .replace("include_bytes!(\"@GPUD@\")", 'include_bytes!("%s/gpud")' % out)
          .replace("include_bytes!(\"@DISPLAYSRV@\")", 'include_bytes!("%s/displaysrv")' % out))
open(p, "w").write(src)
PY
rustc --edition 2021 --target $TGT $CFLAGS --extern easyrt="$LIB" -o "$OUT/launch" "$OUT/launch.rs" 2>&1 | grep -E "^error" -A8 | head -30 || true
[ -x "$OUT/launch" ] || { echo "launch build failed"; exit 1; }
ls -la "$OUT/launch" "$OUT/rootfs.img" | awk '{print $5, $9}'

echo "== running QEMU/KVM 1024x768 with 5 zones and capturing scanouts"
LOG="$OUT/serial.log"
if [ -z "$QEMU_HOST" ]; then
  # Local (in-pod) run: the script already executes inside the QEMU host pod,
  # so drive QEMU/QMP directly without kubectl round-trips.
  QDIR="/tmp/qtest_$QTEST_ID"
  mkdir -p "$QDIR" "$OUT/shots"
  for p in $(pgrep -f "qemu-system-x86_64 .*$QDIR/" 2>/dev/null || true); do kill -9 "$p" 2>/dev/null || true; done
  rm -f "$QDIR"/shot*.ppm "$QDIR"/serial.log "$QDIR"/qmp.sock
  cp "$OUT/launch" "$QDIR/initrd"
  cp "$KERNEL" "$QDIR/kernel"
  cat > "$OUT/pod_run.sh" <<'POD'
#!/bin/bash
set -u
QDIR="$1"; NSHOTS="$2"; EVERY="$3"; INNER="$4"; READY_WAIT="${5:-480}"
cd "$QDIR"
python3 - "$NSHOTS" "$EVERY" "$QDIR" "$READY_WAIT" > "$QDIR/qmp_driver.log" 2>&1 <<'PY' &
import socket, time, os, sys, json
nshots, every, qdir = int(sys.argv[1]), float(sys.argv[2]), sys.argv[3]
sock = qdir + "/qmp.sock"
for _ in range(300):
    if os.path.exists(sock): break
    time.sleep(0.2)
s = socket.socket(socket.AF_UNIX); s.connect(sock)
f = s.makefile("r")
line = f.readline()
def cmd(obj):
    s.sendall((json.dumps(obj) + "\n").encode())
    while True:
        l = f.readline()
        if not l: return {"error": "eof"}
        try: o = json.loads(l)
        except Exception: continue
        if "return" in o or "error" in o: return o
cmd({"execute": "qmp_capabilities"})
t0 = time.time()
READY_WAIT = int(sys.argv[4]) if len(sys.argv) > 4 else 480
while time.time() - t0 < READY_WAIT:
    try:
        txt = open(qdir + "/serial.log", "rb").read().replace(b"\x00", b"")
    except Exception:
        txt = b""
    if b"all_ready" in txt: break
    time.sleep(1.0)
print("capture start ready=%s t=%.1f" % (b"all_ready" in txt, time.time() - t0), flush=True)
for i in range(nshots):
    fn = "%s/shot%02d.ppm" % (qdir, i)
    r = cmd({"execute": "screendump", "arguments": {"filename": fn, "format": "ppm"}})
    print("shot", i, r, os.path.getsize(fn) if os.path.exists(fn) else -1, flush=True)
    time.sleep(every)
PY
DRV=$!
rm -f qmp.sock serial.log
timeout "$INNER" qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 3072M \
  -display none -no-reboot -global virtio-mmio.force-legacy=false \
  -device virtio-gpu-device,xres=1024,yres=768 \
  -kernel "$QDIR/kernel" -initrd "$QDIR/initrd" \
  -serial file:"$QDIR/serial.log" \
  -qmp unix:"$QDIR/qmp.sock",server,nowait > "$QDIR/qemu.log" 2>&1 &
QP=$!
wait $DRV 2>/dev/null || true
kill -9 $QP 2>/dev/null || true
wait $QP 2>/dev/null || true
POD
  chmod +x "$OUT/pod_run.sh"
  READY_WAIT="${READY_WAIT:-480}"
  TOTAL=$(( READY_WAIT + 40 + SHOTS * 4 + 60 ))
  timeout $(( TOTAL + 40 )) bash "$OUT/pod_run.sh" "$QDIR" "$SHOTS" "$SHOT_EVERY" "$TOTAL" "$READY_WAIT" > "$OUT/qmp_driver.log" 2>&1 || true
  cp "$QDIR/qmp_driver.log" "$OUT/qmp_driver.pod.log" 2>/dev/null || true
  cp "$QDIR/serial.log" "$LOG" 2>/dev/null || true
  for i in $(seq 0 $((SHOTS - 1))); do
    n=$(printf "shot%02d.ppm" "$i")
    cp "$QDIR/$n" "$OUT/shots/$n" 2>/dev/null || true
  done
  tail -20 "$OUT/qmp_driver.pod.log" 2>/dev/null || true
elif [ -n "$QEMU_HOST" ]; then
  # Direct pod run so QMP can be driven inside the pod.
  QDIR="/tmp/qtest_$QTEST_ID"
  timeout 30 kubectl -n sandbox exec "$QEMU_HOST" -- bash -c 'mkdir -p "$1"; for p in $(pgrep -f "qemu-system-x86_64 .*$1/" 2>/dev/null); do kill -9 "$p" 2>/dev/null; done; rm -f "$1"/shot*.ppm "$1"/serial.log "$1"/qmp.sock; true' -- "$QDIR" >/dev/null 2>&1 || true
  timeout 60 kubectl -n sandbox cp "$OUT/launch" "$QEMU_HOST:$QDIR/initrd"
  timeout 60 kubectl -n sandbox cp "$KERNEL" "$QEMU_HOST:$QDIR/kernel"
  cat > "$OUT/pod_run.sh" <<'POD'
#!/bin/bash
set -u
QDIR="$1"; NSHOTS="$2"; EVERY="$3"; INNER="$4"; READY_WAIT="${5:-480}"
cd "$QDIR"
python3 - "$NSHOTS" "$EVERY" "$QDIR" "$READY_WAIT" > "$QDIR/qmp_driver.log" 2>&1 <<'PY' &
import socket, time, os, sys, json
nshots, every, qdir = int(sys.argv[1]), float(sys.argv[2]), sys.argv[3]
sock = qdir + "/qmp.sock"
for _ in range(300):
    if os.path.exists(sock): break
    time.sleep(0.2)
s = socket.socket(socket.AF_UNIX); s.connect(sock)
f = s.makefile("r")
line = f.readline()
def cmd(obj):
    s.sendall((json.dumps(obj) + "\n").encode())
    while True:
        l = f.readline()
        if not l: return {"error": "eof"}
        try: o = json.loads(l)
        except Exception: continue
        if "return" in o or "error" in o: return o
cmd({"execute": "qmp_capabilities"})
# wait for the guest to report all zones ready
t0 = time.time()
READY_WAIT = int(sys.argv[4]) if len(sys.argv) > 4 else 480
while time.time() - t0 < READY_WAIT:
    try:
        txt = open(qdir + "/serial.log", "rb").read().replace(b"\x00", b"")
    except Exception:
        txt = b""
    if b"all_ready" in txt: break
    time.sleep(1.0)
print("capture start ready=%s t=%.1f" % (b"all_ready" in txt, time.time() - t0), flush=True)
for i in range(nshots):
    fn = "%s/shot%02d.ppm" % (qdir, i)
    r = cmd({"execute": "screendump", "arguments": {"filename": fn, "format": "ppm"}})
    print("shot", i, r, os.path.getsize(fn) if os.path.exists(fn) else -1, flush=True)
    time.sleep(every)
PY
DRV=$!
rm -f qmp.sock serial.log
timeout "$INNER" qemu-system-x86_64 -machine microvm,accel=kvm -cpu host -smp 2 -m 3072M \
  -display none -no-reboot -global virtio-mmio.force-legacy=false \
  -device virtio-gpu-device,xres=1024,yres=768 \
  -kernel "$QDIR/kernel" -initrd "$QDIR/initrd" \
  -serial file:"$QDIR/serial.log" \
  -qmp unix:"$QDIR/qmp.sock",server,nowait > "$QDIR/qemu.log" 2>&1 &
QP=$!
wait $DRV 2>/dev/null || true
kill -9 $QP 2>/dev/null || true
wait $QP 2>/dev/null || true
POD
  chmod +x "$OUT/pod_run.sh"
  timeout 40 kubectl -n sandbox cp "$OUT/pod_run.sh" "$QEMU_HOST:$QDIR/pod_run.sh" >/dev/null 2>&1
  # Outer time budget: readiness wait up to 280s, then NSHOTS * EVERY + slack.
  READY_WAIT="${READY_WAIT:-480}"
  TOTAL=$(( READY_WAIT + 40 + SHOTS * 4 + 60 ))
  timeout $(( TOTAL + 40 )) kubectl -n sandbox exec "$QEMU_HOST" -- bash -c 'bash "$1/pod_run.sh" "$1" "$2" "$3" "$4" "$5"' -- "$QDIR" "$SHOTS" "$SHOT_EVERY" "$TOTAL" "$READY_WAIT" > "$OUT/qmp_driver.log" 2>&1 || true
  timeout 60 kubectl -n sandbox cp "$QEMU_HOST:$QDIR/qmp_driver.log" "$OUT/qmp_driver.pod.log" >/dev/null 2>&1 || true
  timeout 60 kubectl -n sandbox cp "$QEMU_HOST:$QDIR/serial.log" "$LOG" >/dev/null 2>&1 || true
  mkdir -p "$OUT/shots"
  for i in $(seq 0 $((SHOTS - 1))); do
    n=$(printf "shot%02d.ppm" "$i")
    timeout 30 kubectl -n sandbox cp "$QEMU_HOST:$QDIR/$n" "$OUT/shots/$n" >/dev/null 2>&1 || true
  done
  cat "$OUT/qmp_driver.pod.log" 2>/dev/null | tail -20 || true
fi
[ -s "$LOG" ] || { echo "no serial log captured"; exit 1; }
echo "== serial summary"
tr -d '\000\r' < "$LOG" | grep -aE "^\[tty\]|^\[gpud\]|^\[displaysrv\]|XLAUNCH_KEEP|XLAUNCH_SETMODE|X11_KEEP|WL_KEEP|X11_DEMO_FAIL|segv|PANIC|panic" | tail -60 || true

echo "== checking captured 1024x768 scanouts"
DESKTOP_ZONES="$ZONES" python3 - "$OUT/shots" "$LOG" <<'PYCHK'
import sys, os, glob
shots_dir, log = sys.argv[1], sys.argv[2]
try:
    from PIL import Image
except Exception as e:
    print("PIL missing:", e); sys.exit(2)
cols = {
    "a": (0x00ff00, 0xff0000),
    "b": (0x0000ff, 0xffffff),
    "c": (0xff00ff, 0x00ffff),
    "d": (0x00ffff, 0xffff00),
    "e": (0xffff00, 0x0000ff),
    "f": (0xff8000, 0x0040ff),
}
files = sorted(glob.glob(os.path.join(shots_dir, "shot*.ppm")))
if not files:
    print("NO_SHOTS"); sys.exit(1)
seen = {}
seq = []
prev = None
changes = 0
bad_res = []
import os as _os
_zones = _os.environ.get("DESKTOP_ZONES", "abcde")
for f in files:
    im = Image.open(f).convert("RGB")
    w, h = im.size
    if (w, h) != (1024, 768): bad_res.append((os.path.basename(f), w, h))
    small = im.resize((64, 48))
    px = list(small.getdata())
    cnt = {}
    for r, g, b in px:
        v = ((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4)
        cnt[v] = cnt.get(v, 0) + 1
    # dominant colour (quantised 4 bits/channel) -> arm to zone mapping
    dom = max(cnt.items(), key=lambda kv: kv[1])[0] if cnt else 0
    # exact-ish match to a zone colour with tolerance
    cand = None
    n = len(px)
    for z, (bg, fg) in cols.items():
        if z not in _zones: continue
        def close(a, b, tol=0x18):
            return all(abs(((a >> (8 * i)) & 0xff) - ((b >> (8 * i)) & 0xff)) <= tol for i in range(3))
        bgc = sum(1 for p in px if close((p[0] << 16) | (p[1] << 8) | p[2], bg)) / n
        fgc = sum(1 for p in px if close((p[0] << 16) | (p[1] << 8) | p[2], fg)) / n
        # The Xfce desktop zone paints a real desktop/panel/windows over the
        # zone canvas, so its two colours only cover the desktop/test window
        # (still both clearly present). Plain zones are almost entirely solid.
        xfce_zone = "XFCE_COMPONENTS" in open(log, "rb").read().decode("latin1", "ignore")
        min_bg, min_fg = (0.005, 0.005) if (xfce_zone and z == "f") else (0.30, 0.05)
        if bgc > min_bg and fgc > min_fg:
            if cand is None or bgc + fgc > cand[1]:
                cand = (z, bgc + fgc, bgc, fgc)
    sig = None
    if cand:
        sig = cand[0]
        seen.setdefault(sig, []).append(os.path.basename(f))
    else:
        # fall back: nearest zone by dominant colour
        best = None
        for z, (bg, fg) in cols.items():
            if z not in _zones: continue
            bgg = ((bg >> 16) & 0xff, (bg >> 8) & 0xff, bg & 0xff)
            d = abs(((dom >> 8) & 0xf) * 0x11 - bgg[0]) + abs(((dom >> 4) & 0xf) * 0x11 - bgg[1]) + abs((dom & 0xf) * 0x11 - bgg[2])
            if best is None or d < best[1]: best = (z, d)
        if best and best[1] < 90:
            sig = best[0] + "?"
            seen.setdefault(sig, []).append(os.path.basename(f))
    seq.append(sig)
    if sig is not None and sig != prev: changes += 1
    prev = sig
    print("%s %dx%d -> %s %s" % (os.path.basename(f), w, h, sig, (cand or "")))
print("sequence:", " ".join(str(s) for s in seq))
print("zones seen:", sorted(seen.keys()))
print("scanout changes:", changes)
ok = True
for z in cols:
    if z not in _zones: continue
    if z not in seen:
        print("MISSING zone", z); ok = False
if bad_res:
    print("BAD_RESOLUTION", bad_res); ok = False
_nz = len(_zones)
if _nz >= 2 and changes < min(3, _nz):
    print("TOO_FEW_SWITCHES", changes); ok = False
# require the serial log to show all five zones became ready
txt = open(log, "rb").read().replace(b"\x00", b"").decode("latin1")
import os as _os
zones = _os.environ.get("DESKTOP_ZONES", "abcde")
for z in cols:
    if z not in zones: continue
    if ("ready z=" + z) not in txt:
        print("SERIAL_MISSING_READY zone", z); ok = False
if "all_ready" not in txt:
    print("SERIAL_MISSING_ALL_READY"); ok = False
if ok:
    print("DESKTOP_TTY_PASS")
    sys.exit(0)
print("DESKTOP_TTY_FAIL")
sys.exit(1)
PYCHK
