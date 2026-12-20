/* Lumen app SDK: the C ABI (D49 (4)). Implemented by crates/lumenc (liblumenc.a). Every SDK is built on this.
 * Rules: pass the lumen_app from lumen_connect (NULL is refused); 0 / a node id on success, -1 / 0 on failure;
 * strings are pointer + length, UTF-8, no NUL needed; only the app itself is freed (lumen_free).
 * Units are 1/160 inch. Colours are 0xRRGGBBAA. The system lays out, animates and hit-tests: the app sends only
 * what changed and commits. */
#ifndef LUMEN_LUMEN_H
#define LUMEN_LUMEN_H

#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct lumen_app lumen_app;

/* Axis, cross, main and size kinds: the codes of schema/app.schema. */
enum { LUMEN_COLUMN = 0, LUMEN_ROW = 1, LUMEN_STACK = 2 };
enum { LUMEN_START = 0, LUMEN_CENTER = 1, LUMEN_END = 2, LUMEN_STRETCH = 3, LUMEN_BETWEEN = 3 };
enum { LUMEN_AUTO = 0, LUMEN_FIXED = 1, LUMEN_GROW = 2 };

typedef struct lumen_layout {
    uint8_t axis, cross, main, width_kind, height_kind, scroll;
    float width, height;
    float padding[4]; /* left, top, right, bottom */
    float spacing;
} lumen_layout;

enum {
    LUMEN_EVENT_TAPPED = 1,
    LUMEN_EVENT_CLOSE = 2,
    LUMEN_EVENT_GRANTED = 3,
    LUMEN_EVENT_DENIED = 4,
    LUMEN_EVENT_SURFACE = 5, /* tag: the node whose surface buffers arrived */
    LUMEN_EVENT_FRAME = 6    /* tag: the node whose last frame is on screen: draw the next */
};
typedef struct lumen_event {
    uint32_t kind;
    uint32_t tag; /* the tap's tag; Granted/Denied: the ask's number; Surface/Frame: the node */
    int32_t fd;   /* Granted: the file, open for reading, now the app's to close; else -1 */
} lumen_event;

enum { LUMEN_ASK_FILE = 1 };

lumen_app *lumen_connect(const char *name, size_t len);
void lumen_free(lumen_app *a);
float lumen_width(lumen_app *a);
float lumen_height(lumen_app *a);
uint32_t lumen_node(lumen_app *a, uint32_t parent);
int lumen_remove(lumen_app *a, uint32_t id);
int lumen_set_layout(lumen_app *a, uint32_t id, const lumen_layout *l);
int lumen_set_fill(lumen_app *a, uint32_t id, uint32_t color, float radius, float elevation);
int lumen_set_label(lumen_app *a, uint32_t id, const char *text, size_t len, float size, uint32_t color,
                    uint8_t align, uint8_t weight);
int lumen_set_tap(lumen_app *a, uint32_t id, uint32_t tag);
int lumen_set_look(lumen_app *a, uint32_t id, float opacity, float scale);
int lumen_commit(lumen_app *a);

/* The system style (D110). An app names a token; the system gives the value of the user's style and restyles
 * the node when the user changes it. The numbers are the tokens' places in crates/style (a test holds them). */
/* Colour roles. */
#define LUMEN_ROLE_BACKGROUND 0
#define LUMEN_ROLE_SURFACE 1
#define LUMEN_ROLE_SURFACE_RAISED 2
#define LUMEN_ROLE_SURFACE_SUNKEN 3
#define LUMEN_ROLE_ON_SURFACE 4
#define LUMEN_ROLE_ON_SURFACE_DIM 5
#define LUMEN_ROLE_ON_SURFACE_FAINT 6
#define LUMEN_ROLE_OUTLINE 7
#define LUMEN_ROLE_ACCENT 8
#define LUMEN_ROLE_ON_ACCENT 9
#define LUMEN_ROLE_ACCENT_SOFT 10
#define LUMEN_ROLE_ON_ACCENT_SOFT 11
#define LUMEN_ROLE_POSITIVE 12
#define LUMEN_ROLE_ON_POSITIVE 13
#define LUMEN_ROLE_WARNING 14
#define LUMEN_ROLE_ON_WARNING 15
#define LUMEN_ROLE_DANGER 16
#define LUMEN_ROLE_ON_DANGER 17
#define LUMEN_ROLE_SCRIM 18
#define LUMEN_ROLE_GLASS 19
#define LUMEN_ROLE_GLASS_STRONG 20
#define LUMEN_ROLE_ON_GLASS 21
#define LUMEN_ROLE_ON_GLASS_DIM 22
#define LUMEN_ROLE_PRESS 23
#define LUMEN_ROLE_VEIL 24
/* Text styles. */
#define LUMEN_TEXT_DISPLAY 0
#define LUMEN_TEXT_TITLE 1
#define LUMEN_TEXT_HEADING 2
#define LUMEN_TEXT_SUBHEADING 3
#define LUMEN_TEXT_BODY_LARGE 4
#define LUMEN_TEXT_BODY 5
#define LUMEN_TEXT_LABEL 6
#define LUMEN_TEXT_CAPTION 7
#define LUMEN_TEXT_SMALL 8
/* Radius tokens. */
#define LUMEN_RADIUS_XS 0
#define LUMEN_RADIUS_S 1
#define LUMEN_RADIUS_M 2
#define LUMEN_RADIUS_L 3
#define LUMEN_RADIUS_XL 4
#define LUMEN_RADIUS_FULL 5
/* Elevation tokens. */
#define LUMEN_ELEVATION_NONE 0
#define LUMEN_ELEVATION_LOW 1
#define LUMEN_ELEVATION_MID 2
#define LUMEN_ELEVATION_HIGH 3
/* Spring tokens. */
#define LUMEN_SPRING_SPATIAL_FAST 0
#define LUMEN_SPRING_SPATIAL 1
#define LUMEN_SPRING_SPATIAL_SLOW 2
#define LUMEN_SPRING_EFFECTS_FAST 3
#define LUMEN_SPRING_EFFECTS 4
#define LUMEN_SPRING_EFFECTS_SLOW 5
/* In place of a token: the raw value beside it is drawn. */
#define LUMEN_RAW 255
/* Raw values and tokens mixed, per value: where a token is given, the raw value beside it is only what a system
 * that does not know the token draws. */
int lumen_set_fill_mixed(lumen_app *a, uint32_t id, uint32_t color, float radius, float elevation, uint8_t role,
                         uint8_t radius_role, uint8_t elevation_role);
int lumen_set_label_mixed(lumen_app *a, uint32_t id, const char *text, size_t len, float size, uint32_t color,
                          uint8_t align, uint8_t weight, uint8_t text_style, uint8_t role);
int lumen_set_fill_style(lumen_app *a, uint32_t id, uint8_t role, uint8_t radius, uint8_t elevation);
int lumen_set_label_style(lumen_app *a, uint32_t id, const char *text, size_t len, uint8_t text_style, uint8_t role,
                          uint8_t align);
int lumen_set_look_spring(lumen_app *a, uint32_t id, float opacity, float scale, uint8_t spring);
/* The node's state, drawn by the system the same in every app: disabled (dimmed, no taps reach it or what is under
 * it) and selected (the accent's soft card, its text in the matching ink). */
int lumen_set_state(lumen_app *a, uint32_t id, bool disabled, bool selected);
int lumen_wait(lumen_app *a, lumen_event *e);
/* Asks for something outside the app (D64): LUMEN_ASK_FILE = a file the user picks (the pick is the grant). The
 * answer comes through lumen_wait as GRANTED or DENIED with tag == ask. */
int lumen_ask(lumen_app *a, uint32_t ask, uint8_t kind, const char *why, size_t len);
int64_t lumen_granted_name(lumen_app *a, char *buf, size_t cap); /* the last granted file's name: length */

/* The app's own pixels (D65): node `id` shows what the app draws with the CPU, width x height pixels (its box
 * becomes that size; 0 x 0 stops it). After LUMEN_EVENT_SURFACE, lumen_frame gives a buffer (RGBA8 premultiplied,
 * rows top first, *stride bytes from one row to the next, the first width * 4 of them shown) or NULL when the system
 * holds both; lumen_present shows it from the next screen frame. LUMEN_EVENT_FRAME (once per screen frame) is the
 * cue to draw the next. The system's GPU reads the buffers as they are where it can (D66): lumen_frame may wait
 * until it has finished with the one it hands out. */
float lumen_unit(lumen_app *a); /* pixels per unit */
int lumen_surface(lumen_app *a, uint32_t id, uint32_t width, uint32_t height);
uint8_t *lumen_frame(lumen_app *a, uint32_t id, uint32_t *width, uint32_t *height, uint32_t *stride);
int lumen_present(lumen_app *a, uint32_t id);

/* The app's own data folder (D64; installed apps only): kept across restarts and reboots, removed at uninstall.
 * Files have plain names (no '/'), are read whole and written whole (after a crash: the old file or the new). */
int lumen_data_dir(void);                     /* its descriptor, or -1 when there is none */
int64_t lumen_data_read(const char *name, size_t name_len, void *buf, size_t cap); /* length, -1 none, -2 error */
int lumen_data_write(const char *name, size_t name_len, const void *data, size_t len); /* 0, or -1 */

#ifdef __cplusplus
}
#endif
#endif
