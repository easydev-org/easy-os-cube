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
  Display *d = NULL;
  for (int i = 0; i < 100 && !d; i++) {
    d = XOpenDisplay(NULL);
    if (!d) usleep(100000);
  }
  if (!d) { printf("XOPEN_FAIL DISPLAY=%s\n", getenv("DISPLAY") ? getenv("DISPLAY") : "(null)"); return 1; }
  int scr = DefaultScreen(d);
  Window root = RootWindow(d, scr);
  int W = DisplayWidth(d, scr), H = DisplayHeight(d, scr);
  printf("XOPEN_OK %dx%d\n", W, H);
  Window w = XCreateSimpleWindow(d, root, 0, 0, W, H, 0, 0, 0xff0000);
  XSelectInput(d, w, ExposureMask | KeyPressMask | ButtonPressMask | PointerMotionMask | StructureNotifyMask);
  XMapWindow(d, w);
  XStoreName(d, w, "easyx11");
  // wait MapNotify
  XEvent ev;
  int mapped = 0;
  for (int i = 0; i < 100 && !mapped; i++) {
    while (XPending(d)) { XNextEvent(d, &ev); if (ev.type == MapNotify) mapped = 1; }
    if (!mapped) usleep(10000);
  }
  // Paint green background with an XPutImage of a generated pattern? Use XFillRectangle blue and red cross.
  GC gc = XCreateGC(d, w, 0, NULL);
  XSetForeground(d, gc, 0x00ff00);
  XFillRectangle(d, w, gc, 0, 0, W, H);
  XSetForeground(d, gc, 0xff0000);
  XFillRectangle(d, w, gc, W/4, H/4, W/2, H/2);
  XFlush(d);
  usleep(100000);
  // inject key 'a' and mouse click via XTEST
  int ev_base, err_base, maj, min;
  int xtest = XTestQueryExtension(d, &ev_base, &err_base, &maj, &min);
  printf("XTEST=%d %d.%d\n", xtest, maj, min);
  KeyCode kc = XKeysymToKeycode(d, XK_a);
  printf("KEYCODE_A=%d\n", kc);
  XTestFakeKeyEvent(d, kc, True, 0);
  XTestFakeKeyEvent(d, kc, False, 0);
  XTestFakeMotionEvent(d, -1, W/3, H/3, 0);
  XTestFakeButtonEvent(d, 1, True, 0);
  XTestFakeButtonEvent(d, 1, False, 0);
  XFlush(d);
  int got_key = 0, got_btn = 0, got_motion = 0;
  for (int i = 0; i < 200; i++) {
    while (XPending(d)) {
      XNextEvent(d, &ev);
      if (ev.type == KeyPress) { got_key = 1; printf("GOT_KEY keycode=%d\n", ev.xkey.keycode); }
      else if (ev.type == ButtonPress) { got_btn = 1; printf("GOT_BTN btn=%u x=%d y=%d\n", ev.xbutton.button, ev.xbutton.x, ev.xbutton.y); }
      else if (ev.type == MotionNotify) { got_motion = 1; }
    }
    if (got_key && got_btn) break;
    usleep(10000);
  }
  printf("EVENTS key=%d btn=%d motion=%d\n", got_key, got_btn, got_motion);
  // read pixel back via XGetImage to prove drawing
  XImage *img = XGetImage(d, w, W/4+2, H/4+2, 1, 1, AllPlanes, ZPixmap);
  unsigned long px = img ? XGetPixel(img, 0, 0) : 0;
  if (img) XDestroyImage(img);
  printf("PIXEL=%06lx\n", px & 0xffffff);
  /* read the same pixels back through the guest's /dev/fb0 (the zone's
   * SharedPages, mapped zero-copy into the X server): proves Xorg draws
   * directly into the zone framebuffer. */
  for (int i = 0; i < 10; i++) { XFlush(d); usleep(30000); }
  {
    int fb = open("/dev/fb0", O_RDONLY);
    if (fb >= 0) {
      unsigned int p0 = 0, p1 = 0;
      off_t o0 = (off_t)(2 * W + 2) * 4;
      off_t o1 = (off_t)((H / 4 + 6) * W + (W / 4 + 6)) * 4;
      ssize_t r0 = pread(fb, &p0, 4, o0);
      ssize_t r1 = pread(fb, &p1, 4, o1);
      printf("FB0_PIXELS r0=%zd p0=%06x r1=%zd p1=%06x\n", r0, p0 & 0xffffff, r1, p1 & 0xffffff);
      close(fb);
      if ((p0 & 0xffffff) != 0x00ff00 || (p1 & 0xffffff) != 0xff0000) { printf("FB0_PIXELS_FAIL\n"); }
      else printf("FB0_PIXELS_OK\n");
    } else {
      printf("FB0_OPEN_FAIL\n");
    }
  }
  // leave window painted; keep it alive briefly so the server flushes to fb
  for (int i=0;i<20;i++){ XFlush(d); usleep(50000); }
  if (got_key && got_btn && (px & 0xffffff) == 0xff0000) {
    printf("X11_DEMO_OK\n");
  } else {
    printf("X11_DEMO_FAIL\n");
  }
  XCloseDisplay(d);
  return 0;
}
