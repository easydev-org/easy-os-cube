# Orchestration (O0–O2) — `cube_rs` orchestrator session

`cube_rs` serves the orchestrator on the same `cube-ctl` session endpoint:

| op | name | request | reply |
|---|---|---|---|
| `0x130` | `SOP_ORCH_APPLY` | SharedBuffer template | packed status (below) |
| `0x131` | `SOP_ORCH_STATUS` | — | packed status |
| `0x132` | `SOP_ORCH_STOP` | — | 0 |

Template buffer (SharedBuffer): `[u32 replicas][u32 argc][u32 len_i][argv bytes_i]...`

Packed status word: bits 0..16 = running replicas, bits 16..32 = desired,
bits 32..48 = restarts, bits 48..64 = generation (0 = initial, +1 per
template change).

## Behaviour

* **O0 replicas** — `APPLY` with a desired count converges the workload to N
  replicas by spawning `fs-image` (coreland) + `linuxserver` pairs (each replica is one
  container task). Scaling down stops the extra replicas immediately.
* **O1 self-heal** — cube_rs's main loop polls sessions and, on every pass,
  reconciles each workload: a replica whose `linuxserver` task is no longer
  alive (TASK_DEAD/TASK_UNUSED) is reaped and replaced up to the desired count;
  the restart counter increments. The loop is non-blocking
  (`SessionTable::poll_req` + `sleep(1)`), so reconcile runs while clients are
  idle.
* **O2 rollout** — applying a template with a different argv stops all old
  replicas, bumps `generation`, and lets reconcile start the new generation.
  (Rollback is applying the previous template again.)

`linuxserver` gained `nanosleep`/`clock_nanosleep` (nr 35/230) so replicas
can sleep without pinning the CPU/fault endpoint.

## Verified

`tests/run_orchestrator.sh` on easyos KVM (imported `busybox:latest` rootfs):

```
[orch] apply word=131074 (running=2 desired=2 restarts=0)
REPLICA_UP
REPLICA_UP
REPLICA_DOWN
REPLICA_DOWN
REPLICA_UP
REPLICA_UP
[orch] status word=8590065666 (running=2 desired=2 restarts=2)
ORCH_STATUS_OK
[orch] rollout word=281492156710914 gen=1
REPLICA_V2_UP
REPLICA_V2_UP
[orch] rollout status=20 gen=1
ORCH_ROLLOUT_OK
ORCH_REPLICAS_OK
ORCHESTRATOR_PASS
```

## O3 — placement, quota, health, service discovery

The orchestration session carries three optional groups of `CUBE_*`
environment entries in the template (after the argv list, `[u32 nenv]`
followed by length-prefixed strings; old templates without the env section
still parse). `linuxserver` passes `CUBE_*` through to the container so the
replica can see its own metadata.

| env | meaning |
| --- | --- |
| `CUBE_REQ_CAPS=hex` | capability bitmask the replica requires (placement filter) |
| `CUBE_QUOTA_MEM=pages` | per-replica memory quota in 4 KiB pages |
| `CUBE_MAX_REPLICAS=N` | cluster-wide replica cap (quota) |
| `CUBE_MAX_RESTARTS=N` | health: stop restarting an exiting replica after N restarts |
| `CUBE_NAME=svc` | service-discovery name for the workload |

Built-in zones in `cube_rs` (ring-3 table, no kernel changes):

| zone | caps | mem_limit (pages) |
| --- | --- | --- |
| `zone-a` | `0b11` | 64 |
| `zone-b` | `0b11` | 64 |
| `zone-c` | `0b01` | 8 |

* **Placement** (`place_zone`): replicas are placed round-robin starting at
  zone index `replica_index`; a zone is eligible only if
  `(zone.caps & req_caps) == req_caps` and
  `used_pages(replicas_in_zone) + quota_mem <= zone.mem_limit`. The chosen
  zone index is recorded on each `Replica`.
* **Quota**: if no eligible zone exists (caps or memory limit), or the
  cluster replica cap `CUBE_MAX_REPLICAS` is reached, reconcile stops and sets
  `quota_rejected=1`; running stays below desired.
* **Health**: a replica that exits is restarted up to `CUBE_MAX_RESTARTS`
  times (self-heal is still on); a replica whose restart count reaches the
  limit is no longer restarted and is counted in `unhealthy`.
* **Service discovery**: `0x134` with a `SharedBuffer` holding the service
  name returns the number of live replicas of the workload whose `CUBE_NAME`
  matches (0 if none).

Session ops added: `0x133` returns `[u16 running][u16 desired][u16 restarts]
[u16 generation]`; `0x135` returns `[u16 quota_rejected][u16 unhealthy]
[u16 zone_a][u16 zone_b]`. `cubectl status-detail` prints both;
`cubectl discover <name>` prints the discovered running replica count.

## Verified

`tests/run_orchestrator.sh` on easyos KVM (imported `busybox:latest` rootfs):

```
[orch] apply word=131074 (running=2 desired=2 restarts=0)
REPLICA_UP
REPLICA_UP
REPLICA_DOWN
REPLICA_DOWN
REPLICA_UP
REPLICA_UP
[orch] status word=8590065666 (running=2 desired=2 restarts=2)
ORCH_STATUS_OK
[orch] rollout word=281492156710914 gen=1
REPLICA_V2_UP
REPLICA_V2_UP
[orch] rollout status=20 gen=1
ORCH_ROLLOUT_OK
ORCH_REPLICAS_OK
ORCHESTRATOR_PASS
```

`tests/run_orchestrator_o3.sh` on easyos KVM (3 replicas requesting caps
`0b01`, `CUBE_MAX_REPLICAS=2`, `CUBE_NAME=svc1`; then a workload that exits
immediately with `CUBE_MAX_RESTARTS=1`):

```
[o3] apply1 running=2 desired=3
O3_REPLICA
O3_REPLICA
[o3] status1 running=2 quota_rejected=1 zone_a=1 zone_b=1 discover=2 unhealthy=0
[o3] apply2 running=1
O3_UNHEALTHY
[lsrv] all guests exited
[o3] status2 running=0 restarts=1 unhealthy=1
O3_PLACEMENT_OK
O3_QUOTA_OK
O3_HEALTH_OK
ORCH_O3_OK
ORCHESTRATOR_O3_PASS
```

`tests/run_cubectl.sh` covers `status-detail` as well (`CUBECTL_PASS`).

## Not yet done

* O3 health check beyond process liveness/restart budget (e.g. an exec probe
  command run inside the replica); zone placement is a ring-3 table, not
  capacity reclaimed from real per-zone memory accounting.
* Per-workload CPU limits and dynamic zone registration.
