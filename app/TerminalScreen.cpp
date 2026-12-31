#include "TerminalScreen.h"
#include <QThread>
#include <QTimer>
#include <algorithm>
#include <array>
#include <stdexcept>
#include <utility>
#include <ghostty/vt.h>

namespace {
constexpr size_t scrollbackBytes = 16 * 1024 * 1024;
constexpr size_t scrollbackLines = 10000;
constexpr qsizetype drainBytes = 128 * 1024;
constexpr qsizetype encodedBytes = 32768;
constexpr qsizetype titleCharacters = 256;
constexpr size_t clipboardBytes = 1024 * 1024;
constexpr int holdMilliseconds = 1000;
GhosttyMods ghosttyModifiers(Qt::KeyboardModifiers value) {
    GhosttyMods flags = 0;
    if (value & Qt::ShiftModifier) flags |= GHOSTTY_MODS_SHIFT;
    if (value & Qt::AltModifier) flags |= GHOSTTY_MODS_ALT;
    if (value & Qt::ControlModifier) flags |= GHOSTTY_MODS_CTRL;
    return flags;
}
GhosttyKey functionalKey(int key) {
    switch (key) {
    case Qt::Key_Return: case Qt::Key_Enter: return GHOSTTY_KEY_ENTER;
    case Qt::Key_Tab: case Qt::Key_Backtab: return GHOSTTY_KEY_TAB;
    case Qt::Key_Backspace: return GHOSTTY_KEY_BACKSPACE;
    case Qt::Key_Escape: return GHOSTTY_KEY_ESCAPE;
    case Qt::Key_Up: return GHOSTTY_KEY_ARROW_UP; case Qt::Key_Down: return GHOSTTY_KEY_ARROW_DOWN;
    case Qt::Key_Left: return GHOSTTY_KEY_ARROW_LEFT; case Qt::Key_Right: return GHOSTTY_KEY_ARROW_RIGHT;
    case Qt::Key_Insert: return GHOSTTY_KEY_INSERT; case Qt::Key_Delete: return GHOSTTY_KEY_DELETE;
    case Qt::Key_Home: return GHOSTTY_KEY_HOME; case Qt::Key_End: return GHOSTTY_KEY_END;
    case Qt::Key_PageUp: return GHOSTTY_KEY_PAGE_UP; case Qt::Key_PageDown: return GHOSTTY_KEY_PAGE_DOWN;
    default: return key >= Qt::Key_F1 && key <= Qt::Key_F25 ? static_cast<GhosttyKey>(GHOSTTY_KEY_F1 + key - Qt::Key_F1) : GHOSTTY_KEY_UNIDENTIFIED;
    }
}
GhosttyKey physicalKey(int key) {
    if (key >= Qt::Key_A && key <= Qt::Key_Z) return static_cast<GhosttyKey>(GHOSTTY_KEY_A + key - Qt::Key_A);
    if (key >= Qt::Key_0 && key <= Qt::Key_9) return static_cast<GhosttyKey>(GHOSTTY_KEY_DIGIT_0 + key - Qt::Key_0);
    switch (key) {
    case Qt::Key_Space: return GHOSTTY_KEY_SPACE; case Qt::Key_Minus: return GHOSTTY_KEY_MINUS; case Qt::Key_Equal: return GHOSTTY_KEY_EQUAL;
    case Qt::Key_BracketLeft: return GHOSTTY_KEY_BRACKET_LEFT; case Qt::Key_BracketRight: return GHOSTTY_KEY_BRACKET_RIGHT;
    case Qt::Key_Backslash: return GHOSTTY_KEY_BACKSLASH; case Qt::Key_Semicolon: return GHOSTTY_KEY_SEMICOLON;
    case Qt::Key_Apostrophe: return GHOSTTY_KEY_QUOTE; case Qt::Key_QuoteLeft: return GHOSTTY_KEY_BACKQUOTE;
    case Qt::Key_Comma: return GHOSTTY_KEY_COMMA; case Qt::Key_Period: return GHOSTTY_KEY_PERIOD; case Qt::Key_Slash: return GHOSTTY_KEY_SLASH;
    default: return functionalKey(key);
    }
}
GhosttyPoint gridPoint(GhosttyPointTag tag, int column, int line) {
    GhosttyPoint point{}; point.tag = tag; point.value.coordinate.x = uint16_t(column); point.value.coordinate.y = uint32_t(line); return point;
}
GhosttyColorRgb rgb(const QColor& color) { return {uint8_t(color.red()), uint8_t(color.green()), uint8_t(color.blue())}; }
// xterm's fixed 256-color ramps; the configured theme owns 0–15.
QColor extendedColor(int index) {
    if (index < 232) {
        static constexpr int levels[] = {0, 95, 135, 175, 215, 255}; const int cube = index - 16;
        return QColor(levels[cube / 36], levels[(cube / 6) % 6], levels[cube % 6]);
    }
    const int gray = 8 + 10 * (index - 232); return QColor(gray, gray, gray);
}
QString printable(const GhosttyString& text) {
    QString result;
    for (const auto character : QString::fromUtf8(reinterpret_cast<const char*>(text.ptr), qsizetype(std::min<size_t>(text.len, 4096)))) {
        if (character.isPrint()) result += character;
        if (result.size() == titleCharacters) break;
    }
    return result;
}
// Remote text for the local clipboard. An escape sequence left in it could end a later
// bracketed paste early and run the rest as commands. Empty when the text is unusable.
QString copyable(const GhosttyString& text) {
    if (!text.len || text.len > clipboardBytes) return {};
    QStringDecoder decoder(QStringDecoder::Utf8, QStringDecoder::Flag::Stateless);
    QString result = decoder.decode(QByteArrayView(reinterpret_cast<const char*>(text.ptr), qsizetype(text.len)));
    if (decoder.hasError()) return {};
    result.removeIf([](QChar character) {
        return character.category() == QChar::Other_Control && character != '\n' && character != '\r' && character != '\t';
    });
    return result;
}
// Encoders report the size they need when the buffer is too small.
template <typename Encode> QByteArray encoded(Encode encode) {
    QByteArray bytes(128, Qt::Uninitialized); size_t written = 0;
    auto result = encode(reinterpret_cast<uint8_t*>(bytes.data()), size_t(bytes.size()), &written);
    if (result == GHOSTTY_OUT_OF_SPACE && qsizetype(written) <= encodedBytes) {
        bytes.resize(qsizetype(written)); result = encode(reinterpret_cast<uint8_t*>(bytes.data()), size_t(bytes.size()), &written);
    }
    if (result != GHOSTTY_SUCCESS) return {};
    bytes.truncate(qsizetype(written)); return bytes;
}
}
struct TerminalScreen::State {
    GhosttyTerminal terminal = nullptr;
    GhosttyKeyEncoder keys = nullptr;
    GhosttyKeyEvent key = nullptr;
    GhosttyMouseEncoder mouse = nullptr;
    GhosttyMouseEvent pointer = nullptr;
    // The newest history line, which the library moves as older lines are pruned. History is
    // never edited in place, so its position reveals how many lines went.
    GhosttyTrackedGridRef anchor = nullptr;
    quint64 anchorLine = 0;
    bool anchored = false;
    ~State() {
        ghostty_tracked_grid_ref_free(anchor); ghostty_mouse_event_free(pointer); ghostty_mouse_encoder_free(mouse);
        ghostty_key_event_free(key); ghostty_key_encoder_free(keys); ghostty_terminal_free(terminal);
    }
    void set(GhosttyTerminalOption option, const void* value) { ghostty_terminal_set(terminal, option, value); }
    template <typename Value> Value get(GhosttyTerminalData data, Value fallback = {}) const {
        Value value = fallback; return ghostty_terminal_get(terminal, data, &value) == GHOSTTY_SUCCESS ? value : fallback;
    }
};
TerminalScreen::TerminalScreen(int rows, int columns, QObject* parent) : QObject(parent), state_(std::make_unique<State>()), rows_(rows), columns_(columns) {
    if (rows < 1 || rows > 256 || columns < 1 || columns > 512) throw std::invalid_argument("Invalid terminal cell dimensions.");
    auto& state = *state_;
    if (ghostty_terminal_new(nullptr, &state.terminal, uint16_t(columns), uint16_t(rows)) != GHOSTTY_SUCCESS ||
        ghostty_key_encoder_new(nullptr, &state.keys) != GHOSTTY_SUCCESS || ghostty_key_event_new(nullptr, &state.key) != GHOSTTY_SUCCESS ||
        ghostty_mouse_encoder_new(nullptr, &state.mouse) != GHOSTTY_SUCCESS || ghostty_mouse_event_new(nullptr, &state.pointer) != GHOSTTY_SUCCESS)
        throw std::bad_alloc();
    const bool lastCell = true; ghostty_mouse_encoder_set(state.mouse, GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL, &lastCell);
    state.set(GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &scrollbackBytes);
    state.set(GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &scrollbackLines);
    // Images are not drawn, so the protocol is off and programs that probe for it fall back.
    const uint64_t imageBytes = 0; state.set(GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT, &imageBytes);
    state.set(GHOSTTY_TERMINAL_OPT_USERDATA, this);
    state.set(GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE_MAX_BYTES, &clipboardBytes);
    // Every other effect stays unregistered: no clipboard reads, notifications, window operations,
    // title reports or local actions at the remote program's request. See also setClipboardWriter.
    const GhosttyTerminalWritePtyFn write = [](GhosttyTerminal, void* user, const uint8_t* bytes, size_t length) {
        auto* self = static_cast<TerminalScreen*>(user);
        if (length > size_t(encodedBytes)) emit self->encodingFailed();
        else emit self->outgoing(QByteArray(reinterpret_cast<const char*>(bytes), qsizetype(length)));
    };
    const GhosttyTerminalBellFn ring = [](GhosttyTerminal, void* user) { emit static_cast<TerminalScreen*>(user)->bell(); };
    const GhosttyTerminalTitleChangedFn title = [](GhosttyTerminal, void* user) {
        auto* self = static_cast<TerminalScreen*>(user); emit self->titleChanged(printable(self->state_->get<GhosttyString>(GHOSTTY_TERMINAL_DATA_TITLE)));
    };
    state.set(GHOSTTY_TERMINAL_OPT_WRITE_PTY, reinterpret_cast<const void*>(write));
    state.set(GHOSTTY_TERMINAL_OPT_BELL, reinterpret_cast<const void*>(ring));
    state.set(GHOSTTY_TERMINAL_OPT_TITLE_CHANGED, reinterpret_cast<const void*>(title));
    holdTimer_ = new QTimer(this); holdTimer_->setSingleShot(true); holdTimer_->setInterval(holdMilliseconds);
    // A program that dies mid-update must not freeze the view.
    connect(holdTimer_, &QTimer::timeout, this, &TerminalScreen::changed);
    setAppearance(appearance_); synchronize();
}
TerminalScreen::~TerminalScreen() = default;
void TerminalScreen::setClipboardWriter(std::function<bool(const QString&)> writer) {
    clipboardWriter_ = std::move(writer);
    const GhosttyTerminalClipboardWriteFn copy = [](GhosttyTerminal, void* user, const GhosttyClipboardWrite* write) {
        auto* self = static_cast<TerminalScreen*>(user);
        auto reply = GHOSTTY_INIT_SIZED(GhosttyClipboardWriteReply); reply.result = GHOSTTY_CLIPBOARD_WRITE_RESULT_UNSUPPORTED;
        // Requests to clear the clipboard, and X11's selections, are not honored.
        if (write->location == GHOSTTY_CLIPBOARD_LOCATION_STANDARD) for (size_t index = 0; index < write->contents_len; ++index) {
            const auto& content = write->contents[index];
            const QByteArrayView mime(reinterpret_cast<const char*>(content.mime.ptr), qsizetype(content.mime.len));
            if (mime != "text/plain" && !mime.startsWith("text/plain;")) continue;
            const auto text = copyable(content.data);
            reply.result = text.isEmpty() ? GHOSTTY_CLIPBOARD_WRITE_RESULT_INVALID_DATA :
                self->clipboardWriter_(text) ? GHOSTTY_CLIPBOARD_WRITE_RESULT_SUCCESS : GHOSTTY_CLIPBOARD_WRITE_RESULT_DENIED;
            break;
        }
        write->reply(write, &reply);
    };
    state_->set(GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE, clipboardWriter_ ? reinterpret_cast<const void*>(copy) : nullptr);
}
bool TerminalScreen::setAppearance(const TerminalAppearance& appearance) {
    Q_ASSERT(QThread::currentThread() == thread()); if (!appearance.valid()) return false;
    appearance_ = appearance;
    // Cells resolve against appearance_ when read; the library needs colors only to answer queries.
    const auto foreground = rgb(appearance.foreground), background = rgb(appearance.background), cursor = rgb(appearance.cursorColor);
    std::array<GhosttyColorRgb, 256> palette;
    for (int index = 0; index < 256; ++index) palette[size_t(index)] = rgb(index < 16 ? appearance.ansi[size_t(index)] : extendedColor(index));
    state_->set(GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, &foreground); state_->set(GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, &background);
    state_->set(GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, &cursor); state_->set(GHOSTTY_TERMINAL_OPT_COLOR_PALETTE, palette.data());
    emit appearanceChanged(); return true;
}
bool TerminalScreen::mode(quint16 value) const {
    GhosttyTerminalModeConfig config{}; config.mode = value;
    return ghostty_terminal_get(state_->terminal, GHOSTTY_TERMINAL_DATA_MODE, &config) == GHOSTTY_SUCCESS && config.value;
}
void TerminalScreen::anchorHistory() {
    auto& state = *state_; state.anchored = false; if (alternate_ || !history_) return;
    const auto point = gridPoint(GHOSTTY_POINT_TAG_SCREEN, 0, history_ - 1);
    state.anchored = state.anchor ? ghostty_tracked_grid_ref_set(state.anchor, state.terminal, point) == GHOSTTY_SUCCESS
                                  : ghostty_terminal_grid_ref_track(state.terminal, point, &state.anchor) == GHOSTTY_SUCCESS;
    state.anchorLine = firstLine_ + quint64(history_) - 1;
}
// Copies the state that views read, after anything that can change it.
void TerminalScreen::synchronize() {
    auto& state = *state_; ++contentRevision_;
    // 132-column mode (DECCOLM) resizes the library's grid; the view's size always wins.
    if (state.get<uint16_t>(GHOSTTY_TERMINAL_DATA_COLS) != columns_ || state.get<uint16_t>(GHOSTTY_TERMINAL_DATA_ROWS) != rows_) {
        ghostty_terminal_resize(state.terminal, uint16_t(columns_), uint16_t(rows_), uint32_t(cellPixels_.width()), uint32_t(cellPixels_.height()));
        ++selectionEpoch_; state.anchored = false;
    }
    const bool alternate = state.get(GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, GHOSTTY_TERMINAL_SCREEN_PRIMARY) == GHOSTTY_TERMINAL_SCREEN_ALTERNATE;
    if (alternate != alternate_) { alternate_ = alternate; ++selectionEpoch_; }
    if (!alternate_) {
        if (state.anchored) {
            GhosttyPointCoordinate point{};
            if (ghostty_tracked_grid_ref_has_value(state.anchor) && ghostty_tracked_grid_ref_point(state.anchor, GHOSTTY_POINT_TAG_SCREEN, &point) == GHOSTTY_SUCCESS && point.y <= state.anchorLine)
                firstLine_ = state.anchorLine - point.y;
            else { firstLine_ = state.anchorLine + 1; ++selectionEpoch_; } // cleared, or pruned past the anchor
        }
        history_ = int(state.get<size_t>(GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS)); anchorHistory();
    }
    cursor_ = QPoint(state.get<uint16_t>(GHOSTTY_TERMINAL_DATA_CURSOR_X), state.get<uint16_t>(GHOSTTY_TERMINAL_DATA_CURSOR_Y));
    cursorVisible_ = state.get(GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE, true); mouseTracking_ = state.get(GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING, false);
    reverse_ = mode(GHOSTTY_MODE_REVERSE_COLORS); bracketedPaste_ = mode(GHOSTTY_MODE_BRACKETED_PASTE); alternateScroll_ = mode(GHOSTTY_MODE_MOUSE_ALTERNATE_SCROLL);
    enhancedKeyboard_ = state.get<uint8_t>(GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS) != GHOSTTY_KITTY_KEY_DISABLED || state.get(GHOSTTY_TERMINAL_DATA_MODIFY_OTHER_KEYS_STATE_2, false);
    held_ = mode(GHOSTTY_MODE_SYNCHRONIZED_OUTPUT);
}
void TerminalScreen::publish() {
    if (!held_) { holdTimer_->stop(); emit changed(); }
    else if (!holdTimer_->isActive()) holdTimer_->start();
}
bool TerminalScreen::feed(const QByteArray& bytes) {
    Q_ASSERT(QThread::currentThread() == thread());
    if (bytes.size() > drainBytes) return false;
    ghostty_terminal_vt_write(state_->terminal, reinterpret_cast<const uint8_t*>(bytes.constData()), size_t(bytes.size()));
    synchronize(); publish(); return true;
}
bool TerminalScreen::resizeCells(int rows, int columns, QSize cellPixels, int* line) {
    Q_ASSERT(QThread::currentThread() == thread());
    if (rows < 1 || rows > 256 || columns < 1 || columns > 512) return false;
    const auto pixels = cellPixels.isValid() && !cellPixels.isEmpty() ? cellPixels : cellPixels_;
    if (rows == rows_ && columns == columns_ && pixels == cellPixels_) return true;
    auto& state = *state_; const bool grid = rows != rows_ || columns != columns_;
    GhosttyTrackedGridRef followed = nullptr;
    if (grid && line && !alternate_ && *line >= 0 && *line < history_ + rows_)
        ghostty_terminal_grid_ref_track(state.terminal, gridPoint(GHOSTTY_POINT_TAG_SCREEN, 0, *line), &followed);
    const bool resized = ghostty_terminal_resize(state.terminal, uint16_t(columns), uint16_t(rows), uint32_t(pixels.width()), uint32_t(pixels.height())) == GHOSTTY_SUCCESS;
    if (resized) {
        cellPixels_ = pixels; rows_ = rows; columns_ = columns;
        // Rewrapping renumbers lines, on the primary screen even while the alternate is shown.
        if (grid) { ++selectionEpoch_; state.anchored = false; }
        synchronize();
        GhosttyPointCoordinate point{};
        if (followed && ghostty_tracked_grid_ref_has_value(followed) && ghostty_tracked_grid_ref_point(followed, GHOSTTY_POINT_TAG_SCREEN, &point) == GHOSTTY_SUCCESS) *line = int(point.y);
    }
    ghostty_tracked_grid_ref_free(followed);
    if (line) *line = std::clamp(*line, 0, historyLines() + rows_ - 1);
    if (resized) publish();
    return resized;
}
size_t TerminalScreen::historyBytes() const {
    auto usage = GHOSTTY_INIT_SIZED(GhosttyTerminalMemoryUsage);
    return ghostty_terminal_get(state_->terminal, GHOSTTY_TERMINAL_DATA_MEMORY_USAGE, &usage) == GHOSTTY_SUCCESS ? size_t(usage.primary_resident_bytes) : 0;
}
TerminalCell TerminalScreen::blank() const {
    TerminalCell cell; cell.foreground = appearance_.foreground; cell.background = appearance_.background;
    if (reverse_) std::swap(cell.foreground, cell.background);
    return cell;
}
std::vector<TerminalCell> TerminalScreen::lineCells(int line) const {
    std::vector<TerminalCell> cells(size_t(columns_), blank()); const int history = historyLines();
    if (line < 0 || line >= history + rows_) return cells;
    // Live rows are found directly; history needs a walk of the page list, once per line.
    const auto point = line >= history ? gridPoint(GHOSTTY_POINT_TAG_ACTIVE, 0, line - history) : gridPoint(GHOSTTY_POINT_TAG_SCREEN, 0, line);
    GhosttyGridRef ref{};
    if (ghostty_terminal_grid_ref(state_->terminal, point, &ref) != GHOSTTY_SUCCESS) return cells;
    const auto color = [this](const GhosttyStyleColor& value, const QColor& fallback, bool brighten) {
        if (value.tag == GHOSTTY_STYLE_COLOR_RGB) return QColor(value.value.rgb.r, value.value.rgb.g, value.value.rgb.b);
        if (value.tag != GHOSTTY_STYLE_COLOR_PALETTE) return fallback;
        const int index = value.value.palette + (brighten && value.value.palette < 8 ? 8 : 0);
        return index < 16 ? appearance_.ansi[size_t(index)] : extendedColor(index);
    };
    for (int column = 0; column < columns_; ++column) {
        ref.x = uint16_t(column); GhosttyCell raw = 0;
        if (ghostty_grid_ref_cell(&ref, &raw) != GHOSTTY_SUCCESS) break;
        auto& cell = cells[size_t(column)];
        auto wide = GHOSTTY_CELL_WIDE_NARROW; auto content = GHOSTTY_CELL_CONTENT_CODEPOINT; uint32_t codepoint = 0; bool styled = false;
        static constexpr GhosttyCellData fields[] = {GHOSTTY_CELL_DATA_WIDE, GHOSTTY_CELL_DATA_CONTENT_TAG, GHOSTTY_CELL_DATA_HAS_STYLING};
        void* values[] = {&wide, &content, &styled}; ghostty_cell_get_multi(raw, std::size(fields), fields, values, nullptr);
        cell.width = wide == GHOSTTY_CELL_WIDE_WIDE ? 2 : wide == GHOSTTY_CELL_WIDE_SPACER_TAIL ? 0 : 1;
        if (!cell.width) cell.text.clear();
        else if (content == GHOSTTY_CELL_CONTENT_CODEPOINT) {
            ghostty_cell_get(raw, GHOSTTY_CELL_DATA_CODEPOINT, &codepoint);
            if (codepoint) { const char32_t character = codepoint; cell.text = QString::fromUcs4(&character, 1); }
        } else if (content == GHOSTTY_CELL_CONTENT_CODEPOINT_GRAPHEME) {
            // Longer clusters keep their leading codepoints.
            std::array<uint32_t, 16> cluster{}; size_t length = 0;
            const auto result = ghostty_grid_ref_graphemes(&ref, cluster.data(), cluster.size(), &length);
            if (result == GHOSTTY_OUT_OF_SPACE) { ghostty_cell_get(raw, GHOSTTY_CELL_DATA_CODEPOINT, &cluster[0]); length = 1; }
            if (length) cell.text = QString::fromUcs4(reinterpret_cast<const char32_t*>(cluster.data()), qsizetype(std::min(length, cluster.size())));
        }
        auto foreground = appearance_.foreground, background = appearance_.background; bool inverse = reverse_;
        if (content == GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE) {
            GhosttyColorPaletteIndex index = 0; ghostty_cell_get(raw, GHOSTTY_CELL_DATA_COLOR_PALETTE, &index);
            background = index < 16 ? appearance_.ansi[index] : extendedColor(index);
        } else if (content == GHOSTTY_CELL_CONTENT_BG_COLOR_RGB) {
            GhosttyColorRgb value{}; ghostty_cell_get(raw, GHOSTTY_CELL_DATA_COLOR_RGB, &value); background = QColor(value.r, value.g, value.b);
        }
        GhosttyStyle style{};
        if (styled && ghostty_grid_ref_style(&ref, &style) == GHOSTTY_SUCCESS) {
            cell.bold = style.flags & GHOSTTY_STYLE_FLAG_BOLD; cell.italic = style.flags & GHOSTTY_STYLE_FLAG_ITALIC;
            cell.underline = GHOSTTY_STYLE_UNDERLINE(style) != 0; cell.strike = style.flags & GHOSTTY_STYLE_FLAG_STRIKETHROUGH;
            cell.conceal = style.flags & GHOSTTY_STYLE_FLAG_INVISIBLE;
            foreground = color(style.fg_color, foreground, cell.bold && appearance_.boldBright); background = color(style.bg_color, background, false);
            if (style.flags & GHOSTTY_STYLE_FLAG_INVERSE) inverse = !inverse;
        }
        if (inverse) std::swap(foreground, background);
        cell.foreground = foreground; cell.background = background;
    }
    return cells;
}
TerminalCell TerminalScreen::lineCell(int line, int column) const {
    return column < 0 || column >= columns_ ? blank() : lineCells(line)[size_t(column)];
}
QString TerminalScreen::lineText(int line) const {
    QString text; for (const auto& cell : lineCells(line)) text += cell.text;
    while (text.endsWith(' ')) text.chop(1); return text;
}
bool TerminalScreen::specialKey(int key) { return functionalKey(key) != GHOSTTY_KEY_UNIDENTIFIED; }
QByteArray TerminalScreen::encodeKey(int key, Qt::KeyboardModifiers modifiers) { return encodeKeyEvent(key, {}, modifiers, KeyAction::Press); }
QByteArray TerminalScreen::encodeKeyEvent(int key, const QString& text, Qt::KeyboardModifiers modifiers, KeyAction action) {
    auto& state = *state_; const auto utf8 = text.toUtf8(); if (utf8.size() > 4096) return {};
    ghostty_key_encoder_set_from_terminal(state.keys, state.terminal);
    // Option and Alt are Meta here, on every platform.
    const bool prefix = true; ghostty_key_encoder_set(state.keys, GHOSTTY_KEY_ENCODER_OPT_ALT_ESC_PREFIX, &prefix);
    const auto option = GHOSTTY_OPTION_AS_ALT_TRUE; ghostty_key_encoder_set(state.keys, GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT, &option);
    ghostty_key_event_set_action(state.key, action == KeyAction::Release ? GHOSTTY_KEY_ACTION_RELEASE : action == KeyAction::Repeat ? GHOSTTY_KEY_ACTION_REPEAT : GHOSTTY_KEY_ACTION_PRESS);
    ghostty_key_event_set_key(state.key, physicalKey(key)); ghostty_key_event_set_mods(state.key, ghosttyModifiers(modifiers));
    ghostty_key_event_set_utf8(state.key, {reinterpret_cast<const uint8_t*>(utf8.constData()), size_t(utf8.size())});
    const bool character = key >= Qt::Key_Space && key < Qt::Key_Escape;
    ghostty_key_event_set_unshifted_codepoint(state.key, character ? QChar::toLower(char32_t(key)) : 0);
    // Shift that only selected the character is not reported as a modifier as well.
    ghostty_key_event_set_consumed_mods(state.key, !text.isEmpty() && character ? ghosttyModifiers(modifiers & Qt::ShiftModifier) : 0);
    const auto bytes = encoded([&](uint8_t* buffer, size_t size, size_t* written) { return ghostty_key_encoder_encode(state.keys, state.key, buffer, size, written); });
    ghostty_key_event_set_utf8(state.key, {nullptr, 0}); // the event only borrows the text
    return bytes;
}
QByteArray TerminalScreen::encodeText(const QString& text, Qt::KeyboardModifiers modifiers) {
    if (text.size() > 4096) return {};
    const auto utf8 = text.toUtf8(); if (utf8.size() > 4096) return {};
    if (!(modifiers & (Qt::AltModifier | Qt::ControlModifier))) return utf8;
    QByteArray bytes;
    for (const auto codepoint : text.toUcs4()) {
        if (modifiers & Qt::ControlModifier) bytes += encodeKeyEvent(int(QChar::toUpper(char32_t(codepoint))), QString::fromUcs4(reinterpret_cast<const char32_t*>(&codepoint), 1), modifiers, KeyAction::Press);
        else bytes += '\x1b' + QString::fromUcs4(reinterpret_cast<const char32_t*>(&codepoint), 1).toUtf8();
    }
    return bytes;
}
QByteArray TerminalScreen::encodeMouseButton(MouseButton button, bool pressed, QPoint cell, Qt::KeyboardModifiers modifiers) {
    static constexpr std::pair<GhosttyMouseButton, Qt::MouseButton> buttons[] = {{GHOSTTY_MOUSE_BUTTON_LEFT, Qt::LeftButton},
        {GHOSTTY_MOUSE_BUTTON_MIDDLE, Qt::MiddleButton}, {GHOSTTY_MOUSE_BUTTON_RIGHT, Qt::RightButton}, {GHOSTTY_MOUSE_BUTTON_FOUR, Qt::NoButton}, {GHOSTTY_MOUSE_BUTTON_FIVE, Qt::NoButton}};
    const auto [code, held] = buttons[int(button) - 1]; mouseButtons_.setFlag(held, pressed && held != Qt::NoButton);
    ghostty_mouse_event_set_action(state_->pointer, pressed ? GHOSTTY_MOUSE_ACTION_PRESS : GHOSTTY_MOUSE_ACTION_RELEASE);
    ghostty_mouse_event_set_button(state_->pointer, code); return encodeMouse(cell, modifiers);
}
QByteArray TerminalScreen::encodeMouseMove(QPoint cell, Qt::KeyboardModifiers modifiers) {
    ghostty_mouse_event_set_action(state_->pointer, GHOSTTY_MOUSE_ACTION_MOTION);
    if (mouseButtons_ & Qt::LeftButton) ghostty_mouse_event_set_button(state_->pointer, GHOSTTY_MOUSE_BUTTON_LEFT);
    else if (mouseButtons_ & Qt::MiddleButton) ghostty_mouse_event_set_button(state_->pointer, GHOSTTY_MOUSE_BUTTON_MIDDLE);
    else if (mouseButtons_ & Qt::RightButton) ghostty_mouse_event_set_button(state_->pointer, GHOSTTY_MOUSE_BUTTON_RIGHT);
    else ghostty_mouse_event_clear_button(state_->pointer);
    return encodeMouse(cell, modifiers);
}
QByteArray TerminalScreen::encodeMouse(QPoint cell, Qt::KeyboardModifiers modifiers) {
    auto& state = *state_; ghostty_mouse_encoder_set_from_terminal(state.mouse, state.terminal);
    auto size = GHOSTTY_INIT_SIZED(GhosttyMouseEncoderSize);
    size.cell_width = uint32_t(cellPixels_.width()); size.cell_height = uint32_t(cellPixels_.height());
    size.screen_width = size.cell_width * uint32_t(columns_); size.screen_height = size.cell_height * uint32_t(rows_);
    ghostty_mouse_encoder_set(state.mouse, GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &size);
    const bool held = mouseButtons_ != Qt::NoButton; ghostty_mouse_encoder_set(state.mouse, GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, &held);
    ghostty_mouse_event_set_mods(state.pointer, ghosttyModifiers(modifiers));
    ghostty_mouse_event_set_position(state.pointer, {(float(cell.x()) + 0.5f) * float(size.cell_width), (float(cell.y()) + 0.5f) * float(size.cell_height)});
    return encoded([&](uint8_t* buffer, size_t capacity, size_t* written) { return ghostty_mouse_encoder_encode(state.mouse, state.pointer, buffer, capacity, written); });
}
QByteArray TerminalScreen::pasteStart() const { return bracketedPaste_ ? QByteArray("\x1b[200~") : QByteArray(); }
QByteArray TerminalScreen::pasteEnd() const { return bracketedPaste_ ? QByteArray("\x1b[201~") : QByteArray(); }
void TerminalScreen::clearHistory() {
    Q_ASSERT(QThread::currentThread() == thread());
    if (alternate_ || !history_) return;
    // Not an escape sequence: remote output may be in the middle of one.
    const size_t none = 0; state_->set(GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &none); state_->set(GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &scrollbackBytes);
    synchronize(); publish();
}
