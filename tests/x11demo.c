/* x11demo — X11 client run inside a zone's Linux server.
 *
 * Opens the zone's X display, paints a zone-specific background with a
 * rectangle, injects a key press and a mouse click through XTEST, checks that
 * the events reach the window, and reads the pixels back both via XGetImage
 * and via the guest's /dev/fb0 (the zone's SharedPages framebuffer).
 *
 * ZONE_ID=a (default): green background, red rectangle.
 * ZONE_ID=b:           blue background, white rectangle.
 */
#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <X11/keysym.h>
#include <X11/extensions/XTest.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <stdlib.h>
#include <fcntl.h>

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  const char *zid = getenv("ZONE_ID");
  int zone_b = zid && zid[0] == 'b';
  unsigned long bg = zone_b ? 0x0000ffUL : 0x00ff00UL;
  unsigned long fg = zone_b ? 0xffffffUL : 0xff0000UL;
  printf("ZONE=%s\n", zone_b ? "b" : "a");
  Display *d = NULL;
  for (int i = 0; i < 100 && !d; i++) {
    d = XOpenDisplay(NULL);
    if (!d) usleep(100000);
  }
  if (!d) { printf("XOPEN_FAIL DISPLAY=%s\n", getenv("DISPLAY") ? getenv("DISPLAY") : "(null)"); return 1; }
  int scr = DefaultScreen(d);
  Window root = RootWindow(d, scr);
  int SW = DisplayWidth(d, scr), SH = DisplayHeight(d, scr);
  printf("XOPEN_OK %dx%d\n", SW, SH);
  int wm_mode = getenv("X11_WM_MODE") != NULL;
  int W = SW, H = SH;
  Window w = XCreateSimpleWindow(d, root, 0, 0, W, H, 0, 0, fg);
  XSelectInput(d, w, ExposureMask | KeyPressMask | ButtonPressMask | PointerMotionMask | StructureNotifyMask);
  XMapWindow(d, w);
  XStoreName(d, w, "easyx11");
  XEvent ev;
  int mapped = 0;
  for (int i = 0; i < 100 && !mapped; i++) {
    while (XPending(d)) { XNextEvent(d, &ev); if (ev.type == MapNotify) mapped = 1; }
    if (!mapped) usleep(10000);
  }
  /* In WM mode wait for the window manager to reparent (manage) our window. */
  int wm_managed = 0;
  int ox = 0, oy = 0;
  if (wm_mode) {
    for (int i = 0; i < 200 && !wm_managed; i++) {
      Window rr, par, *kids = NULL; unsigned int nk = 0;
      XQueryTree(d, w, &rr, &par, &kids, &nk);
      if (kids) XFree(kids);
      if (par != root) { wm_managed = 1; break; }
      usleep(20000);
    }
    Window child;
    XTranslateCoordinates(d, w, root, 0, 0, &ox, &oy, &child);
    printf("WM_MANAGED=%d ORIGIN=%d,%d\n", wm_managed, ox, oy);
    if (!wm_managed) { printf("X11_DEMO_FAIL\n"); XCloseDisplay(d); return 1; }
  }
  GC gc = XCreateGC(d, w, 0, NULL);
  XSetForeground(d, gc, bg);
  XFillRectangle(d, w, gc, 0, 0, W, H);
  XSetForeground(d, gc, fg);
  XFillRectangle(d, w, gc, W/4, H/4, W/2, H/2);
  XFlush(d);
  usleep(100000);
  /* Inject key 'a' and mouse click via XTEST. */
  int ev_base, err_base, maj, min;
  int xtest = XTestQueryExtension(d, &ev_base, &err_base, &maj, &min);
  printf("XTEST=%d %d.%d\n", xtest, maj, min);
  KeyCode kc = XKeysymToKeycode(d, XK_a);
  KeyCode expect_kc = XKeysymToKeycode(d, zone_b ? XK_b : XK_a);
  printf("KEYCODE_A=%d EXPECT=%d\n", kc, expect_kc);
  int no_xtest = getenv("X11_NO_XTEST") != NULL;
  if (no_xtest) {
    /* External evdev injector drives /dev/input/event0/1; no synthetic events. */
    printf("XTEST_SKIPPED\n");
  } else {
    XTestFakeKeyEvent(d, kc, True, 0);
    XTestFakeKeyEvent(d, kc, False, 0);
    XTestFakeMotionEvent(d, -1, W/3, H/3, 0);
    XTestFakeButtonEvent(d, 1, True, 0);
    XTestFakeButtonEvent(d, 1, False, 0);
    XFlush(d);
  }
  int got_key = 0, got_btn = 0, got_motion = 0, wrong_key = 0;
  for (int i = 0; i < 1200; i++) {
    while (XPending(d)) {
      XNextEvent(d, &ev);
      if (ev.type == KeyPress) {
        printf("GOT_KEY keycode=%d\n", ev.xkey.keycode);
        if (no_xtest) { if (ev.xkey.keycode == expect_kc) got_key = 1; else wrong_key = 1; }
        else got_key = 1;
      }
      else if (ev.type == ButtonPress) { got_btn = 1; printf("GOT_BTN btn=%u x=%d y=%d\n", ev.xbutton.button, ev.xbutton.x, ev.xbutton.y); }
      else if (ev.type == MotionNotify) { got_motion = 1; }
    }
    if (got_key && got_btn) break;
    usleep(10000);
  }
  printf("EVENTS key=%d btn=%d motion=%d wrong_key=%d\n", got_key, got_btn, got_motion, wrong_key);
  XImage *img = XGetImage(d, w, W/4+2, H/4+2, 1, 1, AllPlanes, ZPixmap);
  unsigned long px = img ? XGetPixel(img, 0, 0) : 0;
  if (img) XDestroyImage(img);
  printf("PIXEL=%06lx\n", px & 0xffffff);
  /* Read the same pixels back through the guest's /dev/fb0 (the zone's
   * SharedPages, mapped zero-copy into the X server). */
  for (int i = 0; i < 10; i++) { XFlush(d); usleep(30000); }
  {
    int fb = open("/dev/fb0", O_RDONLY);
    if (fb >= 0) {
      unsigned int p0 = 0, p1 = 0;
      off_t o0 = (off_t)((oy + 2) * SW + (ox + 2)) * 4;
      off_t o1 = (off_t)((oy + H / 4 + 6) * SW + (ox + W / 4 + 6)) * 4;
      ssize_t r0 = pread(fb, &p0, 4, o0);
      ssize_t r1 = pread(fb, &p1, 4, o1);
      printf("FB0_PIXELS r0=%zd p0=%06x r1=%zd p1=%06x\n", r0, p0 & 0xffffff, r1, p1 & 0xffffff);
      close(fb);
      if ((p0 & 0xffffff) != (bg & 0xffffff) || (p1 & 0xffffff) != (fg & 0xffffff)) { printf("FB0_PIXELS_FAIL\n"); }
      else printf("FB0_PIXELS_OK\n");
    } else {
      printf("FB0_OPEN_FAIL\n");
    }
  }
  for (int i=0;i<20;i++){ XFlush(d); usleep(50000); }
  int ok = 0;
  if (got_key && got_btn && (px & 0xffffff) == (fg & 0xffffff)) {
    printf("X11_DEMO_OK\n");
    ok = 1;
  } else {
    printf("X11_DEMO_FAIL\n");
  }
  XCloseDisplay(d);
  return ok ? 0 : 1;
}
