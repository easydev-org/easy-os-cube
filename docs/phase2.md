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

## Not done yet
- 2b: in-guest TLS (certificate validation + TLS 1.3) so the guest can talk to
  registry-1.docker.io directly; today it pulls from an HTTP registry mirror /
  host proxy (QEMU slirp 10.0.2.2).
- DNS resolution (the client takes `ip:port`; a resolver service or DoH can
  plug in front of it).
- image cache/GC; digest verification is minimal (the client does not verify
  layer bytes against the manifest digest yet). Each SOP_PULL_SIZE does one
  download and caches the flattened CUBEIMG1; SOP_PULL copies it out.

## Notes found while verifying a real image

* The test builds `netstack_rs` from the current easyrt source (the prebuilt
  binary bound the removed `CAP_FIND_NAME`) and patches two things in its
  source: the single legacy TCP terminal aborts the previous socket and varies
  the local port before `connect:` (the fixed port 49152 stays in TIME_WAIT
  after the first request), and `now()` uses `easyrt::clock_ns() / 1_000_000`
  because `easyrt::clock_millis()` only returns the sub-second field and wraps
  every second, which breaks smoltcp's retransmission timers on transfers
  longer than one second.
* `linuxserver` rejects static non-PIE ELF executables linked at low addresses
  (e.g. 0x400000, as in the `hello-world` image): the kernel identity-maps the
  low 1 GiB with 2 MiB huge leaves, so `VSPACE_MAP_RANGE` refuses to install a
  4 KiB page there. PIE/high-address binaries (busybox, alpine, debian) work.

## Test

`tests/run_phase2_registry.sh` — host registry mirror on `127.0.0.1:$PORT`
(served to the guest as `10.0.2.2:$PORT`), easyos KVM, netstack over virtio-net,
cube_rs registry session + runtime session, `TINY_IMG=1` builds a synthetic
static image for a fast smoke; without it uses an imported busybox image.

Verified: `TINY_IMG=1` → `PHASE2_REGISTRY_PASS` (`CUBE_PULL_RUN_OK`); and a
real `busybox:latest` layer pulled from a registry-v2 mirror and run inside the
same easyos KVM guest:

```
[reg] layer 2225642
[reg] tar 4679680 tree 1 -> 448
[reg] packed 4457685
[p2] pull size=4457685
[p2] pull got=4457685
[lsrv] linux server up
hi
CUBE_PULL_RUN_OK
PHASE2_REGISTRY_PASS
```
