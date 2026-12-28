# easy-cube architecture

## 1. Model

A container is an **easyos zone** (capability isolation + separate address space
+ supervised subtree). The zone's services are chosen by the runtime backend;
the orchestrator sees every workload as the same thing: a template + required
capabilities + quota.

```
               cubectl (cap-only CLI)
                    │
              ┌─────▼──────┐
              │   cube_rs  │  control plane (ring 3, one process)
              │ registry   │  pull OCI artifacts
              │ builder    │  Dockerfile/Containerfile -> layers
              │ runtime    │  run/stop/exec/logs
              │ orchestr.  │  replicas, self-heal, rollout, placement
              └──┬───┬───┬─┘
     zone-admin  │   │   │  fs-open / net caps
                 ▼   ▼   ▼
   ┌───────────────────────────────────────────┐
   │ zone: <workload>-<n>                      │
   │  native : easyos services from manifest   │
   │  linux  : linuxserver + imagefs lower     │
   │  vm     : vmm_rs + kernel/initrd/disk     │
   └───────────────────────────────────────────┘
```

`fs-image` (coreland) (read-only image fs server) and `linuxserver` stay separate
processes: the data plane (rootfs bytes) and the ABI translation are distinct
capability domains from the control plane.

## 2. OCI artifact and runtime selection

OCI image = `manifest` + `config` + layer tarballs (plus optional OCI artifact
layers for boot files). Dockerfile/Containerfile only describes rootfs deltas
and image config; it does not mandate a kernel.

Runtime backend selection:

1. `config.os`: `easyos` -> native, `linux` -> linux, otherwise -> vm (when
   available) or linux-compatible if the guest is Linux.
2. Annotation `org.easyos.runtime = native | linux | vm` overrides `os`.
3. Annotation `org.easyos.boot` points at the boot descriptor artifact layer for
   `vm` workloads (`kernel`, `initrd`, `cmdline`, `disk`).

For `native` and `linux`, the run configuration is written into the rootfs at
`/etc/cube/{cmd,env,workdir}` (NUL-separated argv/env).

## 3. Phases

* **Phase 0** — linuxserver pluggable VFS (lower = fs session / embedded, upper =
  in-memory overlay), startup configuration, base syscalls.
* **Phase 1** — `fs-image` (coreland) (rootfs layer image over FsSession, read-only) +
  container zone + local OCI import.
* **Phase 2** — registry client (`cube_rs` registry interface): auth token,
  manifest list, manifests, config, layers, digest verification, gzip + tar
  extraction, whiteouts. Starts with an HTTP/host-proxy path, then in-guest TLS.
* **Phase 3** — Dockerfile builder (`cube_rs` builder interface): FROM / RUN /
  COPY / ADD / ENV / WORKDIR / USER / ARG / LABEL / EXPOSE / CMD / ENTRYPOINT.
  RUN executes in a temporary zone and commits the upper layer.
* **Phase 4** — runtime completeness: threads (`clone(CLONE_VM)`), futex, epoll,
  signal delivery, `/proc` synthesis, `/etc/resolv.conf`, port publish, quotas.
* **Orchestration O0-O3** — declarative workload templates, replica converge,
  health/self-heal, rollouts/rollback, capability-based placement.
