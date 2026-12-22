/* xfce_launch — starts a real Xfce desktop stack inside a zone:
 *   dbus-daemon (session bus) -> xfconfd -> xfwm4
 *   -> xfce4-panel -> xfdesktop -> Thunar -> xfce4-terminal
 *
 * The guest rootfs has no shell utilities, so this helper sets up the
 * directories, starts the session bus + xfconfd, then launches xfwm4 and the
 * Xfce desktop components. Every child shares one process group so the zone
 * launcher can freeze/kill the whole stack with kill(-pgid, sig). */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <fcntl.h>
#include <signal.h>
#include <time.h>

static void msleep(int ms) { struct timespec ts = { ms / 1000, (long)(ms % 1000) * 1000000L }; nanosleep(&ts, NULL); }

static pid_t spawn(const char *path, char *const argv[], const char *log) {
  pid_t p = fork();
  if (p == 0) {
    int f = open(log, O_WRONLY | O_CREAT | O_TRUNC, 0666);
    if (f >= 0) { dup2(f, 1); dup2(f, 2); close(f); }
    execv(path, argv);
    _exit(127);
  }
  return p;
}

static pid_t g_pids[16];
static int g_npids = 0;
static void add_pid(pid_t p) { if (p > 0 && g_npids < 16) g_pids[g_npids++] = p; }
static void cleanup_children(void) {
  for (int i = 0; i < g_npids; i++) if (g_pids[i] > 0) kill(g_pids[i], SIGKILL);
}
static void on_term(int sig) { (void)sig; cleanup_children(); _exit(0); }

int main(void) {
  setpgid(0, 0);
  signal(SIGTERM, on_term);
  signal(SIGINT, on_term);
  mkdir("/tmp/xfcfg", 0700);
  mkdir("/tmp/xfcfg/xfce4", 0700);
  mkdir("/tmp/xfcfg/xfce4/xfconf", 0700);
  mkdir("/tmp/xfcfg/xfce4/xfconf/xfce-perchannel-xml", 0700);
  mkdir("/tmp/xfrun", 0700);
  chmod("/tmp/xfrun", 0700);
  mkdir("/root", 0700);
  setenv("XDG_RUNTIME_DIR", "/tmp/xfrun", 1);
  setenv("XDG_CONFIG_HOME", "/tmp/xfcfg", 1);
  setenv("XDG_CONFIG_DIRS", "/etc/xdg", 1);
  setenv("XDG_DATA_DIRS", "/usr/share", 1);
  setenv("XDG_CACHE_HOME", "/tmp/xfcache", 1);
  setenv("HOME", "/root", 1);
  setenv("DBUS_SESSION_BUS_ADDRESS", "unix:path=/tmp/xf-bus", 1);
  setenv("DISPLAY", ":0", 1);
  /* The Ubuntu gdk-pixbuf in this image routes PNG/SVG decoding through glycin,
   * whose sandboxed loader calls bwrap (unavailable in the zone); SNAP=1 makes
   * glycin run its loader unsandboxed in-process. */
  setenv("SNAP", "1", 1);
  setenv("GTK_THEME", "Adwaita", 1);

  char *dbus_argv[] = { "/usr/bin/dbus-daemon", "--session", "--address=unix:path=/tmp/xf-bus", "--nofork", NULL };
  pid_t sp; sp = spawn("/usr/bin/dbus-daemon", dbus_argv, "/tmp/dbus.log"); add_pid(sp); printf("SPAWN dbus=%d\n", (int)sp);
  msleep(500);
  char *xfconf_argv[] = { "/usr/lib/x86_64-linux-gnu/xfce4/xfconf/xfconfd", NULL };
  sp = spawn("/usr/lib/x86_64-linux-gnu/xfce4/xfconf/xfconfd", xfconf_argv, "/tmp/xfconfd.log"); add_pid(sp); printf("SPAWN xfconfd=%d\n", (int)sp);
  msleep(700);
  char *wm_argv[] = { "/usr/bin/xfwm4", "--replace", "--compositor=off", NULL };
  sp = spawn("/usr/bin/xfwm4", wm_argv, "/tmp/wm.out"); add_pid(sp); printf("SPAWN xfwm4=%d\n", (int)sp);
  msleep(900);
  char *panel_argv[] = { "/usr/bin/xfce4-panel", NULL };
  sp = spawn("/usr/bin/xfce4-panel", panel_argv, "/tmp/panel.out"); add_pid(sp); printf("SPAWN panel=%d\n", (int)sp);
  char *desk_argv[] = { "/usr/bin/xfdesktop", NULL };
  sp = spawn("/usr/bin/xfdesktop", desk_argv, "/tmp/desktop.out"); add_pid(sp); printf("SPAWN xfdesktop=%d\n", (int)sp);
  msleep(1200);
  char *thunar_argv[] = { "/usr/bin/thunar", "/", NULL };
  sp = spawn("/usr/bin/thunar", thunar_argv, "/tmp/thunar.out"); add_pid(sp); printf("SPAWN thunar=%d\n", (int)sp);
  char *term_argv[] = { "/usr/bin/xfce4-terminal", "--title=Xfce Terminal", NULL };
  sp = spawn("/usr/bin/xfce4-terminal", term_argv, "/tmp/terminal.out"); add_pid(sp); printf("SPAWN terminal=%d\n", (int)sp);
  fflush(stdout);
  printf("XFCE_LAUNCH_STARTED n=%d\n", g_npids);
  fflush(stdout);
  /* Stay alive supervising the stack until killed (the zone launcher freezes
   * / terminates the whole process group). */
  for (;;) msleep(500);
}
