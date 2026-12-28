# Phase 3 — Dockerfile builder

`cube_rs/src/builder.rs` implements the `builder` session on `cube-ctl`:

| op | meaning |
|---|---|
| `SOP_BUILD` (0x120) | build an image from a base image + build context + Dockerfile |

Request buffer (SharedBuffer):

```
[u32 base_img_len][base CUBEIMG1, 8-byte aligned][u32 ctx_len][context CUBEIMG1,
8-byte aligned][Dockerfile text]
```

The session also holds two SharedRegion capabilities granted by the caller:
* `cube-out`   — the built image (CUBEIMG1) is written here; reply = length.
* `cube-upper` — scratch overlay region for `RUN` steps (passed, with GRANT, to
  each temporary `linuxserver`, which serializes its upper layer into it as
  `CUBELAYER1` on exit; the builder merges those entries into the tree).

## Supported directives

`FROM` (base supplied by caller; multi-stage/registry pull is future work),
`RUN` (executed as `/bin/sh -c <cmd>` in a temporary container zone:
`fs-image` (coreland) over a snapshot of the tree + `linuxserver` with the run config so
far — `WORKDIR` as cwd, `ENV` as environment), `COPY`/`ADD` (from the build
context tree: files, directories recursively, symlinks, modes), `ENV` (both
`K=V` and `K V` forms), `WORKDIR`, `CMD`/`ENTRYPOINT` (shell and JSON exec
forms), `ARG`, `LABEL`, `EXPOSE`, `USER`, `SHELL`, `VOLUME`.
Line continuations (`\`), comments and blank lines are handled; `$VAR`/`${VAR}`
expansion uses ENV/ARG.

Run configuration is written into the result as `/etc/cube/{cmd,env,workdir}`
plus `/etc/cube/config.json` (OCI-style config). The tree stores file data as
`Rc<Vec<u8>>` and the packer deduplicates hardlinks by shared buffer pointer.

## Verified

`tests/run_phase3_builder.sh` on easyos KVM with the imported `busybox:latest`
image as base; Dockerfile:

```
FROM base
COPY app.txt /app/app.txt
ENV GREET=hello-builder
WORKDIR /app
RUN cat app.txt > out.txt && echo run-step-ok > /tmp/ran
CMD ["/bin/sh","-c","echo BUILDER_RUN_OK; cat /app/out.txt; echo $GREET"]
```

The launcher calls `SOP_BUILD`, then runs the built image via a runtime
`cube_rs` instance; output contains `BUILDER_RUN_OK`, `from-context-42`,
`hello-builder` → `PHASE3_BUILDER_PASS`.
