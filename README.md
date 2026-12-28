# easy-os-cube (easy-cube)

User-space container runtime, image store and workload orchestrator for easyos.
Everything lives in ring 3; the microkernel only provides mechanism.

## Pieces

| component | role |
|---|---|
| `linuxserver` (external: [unixulator](https://github.com/easydev-org/unixulator)) | Linux ABI translation server. Runs inside a container zone; its VFS lower layer is an easyos fs-server session (`FsSession`), the writable upper layer is an in-memory overlay. |
| `fs-image` (coreland) | Read-only CUBEIMG1 image filesystem server over the shared `FsSession` protocol (`IF_FS_OPEN`). Replaces the retired in-repo `imagefs_rs`. |
| `cube_rs/` | easy-cube control server (policy only): registry pull (HTTP/TLS), Dockerfile builder, declarative orchestration. Uses coreland's `netstack` (`IF_NET_REQ`), `virtio-rng` (`IF_RNG`), `timer` (`IF_TIMER`), `memmgr` (`IF_MEMMGR`) + `easy-alloc` for its heap, and delegates task spawning to the zone spawner (`IF_CUBE_SPAWN`, see coreland issue #10). |
| `desktop_rs/` | Per-zone compositor policy client (`zonecomp`) of coreland's `displayd` (`IF_DISPLAY_MGR`); owns no framebuffer/device. |
| `cubectl/` | Control CLI speaking the `easy_svc::session` protocol on `cube-ctl` with Frame payloads. |
| `tools/` | Host-side helpers: OCI layer packing, rootfs image generation, test drivers. |
| `tests/` | End-to-end tests (base-linux and easyos KVM). |

## Runtime backends

An OCI artifact is "rootfs layers + config". easy-cube executes it with one of
three backends selected by the image config (`os` / `org.easyos.runtime`):

* **native** — easyos zone running native ELF services (application or system container).
* **linux** — easyos zone with `linuxserver` + `fs-image` rootfs (application container or LXC-style system container).
* **vm** — easyos zone with `vmm_rs` booting an arbitrary guest OS (kernel/initrd/disk from the artifact).

Under the seL4 ABI `init` is the single spawner; `cube_rs` forwards container,
replica and VM launches to the `IF_CUBE_SPAWN` zone-spawner interface rather
than embedding a loader (coreland issue #10). Without a granted spawner the
runtime replies `ENOSYS`.

See `docs/architecture.md`.

## Phase 0 (linuxserver pluggable VFS)

* The linuxserver VFS (`vfs.rs` in the `unixulator` repository) implements `Lower::Session(FsSession) | Lower::Embedded`
  plus an in-memory writable upper overlay (whiteout, symlinks, directories).
* Run configuration is read from the rootfs (`/etc/cube/cmd`, `/etc/cube/env`,
  `/etc/cube/workdir`), the startup page (`startup_argv/env`), or compile-time
  defaults, in that order.
* Syscalls added: `openat/openat2`, `statx`, `readlinkat`, `getdents64`,
  `mkdirat`, `rmdir`, `unlinkat`, `rename`, `symlink`, `chdir/fchdir`, `getcwd`,
  `truncate/ftruncate`, `faccessat`.

## Build

linuxserver is developed in its own repository,
[`easydev-org/unixulator`](https://github.com/easydev-org/unixulator). easy-cube
consumes it as an external source tree: tests build linuxserver from
`$LSRV_SRC` (default `/root/unixulator`) alongside the cube services.

```
export LSRV_SRC=/path/to/unixulator   # linuxserver source tree
cargo build --release --offline
```

`easyrt`, `easy-svc`, `easy-alloc` and the coreland services (`fs-image`,
`displayd`, `vfsd`) are git dependencies pinned in `Cargo.toml`/`Cargo.lock`:
`easy-os-kernel` (branch `main`) and `easy-os-coreland` (branch `main`).
The retired components (`imagefs_rs`, `rngd`, `desktop_rs/{gpud,displaysrv,displaymux}`)
were replaced by those coreland services.
