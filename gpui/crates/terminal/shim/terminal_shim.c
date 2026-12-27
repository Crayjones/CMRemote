#include "terminal_shim.h"
#include <stdlib.h>
#include <string.h>
#include <vterm.h>

struct cmr_term {
    VTerm* vt;
    VTermScreen* screen;
    int rows, columns;
    uint8_t fg[3], bg[3];
    int bold_bright;
    int cursor_visible;
    uint64_t revision;
    char* encoded;
    size_t encoded_length, encoded_capacity;
};

static int damage(VTermRect rect, void* user) { (void)rect; ((cmr_term*)user)->revision++; return 1; }
static int moverect(VTermRect a, VTermRect b, void* user) { (void)a; (void)b; ((cmr_term*)user)->revision++; return 1; }
static int movecursor(VTermPos a, VTermPos b, int visible, void* user) { (void)a; (void)b; (void)visible; ((cmr_term*)user)->revision++; return 1; }
static int settermprop(VTermProp prop, VTermValue* value, void* user) {
    cmr_term* term = user;
    if (prop == VTERM_PROP_CURSORVISIBLE) term->cursor_visible = value->boolean;
    term->revision++;
    return 1;
}
static int bell(void* user) { (void)user; return 1; }
static int resize(int rows, int columns, void* user) { (void)rows; (void)columns; (void)user; return 1; }

static void output(const char* bytes, size_t length, void* user) {
    cmr_term* term = user;
    /* TerminalScreen::output: at most 32 KiB per encoded event. */
    if (term->encoded_length + length > 32768) return;
    if (term->encoded_length + length > term->encoded_capacity) {
        size_t capacity = term->encoded_capacity ? term->encoded_capacity * 2 : 256;
        while (capacity < term->encoded_length + length) capacity *= 2;
        char* grown = realloc(term->encoded, capacity);
        if (!grown) return;
        term->encoded = grown;
        term->encoded_capacity = capacity;
    }
    memcpy(term->encoded + term->encoded_length, bytes, length);
    term->encoded_length += length;
}

cmr_term* cmr_term_new(int rows, int columns, const uint8_t colors[54], int bold_bright) {
    if (rows < 1 || rows > 256 || columns < 1 || columns > 512) return NULL;
    cmr_term* term = calloc(1, sizeof(cmr_term));
    if (!term) return NULL;
    term->vt = vterm_new(rows, columns);
    if (!term->vt) { free(term); return NULL; }
    term->rows = rows; term->columns = columns; term->cursor_visible = 1; term->bold_bright = bold_bright;
    vterm_set_utf8(term->vt, 1);
    term->screen = vterm_obtain_screen(term->vt);
    static VTermScreenCallbacks callbacks;
    callbacks.damage = damage; callbacks.moverect = moverect; callbacks.movecursor = movecursor;
    callbacks.settermprop = settermprop; callbacks.bell = bell; callbacks.resize = resize;
    vterm_screen_set_callbacks(term->screen, &callbacks, term);
    vterm_screen_set_damage_merge(term->screen, VTERM_DAMAGE_SCREEN);
    vterm_screen_enable_altscreen(term->screen, 1);
    vterm_screen_enable_reflow(term->screen, 0);
    vterm_output_set_callback(term->vt, output, term);
    memcpy(term->fg, colors, 3); memcpy(term->bg, colors + 3, 3);
    VTermColor fg, bg;
    vterm_color_rgb(&fg, colors[0], colors[1], colors[2]);
    vterm_color_rgb(&bg, colors[3], colors[4], colors[5]);
    vterm_screen_set_default_colors(term->screen, &fg, &bg);
    VTermState* state = vterm_obtain_state(term->vt);
    for (int index = 0; index < 16; ++index) {
        VTermColor value;
        const uint8_t* c = colors + 6 + index * 3;
        vterm_color_rgb(&value, c[0], c[1], c[2]);
        vterm_state_set_palette_color(state, index, &value);
    }
    /* Original indices stay, so the view brightens bold cells itself (setAppearance). */
    vterm_state_set_bold_highbright(state, 0);
    vterm_screen_reset(term->screen, 1);
    vterm_screen_flush_damage(term->screen);
    return term;
}

void cmr_term_free(cmr_term* term) {
    if (!term) return;
    vterm_free(term->vt);
    free(term->encoded);
    free(term);
}

size_t cmr_term_feed(cmr_term* term, const char* bytes, size_t length) {
    size_t consumed = vterm_input_write(term->vt, bytes, length);
    vterm_screen_flush_damage(term->screen);
    return consumed;
}

int cmr_term_resize(cmr_term* term, int rows, int columns) {
    if (rows < 1 || rows > 256 || columns < 1 || columns > 512) return 0;
    if (rows == term->rows && columns == term->columns) return 1;
    vterm_set_size(term->vt, rows, columns);
    term->rows = rows; term->columns = columns;
    vterm_screen_flush_damage(term->screen);
    term->revision++;
    return 1;
}

/* TerminalScreen::convert's color rule, including libvterm 0.3.3's extended ramps. */
static void color(cmr_term* term, VTermColor value, int bold, uint8_t out[3]) {
    if (VTERM_COLOR_IS_DEFAULT_FG(&value)) { memcpy(out, term->fg, 3); return; }
    if (VTERM_COLOR_IS_DEFAULT_BG(&value)) { memcpy(out, term->bg, 3); return; }
    if (bold && term->bold_bright && VTERM_COLOR_IS_INDEXED(&value) && value.indexed.idx < 8) value.indexed.idx += 8;
    if (VTERM_COLOR_IS_INDEXED(&value) && value.indexed.idx >= 16) {
        int index = value.indexed.idx;
        if (index < 232) {
            static const int levels[] = {0, 95, 135, 175, 215, 255};
            int cube = index - 16;
            out[0] = (uint8_t)levels[cube / 36]; out[1] = (uint8_t)levels[(cube / 6) % 6]; out[2] = (uint8_t)levels[cube % 6];
            return;
        }
        int gray = 8 + 10 * (index - 232);
        out[0] = out[1] = out[2] = (uint8_t)gray;
        return;
    }
    vterm_screen_convert_color_to_rgb(term->screen, &value);
    out[0] = value.rgb.red; out[1] = value.rgb.green; out[2] = value.rgb.blue;
}

void cmr_term_cell(cmr_term* term, int row, int column, cmr_cell* out) {
    memset(out, 0, sizeof(*out));
    if (row < 0 || row >= term->rows || column < 0 || column >= term->columns) {
        out->width = 1; memcpy(out->fg, term->fg, 3); memcpy(out->bg, term->bg, 3);
        return;
    }
    VTermScreenCell raw;
    memset(&raw, 0, sizeof(raw));
    VTermPos position = {row, column};
    vterm_screen_get_cell(term->screen, position, &raw);
    out->width = raw.chars[0] == (uint32_t)-1 ? 0 : (uint8_t)raw.width;
    for (int i = 0; i < 6 && i < VTERM_MAX_CHARS_PER_CELL; ++i) {
        if (raw.chars[i] == 0 || raw.chars[i] > 0x10ffff) break;
        out->chars[i] = raw.chars[i];
    }
    color(term, raw.fg, raw.attrs.bold, out->fg);
    color(term, raw.bg, 0, out->bg);
    if (raw.attrs.reverse) {
        uint8_t swap[3];
        memcpy(swap, out->fg, 3); memcpy(out->fg, out->bg, 3); memcpy(out->bg, swap, 3);
    }
    out->bold = raw.attrs.bold; out->italic = raw.attrs.italic; out->underline = raw.attrs.underline != 0;
    out->strike = raw.attrs.strike; out->conceal = raw.attrs.conceal;
}

void cmr_term_cursor(cmr_term* term, int* row, int* column, int* visible) {
    VTermPos position;
    vterm_state_get_cursorpos(vterm_obtain_state(term->vt), &position);
    *row = position.row; *column = position.col; *visible = term->cursor_visible;
}

uint64_t cmr_term_revision(const cmr_term* term) { return term->revision; }

static size_t take(cmr_term* term, char* out, size_t capacity) {
    size_t length = term->encoded_length < capacity ? term->encoded_length : capacity;
    memcpy(out, term->encoded, length);
    term->encoded_length = 0;
    return length;
}

size_t cmr_term_key(cmr_term* term, int key, int modifiers, char* out, size_t capacity) {
    term->encoded_length = 0;
    vterm_keyboard_key(term->vt, (VTermKey)key, (VTermModifier)modifiers);
    return take(term, out, capacity);
}

size_t cmr_term_text(cmr_term* term, uint32_t codepoint, int modifiers, char* out, size_t capacity) {
    term->encoded_length = 0;
    vterm_keyboard_unichar(term->vt, codepoint, (VTermModifier)modifiers);
    return take(term, out, capacity);
}
