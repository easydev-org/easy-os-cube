#!/usr/bin/env python3
"""Build a minimal Debian-like rootfs for easy-cube tests from a source rootfs.

Copies the requested binaries and resolves their ELF shared-library dependencies
*inside the source rootfs* (ldd on the host would resolve host paths, not the
source tree). Symlinks are preserved; real files are copied to the path their
symlink chain points at, matching a real Debian layout.
"""
import os
import re
import shutil
import subprocess
import sys

src = os.path.abspath(sys.argv[1])
dst = os.path.abspath(sys.argv[2])
extra_bins = sys.argv[3:]
if os.path.exists(dst):
    shutil.rmtree(dst)
os.makedirs(dst)
for name, target in [("bin", "usr/bin"), ("sbin", "usr/sbin"), ("lib", "usr/lib"), ("lib64", "usr/lib64")]:
    os.symlink(target, os.path.join(dst, name))
for d in ["etc", "tmp", "root", "var/tmp", "dev", "proc", "usr/bin", "usr/lib", "usr/lib64",
          "usr/lib/x86_64-linux-gnu"]:
    os.makedirs(os.path.join(dst, d), exist_ok=True)

LIBDIRS = ["usr/lib/x86_64-linux-gnu", "lib/x86_64-linux-gnu", "usr/lib64", "lib64", "lib"]


def resolve_in_src(vp):
    """Map an absolute guest path to a real file inside the source rootfs."""
    cand = os.path.join(src, vp.lstrip("/"))
    if os.path.exists(cand):
        return os.path.realpath(cand)
    base = os.path.basename(vp)
    for d in LIBDIRS:
        c = os.path.join(src, d, base)
        if os.path.exists(c):
            return os.path.realpath(c)
    return None


def copy_real(real):
    rel = os.path.relpath(real, src)
    if rel.startswith(".."):
        return
    out = os.path.join(dst, rel)
    os.makedirs(os.path.dirname(out), exist_ok=True)
    if not os.path.exists(out):
        shutil.copy2(real, out)


def add_elf(guest_path):
    vp = "/" + guest_path.lstrip("/")
    real = resolve_in_src(vp)
    if not real:
        return
    copy_real(real)
    # DT_NEEDED / interp via readelf (no root needed; paths are names to resolve in src).
    try:
        out = subprocess.check_output(["ldd", real], text=True, stderr=subprocess.DEVNULL)
    except Exception:
        out = ""
    libs = set()
    for line in out.splitlines():
        m = re.search(r"(/\S+)", line)
        if m:
            libs.add(m.group(1))
        m = re.search(r"=>\s+(\S+)\s+\(0x", line)
        if m and m.group(1).startswith("/"):
            libs.add(m.group(1))
    # also parse readelf for NEEDED and INTERP (in case ldd uses host paths)
    try:
        re_out = subprocess.check_output(["readelf", "-l", "-d", real], text=True, stderr=subprocess.DEVNULL)
        for m in re.finditer(r"\[Requesting program interpreter: ([^\]]+)\]", re_out):
            libs.add(m.group(1))
        for m in re.finditer(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", re_out):
            libs.add(m.group(1))
    except Exception:
        pass
    for lib in sorted(libs):
        r = resolve_in_src(lib)
        if r:
            copy_real(r)
            pass


for b in extra_bins:
    add_elf(b)
# Debian's /usr/lib64/ld-linux-x86-64.so.2 -> ../lib/x86_64-linux-gnu/ld-linux-x86-64.so.2
ld = os.path.join(dst, "usr/lib64/ld-linux-x86-64.so.2")
if not os.path.exists(ld) and not os.path.islink(ld):
    os.symlink("../lib/x86_64-linux-gnu/ld-linux-x86-64.so.2", ld)
os.chmod(os.path.join(dst, "tmp"), 0o1777)
with open(os.path.join(dst, "etc/os-release"), "w") as f:
    f.write('PRETTY_NAME="EasyCube Debian testroot"\n')
print("rootfs:", dst, "files:", sum(len(f) for _, _, f in os.walk(dst)))
