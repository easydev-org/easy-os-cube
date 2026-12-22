# easy-os-cube (easy-cube)

User-space container runtime, image store and workload orchestrator for easyos.
Everything lives in ring 3; the microkernel only provides mechanism.

## Pieces

| component | role |
|---|---|
| `linuxserver` (external: [unixulator](https://github.com/easydev-org/unixulator)) | Linux ABI translation server. Runs inside a container zone; its VFS lower layer is an easyos fs-server session (`FsSession`), the writable upper layer is an in-memory overlay. |
| `imagefs_rs/` | Read-only image filesystem server: serves an OCI/rootfs layer tree over the `FsSession` protocol (`SOP_SIZE/READ/STAT/SET_ROOT` + `READDIR`/`READLINK`). |
| `cube_rs/` | easy-cube control server: registry pull (HTTP/TLS), Dockerfile builder, container runtime, declarative orchestration (one server, several session interfaces). |
| `rngd/` | Ring-3 virtio-rng driver + entropy service; `cube_rs` uses it for TLS randomness with RDRAND fallback. |
| `tools/` | Host-side helpers: OCI layer packing, rootfs image generation, test drivers. |
| `tests/` | End-to-end tests (base-linux and easyos KVM). |

## Runtime backends

An OCI artifact is "rootfs layers + config". easy-cube executes it with one of
three backends selected by the image config (`os` / `org.easyos.runtime`):

* **native** — easyos zone running native ELF services (application or system container).
* **linux** — easyos zone with `linuxserver` + `imagefs` rootfs (application container or LXC-style system container).
* **vm** — easyos zone with `vmm_rs` booting an arbitrary guest OS (kernel/initrd/disk from the artifact).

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
export EASYRT=/path/to/easy-os-easyrt
export LSRV_SRC=/path/to/unixulator   # linuxserver source tree
cargo build --release --offline
```
