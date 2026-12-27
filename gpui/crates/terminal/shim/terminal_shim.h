/* A Qt-free port of app/TerminalScreen.cpp's libvterm use, flattened for Rust:
 * cells come back as plain structs with resolved RGB colors, so the Rust side
 * never depends on libvterm's bitfield layout. */
#pragma once
#include <stddef.h>
#include <stdint.h>

typedef struct cmr_term cmr_term;

typedef struct {
    uint32_t chars[6];
    uint8_t width; /* 0 for the right half of a wide character */
    uint8_t bold, italic, underline, strike, conceal;
    uint8_t fg[3], bg[3];
} cmr_cell;

/* colors: foreground, background, then the 16 ANSI colors, 3 bytes each (54 bytes). */
cmr_term* cmr_term_new(int rows, int columns, const uint8_t colors[54], int bold_bright);
void cmr_term_free(cmr_term* term);
size_t cmr_term_feed(cmr_term* term, const char* bytes, size_t length);
int cmr_term_resize(cmr_term* term, int rows, int columns);
void cmr_term_cell(cmr_term* term, int row, int column, cmr_cell* out);
void cmr_term_cursor(cmr_term* term, int* row, int* column, int* visible);
uint64_t cmr_term_revision(const cmr_term* term);
/* Encode a key (VTermKey) or a code point; the bytes for the remote side are copied to out. */
size_t cmr_term_key(cmr_term* term, int key, int modifiers, char* out, size_t capacity);
size_t cmr_term_text(cmr_term* term, uint32_t codepoint, int modifiers, char* out, size_t capacity);
