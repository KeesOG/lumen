/* A Lumen app in C (D49 (4)): the counter, through the C ABI only (lumen.h). Freestanding: no libc headers.
 * Installed, it keeps its count in its own data folder (D64), so it starts where it was left. */
#include <lumen/lumen.h>

static size_t len(const char *s) {
    size_t n = 0;
    while (s[n]) n++;
    return n;
}

static void label(lumen_app *a, uint32_t id, const char *s, float size, uint8_t weight) {
    lumen_set_label(a, id, s, len(s), size, 0xffffffffu, 0, weight);
}

/* "Tapped N times" into buf (N < 10^9). */
static const char *count_text(char *buf, unsigned n) {
    char digits[10];
    int k = 0;
    do { digits[k++] = (char)('0' + n % 10); n /= 10; } while (n && k < 10);
    char *p = buf;
    for (const char *s = "Tapped "; *s; s++) *p++ = *s;
    while (k) *p++ = digits[--k];
    for (const char *s = " times"; *s; s++) *p++ = *s;
    *p = 0;
    return buf;
}

static uint32_t button(lumen_app *a, uint32_t parent, const char *text, uint32_t tag) {
    uint32_t b = lumen_node(a, parent);
    lumen_layout l = {0};
    l.cross = LUMEN_CENTER;
    l.main = LUMEN_CENTER;
    l.height_kind = LUMEN_FIXED;
    l.height = 56;
    lumen_set_layout(a, b, &l);
    lumen_set_fill(a, b, 0xffffff2eu, 18, 4);
    lumen_set_tap(a, b, tag);
    label(a, lumen_node(a, b), text, 17, 1);
    return b;
}

int main(void) {
    lumen_app *a = lumen_connect("counter.c", 9);
    if (!a) return 1;
    uint32_t col = lumen_node(a, 0);
    lumen_layout l = {0};
    l.cross = LUMEN_STRETCH;
    l.height_kind = LUMEN_GROW;
    l.height = 1;
    l.padding[0] = 24; l.padding[1] = 28; l.padding[2] = 24; l.padding[3] = 24;
    l.spacing = 14;
    lumen_set_layout(a, col, &l);
    label(a, lumen_node(a, col), "Hello from C", 30, 1);
    uint32_t count = lumen_node(a, col);
    char buf[64];
    unsigned n = 0;
    unsigned char saved[4];
    if (lumen_data_read("count", 5, saved, sizeof saved) == 4)
        n = saved[0] | saved[1] << 8 | saved[2] << 16 | (unsigned)saved[3] << 24;
    label(a, count, count_text(buf, n), 40, 0);
    button(a, col, "Add one", 1);
    button(a, col, "Reset", 2);
    lumen_commit(a);
    lumen_event e;
    while (lumen_wait(a, &e) == 0 && e.kind == LUMEN_EVENT_TAPPED) {
        n = e.tag == 1 ? n + 1 : 0;
        unsigned char out[4] = {(unsigned char)n, (unsigned char)(n >> 8), (unsigned char)(n >> 16),
                                (unsigned char)(n >> 24)};
        lumen_data_write("count", 5, out, sizeof out);
        label(a, count, count_text(buf, n), 40, 0);
        lumen_commit(a);
    }
    lumen_free(a);
    return 0;
}
