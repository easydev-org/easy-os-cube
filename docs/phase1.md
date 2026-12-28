# Phase 1 — OCI layers, import, and the cube_rs runtime

## What is implemented

| piece | what it does |
|---|---|
| `tools/oci_import.py` | Registry v2 client (Docker Hub token + manifest list + manifest + config + layers, sha256 verified), OCI layer applier with whiteouts (`.wh.<name>`, `.wh..wh..opq`), symlinks, hardlinks, mode bits; converts the image config (Entrypoint/Cmd/Env/WorkingDir) into `/etc/cube/{cmd,env,workdir}`; packs the flattened rootfs into `CUBEIMG1`. Also supports `apply` (local tarballs) and `pack` (directory). |
| `fs-image` (coreland) | Serves `CUBEIMG1` over `FsSession` (`SIZE/READ/STAT/SET_ROOT` + `READDIR 0x59` / `READLINK 0x5A`). Handles empty path / `/` as the image root; resolves symlinks inside the image, confined to the session root. |
| `linuxserver` | Bare command names from OCI configs (`["sh"]`) are resolved via `PATH`; startup-page argv (more than the zone stub) takes precedence over `/etc/cube/cmd`; `LSRV_CMD` build override for `run <image> -- <argv>` tests; `dup2` restores console fds correctly (shell redirection `cmd > file` / `cat file`). |
| `cube_rs` | Control-plane server, first interface = `runtime` session on `cube-ctl`: `SOP_VER (0x102)`, `SOP_RUN (0x101)`. `SOP_RUN` takes an argv bundle in a `SharedBuffer` (`[u32 argc]([u32 len][bytes])*`), spawns `fs-image` (coreland) (serving `cube-image`, a SharedRegion cap) + `linuxserver` (startup page argv + `fs-open-send`), waits for the container task, kills the fs server, replies the exit code (`u64::MAX`-family error word on failure). |

## Test drivers

* `tests/run_phase1_cube.sh <image.img> <argv0> [args...]` — boots easyos KVM
  with a launcher that creates the image region, grants `cube-image` to
  `cube_rs`, opens a runtime session and calls `SOP_RUN`. Passes when the serial
  log contains `EXPECT` (default `CUBE_RUNTIME_OK`).
* `tests/run_phase1_image.sh <image.img> <argv0> [args...]` — lower-level
  driver (launcher spawns `fs-image` (coreland) + `linuxserver` directly) used to
  isolate VFS / guest issues from the control plane.

## Verified

* `busybox:latest` (glibc) via `cube_rs` on easyos KVM (`sh -c 'echo hi > /tmp/w; echo ...'`)
* `alpine:latest` (musl) via `cube_rs` on easyos KVM (`echo ok > /tmp/a; cat /tmp/a`)
* `debian:bookworm-slim` (glibc, 4230 entries / 75 MB) via `cube_rs` on easyos KVM (`echo hi > /tmp/d; cat /tmp/d`)

Fix found along the way: `newfstatat(fd, "", ..., AT_EMPTY_PATH)` / `statx(AT_EMPTY_PATH)` now write the
stat back to the guest and model the fd directly (ld.so fstats glibc libraries before mapping
 them); `readlinkat(fd, "", ...)` resolves the opened file path. Sessions backed by a real fs
server also skip the embedded LD_PRELOAD fast-path library, which external rootfs images do not
contain.

## Reproduce

```
export https_proxy=...   # registry access
python3 tools/oci_import.py pull busybox:latest --out /tmp/oci_busybox
EXPECT=CUBE_RUNTIME_OK bash tests/run_phase1_cube.sh /tmp/oci_busybox/rootfs.img /bin/sh -c "echo hi > /tmp/w; echo CUBE_RUNTIME_OK"
```
