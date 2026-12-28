# Phase 2 — registry session (in-guest OCI pull)

## Implemented (2a: HTTP transport)

`cube_rs` gains a `registry` session on the same `cube-ctl` endpoint
(`cube_rs/src/registry.rs`):

| op | meaning |
|---|---|
| `SOP_PULL_SIZE` (0x111) | fetch manifest/config/layer(s) from a registry v2 over HTTP, flatten to CUBEIMG1, cache it, reply the image size |
| `SOP_PULL` (0x110) | copy the cached image into the caller's `cube-out` SharedRegion, reply the byte count |

Request buffer (NUL/whitespace lines): `ip:port` then `repo:tag`.

What the a in-guest client does:
- HTTP/1.0 GET over the netstack legacy TCP terminal (`tcp-req-send` /
  `tcp-rep-recv`), one connection per request, Content-Length framing;
- registry v2: `/v2/` probe, `/v2/<repo>/manifests/<ref>` (OCI index → pick
  linux/amd64 → manifest), `/v2/<repo>/blobs/<digest>` for config + layers;
- minimal JSON parser (manifest/config), gzip container unwrap + miniz_oxide
  raw inflate, tar reader, OCI whiteout apply (`.wh.<name>`, `.wh..wh..opq`),
  symlink/hardlink/mode, `/etc/cube/{cmd,env,workdir}` from the image config;
- CUBEIMG1 packer into the `cube-out` region.

Network access is still a capability: the session holds only the netstack
terminal endpoints granted by its launcher/zone manager.

## In-guest TLS (Phase 2b, implemented)

`cube_rs/src/tls.rs` speaks HTTPS directly from the guest:

* rustls 0.23 (no_std unbuffered client API) + ring 0.17 as the crypto provider;
  `third_party/ring` is a local copy patched for `x86_64-unknown-none` (perlasm
  ELF target `"none"`, no C stack protector, no SSE compile-time assert).
* Certificate validation: `cube_rs/src/roots.rs` embeds the Mozilla CA bundle
  (121 roots from the build host's `/etc/ssl/certs/ca-certificates.crt`, gzip +
  base64), validated with webpki (chain, signature, hostname, validity).
* Startup-page hazard: `STARTUP_VA` (0x86_0000_0000) numerically coincides with
  the first SharedRegion mapping (`REGION_VA_BASE + 1 * 256 MiB`), so the first
  TLS `SharedBuffer` would overwrite the startup page in cube's address space.
  `cube_rs` therefore snapshots the startup env (`CUBE_BOOT_UNIX`) into a static
  at the very start of `main()` (`tls::capture_startup_env`).
* Randomness: `getrandom` custom provider (`tls::fill_random`). It first asks
  the ring-3 **virtio-rng service** (`virtio-rng` (coreland), virtio-mmio device id 4) over the
  named endpoints `rng-req-send` / `rng-rep-recv` (client sends `len` with a
  SharedBuffer cap, virtio-rng fills it from the device via its `rng-queue` DMA page
  and replies `len`), logging `[tls] rng: virtio-rng`; if the device/service
  is absent it falls back to `RDRAND` (`[tls] rng: rdrand fallback`).
* Time: the guest has no RTC, so `GuestTime` uses the boot-time wall clock
  injected by the launcher through the startup-page env `CUBE_BOOT_UNIX`
  (falling back to the build epoch `CUBE_BUILD_UNIX`), plus the monotonic clock.
* Transport: easyrt netstack TCP terminal, optional HTTP `CONNECT` proxy
  (`proxy=ip:port`), chunked/Content-Length decoding, redirects (301/302/303/
  307/308, including cross-host CDN redirects) and Bearer-token auth
  (`WWW-Authenticate` -> token realm fetch). The response-completion check is
  incremental (parse headers once, then compare `Content-Length` or inspect the
  chunked tail), not a full scan per iteration.
* Building notes for the guest (all in ring 3 / build config):
  - do NOT add `-C target-feature=+sse,+sse2` to cube_rs: rustc 1.99.1/LLVM
    miscompiles small constant `Vec::extend_from_slice` copies into even-byte-
    only writes, corrupting HTTP/DNS request strings;
  - `_start` realigns the stack (`and rsp, -16`) before calling `main`, since
    the kernel enters with `rsp % 16 == 0` while the SysV ABI expects 8;
  - `third_party/ring/build.rs` adds `-fno-stack-protector` for the no_std
    guest (no `%fs:0x28` TLS canary);
  - `third_party/ring` disables the ADX/BMI2 curve25519 path in the guest;
  - the cube heap is a 2 MiB static free-list allocator growing by 16 MiB untyped arenas (a bump allocator
    runs out after one multi-MB pull);
  - the netstack test patch uses a 16 KiB TCP buffer (8 KiB filled while TLS
    decrypts, advertising a zero window and stalling large CDN downloads).

Pull request syntax (lines in the SharedBuffer):

```
https://registry-1.docker.io:443     # endpoint (https implies TLS; port 443 too)
proxy=172.18.0.1:7890                # optional HTTP CONNECT proxy (for TLS)
dns=10.0.2.2:5353                    # optional resolver for names
host=example.com                     # optional SNI/Host override
library/busybox:latest               # repo:tag
```

Verified against the real Docker Hub from the easyos KVM guest (proxy
`CONNECT`, token, index, amd64 manifest, config, layer CDN redirect, digest
verification, then run busybox):

```
[tls] ok 921ms 338 bytes
[tls] ok 1359ms 188 bytes
[tls] ok 1019ms 3062 bytes
[tls] ok 1008ms 3127 bytes
[tls] ok 2118ms 3123 bytes
[tls] ok 539ms 832 bytes
[tls] ok 829ms 3123 bytes
[reg] layer 2225642 digest ok
[p2] pull size=4457685
[p2] pull got=4457685
hi
CUBE_PULL_RUN_OK
PHASE2_REGISTRY_TLS_PASS
```

China mirrors: `docker.m.daocloud.io` (realm `m.daocloud.io/auth/token`) and
`docker.1ms.run` (realm `docker.1ms.run/openapi/v1/auth/token`, layer CDN on
`*.mrs.1ms.run`) both work through the in-guest TLS client. `m.daocloud.io` is
the faster/stabler choice here (no proxy needed, layer ~2s):

```
CUBE_PULL_REQ=$'https://docker.m.daocloud.io:443\n@REPO@:latest\n'
# verified: [reg] layer 2225642 digest ok, hi, CUBE_PULL_RUN_OK,
# PHASE2_REGISTRY_TLS_PASS
```

Run:

```
EASYRT=... EASY_KERNEL=... QEMU_HOST=<pod> REG_REPO=library/busybox \
CUBE_PULL_REQ=$'https://docker.m.daocloud.io:443\n@REPO@:latest\n' \
bash tests/run_phase2_registry.sh
```

## Service (`virtio-rng` (coreland))

`virtio-rng` (coreland) is a ring-3 virtio-rng driver + entropy service in the workspace (no
kernel changes). The launcher finds the virtio-mmio device with device id 4,
grants `rng-device` (MMIO) and `rng-queue` (SharedPage: split virtqueue +
DMA scratch) plus the `rng-req-recv` / `rng-rep-send` endpoints, and grants
`cube` the `rng-req-send` / `rng-rep-recv` client ends.

## Test isolation

Every test script exports `QTEST_ID` (derived from `CUBE_OUT`); the local QEMU
shim copies kernel/initrd into `/tmp/qtest_$QTEST_ID` in the pod and cleans up
only that directory's QEMU process. The registry test runs its host mirror in
`/tmp/qtest_$QTEST_ID` and stops it by PID, so concurrent test runs no longer
clobber each other's files or kill each other's processes.

## Not done yet
- image cache/GC beyond the single last-pulled image.
