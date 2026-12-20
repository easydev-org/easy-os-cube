# Zonefile — a Containerfile superset for easyos zones

A **zonefile** describes an easyos **zone** (the unit of isolation: capability
boundary + address space + supervised task tree), not just an application
rootfs. It is a backwards-compatible superset of the Dockerfile/Containerfile
syntax. A plain Containerfile is a valid zonefile whose only service is the
container entrypoint.

The build output is still a single **OCI artifact**:

```
OCI manifest
  config          (os/arch, Env/Entrypoint/Cmd/WorkingDir, annotations)
  layers[]        rootfs deltas (identical to Containerfile build layers)
  + zone layer    /etc/easy/zone.json  (zone descriptor, machine readable)
  + (vm) boot     OCI artifact layers: kernel, initrd, disk (or one disk image)
```

So registry v2 pull, digest verification, layer caching, image distribution and
the orchestrator (replicas / rollout / placement / quota) are unchanged: only
the runtime backend reads the zone descriptor and decides *what executes the
rootfs*.

## 1. Why Containerfile is not enough

| need | Containerfile | zonefile |
|---|---|---|
| rootfs deltas | `FROM/RUN/COPY/ENV/...` | same (identical semantics) |
| entrypoint process | `CMD`/`ENTRYPOINT` | same; optional `INIT` for PID 1 |
| multiple services (+ ordering/caps) | not expressible | `SERVICE` / `PROVIDES` / `WANTS` / `IFACE` |
| run backend / OS kernel | not expressible | `OS`, `RUNTIME`, `KERNEL`, `INITRD`, `CMDLINE`, `DISK`, `DEVICE` |
| lifecycle (restart/health) | `HEALTHCHECK` only | `RESTART`, `HEALTHCHECK`, `QUOTA` |
| port exposure | `EXPOSE` (metadata) | `EXPOSE` + `PUBLISH` (zone net mapping) |
| LXC-style metadata | not expressible | the zone layer (`/etc/easy/zone.json`) |

## 2. Syntax

Line oriented; `\` continuation, `#` comments, `$VAR`/`${VAR}` expansion from
`ARG`/`ENV` (same as the builder). Keywords are case-insensitive.

### 2.1 Header / backend (zone level)

```
ZONEFILE 0.1
OS        linux            # linux | easyos | <vendor-os> (selects translation)
RUNTIME   linux            # native | linux | vm  (overrides OS inference)
ARCH      amd64
QUOTA     cpu=2 mem=256M pids=64 net=64
```

- `OS` is written to `config.os` (`easyos` / `linux` / other).
- `RUNTIME` becomes annotation `org.easyos.runtime` and wins over `OS`.
- Inference when `RUNTIME` is absent: `OS easyos` -> native; `OS linux` ->
  linux; anything else -> vm (if boot material is present).

Backend-specific directives:

```
# vm backend: boot material (stored as OCI artifact layers, paths in rootfs or
# a boot context)
KERNEL    /boot/vmlinuz
KERNEL_ARGS root=/dev/vda rw console=ttyS0
INITRD    /boot/initrd.img
DISK      rootfs+            # build a disk from rootfs, or reference an image
DEVICE    virtio-blk
DEVICE    virtio-net
```

### 2.2 Build (identical to Containerfile)

```
FROM      debian:bookworm-slim     # registry ref, or `scratch`, or a named stage
ARG       DEBIAN_FRONTEND=noninteractive
ENV       PATH=/usr/sbin:/usr/bin:/sbin:/bin
WORKDIR   /
COPY      rootfs/ /
RUN       apt-get update && apt-get install -y --no-install-recommends openssh-server
USER      root
EXPOSE    22
LABEL     org.opencontainers.image.title=...
STAGE     tools                    # multi-stage: later `COPY --from=tools ...`
```

### 2.3 Services (system container)

```
INIT      /sbin/init               # optional PID 1; default: ENTRYPOINT

SERVICE sshd
  EXEC      /usr/sbin/sshd -D
  PERSIST   true                   # supervised; restarted on exit (default false = task)
  USER      root
  ENV       ...
  WORKDIR   /
  PROVIDES  ssh                    # capability it offers to other services in the zone
  WANTS     log                    # capability it consumes
  IFACE     net-local:2222         # named easyos interface, bound to netstack
  PUBLISH   2222:22                # external:local port mapping (netstack policy)
  RESTART   on-failure             # no | always | on-failure
  HEALTHCHECK CMD /usr/bin/true
  QUOTA     mem=64M

SERVICE logd
  EXEC      /usr/sbin/rsyslogd -n
  PERSIST   true
  PROVIDES  log
  IFACE     tcp-req-send,tcp-rep-recv
```

Semantics:

- Every `SERVICE` becomes a record in the zone's private **manifest v3
  fragment** (`name`, `path`, `persist`, `provides`/`wants` -> named interfaces,
  `ifaces`). `zonemgr`/`init_rs` already consume exactly this fragment.
- `WANTS` must match some `PROVIDES` in the same zone (checked at build time);
  unresolved wants are a build error.
- `PUBLISH` is emitted as a `net-publish:<ext>:<local>` zone rule, not inside
  the service (policy stays in ring 3, granted by the zone manager).
- `PERSIST true` services are supervised (self-heal in the zone); `PERSIST
  false` are run-to-completion tasks.
- With no `SERVICE`, the zone runs `ENTRYPOINT`/`CMD` once — a normal
  application container.

### 2.4 Application vs system container

| form | how | runs |
|---|---|---|
| app container (linux) | `OS linux` + `CMD`/`ENTRYPOINT` | `linuxserver` + imagefs, one process tree |
| system container (linux) | `OS linux` + `INIT /sbin/init` + `SERVICE ...` | `linuxserver` as PID 1 supervisor + multi-service |
| native container | `OS easyos` + `SERVICE` | easyos services directly from the zone fragment, no `linuxserver` |
| VM | `OS <vendor>` + `RUNTIME vm` + `KERNEL`/`INITRD`/`CMDLINE`/`DISK` | `vmm_rs` + guest RAM/disk regions |

## 3. What the build produces

`cubectl build -f Zonefile -t <ref> <context>` (or `SOP_BUILD` 0x120 with the
zonefile instead of a Dockerfile):

1. runs the build directives exactly like the Dockerfile builder (FROM pull or
   base image, COPY/ADD from context, RUN in a temporary container, ...);
2. writes run config to the rootfs: `/etc/cube/{cmd,env,workdir,config.json}`;
3. writes the zone descriptor `/etc/easy/zone.json`:

```json
{
  "zonefile": "0.1",
  "os": "linux",
  "runtime": "linux",
  "arch": "amd64",
  "init": "/sbin/init",
  "quota": {"cpu": 2, "mem": "256M", "pids": 64},
  "services": [
    {"name": "sshd", "exec": ["/usr/sbin/sshd", "-D"], "persist": true,
     "provides": ["ssh"], "wants": ["log"], "ifaces": ["net-local:2222"],
     "publish": ["2222:22"], "restart": "on-failure"}
  ]
}
```

4. sets OCI config/annotations:
   - `config.os = <OS>`, `annotations["org.easyos.runtime"] = <RUNTIME>`
   - `annotations["org.easyos.zone"]` = digest of the zone layer
   - for vm: `annotations["org.easyos.boot"]` = digest of the boot artifact and
     the kernel/initrd/cmdline/disk entries as extra layers;
5. packs the rootfs as CUBEIMG1 and returns the OCI artifact.

## 4. Runtime dispatch

```
OCI artifact
  ├─ runtime=native → write zone fragment (manifest v3) to the zone-cfg region,
  │                   start zonemgr/init from the image; no linuxserver
  ├─ runtime=linux  → imagefs_rs (rootfs) + linuxserver (VFS lower = imagefs)
  │                   INIT present  → PID 1 is INIT, services from zone.json
  │                   else          → ENTRYPOINT/CMD
  └─ runtime=vm     → vmm_rs + guest-RAM/disk regions from the boot layers
                      (kernel/initrd/cmdline/devices), rootfs in initrd/disk
```

All three are the same `cube_rs` runtime session (`SOP_RUN`) with a zone
template; the orchestrator only sees a workload template + required
capabilities + quota.

## 5. Compatibility

- Plain Containerfile: valid; `RUNTIME` inferred from `OS` (default `linux`),
  output byte-compatible with the existing Dockerfile builder (plus a
  `/etc/easy/zone.json` with one implicit service).
- LXC mapping: `distrobuilder` YAML `packages`/`post-packages` -> `RUN`;
  `post-unpack` -> build-time `RUN`/`COPY`; LXC `meta.tar.xz` -> the zone layer
  (`/etc/easy/zone.json`); `lxc.init.cmd`/`systemd` -> `INIT`.
- Zonefile is a *build-time* format; the run-time format stays the OCI artifact
  + zone descriptor so registries, digests and caching keep working.

## 6. Status

**Implemented (build side)**: `cube_rs/src/builder.rs` parses the Zonefile
keywords above (`ZONEFILE/OS/RUNTIME/ARCH/QUOTA/INIT/KERNEL/KERNEL_ARGS/INITRD/
DISK/DEVICE/SERVICE` blocks with `EXEC/PERSIST/USER/ENV/WORKDIR/PROVIDES/WANTS/
IFACE/PUBLISH/RESTART/HEALTHCHECK/QUOTA`, `INSTALL` as alias of `COPY`).
`build()` writes `/etc/easy/zone.json` (plus `/etc/cube/*` and
`/etc/cube/config.json`), validates that every `WANTS` is provided in the same
zone, and `runtime`-selects the backend from `RUNTIME`, then `OS`
(`easyos`→native, `linux`→linux, boot material→vm).

**Runtime dispatch (cube_rs SOP_RUN)**: reads `/etc/easy/zone.json` from the
image via `builder::parse_zone_info`:
- `linux`: runs as before; if the zonefile has `INIT`, that path becomes the
  container's PID 1 (replaces the default image command when the caller greps
  with the generic `linuxserver` stub).
- `native`: the native backend (`cube_rs/src/main.rs::run_native`) loads each
  SERVICE EXEC ELF from the image tree, spawns it as an easyos task with a
  startup page (argv) and waits for it — no linuxserver/imagefs involved.
- `vm`: `cube_rs/src/main.rs::run_vm` stages the zonefile KERNEL at guest GPA
  0x100000 (plus optional INITRD at the page after it, with the Linux
  boot_params ramdisk fields, and the DISK in a `disk-region` capability), into
  a 256 MiB guest-RAM region granted as `guest-ram-region`, then spawns the
  embedded ring-3 `vmm_rs` (built-in as `VMM_ELF` / `CUBE_VMM`) and waits for it.

Verified by `tests/run_native_backend.sh` on easyos KVM: `OS easyos /
RUNTIME native` with `COPY ... /bin/svc1 /bin/svc2` and two SERVICE blocks
(`EXEC /bin/svc1`, `EXEC /bin/svc2`) builds an image of ~1.4 MB and the
native backend spawns both easyos ELFs directly:

```
[builder] COPY -> 1 entries
[cube-run] native service svc1 tid=4
[cube-run] native service svc2 tid=5
NATIVE_SVC1_OK
NATIVE_SVC2_OK
[native] run word=0
NATIVE_OK
NATIVE_BACKEND_PASS
```

Verified by `tests/run_zonefile_build.sh` on easyos KVM: a zonefile with
`OS linux / ENV / WORKDIR / COPY / INIT /bin/unit-init / SERVICE sshd (PROVIDES
ssh WANTS log PUBLISH 2222:22) / SERVICE logd (PROVIDES log)` builds a
4.4 MB image and the container runs `INIT`:
`[builder] COPY -> 1 entries`, `INIT_PID1_OK`, `ZONEFILE_OK`.

Verified by `tests/run_vm_backend.sh` on easyos KVM (nested VMX): a zonefile
with `OS generic / RUNTIME vm / KERNEL /boot/gk` (a flat 64-bit guest kernel
linked at 0x100000 built from `tests/vm_guest.S`) builds an image, `SOP_RUN`
spawns `vmm_rs` with the guest RAM region, VMX entry runs the guest and its
COM1 output appears:

```
[cube-run] runtime=vm: vmm started tid=4 kernel=55
[vmm] create: vmxon_core
... [vmm] create: done
VM_GUEST_OK
[cube-run] runtime=vm: vmm exited 0
[vm] run word=0
VM_BACKEND_OK
VM_BACKEND_PASS
```

Remaining: multi-stage `STAGE`/`COPY --from`, pulling `FROM` directly from the
registry session, booting a real distro kernel/initrd with virtio-blk /
virtio-net devices, and orchestrator/cubectl.

1. parse the new keywords (`ZONEFILE/OS/RUNTIME/ARCH/QUOTA/INIT/SERVICE` block,
   `KERNEL/KERNEL_ARGS/INITRD/DISK/DEVICE`, `PROVIDES/WANTS/IFACE/PUBLISH/
   RESTART/HEALTHCHECK`);
2. emit `/etc/easy/zone.json` + annotations/boot layers in the artifact;
3. runtime: parse the zone descriptor and pick native/linux/vm; for the linux
   system container, launch `INIT` as the container PID 1 (linuxserver already
   supports fork/exec/pipe/signals/threads/epoll/proc from Phase 4).
