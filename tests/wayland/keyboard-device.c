// Virtual keyboard for isolated GUI tests. Reads commands from stdin and
// answers "ok" after the compositor has processed each one:
//   key ctrl-shift-j      (modifiers ctrl, shift, alt; keys tab, enter,
//                          escape, backspace, space or one ASCII character)
//   type /some/ascii/text
// Every symbol gets its own keycode in a one-level keymap, so typing never
// depends on the host keyboard layout.
#define _GNU_SOURCE
#include <wayland-client.h>
#include <linux/input-event-codes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include "virtual-keyboard.h"

enum { FIRST_ASCII = 0x20, LAST_ASCII = 0x7e };
// Keysyms after the printable ASCII range, in keycode order.
static const uint32_t specials[] = {0xff09, 0xff0d, 0xff1b, 0xff08, 0xffe1, 0xffe3, 0xffe9};
enum { TAB, RETURN, ESCAPE, BACKSPACE, SHIFT, CONTROL, ALT };
enum { MOD_SHIFT = 1 << 0, MOD_CONTROL = 1 << 2, MOD_ALT = 1 << 3 };
#define ASCII_COUNT (LAST_ASCII - FIRST_ASCII + 1)
#define SPECIAL_COUNT (sizeof specials / sizeof *specials)

static struct wl_seat *seat;
static struct zwp_virtual_keyboard_manager_v1 *manager;
static struct wl_display *display;
static struct zwp_virtual_keyboard_v1 *keyboard;

static void global(void *data, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    if (!strcmp(interface, "wl_seat") && !seat)
        seat = wl_registry_bind(registry, name, &wl_seat_interface, 1);
    else if (!strcmp(interface, "zwp_virtual_keyboard_manager_v1"))
        manager = wl_registry_bind(registry, name, &zwp_virtual_keyboard_manager_v1_interface, 1);
}
static void removed(void *data, struct wl_registry *registry, uint32_t name) {}

static uint32_t timestamp(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

// Evdev code of the n-th symbol; XKB keycodes are evdev codes plus 8.
static uint32_t code(int index) { return index + 1; }
static int ascii_index(char c) { return c - FIRST_ASCII; }
static int special_index(int special) { return ASCII_COUNT + special; }

// Returns the keymap text, or NULL. `--keymap` prints it for inspection.
static char *keymap(size_t *length) {
    size_t capacity = 64 * 1024, used = 0;
    char *text = malloc(capacity);
    if (!text) return NULL;
#define EMIT(...) used += snprintf(text + used, capacity - used, __VA_ARGS__)
    int total = ASCII_COUNT + SPECIAL_COUNT;
    EMIT("xkb_keymap {\nxkb_keycodes \"wpe\" {\nminimum = 8;\nmaximum = %d;\n", code(total) + 8);
    for (int i = 0; i < total; ++i) EMIT("<K%d> = %u;\n", i, code(i) + 8);
    EMIT("};\nxkb_types \"wpe\" { include \"complete\" };\n");
    EMIT("xkb_compatibility \"wpe\" { include \"complete\" };\nxkb_symbols \"wpe\" {\n");
    for (int i = 0; i < ASCII_COUNT; ++i) EMIT("key <K%d> { [ 0x%x ] };\n", i, FIRST_ASCII + i);
    for (size_t i = 0; i < SPECIAL_COUNT; ++i)
        EMIT("key <K%d> { [ 0x%x ] };\n", special_index(i), specials[i]);
    EMIT("modifier_map Shift { <K%d> };\n", special_index(SHIFT));
    EMIT("modifier_map Control { <K%d> };\n", special_index(CONTROL));
    EMIT("modifier_map Mod1 { <K%d> };\n};\n};\n", special_index(ALT));
#undef EMIT
    if (used >= capacity) {
        free(text);
        return NULL;
    }
    *length = used;
    return text;
}

static int upload_keymap(void) {
    size_t used;
    char *text = keymap(&used);
    if (!text) return -1;
    int fd = memfd_create("wpe-test-keymap", MFD_CLOEXEC);
    if (fd < 0 || write(fd, text, used + 1) != (ssize_t)(used + 1)) return -1;
    zwp_virtual_keyboard_v1_keymap(keyboard, WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1, fd, used + 1);
    wl_display_roundtrip(display);
    close(fd);
    free(text);
    return 0;
}

static void press(int index, int down) {
    zwp_virtual_keyboard_v1_key(keyboard, timestamp(), code(index),
                                down ? WL_KEYBOARD_KEY_STATE_PRESSED : WL_KEYBOARD_KEY_STATE_RELEASED);
    wl_display_roundtrip(display);
    usleep(12000);
}

static void modifiers(uint32_t mask) {
    zwp_virtual_keyboard_v1_modifiers(keyboard, mask, 0, 0, 0);
    wl_display_roundtrip(display);
}

static int key_index(const char *name) {
    if (!strcmp(name, "tab")) return special_index(TAB);
    if (!strcmp(name, "enter")) return special_index(RETURN);
    if (!strcmp(name, "escape")) return special_index(ESCAPE);
    if (!strcmp(name, "backspace")) return special_index(BACKSPACE);
    if (!strcmp(name, "space")) return ascii_index(' ');
    if (strlen(name) == 1 && name[0] >= FIRST_ASCII && name[0] <= LAST_ASCII) return ascii_index(name[0]);
    return -1;
}

// "ctrl-shift-j": hold the modifiers, tap the key, release in reverse.
static int combo(char *spec) {
    int held[3], count = 0;
    uint32_t mask = 0;
    char *part = spec, *dash;
    while ((dash = strchr(part, '-')) && dash[1]) {
        *dash = 0;
        if (!strcmp(part, "ctrl")) held[count++] = CONTROL, mask |= MOD_CONTROL;
        else if (!strcmp(part, "shift")) held[count++] = SHIFT, mask |= MOD_SHIFT;
        else if (!strcmp(part, "alt")) held[count++] = ALT, mask |= MOD_ALT;
        else return -1;
        if (count == 3 && strchr(dash + 1, '-')) return -1;
        part = dash + 1;
    }
    int index = key_index(part);
    if (index < 0) return -1;
    for (int i = 0; i < count; ++i) press(special_index(held[i]), 1);
    if (mask) modifiers(mask);
    press(index, 1);
    press(index, 0);
    for (int i = count - 1; i >= 0; --i) press(special_index(held[i]), 0);
    if (mask) modifiers(0);
    return 0;
}

static int type(const char *text) {
    for (const char *c = text; *c; ++c)
        if (*c < FIRST_ASCII || *c > LAST_ASCII) return -1;
    for (const char *c = text; *c; ++c) {
        press(ascii_index(*c), 1);
        press(ascii_index(*c), 0);
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "--keymap")) {
        size_t length;
        char *text = keymap(&length);
        if (!text) return 3;
        fputs(text, stdout);
        free(text);
        return 0;
    }
    display = wl_display_connect(NULL);
    if (!display) return 1;
    struct wl_registry *registry = wl_display_get_registry(display);
    static const struct wl_registry_listener listener = {global, removed};
    wl_registry_add_listener(registry, &listener, NULL);
    wl_display_roundtrip(display);
    if (!seat || !manager) return 2;
    keyboard = zwp_virtual_keyboard_manager_v1_create_virtual_keyboard(manager, seat);
    if (upload_keymap()) return 3;
    puts("ready");
    fflush(stdout);
    char line[4096];
    while (fgets(line, sizeof line, stdin)) {
        line[strcspn(line, "\n")] = 0;
        int result = -1;
        if (!strncmp(line, "key ", 4)) result = combo(line + 4);
        else if (!strncmp(line, "type ", 5)) result = type(line + 5);
        puts(result ? "error" : "ok");
        fflush(stdout);
    }
    zwp_virtual_keyboard_v1_destroy(keyboard);
    wl_display_disconnect(display);
    return 0;
}
