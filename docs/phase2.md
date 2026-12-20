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
- 2b TLS: in-guest HTTPS (certificate validation + TLS 1.3) so the guest can talk
  to registry-1.docker.io directly; today it pulls from an HTTP registry mirror /
  host proxy (QEMU slirp 10.0.2.2). Digest verification and DNS are implemented
  (below).
- image cache/GC beyond the single last-pulled image.

## Digest verification + DNS (Phase 2b, implemented)

* `cube_rs/src/registry.rs` includes a pure-Rust no_std SHA-256; every config and
  layer blob fetched over HTTP is verified against the `sha256:<hex>` digest from
  the manifest (`verify_digest`, logs `digest ok`; mismatch aborts the pull).
* DNS: the pull request may give a host name instead of an IPv4 literal:
  ```
  <ip:port or host:port>      # registry endpoint (port used with host=)
  dns=<ip:port>               # resolver (RFC 1035 over TCP, A records)
  host=registry.test          # name to resolve
  <repo>:tag
  ```
  `dns_query` builds a standard query, sends it length-prefixed over the netstack
  TCP terminal, parses the answer section (compression pointers supported) and
  returns the first A record.
* `tests/run_phase2_registry.sh` runs a host DNS server (port+1000) serving
  `registry.test -> 10.0.2.2`, the guest resolves the name, fetches manifest /
  config / layer, verifies digests, and runs the image (`CUBE_PULL_RUN_OK`,
  `PHASE2_REGISTRY_PASS`). With `QEMU_HOST=<pod>` the mirror + DNS are started
  inside that pod so slirp's 10.0.2.2 reaches them.

Verified real `busybox:latest`:
```
[reg] dns registry.test
[reg] layer 2225642 digest ok
[p2] pull size=4457685
[p2] pull got=4457685
hi
CUBE_PULL_RUN_OK
PHASE2_REGISTRY_PASS
```
