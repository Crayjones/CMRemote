#pragma once
#include "TerminalAppearance.h"
#include <QObject>
#include <QByteArray>
#include <QColor>
#include <QPoint>
#include <QSize>
#include <functional>
#include <memory>
#include <vector>

class QTimer;
struct TerminalCell {
    QString text = " ";
    QColor foreground{240, 240, 240}, background{0, 0, 0};
    int width = 1;
    bool bold = false, italic = false, underline = false, strike = false, conceal = false;
};
// The terminal emulator (libghostty-vt). Its types stay in the implementation file.
class TerminalScreen final : public QObject {
    Q_OBJECT
public:
    explicit TerminalScreen(int rows = 24, int columns = 80, QObject* parent = nullptr);
    ~TerminalScreen() override;
    bool feed(const QByteArray& bytes);
    bool setAppearance(const TerminalAppearance& appearance);
    // Rewraps the primary screen and its history. A valid *line follows its text to the new layout.
    bool resizeCells(int rows, int columns, QSize cellPixels = {}, int* line = nullptr);
    QSize cells() const { return QSize(columns_, rows_); }
    QPoint cursor() const { return cursor_; }
    bool cursorVisible() const { return cursorVisible_; }
    bool alternate() const { return alternate_; }
    int historyLines() const { return alternate_ ? 0 : history_; }
    size_t historyBytes() const;
    // Lines keep the number firstLine() + index for as long as history retains them.
    quint64 firstLine() const { return firstLine_; }
    quint64 contentRevision() const { return contentRevision_; }
    // Changes when line numbers held by a caller no longer name the same text.
    quint64 selectionEpoch() const { return selectionEpoch_; }
    TerminalCell cell(int row, int column) const { return lineCell(historyLines() + row, column); }
    TerminalCell lineCell(int line, int column) const;
    // A whole line, columns() cells wide; cheaper than asking for each cell.
    std::vector<TerminalCell> lineCells(int line) const;
    QString lineText(int line) const;
    // Modifiers name physical keys: Qt::ControlModifier is Control on every platform.
    static bool specialKey(int key);
    QByteArray encodeKey(int key, Qt::KeyboardModifiers modifiers = Qt::NoModifier);
    QByteArray encodeText(const QString& text, Qt::KeyboardModifiers modifiers = Qt::NoModifier);
    // The program asked for a keyboard protocol (Kitty, modifyOtherKeys) in which every key
    // needs encodeKeyEvent; releases produce bytes only if it asked for those too.
    bool enhancedKeyboard() const { return enhancedKeyboard_; }
    enum class KeyAction { Release, Press, Repeat };
    QByteArray encodeKeyEvent(int key, const QString& text, Qt::KeyboardModifiers modifiers, KeyAction action);
    // Empty when the remote program did not ask for this event. Cells are on the live grid.
    enum class MouseButton { Left = 1, Middle, Right, WheelUp, WheelDown };
    bool mouseTracking() const { return mouseTracking_; }
    QByteArray encodeMouseButton(MouseButton button, bool pressed, QPoint cell, Qt::KeyboardModifiers modifiers = Qt::NoModifier);
    QByteArray encodeMouseMove(QPoint cell, Qt::KeyboardModifiers modifiers = Qt::NoModifier);
    // The wheel sends arrow keys to a full-screen program that does not track the mouse.
    bool alternateScroll() const { return alternate_ && alternateScroll_; }
    QByteArray pasteStart() const;
    QByteArray pasteEnd() const;
    // Drops retained primary-screen scrollback; the visible grid is unchanged.
    void clearHistory();
    // Text a remote program asks to copy (OSC 52, OSC 1337, OSC 5522): bounded, without control
    // characters. The writer says whether it took the text and must not call back into the screen.
    // Without a writer such requests are ignored; requests to read the clipboard always are.
    void setClipboardWriter(std::function<bool(const QString&)> writer);
signals:
    void changed();
    void appearanceChanged();
    void outgoing(QByteArray bytes);
    void encodingFailed();
    void bell();
    // Untrusted remote text, already stripped of control characters and shortened.
    void titleChanged(QString title);
private:
    struct State;
    TerminalCell blank() const;
    QByteArray encodeMouse(QPoint cell, Qt::KeyboardModifiers modifiers);
    bool mode(quint16 value) const;
    void synchronize();
    void anchorHistory();
    void publish();
    TerminalAppearance appearance_;
    std::unique_ptr<State> state_;
    std::function<bool(const QString&)> clipboardWriter_;
    int rows_, columns_, history_ = 0;
    QSize cellPixels_{1, 1};
    QPoint cursor_;
    bool cursorVisible_ = true, alternate_ = false, reverse_ = false, mouseTracking_ = false, alternateScroll_ = true;
    bool enhancedKeyboard_ = false, bracketedPaste_ = false;
    // A program is between synchronized-output marks; its half-drawn screen is not announced.
    bool held_ = false;
    QTimer* holdTimer_ = nullptr;
    Qt::MouseButtons mouseButtons_;
    quint64 firstLine_ = 0, contentRevision_ = 0, selectionEpoch_ = 0;
};
