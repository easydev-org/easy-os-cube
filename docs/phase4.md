# Phase 4 — runtime completeness (linuxserver)

Implemented in linuxserver (`src/main.rs` / `src/vfs.rs`, repository
[easydev-org/unixulator](https://github.com/easydev-org/unixulator)):

| feature | details |
|---|---|
| pipes | `pipe`/`pipe2` (nr 22/293), 64 KiB ring, separate reader/writer refcounts, `dup`/`dup2`/`dup3` refcounts, blocking `read`/`write` via saved one-shot Reply caps (`pending_pipe`), wake on data / EOF / EPIPE, release on exit (`close_all_fds` + `wake_pipe_waiters`). Shell pipelines work (`echo A | cat`, `seq 1 5 | wc -l`). |
| epoll | `epoll_create1` (291), `epoll_ctl` (233), `epoll_wait`/`epoll_pwait` (232/281), level-triggered readiness table over pipes/devices/console; blocking wait in 10 ms slices with timeout. |
| /proc | synthesized `/proc/self/{status,stat,cmdline,cwd,exe,comm,maps}`, `/proc/mounts`, `/proc/cpuinfo`, `/proc/meminfo`, `/proc/version`; directories created on demand. |
| signals | `rt_sigaction` (handler + restorer stored per process, `rt_sigaction` oldact layout fixed: handler at 0, restorer at 16), `kill`/`tkill`/`tgkill` queue a pending signal; delivery at syscall return pushes the interrupted RIP and jumps to the handler with `rdi = sig`; SIGKILL terminates. `fork` inherits handlers. |
| threads | `clone(CLONE_VM)` (nr 56, flag 0x100) creates a thread sharing the parent's VSpace, pages, VMAs and fds, with its own TCB (fault endpoint + delegate + TLS wired like a process), returning 0 in the thread and its pid in the parent; thread `exit` retires only the TCB; leader `exit`/`exit_group` stops sibling threads. |
| fstat on pipes | `fstat` reports FIFO mode for pipe fds (glibc isatty/stdio behave). |
| futex | `futex(FUTEX_WAIT)` parks the task via a saved Reply cap (`Proc.futex_wait`), `FUTEX_WAKE` resumes up to N waiters on the same uaddr (checks the expected value before parking). Verified with a clone(CLONE_VM) thread parked and woken by the main thread (`FUTEX_OK`). |
| rt_sigreturn | signal delivery writes a 96-byte sigframe ([rax,rdi,rsi,rdx,rcx,r8,r9,r10,r11,rflags,rsp,rip]) under the handler stack and pushes the restorer address; syscall 15 restores the full trap frame so handlers can return (`SIGRET_OK`). |
| /proc per-pid | `vfs::set_proc_ctx` passes the calling process's pid/ppid/tid/cwd/argv0; `/proc/self/{status,stat,cmdline,comm,cwd,exe}` report real per-process values (`Pid`/`PPid`/`Name`). |

Verified with `tests/run_phase4_runtime.sh` on easyos KVM (busybox rootfs +
static C probes):

```
--- pipes
A
B
C
5
--- proc
Name:	proc
State:	R (running)
processor	: 0
--- epoll
EPOLL_OK
--- sig
SIG_OK
--- thread
THREAD_OK
PARENT_OK
--- done
PHASE4_OK
PHASE4_RUNTIME_PASS
```

Not yet in this phase: signal mask/blocked signals, vfork sharing, PTY/termios,
`/proc/<other-pid>` (only self is exact), futex requeue/priority-inheritance.
