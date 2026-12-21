/* x11_launcher — guest-side orchestrator: starts Xorg on /dev/fb0, waits for
 * the X server to finish initializing and accept connections, runs an X11
 * client, then stops the server. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>
#include <sys/stat.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <fcntl.h>
#include <time.h>
#include <signal.h>

static long now_ms(void) {
  struct timespec ts; clock_gettime(CLOCK_MONOTONIC, &ts);
  return (long)ts.tv_sec * 1000L + ts.tv_nsec / 1000000L;
}
static void msleep(int ms) {
  struct timespec ts = { ms / 1000, (long)(ms % 1000) * 1000000L };
  nanosleep(&ts, NULL);
}
static void dump_log(const char *tag) {
  int lf = open("/tmp/xorg.log", O_RDONLY);
  if (lf < 0) { printf("XLAUNCH_LOG_%s_OPEN_FAIL\n", tag); return; }
  char b[1024]; ssize_t n;
  printf("XLAUNCH_LOG_%s_BEGIN\n", tag);
  while ((n = read(lf, b, sizeof b)) > 0) { if (write(1, b, n) < 0) break; }
  close(lf);
  printf("\nXLAUNCH_LOG_%s_END\n", tag);
}
static int log_has(const char *needle, int *size_out) {
  int lf = open("/tmp/xorg.log", O_RDONLY);
  if (lf < 0) { if (size_out) *size_out = 0; return 0; }
  static char buf[65536];
  ssize_t n = read(lf, buf, sizeof buf - 1); close(lf);
  if (n < 0) n = 0;
  buf[n] = 0;
  if (size_out) *size_out = (int)n;
  return strstr(buf, needle) != NULL;
}
static pid_t run(char *const argv[]) {
  pid_t p = fork();
  if (p == 0) {
    if (strstr(argv[0], "x11demo")) {
      int f = open("/tmp/demo.out", O_WRONLY|O_CREAT|O_TRUNC, 0666);
      if (f >= 0) { dup2(f, 1); dup2(f, 2); close(f); }
    }
    setenv("DISPLAY", ":0", 1);
    setenv("HOME", "/root", 1);
    setenv("TMPDIR", "/tmp", 1);
    if (getenv("X11_EVDEV")) setenv("X11_NO_XTEST", "1", 1);
    if (getenv("X11_WM")) setenv("X11_WM_MODE", "1", 1);
    execv(argv[0], argv);
    printf("EXEC_FAIL %s\n", argv[0]);
    _exit(127);
  }
  return p;
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  const char *client = argc > 1 ? argv[1] : "/bin/x11demo";
  long t0 = now_ms();
  mkdir("/tmp/.X11-unix", 0777);
  chmod("/tmp/.X11-unix", 0777);
  mkdir("/var/lib/xkb", 0777);
  char *xorg_argv[] = {
    "/usr/lib/xorg/Xorg", ":0",
    "-config", "/etc/X11/xorg.conf",
    "-modulepath", "/usr/lib/xorg/modules",
    /* No -terminate: the readiness probe below connects and immediately
     * closes, and -terminate would make Xorg exit as soon as its last client
     * disconnects (racy once startup is fast). The launcher stops Xorg itself. */
    "-nolisten", "tcp", "-noreset",
    "-logfile", "/tmp/xorg.log",
    NULL
  };
  printf("XLAUNCH_START\n");
  pid_t xp = run(xorg_argv);
  /* Wait until Xorg reaches its main loop ("Initializing extension DRI2")
   * or exits. Xorg creates /tmp/.X11-unix/X0 at listen() time, before the
   * keyboard/input init completes, so the socket file alone is not enough. */
  int ready = 0, log_seen = 0, sz = 0;
  for (int i = 0; i < 2400; i++) {
    if (access("/tmp/.X11-unix/X0", F_OK) == 0) ready = 1;
    log_seen = log_has("Initializing extension DRI2", &sz);
    if (log_seen) break;
    int st = 0;
    if (waitpid(xp, &st, WNOHANG) == xp) { printf("XLAUNCH_XORG_EXITED st=%d\n", st); break; }
    msleep(100);
  }
  /* DRI2 init happens before input/keyboard init (xkbcomp via posix_spawn).
   * Wait until the server actually accepts a connection on the display
   * socket; that is the definitive "ready" signal. */
  int accepted = 0;
  for (int i = 0; i < 600 && log_seen; i++) {
    int s = socket(AF_UNIX, SOCK_STREAM, 0);
    if (s >= 0) {
      struct sockaddr_un a; memset(&a, 0, sizeof a); a.sun_family = AF_UNIX;
      strcpy(a.sun_path, "/tmp/.X11-unix/X0");
      if (connect(s, (struct sockaddr *)&a, sizeof a) == 0) { accepted = 1; close(s); break; }
      close(s);
    }
    msleep(100);
  }
  printf("XLAUNCH_READY sock=%d log=%d accepted=%d t=%ldms\n", ready, log_seen, accepted, now_ms() - t0);
  if (!ready || !log_seen || !accepted) { dump_log("FAIL"); return 2; }
  /* Optional window manager (X11_WM=/usr/bin/twm): start it before the client
   * so the client's window is managed (reparented) by a real WM. */
  pid_t wmp = -1;
  const char *wm = getenv("X11_WM");
  if (wm && wm[0]) {
    /* X11_WM_ARGS: optional space-separated args for the WM (default twm -f). */
    static char argsbuf[256];
    char *wm_argv[8]; int n = 0;
    wm_argv[n++] = (char *)wm;
    const char *wa = getenv("X11_WM_ARGS");
    if (wa && wa[0]) {
      strncpy(argsbuf, wa, sizeof argsbuf - 1);
      argsbuf[sizeof argsbuf - 1] = 0;
      char *tok = strtok(argsbuf, " ");
      while (tok && n < 7) { wm_argv[n++] = tok; tok = strtok(NULL, " "); }
    } else if (strstr(wm, "twm")) {
      /* twm's default config path (/etc/X11/twm/system.twmrc) is not packaged
       * in the minimal rootfs: point it at our self-contained twmrc. */
      wm_argv[n++] = "-f";
      wm_argv[n++] = "/etc/X11/twmrc";
    }
    wm_argv[n] = NULL;
    wmp = run(wm_argv);
    printf("XLAUNCH_WM_PID=%d\n", (int)wmp);
    msleep(1200);
  }
  char *cli_argv[] = { (char *)client, NULL };
  pid_t cp = run(cli_argv);
  int st = 0;
  waitpid(cp, &st, 0);
  printf("XLAUNCH_CLIENT_STATUS=%d t=%ldms\n", WIFEXITED(st) ? WEXITSTATUS(st) : -1, now_ms() - t0);
  if (wmp > 0) {
    int wst = 0;
    /* WM should still be alive while the client runs; if it exited early say so. */
    int w_alive = waitpid(wmp, &wst, WNOHANG) == 0;
    printf("XLAUNCH_WM_ALIVE=%d\n", w_alive);
    if (w_alive) { kill(wmp, SIGTERM); waitpid(wmp, &wst, 0); }
    printf("XLAUNCH_WM_STATUS=%d\n", WIFEXITED(wst) ? WEXITSTATUS(wst) : -WTERMSIG(wst));
    {
      int wf = open("/tmp/wm.out", O_RDONLY);
      if (wf >= 0) { char b[512]; ssize_t n; int total = 0; printf("XLAUNCH_WMLOG_BEGIN\n"); while ((n = read(wf, b, sizeof b)) > 0) { if (write(1, b, n) < 0) break; total += n; if (total > 4096) break; } close(wf); printf("\nXLAUNCH_WMLOG_END\n"); }
    }
  }
  /* Stop the X server; "-noreset -terminate" does not exit on its own.
   * SIGKILL: a graceful SIGTERM runs Xorg's CloseScreen/fbdev restore, which
   * can clear the zone framebuffer before the launcher verifies its pixels. */
  kill(xp, SIGKILL);
  waitpid(xp, NULL, 0);
  if (!(WIFEXITED(st) && WEXITSTATUS(st) == 0)) dump_log("CLIENTFAIL");
  {
    int df = open("/tmp/demo.out", O_RDONLY);
    if (df >= 0) { char b[512]; ssize_t n; printf("XLAUNCH_DEMOOUT_BEGIN\n"); while ((n = read(df, b, sizeof b)) > 0) { if (write(1, b, n) < 0) break; } close(df); printf("\nXLAUNCH_DEMOOUT_END\n"); }
  }
  printf("XLAUNCH_DONE\n");
  return (WIFEXITED(st) && WEXITSTATUS(st) == 0) ? 0 : 1;
}
