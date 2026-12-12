// vp-inject.c — virtual-pointer injection client for headless-shot.sh.
// Speaks zwlr_virtual_pointer_manager_v1 (wlroots/sway advertise v2; we
// bind v2 because the v1 opcode table's destroy slot collides with the
// server's axis_source and the compositor drops the connection).
// Reads commands (one per line) from a file:
//   move X Y | click X Y | down | up | sleep MS
//   wheelup N | wheeldown N                 (plain axis; GPUI ignores)
//   wheelupdiscrete N | wheeldowndiscrete N (axis_discrete; GPUI scrolls)
// Coordinates are absolute output pixels; WIDTH/HEIGHT give the
// motion_absolute extent (the --out-res size), default 1600x1000.
// Usage: vp-inject <cmdfile> [WIDTH HEIGHT]
#define _POSIX_C_SOURCE 200809L
#define _DEFAULT_SOURCE 1
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>
#include "wlr-virtual-pointer-unstable-v1-client-protocol.h"

static struct zwlr_virtual_pointer_manager_v1 *mgr;
static struct wl_seat *seat;
static struct zwlr_virtual_pointer_v1 *vp;
static uint32_t out_w = 1600, out_h = 1000;

static uint32_t now_ms(void) {
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint32_t)(ts.tv_sec * 1000 + ts.tv_nsec / 1000000);
}
static void flush_frame(struct wl_display *d) {
	zwlr_virtual_pointer_v1_frame(vp);
	if (wl_display_roundtrip(d) < 0) { fprintf(stderr, "roundtrip failed\n"); }
}
static void do_move(struct wl_display *d, int x, int y) {
	zwlr_virtual_pointer_v1_motion_absolute(vp, now_ms(), (uint32_t)x, (uint32_t)y, out_w, out_h);
	flush_frame(d);
	printf("vp: move %d %d\n", x, y); fflush(stdout);
}
static void do_button(struct wl_display *d, int pressed) {
	zwlr_virtual_pointer_v1_button(vp, now_ms(), 272 /*BTN_LEFT*/,
		pressed ? WL_POINTER_BUTTON_STATE_PRESSED : WL_POINTER_BUTTON_STATE_RELEASED);
	flush_frame(d);
	printf("vp: button %s\n", pressed ? "down" : "up"); fflush(stdout);
}
static void do_wheel(struct wl_display *d, int n, int up) {
	for (int i = 0; i < n; i++) {
		double v = up ? -120.0 : 120.0;
		zwlr_virtual_pointer_v1_axis(vp, now_ms(), WL_POINTER_AXIS_VERTICAL_SCROLL,
			wl_fixed_from_double(v));
		flush_frame(d);
		usleep(80000);
	}
	printf("vp: wheel%s x%d\n", up ? "up" : "down", n); fflush(stdout);
}
static void do_wheel_discrete(struct wl_display *d, int n, int up) {
	zwlr_virtual_pointer_v1_axis_source(vp, WL_POINTER_AXIS_SOURCE_WHEEL);
	flush_frame(d);
	for (int i = 0; i < n; i++) {
		double v = up ? -120.0 : 120.0;
		int32_t disc = up ? -1 : 1;
		zwlr_virtual_pointer_v1_axis_discrete(vp, now_ms(),
			WL_POINTER_AXIS_VERTICAL_SCROLL, wl_fixed_from_double(v), disc);
		flush_frame(d);
		usleep(80000);
	}
	printf("vp: wheelDiscrete%s x%d\n", up ? "up" : "down", n); fflush(stdout);
}

static void reg_global(void *data, struct wl_registry *reg, uint32_t name,
		       const char *iface, uint32_t ver) {
	(void)data;
	if (strcmp(iface, "zwlr_virtual_pointer_manager_v1") == 0) {
		uint32_t v = ver < 2 ? ver : 2;
		mgr = wl_registry_bind(reg, name, &zwlr_virtual_pointer_manager_v1_interface, v);
		printf("bound manager v%u (advertised v%u)\n", v, ver);
	} else if (strcmp(iface, "wl_seat") == 0) {
		seat = wl_registry_bind(reg, name, &wl_seat_interface, ver < 5 ? ver : 5);
		printf("bound seat v%u\n", seat ? (ver < 5 ? ver : 5) : 0);
	}
	fflush(stdout);
}
static void reg_remove(void *d, struct wl_registry *r, uint32_t n) { (void)d; (void)r; (void)n; }
static const struct wl_registry_listener reg_listener = {reg_global, reg_remove};

int main(int argc, char **argv) {
	if (argc < 2) { fprintf(stderr, "usage: vp-inject <cmdfile> [W H]\n"); return 2; }
	if (argc > 3) { out_w = atoi(argv[2]); out_h = atoi(argv[3]); }
	FILE *f = fopen(argv[1], "r");
	if (!f) { perror("cmdfile"); return 2; }

	struct wl_display *dpy = wl_display_connect(NULL);
	if (!dpy) { fprintf(stderr, "connect failed\n"); return 1; }
	struct wl_registry *reg = wl_display_get_registry(dpy);
	wl_registry_add_listener(reg, &reg_listener, NULL);
	wl_display_roundtrip(dpy);
	if (!mgr) { fprintf(stderr, "FAIL: no zwlr_virtual_pointer_manager_v1\n"); return 3; }
	vp = zwlr_virtual_pointer_manager_v1_create_virtual_pointer(mgr, seat);
	if (wl_display_roundtrip(dpy) < 0) { fprintf(stderr, "create failed\n"); return 4; }
	printf("vp: created (seat=%p)\n", (void *)seat); fflush(stdout);

	char line[256];
	while (fgets(line, sizeof line, f)) {
		char cmd[64], a1[64] = "", a2[64] = "";
		int n = sscanf(line, "%63s %63s %63s", cmd, a1, a2);
		if (n < 1 || cmd[0] == '#') continue;
		if (!strcmp(cmd, "move") && n >= 3) do_move(dpy, atoi(a1), atoi(a2));
		else if (!strcmp(cmd, "click") && n >= 3) {
			do_move(dpy, atoi(a1), atoi(a2)); usleep(250000);
			do_button(dpy, 1); usleep(150000); do_button(dpy, 0); usleep(200000);
		}
		else if (!strcmp(cmd, "down")) do_button(dpy, 1);
		else if (!strcmp(cmd, "up")) do_button(dpy, 0);
		else if (!strcmp(cmd, "wheelup")) do_wheel(dpy, n >= 2 ? atoi(a1) : 1, 1);
		else if (!strcmp(cmd, "wheeldown")) do_wheel(dpy, n >= 2 ? atoi(a1) : 1, 0);
		else if (!strcmp(cmd, "wheelupdiscrete")) do_wheel_discrete(dpy, n >= 2 ? atoi(a1) : 1, 1);
		else if (!strcmp(cmd, "wheeldowndiscrete")) do_wheel_discrete(dpy, n >= 2 ? atoi(a1) : 1, 0);
		else if (!strcmp(cmd, "sleep")) usleep((useconds_t)atoi(a1) * 1000);
		else fprintf(stderr, "vp: unknown cmd '%s'\n", cmd);
	}
	zwlr_virtual_pointer_v1_destroy(vp);
	wl_display_roundtrip(dpy);
	wl_display_disconnect(dpy);
	fclose(f);
	printf("vp: done\n");
	return 0;
}
