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
  replicas by spawning `imagefs_rs` + `linuxserver` pairs (each replica is one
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

## Not yet done

* O3: capability-based placement (multiple nodes/zones), quotas enforcement,
  health checks beyond process liveness, per-workload memory/CPU limits,
  named service discovery between replicas.
* `cubectl`: a ring-3 CLI client that opens the `cube_ctl` session, converts
  CLI subcommands (`run`, `pull`, `build`, `apply`, `status`, `rollout`,
  `stop`) into the SOP requests, and is granted capability slots by init.
