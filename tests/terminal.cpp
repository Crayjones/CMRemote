#include "TerminalScreen.h"
#include "Views.h"
#include "SessionClipboard.h"
#include "GridDriver.h"
#include <QAction>
#include <QApplication>
#include <QLineEdit>
#include <QScrollBar>
#include <QVBoxLayout>
#include <QWindow>
#include <QInputMethodEvent>
#include <QKeyEvent>
#include <QMouseEvent>
#include <QPointer>
#include <QSignalSpy>
#include <QTimer>
#include <QWheelEvent>
#include <QTest>
#include <cmath>
#include <functional>

class FakeTerminalClipboard final : public ClipboardEndpoint {
public:
    void watch() override {}
    std::optional<QString> readText() override { ++reads; return value; }
    void writeText(const QString& text) override { ++writes; value = text; }
    QString value; int reads = 0, writes = 0;
};
namespace {
Qt::KeyboardModifier physicalControl() {
#ifdef Q_OS_MACOS
    return Qt::MetaModifier;
#else
    return Qt::ControlModifier;
#endif
}
bool activateTerminal(QWidget& widget, TerminalView& view) {
    widget.show(); if (!QTest::qWaitForWindowExposed(&widget)) return false;
    QTest::qWait(100);
#ifdef Q_OS_MACOS
    if (QGuiApplication::platformName() == "cocoa") activateNativeTestApplication(&widget);
#endif
    widget.raise(); widget.activateWindow(); widget.windowHandle()->requestActivate();
    if (QGuiApplication::platformName() == "offscreen") QApplication::setActiveWindow(&widget);
    view.setFocus(); return QTest::qWaitFor([&] { return widget.isActiveWindow() && view.hasFocus(); });
}
void keyEvent(TerminalView& view, int key, Qt::KeyboardModifiers flags, const QString& text = {}) {
    QKeyEvent event(QEvent::KeyPress, key, flags, text); QApplication::sendEvent(&view, &event);
}
QSize cellSize(const TerminalView& view) {
    const QFontMetricsF metrics(view.font());
    return QSize(int(std::ceil(metrics.horizontalAdvance('M'))), int(std::ceil(metrics.height())));
}
QPoint cellPosition(const TerminalView& view, int column, int row) {
    const auto size = cellSize(view); return QPoint(column * size.width() + size.width() / 2, row * size.height() + size.height() / 2);
}
void dragMove(TerminalView& view, QPoint position, Qt::MouseButtons buttons = Qt::LeftButton) {
    QMouseEvent event(QEvent::MouseMove, position, view.mapToGlobal(position), Qt::NoButton, buttons, Qt::NoModifier);
    QApplication::sendEvent(&view, &event);
}
void wheel(TerminalView& view, QPoint position, QPoint pixel, QPoint angle, Qt::ScrollPhase phase = Qt::NoScrollPhase) {
    QWheelEvent event(position, view.mapToGlobal(position), pixel, angle, Qt::LeftButton, Qt::NoModifier, phase, false);
    QApplication::sendEvent(&view, &event);
}
QString ownedLine(int line) { return QString("owned-%1").arg(line, 4, 10, QLatin1Char('0')); }
QString ownedRange(int first, int last) {
    QStringList lines; for (int line = first; line <= last; ++line) lines += ownedLine(line); return lines.join('\n');
}
bool populate(TerminalView& view, int first = 0, int last = 79) {
    for (int line = first; line <= last; ++line) if (!view.append(ownedLine(line).toUtf8() + "\r\n")) return false;
    return true;
}
}
class TerminalTest final : public QObject {
    Q_OBJECT
private slots:
    void terminalUtf8ChunkingWideAndCombiningCells() {
        TerminalScreen screen(4, 20); const auto bytes = QString::fromUtf8("Aé界é").toUtf8();
        for (const auto byte : bytes) QVERIFY(screen.feed(QByteArray(1, byte)));
        QVERIFY(screen.cell(0, 0).text == "A"); QVERIFY(screen.cell(0, 1).text == QString::fromUtf8("é"));
        QVERIFY(screen.cell(0, 2).text == QString::fromUtf8("界")); QCOMPARE(screen.cell(0, 2).width, 2);
        QCOMPARE(screen.cell(0, 3).width, 0); QVERIFY(screen.cell(0, 4).text == QString::fromUtf8("é"));
        QCOMPARE(screen.cursor(), QPoint(5, 0));
    }
    void terminalCursorColorsAndAlternateScreen() {
        TerminalScreen screen(4, 20); QVERIFY(screen.feed("\x1b[38;2;12;34;56m\x1b[48;2;65;43;21mX"));
        QCOMPARE(screen.cell(0, 0).foreground, QColor(12, 34, 56)); QCOMPARE(screen.cell(0, 0).background, QColor(65, 43, 21));
        QVERIFY(screen.feed("\x1b[?25l\x1b[3;4H")); QVERIFY(!screen.cursorVisible()); QCOMPARE(screen.cursor(), QPoint(3, 2));
        QVERIFY(screen.feed("\x1b[?1049hALT")); QVERIFY(screen.alternate()); QCOMPARE(screen.historyLines(), 0);
        QVERIFY(screen.feed("\x1b[?1049l")); QVERIFY(!screen.alternate()); QVERIFY(screen.cell(0, 0).text == "X");
        QCOMPARE(screen.cursor(), QPoint(3, 2));
    }
    void terminalKeyboardImeAndCellResize() {
        TerminalScreen screen(4, 20); QVERIFY(screen.encodeKey(Qt::Key_Up) == "\x1b[A");
        QVERIFY(screen.encodeText(QString::fromUtf8("λ界")) == QString::fromUtf8("λ界").toUtf8());
        QVERIFY(screen.encodeText("c", Qt::ControlModifier) == QByteArray(1, '\3'));
        QVERIFY(screen.resizeCells(24, 80)); QCOMPARE(screen.cells(), QSize(80, 24));
        QVERIFY(!screen.resizeCells(0, 80)); QVERIFY(!screen.resizeCells(24, 513)); QCOMPARE(screen.cells(), QSize(80, 24));
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view;
        view.initializeTerminal(clipboard); view.setInputEnabled(true); QByteArray received;
        view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        QInputMethodEvent ime; ime.setCommitString(QString::fromUtf8("é界")); QCoreApplication::sendEvent(&view, &ime);
        QVERIFY(received == QString::fromUtf8("é界").toUtf8());
        view.resize(640, 480); view.show(); QTest::qWait(1);
        const auto size = view.screen()->cells(); QVERIFY(size.width() >= 1 && size.width() <= 512); QVERIFY(size.height() >= 1 && size.height() <= 256);
        QCOMPARE(clipboard->reads, 0); QCOMPARE(clipboard->writes, 0);
    }
    void terminalControlShortcutsIgnoreNativeEventText_data() {
        QTest::addColumn<int>("key"); QTest::addColumn<QString>("text"); QTest::addColumn<QByteArray>("expected");
        for (int i = 0; i < 26; ++i) {
            const auto letter = QString(QChar('a' + i)); const auto bytes = QByteArray(1, char(i + 1));
            QTest::newRow(qPrintable(letter + "-letter")) << int(Qt::Key_A + i) << letter << bytes;
            QTest::newRow(qPrintable(letter + "-control")) << int(Qt::Key_A + i) << QString(QChar(i + 1)) << bytes;
            QTest::newRow(qPrintable(letter + "-empty")) << int(Qt::Key_A + i) << QString() << bytes;
        }
        const std::pair<int, int> punctuation[] = {{Qt::Key_Space, 0}, {Qt::Key_At, 0}, {Qt::Key_BracketLeft, 27},
            {Qt::Key_Backslash, 28}, {Qt::Key_BracketRight, 29}, {Qt::Key_AsciiCircum, 30}, {Qt::Key_Underscore, 31}, {Qt::Key_Question, 127},
            {Qt::Key_2, 0}, {Qt::Key_3, 27}, {Qt::Key_4, 28}, {Qt::Key_5, 29}, {Qt::Key_6, 30}, {Qt::Key_7, 31}, {Qt::Key_8, 127}};
        for (const auto [key, byte] : punctuation) {
            QTest::newRow(qPrintable(QString("punctuation-%1").arg(key))) << key << QString() << QByteArray(1, char(byte));
        }
    }
    void terminalControlShortcutsIgnoreNativeEventText() {
        QFETCH(int, key); QFETCH(QString, text); QFETCH(QByteArray, expected);
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.initializeTerminal(clipboard); view.setInputEnabled(true);
        QByteArray received; view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        keyEvent(view, key, physicalControl(), text); QCOMPARE(received, expected);
        received.clear(); keyEvent(view, Qt::Key_B, physicalControl(), QString(QChar(2))); keyEvent(view, Qt::Key_C, Qt::NoModifier, "c");
        QCOMPARE(received, QByteArray("\x02" "c")); QCOMPARE(clipboard->reads, 0); QCOMPARE(clipboard->writes, 0);
        view.setInputEnabled(false); received.clear(); keyEvent(view, key, physicalControl(), text); QVERIFY(received.isEmpty());
    }
    void terminalMetaAndSpecialKeysPreserveApplicationModes() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.initializeTerminal(clipboard); view.setInputEnabled(true);
        QByteArray received; view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        for (const auto key : {Qt::Key_B, Qt::Key_F, Qt::Key_D, Qt::Key_T, Qt::Key_U, Qt::Key_L, Qt::Key_C}) {
            const auto letter = QString(QChar('a' + key - Qt::Key_A));
            for (const auto& text : {letter, QString(), QString("\x1b") + letter}) {
                received.clear(); keyEvent(view, key, Qt::AltModifier, text); QCOMPARE(received, QByteArray("\x1b") + letter.toUtf8());
            }
            received.clear(); keyEvent(view, key, Qt::AltModifier | physicalControl(), QString());
            QCOMPARE(received, QByteArray("\x1b") + QByteArray(1, char(key - Qt::Key_A + 1)));
        }
        received.clear(); keyEvent(view, Qt::Key_Space, Qt::ShiftModifier, " "); QCOMPARE(received, QByteArray(" "));
        received.clear(); keyEvent(view, Qt::Key_Space, Qt::ShiftModifier | Qt::AltModifier, " "); QCOMPARE(received, QByteArray("\x1b "));
        received.clear(); keyEvent(view, Qt::Key_ParenLeft, Qt::ShiftModifier, "("); QCOMPARE(received, QByteArray("("));
        received.clear(); keyEvent(view, Qt::Key_Backspace, Qt::AltModifier); QCOMPARE(received, QByteArray("\x1b\x7f"));
        received.clear(); keyEvent(view, Qt::Key_Return, Qt::ShiftModifier); QCOMPARE(received, QByteArray("\x1b[27;2;13~")); // the WinRM prompt relies on it
        received.clear(); keyEvent(view, Qt::Key_Return, Qt::AltModifier); QCOMPARE(received, QByteArray("\x1b\r"));
        received.clear(); keyEvent(view, Qt::Key_Up, Qt::NoModifier); QCOMPARE(received, QByteArray("\x1b[A"));
        QVERIFY(view.append("\x1b[?1h")); received.clear(); keyEvent(view, Qt::Key_Up, Qt::NoModifier); QCOMPARE(received, QByteArray("\x1bOA"));
        QVERIFY(view.append("\x1b[?1049h"));
        // xterm's application-cursor encodings; the modifier parameter is 1 + Shift 1, Alt 2, Control 4.
        const auto letter = [](char final) { return [final](int flags) { return flags ? "\x1b[1;" + QByteArray::number(flags + 1) + final : QByteArray("\x1bO") + final; }; };
        const auto tilde = [](int code) { return [code](int flags) { return "\x1b[" + QByteArray::number(code) + (flags ? ";" + QByteArray::number(flags + 1) : QByteArray()) + "~"; }; };
        const std::pair<int, std::function<QByteArray(int)>> keys[] = {{Qt::Key_Left, letter('D')}, {Qt::Key_Home, letter('H')}, {Qt::Key_End, letter('F')},
            {Qt::Key_Insert, tilde(2)}, {Qt::Key_Delete, tilde(3)}, {Qt::Key_PageUp, tilde(5)}, {Qt::Key_PageDown, tilde(6)}, {Qt::Key_F1, letter('P')}, {Qt::Key_F12, tilde(24)}};
        for (const auto& [key, expected] : keys) {
            for (int flags = 0; flags < 8; ++flags) {
                // These exact combinations are the documented local clipboard aliases.
                if (key == Qt::Key_Insert && flags == 1) continue;
#ifndef Q_OS_MACOS
                if (key == Qt::Key_Insert && flags == 4) continue;
#endif
                Qt::KeyboardModifiers qt;
                if (flags & 1) qt |= Qt::ShiftModifier;
                if (flags & 2) qt |= Qt::AltModifier;
                if (flags & 4) qt |= physicalControl();
                received.clear(); keyEvent(view, key, qt); QCOMPARE(received, expected(flags));
            }
        }
        received.clear(); QInputMethodEvent ime; ime.setCommitString(QString::fromUtf8("é界")); QApplication::sendEvent(&view, &ime);
        QCOMPARE(received, QString::fromUtf8("é界").toUtf8()); QCOMPARE(clipboard->reads, 0); QCOMPARE(clipboard->writes, 0);
    }
    void terminalTabAndBacktabNeverMoveFocus() {
        QWidget window; auto* layout = new QVBoxLayout(&window); layout->addWidget(new QLineEdit(&window));
        auto* view = new TerminalView(&window); layout->addWidget(view); layout->addWidget(new QLineEdit(&window));
        view->initializeTerminal(std::make_shared<FakeTerminalClipboard>()); view->setInputEnabled(true);
        QByteArray received; view->setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        QVERIFY(activateTerminal(window, *view)); QTest::keyClick(view, Qt::Key_Tab); QCOMPARE(received, QByteArray("\t")); QVERIFY(view->hasFocus());
        received.clear(); QTest::keyClick(view, Qt::Key_Backtab, Qt::ShiftModifier); QCOMPARE(received, QByteArray("\x1b[Z")); QVERIFY(view->hasFocus());
    }
    void terminalShortcutOverridePreservesRemoteInputAndLocalClipboard() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(800, 480); view.initializeTerminal(clipboard); view.setInputEnabled(true);
        QByteArray received; view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        int triggered = 0;
        for (int key = Qt::Key_A; key <= Qt::Key_Z; ++key) {
            auto* action = new QAction(&view); action->setShortcut(QKeySequence(int(physicalControl()) | key)); view.addAction(action);
            connect(action, &QAction::triggered, &view, [&] { ++triggered; });
        }
        QVERIFY(activateTerminal(view, view));
        for (int key = Qt::Key_A; key <= Qt::Key_Z; ++key) {
            QKeyEvent override(QEvent::ShortcutOverride, key, physicalControl()); override.ignore(); QApplication::sendEvent(&view, &override); QVERIFY(override.isAccepted());
            received.clear(); QTest::keyClick(&view, Qt::Key(key), physicalControl()); QCOMPARE(received, QByteArray(1, char(key - Qt::Key_A + 1)));
        }
        QCOMPARE(triggered, 0); QVERIFY(view.append("owned")); view.selectCells(QPoint(0, 0), QPoint(4, 0));
#ifdef Q_OS_MACOS
        const auto copyFlags = Qt::KeyboardModifiers(Qt::ControlModifier);
#else
        const auto copyFlags = Qt::ControlModifier | Qt::ShiftModifier;
#endif
        received.clear(); QTest::keyClick(&view, Qt::Key_C, copyFlags); QCOMPARE(clipboard->value, QString("owned")); QCOMPARE(clipboard->writes, 1); QVERIFY(received.isEmpty());
        clipboard->value = "paste"; QTest::keyClick(&view, Qt::Key_V, copyFlags); QCOMPARE(received, QByteArray("paste")); QCOMPARE(clipboard->reads, 1);
        received.clear(); QTest::keyClick(&view, Qt::Key_Insert, Qt::ShiftModifier); QCOMPARE(received, QByteArray("paste")); QCOMPARE(clipboard->reads, 2);
#ifndef Q_OS_MACOS
        received.clear(); QTest::keyClick(&view, Qt::Key_Insert, Qt::ControlModifier); QCOMPARE(clipboard->value, QString("owned")); QCOMPARE(clipboard->writes, 2); QVERIFY(received.isEmpty());
#endif
        const int writes = clipboard->writes;
        view.setInputEnabled(false); received.clear(); QTest::keyClick(&view, Qt::Key_V, copyFlags); QTest::keyClick(&view, Qt::Key_Insert, Qt::ShiftModifier);
        QCOMPARE(clipboard->reads, 2); QVERIFY(received.isEmpty());
        QTest::keyClick(&view, Qt::Key_C, copyFlags); QCOMPARE(clipboard->writes, writes + 1);
#ifdef Q_OS_MACOS
        QKeyEvent quit(QEvent::ShortcutOverride, Qt::Key_Q, Qt::ControlModifier); quit.ignore(); QApplication::sendEvent(&view, &quit); QVERIFY(!quit.isAccepted());
        view.setInputEnabled(true); QVERIFY(view.append("\x1b[?1049h"));
        for (const auto key : {Qt::Key_Home, Qt::Key_End}) {
            auto* action = new QAction(&view); action->setShortcut(QKeySequence(int(Qt::ControlModifier) | key)); view.addAction(action);
            connect(action, &QAction::triggered, &view, [&] { ++triggered; });
            QKeyEvent override(QEvent::ShortcutOverride, key, Qt::ControlModifier); override.ignore(); QApplication::sendEvent(&view, &override); QVERIFY(override.isAccepted());
            received.clear(); QTest::keyClick(&view, key, Qt::ControlModifier);
            QCOMPARE(received, key == Qt::Key_Home ? QByteArray("\x1b[1;6H") : QByteArray("\x1b[1;6F")); QCOMPARE(triggered, 0);
        }
#endif
    }
    void terminalSelectionAndScrollbackShortcutsStayLocal() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 140); view.initializeTerminal(clipboard); view.setInputEnabled(true);
        QByteArray received; view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        QVERIFY(activateTerminal(view, view));
        for (int line = 0; line < 40; ++line) QVERIFY(view.append(QByteArray("owned-") + QByteArray::number(line) + "\r\n"));
        auto* scroll = view.findChild<QScrollBar*>(); QVERIFY(scroll && scroll->maximum() > 0);
#ifdef Q_OS_MACOS
        const auto selectFlags = Qt::KeyboardModifiers(Qt::ControlModifier);
        const auto endFlags = Qt::KeyboardModifiers(Qt::ControlModifier);
#else
        const auto selectFlags = Qt::ControlModifier | Qt::ShiftModifier;
        const auto endFlags = Qt::ControlModifier | Qt::ShiftModifier;
#endif
        QTest::keyClick(&view, Qt::Key_A, selectFlags); QCOMPARE(clipboard->writes, 0); QVERIFY(view.copySelection());
        QVERIFY(clipboard->value.contains("owned-0")); QVERIFY(clipboard->value.contains("owned-39"));
        QTest::keyClick(&view, Qt::Key_Home, endFlags); QCOMPARE(scroll->value(), 0);
        QTest::keyClick(&view, Qt::Key_End, endFlags); QCOMPARE(scroll->value(), scroll->maximum());
        QTest::keyClick(&view, Qt::Key_PageUp, Qt::ShiftModifier); QVERIFY(scroll->value() < scroll->maximum());
        QTest::keyClick(&view, Qt::Key_PageDown, Qt::ShiftModifier); QCOMPARE(scroll->value(), scroll->maximum()); QVERIFY(received.isEmpty());
        QVERIFY(view.append("\x1b[?1049h")); QTest::keyClick(&view, Qt::Key_PageUp, Qt::ShiftModifier); QCOMPARE(received, QByteArray("\x1b[5;2~"));
        QCOMPARE(clipboard->reads, 0); QCOMPARE(clipboard->writes, 1);
    }
    void terminalScrollbarShowsAndInputReturnsToPrompt() {
        // SSH initializes after the pane is visible; the scrollbar must still appear.
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 140);
        QByteArray received; view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        QVERIFY(activateTerminal(view, view)); view.initializeTerminal(clipboard); view.setInputEnabled(true);
        auto* scroll = view.findChild<QScrollBar*>(); QVERIFY(scroll); QVERIFY(scroll->isVisible());
        QVERIFY(populate(view, 0, 39)); QVERIFY(scroll->maximum() > 0);
        QTest::keyClick(&view, Qt::Key_PageUp, Qt::ShiftModifier); QVERIFY(scroll->value() < scroll->maximum());
        QTest::keyClick(&view, Qt::Key_X, Qt::NoModifier, 'x'); QCOMPARE(received, QByteArray("x")); QCOMPARE(scroll->value(), scroll->maximum());
        // Ctrl+L drops retained history as well as sending form feed.
        QTest::keyClick(&view, Qt::Key_PageUp, Qt::ShiftModifier); received.clear();
        keyEvent(view, Qt::Key_L, physicalControl(), "\x0c"); QCOMPARE(received, QByteArray("\x0c"));
        QCOMPARE(view.screen()->historyLines(), 0); QCOMPARE(scroll->maximum(), 0); QCOMPARE(scroll->value(), 0);
        // Full-screen programs keep Ctrl+L as redraw.
        QVERIFY(populate(view, 40, 79)); const int history = view.screen()->historyLines(); QVERIFY(history > 0);
        QVERIFY(view.append("\x1b[?1049h")); keyEvent(view, Qt::Key_L, physicalControl(), "\x0c");
        QVERIFY(view.append("\x1b[?1049l")); QCOMPARE(view.screen()->historyLines(), history);
    }
    void terminalTypingEndsScrollGestureSoMomentumCannotPullViewUp() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 140);
        QByteArray received; view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        QVERIFY(activateTerminal(view, view)); view.initializeTerminal(clipboard); view.setInputEnabled(true);
        auto* scroll = view.findChild<QScrollBar*>(); QVERIFY(populate(view, 0, 79));
        const QPoint centre(100, 50); const int row = cellSize(view).height();
        // A trackpad flick upward: fingers down, moving, then lifted with momentum still arriving.
        wheel(view, centre, {0, row * 4}, {0, 120}, Qt::ScrollBegin);
        wheel(view, centre, {0, row * 4}, {0, 120}, Qt::ScrollUpdate); QVERIFY(scroll->value() < scroll->maximum());
        QTest::keyClick(&view, Qt::Key_X, Qt::NoModifier, 'x'); QCOMPARE(scroll->value(), scroll->maximum());
        for (int i = 0; i < 5; ++i) wheel(view, centre, {0, row * 3}, {0, 90}, Qt::ScrollMomentum);
        wheel(view, centre, {0, row}, {0, 30}, Qt::ScrollUpdate); wheel(view, centre, {0, 0}, {0, 0}, Qt::ScrollEnd);
        QCOMPARE(scroll->value(), scroll->maximum());
        // The echo and further output keep the prompt in view.
        QVERIFY(view.append("x\r\nowned-output\r\n")); QCOMPARE(scroll->value(), scroll->maximum());
        // A new gesture, or a mouse wheel notch, scrolls normally again.
        wheel(view, centre, {0, row * 2}, {0, 120}, Qt::ScrollBegin); QVERIFY(scroll->value() < scroll->maximum());
        wheel(view, centre, {0, 0}, {0, 0}, Qt::ScrollEnd);
        QTest::keyClick(&view, Qt::Key_Y, Qt::NoModifier, 'y'); QCOMPARE(scroll->value(), scroll->maximum());
        wheel(view, centre, {}, {0, 120}); QVERIFY(scroll->value() < scroll->maximum());
    }
    void terminalDragSelectionSpansVisibleRows() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 180); view.initializeTerminal(clipboard);
        QByteArray received; view.setInputEnabled(true); view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        QVERIFY(activateTerminal(view, view)); QVERIFY(view.append(QString::fromUtf8("alpha\r\nbeta 界é\r\ngamma").toUtf8()));
        for (const bool reverse : {false, true}) {
            const auto first = cellPosition(view, 2, 0), last = cellPosition(view, 3, 2);
            QTest::mousePress(&view, Qt::LeftButton, Qt::NoModifier, reverse ? last : first); dragMove(view, reverse ? first : last);
            QTest::mouseRelease(&view, Qt::LeftButton, Qt::NoModifier, reverse ? first : last);
            const int writes = clipboard->writes; QVERIFY(view.copySelection()); QCOMPARE(clipboard->writes, writes + 1);
            QCOMPARE(clipboard->value, QString::fromUtf8("pha\nbeta 界é\ngamm"));
        }
        QTest::mousePress(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 1, 1)); dragMove(view, cellPosition(view, 3, 2));
        QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, QString::fromUtf8("eta 界é\ngamm"));
        dragMove(view, cellPosition(view, 2, 0)); QTest::mouseRelease(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 2, 0));
        view.setInputEnabled(false); QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, QString("pha\nbe"));
        view.selectCells(QPoint(6, 1), QPoint(6, 1)); QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, QString::fromUtf8("界"));
        QCOMPARE(clipboard->reads, 0); QVERIFY(received.isEmpty());
    }
    void terminalWheelAndTrackpadExtendActiveSelection() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 180); view.initializeTerminal(clipboard);
        QVERIFY(activateTerminal(view, view)); QVERIFY(populate(view)); auto* scroll = view.findChild<QScrollBar*>(); scroll->setValue(10);
        QTest::mousePress(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 9, 3)); const auto pointer = cellPosition(view, 0, 2); dragMove(view, pointer);
        wheel(view, pointer, {}, QPoint(0, 120)); QCOMPARE(scroll->value(), 7); QCOMPARE(clipboard->writes, 0);
        QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, ownedRange(9, 13));
        const int height = cellSize(view).height(); wheel(view, pointer, QPoint(0, height - 1), {}, Qt::ScrollBegin); QCOMPARE(scroll->value(), 7);
        wheel(view, pointer, QPoint(0, 1), {}, Qt::ScrollUpdate); QCOMPARE(scroll->value(), 6);
        QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, ownedRange(8, 13));
        wheel(view, pointer, QPoint(0, height), QPoint(0, 120), Qt::ScrollUpdate); QCOMPARE(scroll->value(), 5);
        wheel(view, pointer, QPoint(30, 0), QPoint(120, 0), Qt::ScrollUpdate); QCOMPARE(scroll->value(), 5);
        wheel(view, pointer, {}, {}, Qt::ScrollEnd);
        wheel(view, pointer, {}, QPoint(0, 20)); QCOMPARE(scroll->value(), 5);
        wheel(view, pointer, {}, QPoint(0, 20)); QCOMPARE(scroll->value(), 4);
        QTest::mouseRelease(&view, Qt::LeftButton, Qt::NoModifier, pointer); QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, ownedRange(6, 13));
        const auto selected = clipboard->value; wheel(view, pointer, {}, QPoint(0, 120)); QCOMPARE(scroll->value(), 1);
        QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, selected); QCOMPARE(clipboard->reads, 0);
    }
    void terminalEdgeDragAutoScrollsThroughHistory() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 180); view.initializeTerminal(clipboard);
        QVERIFY(activateTerminal(view, view)); QVERIFY(populate(view)); auto* scroll = view.findChild<QScrollBar*>(); scroll->setValue(20);
        QTest::mousePress(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 9, 3)); const int height = cellSize(view).height();
        dragMove(view, QPoint(1, -3 * height)); QTRY_COMPARE_WITH_TIMEOUT(scroll->value(), 0, 3000);
        auto* timer = view.findChild<QTimer*>("terminalSelectionScroll"); QVERIFY(timer); QVERIFY(!timer->isActive());
        QCOMPARE(clipboard->writes, 0); QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, ownedRange(0, 23));
        dragMove(view, QPoint(cellPosition(view, view.screen()->cells().width() - 1, 0).x(), (view.screen()->cells().height() + 3) * height));
        QTRY_COMPARE_WITH_TIMEOUT(scroll->value(), scroll->maximum(), 3000); QVERIFY(!timer->isActive());
        QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, ownedLine(23).mid(9) + '\n' + ownedRange(24, 79) + '\n');
        QTest::mouseRelease(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 0, 3));
        scroll->setValue(20); QTest::mousePress(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 9, 3));
        dragMove(view, QPoint(1, -height)); QTRY_VERIFY(scroll->value() < 20); dragMove(view, cellPosition(view, 0, 2));
        QVERIFY(!timer->isActive()); const int stopped = scroll->value(); QTest::qWait(160); QCOMPARE(scroll->value(), stopped);
        QTest::mouseRelease(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 0, 2)); QCOMPARE(clipboard->reads, 0);
    }
    void terminalDragAutoScrollStopsOnLifecycleEvents_data() {
        QTest::addColumn<int>("reason"); const char* names[] = {"release", "buttons-lost", "ungrab", "focus", "deactivate", "hide", "resize", "destroy"};
        for (int reason = 0; reason < 8; ++reason) QTest::newRow(names[reason]) << reason;
    }
    void terminalDragAutoScrollStopsOnLifecycleEvents() {
        QFETCH(int, reason); auto clipboard = std::make_shared<FakeTerminalClipboard>(); auto view = std::make_unique<TerminalView>();
        view->resize(600, 180); view->initializeTerminal(clipboard); QVERIFY(activateTerminal(*view, *view)); QVERIFY(populate(*view));
        auto* scroll = view->findChild<QScrollBar*>(); scroll->setValue(30);
        QTest::mousePress(view.get(), Qt::LeftButton, Qt::NoModifier, cellPosition(*view, 9, 3)); dragMove(*view, QPoint(1, -1));
        auto* timer = view->findChild<QTimer*>("terminalSelectionScroll"); QVERIFY(timer); QVERIFY(timer->isActive());
        if (reason == 7) { QPointer<QTimer> owned = timer; view.reset(); QVERIFY(owned.isNull()); QTest::qWait(100); return; }
        if (reason == 0) QTest::mouseRelease(view.get(), Qt::LeftButton, Qt::NoModifier, QPoint(1, -1));
        else if (reason == 1) dragMove(*view, QPoint(1, -1), Qt::NoButton);
        else if (reason == 5) view->hide();
        else if (reason == 6) view->resize(600, 220);
        else if (reason == 3) { QFocusEvent event(QEvent::FocusOut); QApplication::sendEvent(view.get(), &event); }
        else {
            QEvent event(reason == 2 ? QEvent::UngrabMouse : QEvent::WindowDeactivate); QApplication::sendEvent(view.get(), &event);
        }
        QVERIFY(!timer->isActive()); const int stopped = scroll->value(); QTest::qWait(160); QCOMPARE(scroll->value(), stopped);
        QTest::mouseRelease(view.get(), Qt::LeftButton, Qt::NoModifier, QPoint(1, -1)); QCOMPARE(clipboard->reads, 0); QCOMPARE(clipboard->writes, 0);
    }
    void terminalHistorySelectionKeepsStableAnchors() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 180); view.initializeTerminal(clipboard);
        QVERIFY(activateTerminal(view, view)); QVERIFY(populate(view)); auto* scroll = view.findChild<QScrollBar*>(); scroll->setValue(10);
        view.selectCells(QPoint(0, 10), QPoint(9, 12)); QVERIFY(view.append("\x1b[?25l\x1b[1;1H"));
        QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, ownedRange(10, 12));
        QVERIFY(view.append("\x1b[999;1H")); QVERIFY(populate(view, 80, 99)); QCOMPARE(scroll->value(), 10);
        QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, ownedRange(10, 12));
        QVERIFY(populate(view, 100, 11099)); QVERIFY(view.screen()->firstLine() > 12); QCOMPARE(scroll->value(), 0);
        QVERIFY(!view.copySelection()); QVERIFY(view.screen()->historyLines() <= 11000); QVERIFY(view.screen()->historyBytes() <= 17 * 1024 * 1024);
        // Old lines go in blocks, so read back far enough that the next one keeps the selection.
        const auto base = view.screen()->firstLine(); scroll->setValue(5000); view.selectCells(QPoint(0, 5000), QPoint(9, 5002));
        QVERIFY(view.copySelection()); const auto retained = clipboard->value; int next = 11100;
        while (view.screen()->firstLine() == base && next < 13000) { QVERIFY(populate(view, next, next)); ++next; }
        const int pruned = int(view.screen()->firstLine() - base); QVERIFY(pruned > 0 && pruned < 5000);
        QCOMPARE(scroll->value(), 5000 - pruned); QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, retained);
        scroll->setValue(scroll->maximum()); QVERIFY(populate(view, 11103, 11105)); QCOMPARE(scroll->value(), scroll->maximum());
    }
    void terminalSelectionInvalidatesOnContentAndBufferChanges() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 180); view.initializeTerminal(clipboard);
        QVERIFY(activateTerminal(view, view)); QVERIFY(view.append("alpha")); view.selectCells(QPoint(0, 0), QPoint(4, 0));
        QVERIFY(view.append("\x1b[?25l\x1b[1;1H")); QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, QString("alpha"));
        auto appearance = view.appearance(); appearance.selectionBackground = QColor("#123456"); QVERIFY(view.setAppearance(appearance));
        QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, QString("alpha"));
        // Output elsewhere, or a redraw of the same text, leaves the selection alone.
        QVERIFY(view.append("\x1b[2;1Hstatus\x1b[1;1Halpha\x1b[1;1H")); QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, QString("alpha"));
        QVERIFY(view.append("X")); QVERIFY(!view.copySelection());
        QVERIFY(populate(view)); view.selectCells(QPoint(0, 0), QPoint(9, 2)); QVERIFY(view.append("\x1b[?1049h")); QVERIFY(view.append("\x1b[?1049l")); QVERIFY(!view.copySelection());
        view.selectCells(QPoint(0, 0), QPoint(9, 2)); QVERIFY(view.append("\x1b[3J")); QVERIFY(!view.copySelection());
        view.selectCells(QPoint(0, 0), QPoint(4, 0)); view.resize(600, 220); QVERIFY(!view.copySelection());
        view.selectCells(QPoint(0, 0), QPoint(4, 0)); keyEvent(view, Qt::Key_Plus, Qt::ControlModifier); QVERIFY(!view.copySelection());
        QCOMPARE(clipboard->reads, 0);
    }
    void terminalDragSelectionRemainsLocalAndSessionScoped() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view, other; view.resize(600, 180); view.initializeTerminal(clipboard);
        other.initializeTerminal(clipboard); QVERIFY(other.append("other-owned")); const auto otherSize = other.screen()->cells();
        other.selectCells(QPoint(0, 0), QPoint(10, 0)); QByteArray received; view.setInputEnabled(true);
        view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; }); QVERIFY(activateTerminal(view, view)); QVERIFY(populate(view));
        auto* scroll = view.findChild<QScrollBar*>(); scroll->setValue(10); QTest::mousePress(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 9, 3));
        dragMove(view, cellPosition(view, 0, 2)); wheel(view, cellPosition(view, 0, 2), {}, QPoint(0, 120));
        QTest::mouseRelease(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 0, 2));
        QVERIFY(received.isEmpty()); QCOMPARE(clipboard->reads, 0); QCOMPARE(clipboard->writes, 0); QCOMPARE(other.screen()->cells(), otherSize);
        QVERIFY(other.copySelection()); QCOMPARE(clipboard->value, QString("other-owned"));
        view.setInputEnabled(false); QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, ownedRange(9, 13));
        QVERIFY(view.append("\x1b[?1049h\x1b[HALT\r\nSECOND")); QCOMPARE(scroll->maximum(), 0);
        QTest::mousePress(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 0, 0)); dragMove(view, QPoint(1, -1));
        auto* timer = view.findChild<QTimer*>("terminalSelectionScroll"); QVERIFY(timer); QVERIFY(!timer->isActive());
        dragMove(view, cellPosition(view, 5, 1)); QTest::mouseRelease(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 5, 1));
        QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, QString("ALT\nSECOND")); QVERIFY(received.isEmpty()); QCOMPARE(clipboard->reads, 0);
    }
    void terminalResizeRewrapsLinesAndKeepsScrolledText() {
        TerminalScreen screen(4, 20); QVERIFY(screen.feed("0123456789abcdefghijKLMNO\r\nend"));
        QCOMPARE(screen.lineText(0), QString("0123456789abcdefghij")); QCOMPARE(screen.lineText(1), QString("KLMNO"));
        QVERIFY(screen.resizeCells(4, 40)); QCOMPARE(screen.lineText(0), QString("0123456789abcdefghijKLMNO")); QCOMPARE(screen.lineText(1), QString("end"));
        QVERIFY(screen.resizeCells(4, 10)); QCOMPARE(screen.lineText(2), QString("KLMNO")); QCOMPARE(screen.lineText(3), QString("end")); QCOMPARE(screen.cursor(), QPoint(3, 3));
        // The alternate screen is redrawn by its program instead, and the primary rewraps behind it.
        QVERIFY(screen.feed("\x1b[?1049h\x1b[Habcdefghij")); QVERIFY(screen.resizeCells(4, 40)); QCOMPARE(screen.lineText(0), QString("abcdefghij"));
        QVERIFY(screen.feed("\x1b[?1049l")); QCOMPARE(screen.lineText(0), QString("0123456789abcdefghijKLMNO"));
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 180); view.initializeTerminal(clipboard); QVERIFY(activateTerminal(view, view));
        for (int line = 0; line < 60; ++line) QVERIFY(view.append((ownedLine(line) + QString(60, 'x') + "\r\n").toUtf8()));
        auto* scroll = view.findChild<QScrollBar*>(); const int columns = view.screen()->cells().width(); int top = 0;
        while (!view.screen()->lineText(top).startsWith("owned-0020")) ++top;
        scroll->setValue(top); QVERIFY(scroll->value() < scroll->maximum()); view.resize(300, 180); QTRY_VERIFY(view.screen()->cells().width() < columns);
        QVERIFY(view.screen()->lineText(scroll->value()).startsWith("owned-0020")); scroll->setValue(scroll->maximum()); view.resize(600, 180); QTRY_COMPARE(scroll->value(), scroll->maximum());
    }
    void terminalRemoteColumnModeCannotResizeTheGrid() {
        TerminalScreen screen(4, 20); QVERIFY(screen.feed("\x1b[?40h\x1b[?3h" + QByteArray(30, 'x'))); QCOMPARE(screen.cells(), QSize(20, 4));
        QCOMPARE(screen.lineText(0), QString(20, 'x')); QCOMPARE(int(screen.lineCells(0).size()), 20);
        QVERIFY(screen.feed("\x1b[?3l\x1b[HA")); QCOMPARE(screen.lineText(0), QString("A")); int line = 400; QVERIFY(screen.resizeCells(2, 10, {}, &line)); QVERIFY(line < screen.historyLines() + 2);
    }
    void terminalSynchronizedOutputAppearsAtOnce() {
        TerminalScreen screen(4, 20); QSignalSpy changes(&screen, &TerminalScreen::changed);
        QVERIFY(screen.feed("\x1b[?2026hhalf")); QVERIFY(screen.feed(" drawn")); QCOMPARE(changes.size(), 0);
        QVERIFY(screen.feed("\x1b[?2026l")); QCOMPARE(changes.size(), 1); QTest::qWait(1100); QCOMPARE(changes.size(), 1);
        // A program that never finishes cannot freeze the view.
        QVERIFY(screen.feed("\x1b[?2026hstuck")); QCOMPARE(changes.size(), 1); QTRY_COMPARE_WITH_TIMEOUT(changes.size(), 2, 3000);
    }
    void terminalEnhancedKeyboardFollowsTheProgram() {
        TerminalView view; view.initializeTerminal(std::make_shared<FakeTerminalClipboard>()); view.setInputEnabled(true);
        QByteArray received; view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        const auto release = [&](int key, const QString& text) { QKeyEvent event(QEvent::KeyRelease, key, Qt::NoModifier, text); QApplication::sendEvent(&view, &event); };
        keyEvent(view, Qt::Key_Escape, Qt::NoModifier, "\x1b"); release(Qt::Key_Escape, "\x1b"); QCOMPARE(received, QByteArray("\x1b"));
        QVERIFY(view.append("\x1b[>1u")); QVERIFY(view.screen()->enhancedKeyboard()); received.clear();
        keyEvent(view, Qt::Key_Escape, Qt::NoModifier, "\x1b"); QCOMPARE(received, QByteArray("\x1b[27u")); received.clear();
        keyEvent(view, Qt::Key_C, physicalControl(), "\x03"); QCOMPARE(received, QByteArray("\x1b[99;5u")); received.clear();
        keyEvent(view, Qt::Key_B, Qt::AltModifier, QString::fromUtf8("∫")); QCOMPARE(received, QByteArray("\x1b[98;3u")); received.clear();
        keyEvent(view, Qt::Key_A, Qt::ShiftModifier, "A"); keyEvent(view, Qt::Key_Space, Qt::NoModifier, " "); release(Qt::Key_A, "a"); QCOMPARE(received, QByteArray("A ")); received.clear();
        QVERIFY(view.append("\x1b[>3u")); keyEvent(view, Qt::Key_Up, Qt::NoModifier); release(Qt::Key_Up, {}); QCOMPARE(received, QByteArray("\x1b[1;1:1A\x1b[1;1:3A"));
        QVERIFY(view.append("\x1b[<2u")); QVERIFY(!view.screen()->enhancedKeyboard()); received.clear(); keyEvent(view, Qt::Key_C, physicalControl(), "\x03"); QCOMPARE(received, QByteArray("\x03"));
    }
    void terminalScrollbackAndDrainAreBounded() {
        TerminalScreen screen(2, 512);
        for (int i = 0; i < 11000; ++i) QVERIFY(screen.feed("owned line\r\n"));
        QVERIFY(screen.historyLines() > 0); QVERIFY(screen.historyLines() <= 11000);
        QVERIFY(screen.historyBytes() <= 17 * 1024 * 1024); QVERIFY(screen.firstLine() > 0);
        QVERIFY(!screen.feed(QByteArray(128 * 1024 + 1, 'x')));
        const auto history = screen.historyLines(); QVERIFY(screen.feed("\x1b[?1049h"));
        for (int i = 0; i < 10; ++i) QVERIFY(screen.feed("alternate\r\n"));
        QCOMPARE(screen.historyLines(), 0); QVERIFY(screen.feed("\x1b[?1049l")); QCOMPARE(screen.historyLines(), history);
    }
    void terminalOutputIsNeverDroppedUnderBackpressure() {
        TerminalScreen screen(4, 40); QByteArray expected;
        for (int i = 0; i < 1000; ++i) {
            const auto packet = QString("owned-%1\r\n").arg(i).toUtf8(); expected += packet; QVERIFY(screen.feed(packet));
        }
        QString all; for (int line = 0; line < screen.historyLines() + screen.cells().height(); ++line) all += screen.lineText(line) + '\n';
        QVERIFY(all.contains("owned-0")); QVERIFY(all.contains("owned-999"));
    }
    void terminalSelectionAndExplicitCopyPasteUseFakeEndpoint() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.initializeTerminal(clipboard);
        QVERIFY(view.append("owned visible text")); view.selectCells(QPoint(0, 0), QPoint(4, 0));
        QCOMPARE(clipboard->reads, 0); QCOMPARE(clipboard->writes, 0);
        QVERIFY(view.copySelection()); QCOMPARE(clipboard->writes, 1); QVERIFY(clipboard->value == "owned");
        QVERIFY(!view.pasteClipboard()); QCOMPARE(clipboard->reads, 0);
        view.setInputEnabled(true); QByteArray accepted; view.setInputSink([&](const QByteArray& bytes) { accepted += bytes; return true; });
        clipboard->value = QString::fromUtf8("explicit λ paste\n"); QVERIFY(view.pasteClipboard());
        QTRY_VERIFY(accepted == clipboard->value.toUtf8()); QCOMPARE(clipboard->reads, 1);
        view.setInputEnabled(false); QVERIFY(view.copySelection()); QCOMPARE(clipboard->writes, 2);
    }
    void terminalBracketedPasteAndInactiveInput() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.initializeTerminal(clipboard);
        QVERIFY(view.append("\x1b[?2004h")); view.setInputEnabled(true); QByteArray accepted; bool credit = false;
        view.setInputSink([&](const QByteArray& bytes) { if (!credit) return false; accepted += bytes; return true; });
        clipboard->value = QString(40000, 'p'); QVERIFY(view.pasteClipboard()); QTest::qWait(15); QVERIFY(accepted.isEmpty());
        credit = true; QTRY_COMPARE(accepted.size(), 40012); QVERIFY(accepted.startsWith("\x1b[200~")); QVERIFY(accepted.endsWith("\x1b[201~"));
        view.setInputEnabled(false); QTest::keyClick(&view, Qt::Key_A); QVERIFY(!view.pasteClipboard()); QCOMPARE(accepted.size(), 40012);
        view.setInputEnabled(true); clipboard->value = QString(1024 * 1024 + 1, 'x'); QVERIFY(!view.pasteClipboard()); QCOMPARE(accepted.size(), 40012);
    }
    void terminalMouseReportsReachTrackingProgramsOnly() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 180); view.initializeTerminal(clipboard); view.setInputEnabled(true);
        QByteArray received; view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        QVERIFY(activateTerminal(view, view)); QVERIFY(view.append("alpha beta"));
        const auto click = [&](Qt::MouseButton button, Qt::KeyboardModifiers flags = Qt::NoModifier) {
            received.clear(); QTest::mousePress(&view, button, flags, cellPosition(view, 2, 1)); QTest::mouseRelease(&view, button, flags, cellPosition(view, 4, 1));
        };
        click(Qt::LeftButton); QVERIFY(received.isEmpty());
        QVERIFY(view.append("\x1b[?1000h\x1b[?1006h"));
        click(Qt::LeftButton); QCOMPARE(received, QByteArray("\x1b[<0;3;2M\x1b[<0;5;2m"));
        click(Qt::MiddleButton); QCOMPARE(received, QByteArray("\x1b[<1;3;2M\x1b[<1;5;2m"));
        click(Qt::RightButton); QCOMPARE(received, QByteArray("\x1b[<2;3;2M\x1b[<2;5;2m"));
        click(Qt::LeftButton, physicalControl()); QCOMPARE(received, QByteArray("\x1b[<16;3;2M\x1b[<16;5;2m"));
        // The second press of a double click is reported too.
        received.clear(); QTest::mouseDClick(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 0, 0));
        QTest::mouseRelease(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 0, 0)); QCOMPARE(received, QByteArray("\x1b[<0;1;1M\x1b[<0;1;1m"));
        // Shift selects locally.
        received.clear(); QTest::mousePress(&view, Qt::LeftButton, Qt::ShiftModifier, cellPosition(view, 0, 0)); dragMove(view, cellPosition(view, 4, 0));
        QTest::mouseRelease(&view, Qt::LeftButton, Qt::ShiftModifier, cellPosition(view, 4, 0));
        QVERIFY(received.isEmpty()); QVERIFY(view.copySelection()); QCOMPARE(clipboard->value, QString("alpha"));
        // Click tracking has no motion; drag tracking reports each new cell once; any-motion needs no button.
        received.clear(); QTest::mousePress(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 0, 0)); received.clear();
        dragMove(view, cellPosition(view, 1, 0)); QVERIFY(received.isEmpty()); QTest::mouseRelease(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 1, 0));
        QVERIFY(view.append("\x1b[?1002h")); QTest::mousePress(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 0, 0)); received.clear();
        dragMove(view, cellPosition(view, 1, 0)); dragMove(view, cellPosition(view, 1, 0) + QPoint(1, 0)); QCOMPARE(received, QByteArray("\x1b[<32;2;1M"));
        // A lost grab still releases the button remotely, once.
        received.clear(); QEvent ungrab(QEvent::UngrabMouse); QApplication::sendEvent(&view, &ungrab); QCOMPARE(received, QByteArray("\x1b[<0;2;1m"));
        received.clear(); QTest::mouseRelease(&view, Qt::LeftButton, Qt::NoModifier, cellPosition(view, 1, 0)); QVERIFY(received.isEmpty());
        QVERIFY(view.append("\x1b[?1003h")); received.clear(); dragMove(view, cellPosition(view, 6, 1), Qt::NoButton); QCOMPARE(received, QByteArray("\x1b[<35;7;2M"));
        view.setInputEnabled(false); click(Qt::LeftButton); QVERIFY(received.isEmpty()); view.setInputEnabled(true);
        QVERIFY(view.append("\x1b[?1003l\x1b[?1002l\x1b[?1000l")); click(Qt::LeftButton); QVERIFY(received.isEmpty());
        QCOMPARE(clipboard->reads, 0);
    }
    void terminalWheelReachesFullScreenPrograms() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 180); view.initializeTerminal(clipboard); view.setInputEnabled(true);
        QByteArray received; view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; });
        QVERIFY(activateTerminal(view, view)); QVERIFY(populate(view)); auto* scroll = view.findChild<QScrollBar*>(); const auto pointer = cellPosition(view, 2, 1);
        const int height = cellSize(view).height();
        wheel(view, pointer, {}, QPoint(0, 120)); QVERIFY(received.isEmpty()); QCOMPARE(scroll->value(), scroll->maximum() - 3);
        // Scrollback is local, so a click there is too, even while a program tracks the mouse.
        QVERIFY(view.append("\x1b[?1000h\x1b[?1006h")); QTest::mouseClick(&view, Qt::LeftButton, Qt::NoModifier, pointer); QVERIFY(received.isEmpty());
        scroll->setValue(scroll->maximum()); wheel(view, pointer, {}, QPoint(0, 120)); QCOMPARE(received, QByteArray("\x1b[<64;3;2M")); QCOMPARE(scroll->value(), scroll->maximum());
        received.clear(); wheel(view, pointer, {}, QPoint(0, -120)); QCOMPARE(received, QByteArray("\x1b[<65;3;2M"));
        QVERIFY(view.append("\x1b[?1000l\x1b[?1049h")); received.clear(); wheel(view, pointer, {}, QPoint(0, 120)); QCOMPARE(received, QByteArray("\x1b[A\x1b[A\x1b[A"));
        QVERIFY(view.append("\x1b[?1h")); received.clear(); wheel(view, pointer, QPoint(0, -height), {}, Qt::ScrollUpdate); QCOMPARE(received, QByteArray("\x1bOB"));
        // One event cannot flood the remote program, and a paste in progress is never split.
        received.clear(); wheel(view, pointer, QPoint(0, -height * 5000), {}, Qt::ScrollUpdate); QCOMPARE(received.size(), 150);
        view.setInputEnabled(false); received.clear(); wheel(view, pointer, {}, QPoint(0, 120)); QVERIFY(received.isEmpty());
        view.setInputEnabled(true); QVERIFY(view.append("\x1b[?1000h\x1b[?2004h")); bool credit = false; received.clear();
        view.setInputSink([&](const QByteArray& bytes) { if (!credit) return false; received += bytes; return true; });
        clipboard->value = "paste"; QVERIFY(view.pasteClipboard()); credit = true; QTest::mouseClick(&view, Qt::LeftButton, Qt::NoModifier, pointer);
        QTRY_COMPARE(received, QByteArray("\x1b[200~paste\x1b[201~"));
    }
    void terminalTitleAndBellAreBoundedSignals() {
        TerminalView view; view.initializeTerminal(std::make_shared<FakeTerminalClipboard>());
        QSignalSpy titles(&view, &TerminalView::titleChanged), bells(&view, &TerminalView::bell);
        QVERIFY(view.append("\x1b]0;user@ho")); QCOMPARE(titles.size(), 0); QVERIFY(view.append("st: ~\x07")); QCOMPARE(titles.takeFirst().first().toString(), QString("user@host: ~"));
        QVERIFY(view.append(QString::fromUtf8("\x1b]2;λ <b>x</b>\x1b\\").toUtf8())); QCOMPARE(titles.takeFirst().first().toString(), QString::fromUtf8("λ <b>x</b>"));
        QVERIFY(view.append("\x1b]2;" + QByteArray(1000, 'x') + "\x07")); QCOMPARE(titles.takeFirst().first().toString(), QString(256, 'x'));
        QCOMPARE(bells.size(), 0); QVERIFY(view.append(QByteArray(1000, '\7'))); QCOMPARE(bells.size(), 1);
        QVERIFY(view.windowTitle().isEmpty());
    }
    void terminalOscClipboardAndLocalActionsNeverTouchHost() {
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.initializeTerminal(clipboard);
        QVERIFY(view.append("\x1b]52;c;c3ludGhldGlj\7\x1b]52;c;?\7\x1b]0;ignored-title\7\x1b]8;;file:///owned/no-open\7owned\x1b]8;;\7"));
        QVERIFY(view.append("\x1bP+qowned-no-exec\x1b\\")); QCOMPARE(clipboard->reads, 0); QCOMPARE(clipboard->writes, 0);
        QVERIFY(view.windowTitle().isEmpty()); QVERIFY(view.screen()->lineText(0).contains("owned"));
        QTest::qWait(50); QCOMPARE(clipboard->writes, 0);
    }
    void terminalRemoteCopyNeedsPermissionFocusAndConnection() {
        const auto copy = [](const QByteArray& text, const QByteArray& target = "c") { return "\x1b]52;" + target + ";" + text.toBase64() + "\7"; };
        auto clipboard = std::make_shared<FakeTerminalClipboard>(); TerminalView view; view.resize(600, 180); view.setRemoteCopyAllowed(true);
        view.initializeTerminal(clipboard); view.setInputEnabled(true); QByteArray received;
        view.setInputSink([&](const QByteArray& bytes) { received += bytes; return true; }); QVERIFY(activateTerminal(view, view));
        const auto refused = [&](const QByteArray& bytes) { const int before = clipboard->writes; const bool fed = view.append(bytes); QTest::qWait(50); return fed && clipboard->writes == before; };
        // The transport delivers long sequences in parts.
        const auto feedParts = [&](const QByteArray& bytes) { bool fed = true; for (qsizetype at = 0; at < bytes.size(); at += 32768) fed = view.append(bytes.mid(at, 32768)) && fed; return fed; };
        const auto text = QString::fromUtf8("line λ\n\tnext"); received.clear();
        QVERIFY(view.append(copy(text.toUtf8()))); QTRY_COMPARE(clipboard->value, text); QCOMPARE(clipboard->writes, 1);
        // A flood reaches the clipboard once, with the last text.
        for (int index = 0; index < 1000; ++index) QVERIFY(view.append(copy("flood " + QByteArray::number(index))));
        QTRY_COMPARE(clipboard->value, QString("flood 999")); QVERIFY(clipboard->writes < 200);
        // Escape sequences cannot ride along into a later paste.
        QVERIFY(view.append(copy(QByteArrayLiteral("safe\x1b[201~\0\x7f\xc2\x9b") + "end"))); QTRY_COMPARE(clipboard->value, QString("safe[201~end"));
        QVERIFY(refused(copy("invalid \xff"))); QVERIFY(refused(copy("\x1b\x07"))); QVERIFY(refused(copy("primary", "p")));
        QVERIFY(refused(copy({}))); QVERIFY(refused("\x1b]52;c;!\7"));
        { const int before = clipboard->writes; QVERIFY(feedParts(copy(QByteArray(1024 * 1024 + 1, 'x')))); QTest::qWait(50); QCOMPARE(clipboard->writes, before); }
        QVERIFY(feedParts(copy(QByteArray(100000, 'y')))); QTRY_COMPARE(clipboard->value, QString(100000, 'y'));
        // Reading stays impossible: no access and no reply.
        QVERIFY(refused("\x1b]52;c;?\7")); QCOMPARE(clipboard->reads, 0); QVERIFY(received.isEmpty());
        // The user's own copy wins over a remote one still waiting.
        QVERIFY(view.append("\x1b[2J\x1b[Hmine")); view.selectCells(QPoint(0, 0), QPoint(3, 0));
        QVERIFY(view.append(copy("theirs"))); QVERIFY(view.copySelection()); QTest::qWait(50); QCOMPARE(clipboard->value, QString("mine"));
        view.setInputEnabled(false); QVERIFY(refused(copy("disconnected"))); view.setInputEnabled(true);
        view.clearFocus(); QVERIFY(refused(copy("background"))); view.setFocus(); QTRY_VERIFY(view.hasFocus());
        QVERIFY(view.append(copy("pending"))); view.setRemoteCopyAllowed(false); QTest::qWait(50); QCOMPARE(clipboard->value, QString("mine"));
        QVERIFY(refused(copy("off"))); view.setRemoteCopyAllowed(true); QVERIFY(view.append(copy("on"))); QTRY_COMPARE(clipboard->value, QString("on"));
    }
};
QTEST_MAIN(TerminalTest)
#include "terminal.moc"
