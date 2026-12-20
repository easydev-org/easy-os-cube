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
- image cache/GC and digest verification are minimal: content is not verified
  against the manifest digest yet (verify sha256 in the Tar/Registry path is a
  follow-up), and each SOP_PULL_SIZE does one download then SOP_PULL copies the
  cached bytes.

## Test

`tests/run_phase2_registry.sh` — host registry mirror on `127.0.0.1:$PORT`
(served to the guest as `10.0.2.2:$PORT`), easyos KVM, netstack over virtio-net,
cube_rs registry session + runtime session, `TINY_IMG=1` builds a synthetic
static image for a fast smoke; without it uses an imported busybox image.

Verified: `TINY_IMG=1` → `PHASE2_REGISTRY_PASS` (`CUBE_PULL_RUN_OK`).
