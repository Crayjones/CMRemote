#include "ModernTheme.h"
#include "Appearance.h"
#include <QAbstractItemView>
#include <QHash>
#include <QIconEngine>
#include <QPainter>
#include <QPainterPath>
#include <QFileInfo>
#include <QTemporaryDir>
#include <QStyleOption>
#include <QtMath>

namespace ModernTheme {
const Tokens& tokens(bool dark) {
    static const Tokens light{
        "#f3f4f6", "#f3f4f6", "#ffffff", "#ffffff",
        "#e3e5e9", "#d2d5db",
        "#1c1f24", "#5f6672", "#9aa0aa",
        "#e6e8ec", "#dcdfe4",
        "#3a6df0", "#2f5fdc", "#ffffff", "#e2eafd", "#1d3f9e",
        "#e5484d"};
    static const Tokens night{
        "#17181c", "#17181c", "#1e1f24", "#25262c",
        "#2a2c32", "#3a3c44",
        "#e6e7ea", "#9a9fa9", "#62666f",
        "#26282e", "#2f3138",
        "#5c8dff", "#739dff", "#ffffff", "#223150", "#c9d8ff",
        "#ff6369"};
    return dark ? night : light;
}

QPalette palette(bool dark) {
    const auto& t = tokens(dark);
    QPalette result(t.surface, t.chrome); // button, window: derives the bevel shades
    result.setColor(QPalette::WindowText, t.text);
    result.setColor(QPalette::Base, t.surface);
    result.setColor(QPalette::AlternateBase, t.chrome);
    result.setColor(QPalette::Text, t.text);
    result.setColor(QPalette::ButtonText, t.text);
    result.setColor(QPalette::BrightText, dark ? QColor(Qt::white) : QColor(Qt::black));
    result.setColor(QPalette::ToolTipBase, t.raised);
    result.setColor(QPalette::ToolTipText, t.text);
    result.setColor(QPalette::PlaceholderText, t.faint);
    result.setColor(QPalette::Link, t.accent);
    result.setColor(QPalette::Highlight, t.accent);
    result.setColor(QPalette::HighlightedText, t.accentText);
    result.setColor(QPalette::Mid, t.borderStrong);
    result.setColor(QPalette::Midlight, t.border);
    result.setColor(QPalette::Accent, t.accent);
    for (const auto role : {QPalette::WindowText, QPalette::Text, QPalette::ButtonText}) result.setColor(QPalette::Disabled, role, t.faint);
    result.setColor(QPalette::Disabled, QPalette::Base, t.chrome);
    return result;
}

QString styleSheet(bool dark) {
    // Hairline splitters: a 1px line centered in a 5px handle that is still easy to grab.
    QString sheet = QStringLiteral(R"(
QMainWindow, QDialog { background: @chrome; }
QMainWindow::separator { background: @chrome; width: 5px; height: 5px; }
QMainWindow::separator:hover { background: @accent; }

QDockWidget { color: @muted; font-weight: 600; }
QDockWidget::title { background: @sidebar; padding: 9px 8px 5px 12px; text-align: left; }
QDockWidget::close-button, QDockWidget::float-button { background: transparent; border: none; border-radius: 4px; padding: 2px; }
QDockWidget::close-button:hover, QDockWidget::float-button:hover { background: @hover; }
QWidget#connectionsContents, QWidget#configContents, QWidget#notificationsContents { background: @sidebar; }

QToolBar { background: @chrome; border: none; spacing: 2px; padding: 3px 6px; }
QDockWidget QToolBar { background: @sidebar; padding: 0px 8px 4px 8px; }
QToolBar::separator { background: @border; width: 1px; height: 1px; margin: 5px 4px; }
QToolButton { background: transparent; color: @text; border: 1px solid transparent; border-radius: 6px; padding: 3px; }
QToolButton:hover { background: @hover; }
QToolButton:pressed { background: @pressed; }
QToolButton:checked { background: @accentSoft; color: @accentSoftText; }
QToolButton:disabled { color: @faint; }
QToolButton[popupMode="1"] { padding-right: 17px; }
QToolButton::menu-button { border: none; width: 15px; border-top-right-radius: 6px; border-bottom-right-radius: 6px; }
QToolButton::menu-button:hover { background: @pressed; }
QToolButton::menu-indicator { image: none; width: 0px; }
QToolButton#quickConnectButton { background: @accent; color: @accentText; border: none; padding: 4px 21px 4px 9px; font-weight: 600; }
QToolButton#quickConnectButton:hover { background: @accentHover; }
QToolButton#quickConnectButton::menu-button { border-left: 1px solid rgba(255, 255, 255, 70); }
QToolButton#quickConnectButton::menu-button:hover { background: @accentHover; }
QLabel#quickConnectLabel { color: @muted; padding-left: 2px; }

QMenuBar { background: @chrome; padding: 2px 4px; }
QMenuBar::item { background: transparent; color: @text; padding: 4px 10px; border-radius: 5px; }
QMenuBar::item:selected { background: @hover; }
QMenuBar::item:pressed { background: @pressed; }
QMenu { background: @raised; color: @text; border: 1px solid @border; border-radius: 9px; padding: 5px; }
QMenu::item { background: transparent; padding: 5px 26px 5px 8px; border-radius: 5px; }
QMenu::item:selected { background: @hover; color: @text; }
QMenu::item:disabled { background: transparent; color: @faint; }
QMenu::separator { height: 1px; background: @border; margin: 4px 6px; }
QMenu::icon { padding-left: 8px; }
QToolTip { background: @raised; color: @text; border: 1px solid @border; border-radius: 6px; padding: 4px 8px; }

QAbstractItemView { background: @surface; color: @text; border: none; outline: 0;
    selection-background-color: @accentSoft; selection-color: @accentSoftText; alternate-background-color: @chrome; }
QTreeView { show-decoration-selected: 0; }
QTreeView#connectionTree { background: @sidebar; padding: 0px 6px; }
QTreeView#connectionTree::item { height: 26px; }
QTreeWidget#configTree { background: @surface; border-top: 1px solid @border; border-bottom: 1px solid @border; }
QTreeWidget#configTree::item:selected { background: @accentSoft; color: @accentSoftText; }
QListWidget#categories { background: transparent; padding: 2px 8px 2px 2px; }
QListWidget#categories::item { padding: 7px 10px; border-radius: 6px; margin-bottom: 2px; }
QListWidget#categories::item:hover { background: @hover; }
QListWidget#categories::item:selected { background: @accentSoft; color: @accentSoftText; }
QListWidget#notificationsList { background: @sidebar; padding: 4px; }
QListWidget#notificationsList::item { padding: 4px 6px; border-radius: 5px; }
QListWidget#notificationsList::item:hover { background: @hover; }
QListWidget#notificationsList::item:selected { background: @accentSoft; color: @accentSoftText; }
QHeaderView::section { background: @chrome; color: @muted; border: none; border-bottom: 1px solid @border; padding: 4px 8px; }

QLineEdit, QComboBox, QAbstractSpinBox { background: @surface; color: @text; border: 1px solid @borderStrong; border-radius: 6px;
    padding: 4px 8px; selection-background-color: @accent; selection-color: @accentText; }
QLineEdit:hover, QComboBox:hover, QAbstractSpinBox:hover { border-color: @faint; }
QLineEdit:focus, QComboBox:focus, QAbstractSpinBox:focus { border-color: @accent; }
QLineEdit:disabled, QComboBox:disabled, QAbstractSpinBox:disabled { background: @chrome; color: @faint; border-color: @border; }
QLineEdit:read-only { background: @chrome; }
QComboBox { padding: 3px 8px; }
QComboBox QLineEdit, QComboBox QLineEdit:read-only { background: transparent; border: none; border-radius: 0px; padding: 0px; }
QComboBox::drop-down { border: none; width: 22px; subcontrol-origin: padding; subcontrol-position: center right; }
QComboBox::down-arrow { image: url(@chevronDown); width: 10px; height: 10px; }
QComboBox::down-arrow:disabled { image: url(@chevronDisabled); }
QAbstractSpinBox::up-button, QAbstractSpinBox::down-button { border: none; width: 16px; }
QAbstractSpinBox::up-arrow { image: url(@chevronUp); width: 8px; height: 8px; }
QAbstractSpinBox::down-arrow { image: url(@chevronDown); width: 8px; height: 8px; }
QComboBox QAbstractItemView { background: @raised; border: 1px solid @border; padding: 4px;
    selection-background-color: @hover; selection-color: @text; }
QLineEdit#searchEdit { background: @sidebar; border: none; border-top: 1px solid @border; border-radius: 0px; padding: 7px 6px; }
QAbstractItemView QLineEdit, QAbstractItemView QComboBox, QAbstractItemView QAbstractSpinBox { border: 1px solid @accent; border-radius: 0px; padding: 0px 3px; }
QPlainTextEdit, QTextEdit { background: @surface; color: @text; border: 1px solid @border; border-radius: 6px; padding: 4px;
    selection-background-color: @accent; selection-color: @accentText; }
QPlainTextEdit#notificationText { background: @sidebar; border: none; border-radius: 0px; }

QPushButton { background: @surface; color: @text; border: 1px solid @borderStrong; border-radius: 6px; padding: 5px 14px; min-width: 56px; }
QPushButton:hover { background: @hover; }
QPushButton:pressed { background: @pressed; }
QPushButton:default { background: @accent; color: @accentText; border-color: @accent; }
QPushButton:default:hover { background: @accentHover; border-color: @accentHover; }
QPushButton:disabled { background: @chrome; color: @faint; border-color: @border; }
QCheckBox, QRadioButton { color: @text; spacing: 8px; }
QCheckBox:disabled, QRadioButton:disabled { color: @faint; }
QGroupBox { border: 1px solid @border; border-radius: 8px; margin-top: 14px; padding: 10px 8px 8px 8px; }
QGroupBox::title { subcontrol-origin: margin; left: 10px; padding: 0px 4px; color: @muted; }
QProgressBar { background: @hover; border: none; border-radius: 3px; color: @text; text-align: center; }
QProgressBar::chunk { background: @accent; border-radius: 3px; }

QTabWidget::pane { border: none; background: @surface; }
QTabWidget#sessionTabs > QStackedWidget, QTabWidget#panelSessionTabs > QStackedWidget { background: @surface; }
QTabBar { qproperty-drawBase: 0; }
QTabBar::tab { background: transparent; color: @muted; border: 1px solid transparent; border-radius: 7px;
    padding: 4px 8px 4px 10px; margin: 5px 0px 5px 5px; min-width: 48px; font-weight: 500; }
QTabBar::tab:hover { background: @hover; color: @text; }
QTabBar::tab:selected { background: @surface; color: @text; border-color: @border; }
QTabBar QToolButton { background: @chrome; border-radius: 4px; }

QScrollBar:vertical { background: transparent; width: 10px; margin: 2px 2px 2px 0px; }
QScrollBar:horizontal { background: transparent; height: 10px; margin: 0px 2px 2px 2px; }
QScrollBar::handle { background: @scroll; border-radius: 4px; }
QScrollBar::handle:hover { background: @scrollHover; }
QScrollBar::handle:vertical { min-height: 28px; }
QScrollBar::handle:horizontal { min-width: 28px; }
QScrollBar::add-line, QScrollBar::sub-line { width: 0px; height: 0px; border: none; background: none; }
QScrollBar::add-page, QScrollBar::sub-page { background: none; }

QSplitter::handle { background: transparent; }
QSplitter::handle:vertical { height: 5px; background: qlineargradient(x1:0, y1:0, x2:0, y2:1, stop:0 transparent, stop:0.39 transparent, stop:0.4 @border, stop:0.6 @border, stop:0.61 transparent, stop:1 transparent); }
QSplitter::handle:horizontal { width: 5px; background: qlineargradient(x1:0, y1:0, x2:1, y2:0, stop:0 transparent, stop:0.39 transparent, stop:0.4 @border, stop:0.6 @border, stop:0.61 transparent, stop:1 transparent); }

QWidget#configHelp, QWidget#notificationDetails { background: @sidebar; }
QLabel#configHelpTitle { color: @text; font-weight: 600; }
QLabel#configHelpText, QLabel#notificationDate { color: @muted; }
QWidget#sessionSurface { background: #111214; }
QLabel#sessionMessage { color: #c9ccd2; background: transparent; }
QLabel#sessionStatus { color: @muted; background: @surface; padding: 6px 12px; border-bottom: 1px solid @border; }
QLabel#appearanceTitle, QLabel#panelsTitle, QLabel#rdpTitle, QLabel#clipboardTitle, QLabel#keyboardTitle, QLabel#updatesTitle {
    color: @text; font-weight: 600; padding-top: 8px; }
QLabel#openh264Credit, QLabel#openh264Status, QLabel#openh264Help, QLabel#clipboardHelp, QLabel#remoteCopyHelp, QLabel#commandAsControlHelp, QLabel#autoUpdateHelp { color: @muted; }
QLabel#error { color: @danger; }
)");
    const auto& t = tokens(dark);
    // Stylesheet arrows need image files, so the chevrons are drawn once into a private temporary directory.
    static QTemporaryDir images;
    auto chevronImage = [&](const QString& name, Qt::ArrowType direction, const QColor& color) {
        const auto path = images.filePath(name + (dark ? "-dark" : "-light") + ".png");
        if (!QFileInfo::exists(path)) {
            QImage image(40, 40, QImage::Format_ARGB32_Premultiplied); image.fill(Qt::transparent); image.setDevicePixelRatio(4);
            QPainter painter(&image); painter.setRenderHint(QPainter::Antialiasing);
            const QPolygonF down{{2, 3.5}, {5, 6.5}, {8, 3.5}}, up{{2, 6.5}, {5, 3.5}, {8, 6.5}};
            painter.setPen(QPen(color, 1.4, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin)); painter.drawPolyline(direction == Qt::UpArrow ? up : down);
            painter.end(); image.save(path);
        }
        return path;
    };
    auto rgba = [](QColor color, int alpha) { color.setAlpha(alpha); return QString("rgba(%1, %2, %3, %4)").arg(color.red()).arg(color.green()).arg(color.blue()).arg(alpha); };
    // Longest names first so @accentSoft is not read as @accent + "Soft".
    const std::pair<const char*, QString> values[] = {
        {"@accentSoftText", t.accentSoftText.name()}, {"@accentSoft", t.accentSoft.name()}, {"@accentHover", t.accentHover.name()},
        {"@accentText", t.accentText.name()}, {"@accent", t.accent.name()}, {"@borderStrong", t.borderStrong.name()}, {"@border", t.border.name()},
        {"@scrollHover", rgba(t.text, dark ? 110 : 120)}, {"@scroll", rgba(t.text, dark ? 60 : 70)},
        {"@chrome", t.chrome.name()}, {"@sidebar", t.sidebar.name()}, {"@surface", t.surface.name()}, {"@raised", t.raised.name()},
        {"@text", t.text.name()}, {"@muted", t.muted.name()}, {"@faint", t.faint.name()}, {"@hover", t.hover.name()},
        {"@pressed", t.pressed.name()}, {"@danger", t.danger.name()},
        {"@chevronDown", chevronImage("down", Qt::DownArrow, t.muted)}, {"@chevronUp", chevronImage("up", Qt::UpArrow, t.muted)},
        {"@chevronDisabled", chevronImage("down-disabled", Qt::DownArrow, t.faint)}};
    for (const auto& [token, value] : values) sheet.replace(QLatin1String(token), value);
    return sheet;
}

namespace {
// Concatenated subpaths. QPainterPath's own + is a boolean union, which would close open strokes.
struct Shape {
    QPainterPath path;
    Shape(QPainterPath p = {}) : path(std::move(p)) {}
    Shape operator+(const Shape& other) const { Shape result = *this; result.path.addPath(other.path); return result; }
    Shape& operator+=(const Shape& other) { path.addPath(other.path); return *this; }
};
// Corners rounded by up to radius; closed shapes round every corner, open ones only the inner ones.
Shape rounded(const QList<QPointF>& points, qreal radius, bool closed) {
    QPainterPath path; const auto count = points.size(); if (count < 2) return path;
    auto towards = [](QPointF from, QPointF to, qreal distance) {
        const auto delta = to - from; const auto length = std::hypot(delta.x(), delta.y());
        return length <= 0 ? from : from + delta * (std::min(distance, length / 2) / length);
    };
    if (closed) path.moveTo(towards(points[0], points[1], radius)); else path.moveTo(points[0]);
    for (qsizetype i = 1; i < count + (closed ? 1 : -1); ++i) {
        const auto corner = points[i % count], previous = points[i - 1], next = points[(i + 1) % count];
        path.lineTo(towards(corner, previous, radius)); path.quadTo(corner, towards(corner, next, radius));
    }
    if (closed) path.closeSubpath(); else path.lineTo(points.last());
    return path;
}
Shape line(qreal x1, qreal y1, qreal x2, qreal y2) { QPainterPath p; p.moveTo(x1, y1); p.lineTo(x2, y2); return p; }
Shape polyline(std::initializer_list<QPointF> points) { return rounded(QList<QPointF>(points), 1.0, false); }
Shape box(qreal x, qreal y, qreal w, qreal h, qreal r) { QPainterPath p; p.addRoundedRect(QRectF(x, y, w, h), r, r); return p; }
Shape circle(qreal x, qreal y, qreal r) { QPainterPath p; p.addEllipse(QPointF(x, y), r, r); return p; }
Shape ellipse(qreal x, qreal y, qreal rx, qreal ry) { QPainterPath p; p.addEllipse(QPointF(x, y), rx, ry); return p; }
Shape folderShape() { return rounded({{2, 4.5}, {9.2, 4.5}, {11.4, 7}, {22, 7}, {22, 20}, {2, 20}}, 2, true); }
Shape hierarchy() {
    return box(9, 2, 6, 6, 1.2) + box(2, 16, 6, 6, 1.2) + box(16, 16, 6, 6, 1.2) + line(12, 8, 12, 12) + polyline({{5, 16}, {5, 12}, {19, 12}, {19, 16}});
}
Shape sliders() {
    Shape p;
    for (const auto& [y, knob] : {std::pair{5.0, 15.0}, {12.0, 8.0}, {19.0, 16.0}}) p += line(3, y, knob - 2.6, y) + circle(knob, y, 2.6) + line(knob + 2.6, y, 21, y);
    return p;
}
Shape sortLines(bool wideFirst) {
    Shape p = line(6, 4, 6, 20) + polyline({{2.5, 16.5}, {6, 20}, {9.5, 16.5}});
    const qreal widths[] = {4, 7, 10};
    for (int i = 0; i < 3; ++i) p += line(12, 6 + i * 6, 12 + widths[wideFirst ? 2 - i : i], 6 + i * 6);
    return p;
}
Shape gear() {
    QList<QPointF> points;
    for (int tooth = 0; tooth < 8; ++tooth) {
        const qreal centre = tooth * 45.0;
        for (const auto& [offset, radius] : {std::pair{-24.0, 7.6}, {-11.0, 10.2}, {11.0, 10.2}, {24.0, 7.6}}) {
            const qreal angle = qDegreesToRadians(centre + offset);
            points.append({12 + radius * std::cos(angle), 12 + radius * std::sin(angle)});
        }
    }
    return rounded(points, 0.8, true) + circle(12, 12, 3);
}
Shape star() {
    QList<QPointF> points;
    for (int i = 0; i < 10; ++i) {
        const qreal angle = qDegreesToRadians(-90.0 + i * 36.0), radius = i % 2 ? 4.4 : 10;
        points.append({12 + radius * std::cos(angle), 12.6 + radius * std::sin(angle)});
    }
    return rounded(points, 1.0, true);
}
Shape monitor() { return box(2, 3, 20, 14, 2.5) + line(8, 21, 16, 21) + line(12, 17, 12, 21); }
Shape console() { return box(2, 3.5, 20, 17, 2.5) + polyline({{6.5, 9}, {9.5, 12}, {6.5, 15}}) + line(12, 15, 17, 15); }

// stroke is outlined; fill is tinted, or painted solid for marks such as the play triangle.
struct Glyph { Shape stroke, fill; QColor tint; bool badge = false, solid = false; };
Glyph glyph(const QString& name, bool dark) {
    const auto& t = tokens(dark);
    const QColor folder = dark ? QColor("#e2b454") : QColor("#d39a26"), ssh = dark ? QColor("#4cc38a") : QColor("#23945f"),
        vnc = dark ? QColor("#a78bfa") : QColor("#7c4fe0");
    if (name == "plus") return {line(12, 5, 12, 19) + line(5, 12, 19, 12)};
    if (name == "folder") return {folderShape(), folderShape(), folder};
    if (name == "folder-plus") return {folderShape() + line(12, 10.5, 12, 16.5) + line(9, 13.5, 15, 13.5)};
    if (name == "folder-open") return {polyline({{2, 20}, {2, 4.5}, {9.2, 4.5}, {11.4, 7}, {19, 7}, {19, 10.5}}) + rounded({{2, 20}, {5.5, 10.5}, {22.5, 10.5}, {19, 20}}, 1.2, true)};
    if (name == "file-plus") return {rounded({{4, 2}, {14, 2}, {20, 8}, {20, 22}, {4, 22}}, 2, true) + polyline({{14, 2}, {14, 8}, {20, 8}}) + line(12, 12, 12, 18) + line(9, 15, 15, 15)};
    if (name == "expand") return {polyline({{7, 15}, {12, 20}, {17, 15}}) + polyline({{7, 9}, {12, 4}, {17, 9}})};
    if (name == "collapse") return {polyline({{7, 20}, {12, 15}, {17, 20}}) + polyline({{7, 4}, {12, 9}, {17, 4}})};
    if (name == "sort" || name == "sort-ascending") return {sortLines(false)};
    if (name == "sort-descending") return {sortLines(true)};
    if (name == "categories") return {box(3, 3, 7, 7, 1.5) + box(3, 14, 7, 7, 1.5) + line(14, 4.5, 21, 4.5) + line(14, 8.5, 19, 8.5) + line(14, 15.5, 21, 15.5) + line(14, 19.5, 19, 19.5)};
    if (name == "sliders") return {sliders()};
    if (name == "sliders-default") return {sliders(), {}, {}, true};
    if (name == "hierarchy") return {hierarchy()};
    if (name == "hierarchy-default") return {hierarchy(), {}, {}, true};
    if (name == "play") { const auto p = rounded({{6.5, 3.5}, {20, 12}, {6.5, 20.5}}, 2, true); return {p, p, {}, false, true}; }
    if (name == "stop") return {circle(12, 12, 10), box(8.5, 8.5, 7, 7, 1.2), {}, false, true};
    if (name == "copy") return {box(8, 8, 14, 14, 2) + polyline({{4, 16}, {2, 16}, {2, 2}, {16, 2}, {16, 4}})};
    if (name == "pencil") return {rounded({{16.5, 3.5}, {20.5, 7.5}, {8, 20}, {3, 21}, {4, 16}}, 1.2, true) + line(14, 6, 18, 10)};
    if (name == "trash") return {line(3, 6, 21, 6) + polyline({{5, 6}, {6, 21}, {18, 21}, {19, 6}}) + polyline({{8.5, 6}, {8.5, 3}, {15.5, 3}, {15.5, 6}}) + line(10, 11, 10, 16.5) + line(14, 11, 14, 16.5)};
    if (name == "x") return {line(6, 6, 18, 18) + line(18, 6, 6, 18)};
    if (name == "maximize") return {polyline({{8, 3}, {3, 3}, {3, 8}}) + polyline({{16, 3}, {21, 3}, {21, 8}}) + polyline({{3, 16}, {3, 21}, {8, 21}}) + polyline({{21, 16}, {21, 21}, {16, 21}})};
    if (name == "minimize") return {line(5, 18, 19, 18)};
    if (name == "resize") return {polyline({{15, 3}, {21, 3}, {21, 9}}) + line(21, 3, 14, 10) + polyline({{9, 21}, {3, 21}, {3, 15}}) + line(3, 21, 10, 14)};
    if (name == "refresh") {
        QPainterPath p; p.moveTo(21, 12); p.arcTo(QRectF(3, 3, 18, 18), 0, -270); p.cubicTo(14.5, 3, 16.9, 4, 18.7, 5.7); p.lineTo(21, 8);
        return {Shape(p) + polyline({{21, 3}, {21, 8}, {16, 8}})};
    }
    if (name == "sync") {
        QPainterPath top; top.moveTo(4, 12); top.arcTo(QRectF(4, 4, 16, 16), 180, -150);
        QPainterPath bottom; bottom.moveTo(20, 12); bottom.arcTo(QRectF(4, 4, 16, 16), 0, -150);
        return {Shape(top) + Shape(bottom) + polyline({{20, 3}, {19.2, 7.4}, {15, 6.5}}) + polyline({{4, 21}, {4.8, 16.6}, {9, 17.5}})};
    }
    if (name == "panel") return {box(3, 3, 18, 18, 2.5) + line(9.5, 3, 9.5, 21)};
    if (name == "panel-plus") return {box(3, 3, 18, 18, 2.5) + line(9.5, 3, 9.5, 21) + line(15.5, 9, 15.5, 15) + line(12.5, 12, 18.5, 12)};
    if (name == "settings") return {gear()};
    if (name == "log-out") return {polyline({{9, 21}, {3, 21}, {3, 3}, {9, 3}}) + polyline({{16, 17}, {21, 12}, {16, 7}}) + line(21, 12, 9, 12)};
    if (name == "help") {
        QPainterPath mark; mark.moveTo(9.1, 9); mark.cubicTo(9.5, 6.4, 14.9, 6.4, 14.9, 9.8); mark.cubicTo(14.9, 12, 12, 12.4, 12, 14.2);
        return {circle(12, 12, 10) + Shape(mark), circle(12, 17.6, 1.1), {}, false, true};
    }
    if (name == "download") return {line(12, 3, 12, 15) + polyline({{7, 10}, {12, 15}, {17, 10}}) + polyline({{21, 15}, {21, 21}, {3, 21}, {3, 15}})};
    if (name == "upload") return {line(12, 15, 12, 3) + polyline({{7, 8}, {12, 3}, {17, 8}}) + polyline({{21, 15}, {21, 21}, {3, 21}, {3, 15}})};
    if (name == "home") return {rounded({{4, 10.5}, {12, 3.5}, {20, 10.5}, {20, 21}, {4, 21}}, 1.5, true) + polyline({{9.5, 21}, {9.5, 14}, {14.5, 14}, {14.5, 21}})};
    if (name == "file") return {rounded({{5, 2}, {14, 2}, {19, 7}, {19, 22}, {5, 22}}, 2, true) + polyline({{14, 2}, {14, 7}, {19, 7}})};
    if (name == "info") return {circle(12, 12, 10) + line(12, 11, 12, 16.5), circle(12, 7.8, 1.1), {}, false, true};
    if (name == "terminal") return {console()};
    if (name == "eye") {
        QPainterPath p; p.moveTo(2, 12); p.cubicTo(5, 5, 19, 5, 22, 12); p.cubicTo(19, 19, 5, 19, 2, 12);
        return {Shape(p) + circle(12, 12, 3)};
    }
    if (name == "key") return {circle(7.5, 15.5, 5) + line(11.1, 11.9, 20.5, 2.5) + line(15.5, 7.5, 18.5, 10.5) + line(18, 5, 20.5, 7.5)};
    if (name == "star") return {star()};
    if (name == "arrow-up") return {line(12, 19, 12, 5) + polyline({{5.5, 11.5}, {12, 5}, {18.5, 11.5}})};
    if (name == "arrow-down") return {line(12, 5, 12, 19) + polyline({{5.5, 12.5}, {12, 19}, {18.5, 12.5}})};
    if (name == "message") return {rounded({{3, 4}, {21, 4}, {21, 17}, {8, 17}, {3, 21}}, 2.5, true)};
    if (name == "keyboard") {
        Shape p = box(2, 5, 20, 14, 2.5) + line(7, 15, 17, 15);
        for (const qreal x : {6.0, 10.0, 14.0, 18.0}) p += line(x, 10, x + 0.01, 10);
        return {p};
    }
    if (name == "globe") return {circle(12, 12, 10) + ellipse(12, 12, 4.2, 10) + line(2, 12, 22, 12)};
    if (name == "search") return {circle(11, 11, 7) + line(21, 21, 16.2, 16.2)};
    if (name == "database") {
        QPainterPath body; body.moveTo(3, 5); body.lineTo(3, 19); body.arcTo(QRectF(3, 16, 18, 6), 180, 180); body.lineTo(21, 5);
        QPainterPath middle; middle.moveTo(3, 12); middle.arcTo(QRectF(3, 9, 18, 6), 180, 180);
        return {ellipse(12, 5, 9, 3) + Shape(body) + Shape(middle), {}, t.accent};
    }
    if (name == "connection-rdp") return {monitor(), box(2, 3, 20, 14, 2.5), t.accent};
    if (name == "connection-ssh") return {console(), box(2, 3.5, 20, 17, 2.5), ssh};
    if (name == "connection-winrm") return {console(), box(2, 3.5, 20, 17, 2.5), t.accent};
    // Amber: nothing on these connections is encrypted.
    if (name == "connection-telnet" || name == "connection-raw") return {console(), box(2, 3.5, 20, 17, 2.5), folder};
    // A folder with an arrow each way. FTP may be unencrypted, so it has another color.
    if (name == "connection-sftp" || name == "connection-ftp") return {folderShape() + line(9.2, 16.5, 9.2, 11) + polyline({{7.4, 12.6}, {9.2, 10.8}, {11, 12.6}}) + line(14.8, 11, 14.8, 16.5) + polyline({{13, 14.9}, {14.8, 16.7}, {16.6, 14.9}}), folderShape(), name == "connection-sftp" ? ssh : t.accent};
    // A D-shaped serial connector with its pins.
    if (name == "connection-serial") {
        QPainterPath plug; plug.moveTo(4, 7); plug.lineTo(20, 7); plug.lineTo(17.5, 17); plug.lineTo(6.5, 17); plug.closeSubpath(); Shape pins;
        for (const qreal x : {8.0, 12.0, 16.0}) pins += line(x, 10.5, x + 0.01, 10.5);
        for (const qreal x : {10.0, 14.0}) pins += line(x, 13.5, x + 0.01, 13.5);
        return {Shape(plug) + pins, Shape(plug), ssh};
    }
    if (name == "connection-vnc") return {monitor() + polyline({{9, 12.5}, {12, 9.5}, {15, 12.5}}) + line(12, 9.5, 12, 14), box(2, 3, 20, 14, 2.5), vnc};
    if (name == "status") return {circle(12, 12, 9) + polyline({{8, 12.5}, {11, 15.5}, {16.5, 9}}), {}, ssh};
    return {};
}

// Painted on demand, so the current theme picks the colors and every scale stays sharp.
class LineIconEngine final : public QIconEngine {
public:
    LineIconEngine(QString name, QColor color) : name_(std::move(name)), color_(std::move(color)) {}
    void paint(QPainter* painter, const QRect& rect, QIcon::Mode mode, QIcon::State) override {
        const bool dark = themeIsDark(); const auto glyph = ModernTheme::glyph(name_, dark);
        if (glyph.stroke.path.isEmpty() && glyph.fill.path.isEmpty()) return;
        QColor color = color_.isValid() ? color_ : glyph.tint.isValid() ? glyph.tint : tokens(dark).muted;
        if (mode == QIcon::Disabled) color.setAlphaF(0.4);
        painter->save(); painter->setRenderHint(QPainter::Antialiasing);
        const qreal side = std::min(rect.width(), rect.height());
        painter->translate(rect.x() + (rect.width() - side) / 2.0, rect.y() + (rect.height() - side) / 2.0); painter->scale(side / 24.0, side / 24.0);
        // Thinner strokes as icons grow, like the Lucide set at 16 and 24 pixels.
        const qreal width = side <= 16 ? 2.1 : side <= 24 ? 1.9 : 1.75;
        if (!glyph.fill.path.isEmpty()) {
            QColor fill = color; if (!glyph.solid) fill.setAlphaF(color.alphaF() * 0.16);
            painter->fillPath(glyph.fill.path, fill);
        }
        painter->strokePath(glyph.stroke.path, QPen(color, width, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        if (glyph.badge) {
            painter->setCompositionMode(QPainter::CompositionMode_Clear); painter->setPen(Qt::NoPen); painter->setBrush(Qt::black);
            painter->drawEllipse(QPointF(19, 19), 5.5, 5.5);
            painter->setCompositionMode(QPainter::CompositionMode_SourceOver); painter->setBrush(tokens(dark).accent);
            painter->drawEllipse(QPointF(19, 19), 3.6, 3.6);
        }
        painter->restore();
    }
    QPixmap pixmap(const QSize& size, QIcon::Mode mode, QIcon::State state) override { return scaledPixmap(size, mode, state, 1.0); }
    QPixmap scaledPixmap(const QSize& size, QIcon::Mode mode, QIcon::State state, qreal scale) override {
        QPixmap pixmap(size * scale); pixmap.fill(Qt::transparent); pixmap.setDevicePixelRatio(scale);
        QPainter painter(&pixmap); paint(&painter, QRect(QPoint(), size), mode, state); return pixmap;
    }
    QSize actualSize(const QSize& size, QIcon::Mode, QIcon::State) override { return size; }
    QList<QSize> availableSizes(QIcon::Mode, QIcon::State) override { return {QSize(16, 16), QSize(24, 24), QSize(32, 32)}; }
    QString key() const override { return QStringLiteral("rm-line"); }
    QIconEngine* clone() const override { return new LineIconEngine(name_, color_); }
private:
    QString name_; QColor color_;
};
}

QIcon icon(const QString& name, const QColor& color) {
    if (const auto shape = glyph(name, false); shape.stroke.path.isEmpty() && shape.fill.path.isEmpty()) return {};
    return QIcon(new LineIconEngine(name, color));
}

QString actionIconName(const QString& actionName) {
    static const QHash<QString, QString> names{
        {"actionNewFile", "file-plus"}, {"actionOpenFile", "folder-open"}, {"actionOptions", "settings"}, {"actionExit", "log-out"},
        {"actionReconnectAll", "refresh"}, {"actionAddPanel", "panel-plus"}, {"actionFullscreen", "maximize"}, {"actionExternalTools", "terminal"},
        {"actionHelpContents", "help"}, {"actionCheckUpdates", "download"}, {"actionAbout", "info"},
        {"actionAddConnection", "plus"}, {"actionAddFolder", "folder-plus"}, {"actionAddRoot", "database"},
        {"actionExpandAll", "expand"}, {"actionCollapseAll", "collapse"}, {"actionSort", "sort"}, {"actionFavorites", "star"},
        {"actionCategorized", "categories"}, {"actionAlphabetical", "sort"}, {"actionProperties", "sliders"}, {"actionInheritance", "hierarchy"},
        {"actionDefaultProperties", "sliders-default"}, {"actionDefaultInheritance", "hierarchy-default"},
        {"actionTreeExternalTools", "terminal"}, {"actionTreeConnect", "play"}, {"actionConnectFullscreen", "maximize"},
        {"actionNoCredentials", "key"}, {"actionChoosePanel", "panel"}, {"actionConnectViewOnly", "eye"}, {"actionTreeDisconnect", "stop"},
        {"actionTreeDuplicate", "copy"}, {"actionTreeRename", "pencil"}, {"actionTreeDelete", "trash"},
        {"actionSortAscending", "sort-ascending"}, {"actionSortDescending", "sort-descending"}, {"actionMoveUp", "arrow-up"}, {"actionMoveDown", "arrow-down"},
        {"actionTabReconnect", "refresh"}, {"actionTabDisconnect", "stop"}, {"actionTabMinimize", "minimize"},
        {"actionTabDisconnectOthers", "x"}, {"actionTabDisconnectRight", "x"}, {"actionTabRename", "pencil"}, {"actionTabDuplicate", "copy"},
        {"actionTabFullscreen", "maximize"}, {"actionTabSmartSize", "resize"}, {"actionTabViewOnly", "eye"}, {"actionTabChat", "message"},
        {"actionTabRefresh", "refresh"}, {"actionTabTransfer", "sync"}, {"actionSpecialKeys", "keyboard"}, {"actionPuttySettings", "settings"},
        {"actionTabExternalTools", "terminal"}, {"actionPanelRename", "pencil"}, {"actionPanelSendTo", "panel"}, {"actionPanelClose", "x"},
        {"actionNotificationCopy", "copy"}, {"actionNotificationDelete", "trash"}, {"actionHostStatus", "status"},
        {"savedConnectionsButton", "globe"}, {"searchIcon", "search"}};
    return names.value(actionName);
}

namespace {
QColor stateColor(const QStyleOption* option, QPalette::ColorRole role = QPalette::ButtonText) {
    return option->palette.color(option->state & QStyle::State_Enabled ? QPalette::Active : QPalette::Disabled, role);
}
void chevron(QPainter* painter, const QRectF& rect, Qt::ArrowType direction, const QColor& color, qreal size) {
    const auto c = rect.center(); const qreal h = size / 2, q = size / 4;
    QPolygonF points;
    switch (direction) {
    case Qt::DownArrow: points = {{c.x() - h, c.y() - q}, {c.x(), c.y() + q}, {c.x() + h, c.y() - q}}; break;
    case Qt::UpArrow: points = {{c.x() - h, c.y() + q}, {c.x(), c.y() - q}, {c.x() + h, c.y() + q}}; break;
    case Qt::LeftArrow: points = {{c.x() + q, c.y() - h}, {c.x() - q, c.y()}, {c.x() + q, c.y() + h}}; break;
    default: points = {{c.x() - q, c.y() - h}, {c.x() + q, c.y()}, {c.x() - q, c.y() + h}}; break;
    }
    painter->save(); painter->setRenderHint(QPainter::Antialiasing);
    painter->setPen(QPen(color, 1.5, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin)); painter->setBrush(Qt::NoBrush);
    painter->drawPolyline(points); painter->restore();
}
}

bool drawPrimitive(QStyle::PrimitiveElement element, const QStyleOption* option, QPainter* painter, const QWidget* widget) {
    const auto& t = tokens(themeIsDark());
    const bool enabled = option->state & QStyle::State_Enabled;
    switch (element) {
    case QStyle::PE_IndicatorBranch: {
        if (!(option->state & QStyle::State_Children)) return true;
        const bool selected = option->state & QStyle::State_Selected;
        chevron(painter, QRectF(option->rect), option->state & QStyle::State_Open ? Qt::DownArrow : Qt::RightArrow, selected ? t.text : t.faint, 7);
        return true;
    }
    case QStyle::PE_IndicatorArrowDown: case QStyle::PE_IndicatorArrowUp: case QStyle::PE_IndicatorArrowLeft: case QStyle::PE_IndicatorArrowRight: {
        const auto direction = element == QStyle::PE_IndicatorArrowDown ? Qt::DownArrow : element == QStyle::PE_IndicatorArrowUp ? Qt::UpArrow
            : element == QStyle::PE_IndicatorArrowLeft ? Qt::LeftArrow : Qt::RightArrow;
        chevron(painter, QRectF(option->rect), direction, stateColor(option), std::clamp(std::min(option->rect.width(), option->rect.height()) * 0.6, 6.0, 8.0));
        return true;
    }
    case QStyle::PE_IndicatorCheckBox: case QStyle::PE_IndicatorItemViewItemCheck: {
        const QRectF box = QRectF(option->rect).adjusted(0.5, 0.5, -0.5, -0.5);
        const bool on = option->state & (QStyle::State_On | QStyle::State_NoChange);
        painter->save(); painter->setRenderHint(QPainter::Antialiasing);
        QColor fill = on ? t.accent : t.surface, edge = on ? t.accent : (option->state & QStyle::State_MouseOver ? t.accent : t.borderStrong);
        if (!enabled) { fill.setAlphaF(0.45); edge.setAlphaF(0.45); }
        painter->setPen(QPen(edge, 1)); painter->setBrush(fill); painter->drawRoundedRect(box, 4, 4);
        painter->setPen(QPen(t.accentText, 1.6, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin)); painter->setBrush(Qt::NoBrush);
        const auto r = box.adjusted(box.width() * 0.22, box.height() * 0.22, -box.width() * 0.22, -box.height() * 0.22);
        if (option->state & QStyle::State_NoChange) painter->drawLine(QPointF(r.left(), r.center().y()), QPointF(r.right(), r.center().y()));
        else if (on) painter->drawPolyline(QPolygonF{{r.left(), r.center().y()}, {r.left() + r.width() * 0.38, r.bottom() - r.height() * 0.08}, {r.right(), r.top() + r.height() * 0.1}});
        painter->restore();
        return true;
    }
    case QStyle::PE_IndicatorRadioButton: {
        const QRectF box = QRectF(option->rect).adjusted(0.5, 0.5, -0.5, -0.5);
        const bool on = option->state & QStyle::State_On;
        painter->save(); painter->setRenderHint(QPainter::Antialiasing);
        QColor fill = on ? t.accent : t.surface, edge = on ? t.accent : (option->state & QStyle::State_MouseOver ? t.accent : t.borderStrong);
        if (!enabled) { fill.setAlphaF(0.45); edge.setAlphaF(0.45); }
        painter->setPen(QPen(edge, 1)); painter->setBrush(fill); painter->drawEllipse(box);
        if (on) { painter->setPen(Qt::NoPen); painter->setBrush(t.accentText); painter->drawEllipse(box.center(), box.width() * 0.2, box.height() * 0.2); }
        painter->restore();
        return true;
    }
    case QStyle::PE_IndicatorMenuCheckMark: {
        const QRectF r = QRectF(option->rect).adjusted(option->rect.width() * 0.25, option->rect.height() * 0.3, -option->rect.width() * 0.25, -option->rect.height() * 0.3);
        painter->save(); painter->setRenderHint(QPainter::Antialiasing);
        painter->setPen(QPen(enabled ? t.text : t.faint, 1.6, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        painter->drawPolyline(QPolygonF{{r.left(), r.center().y()}, {r.left() + r.width() * 0.38, r.bottom()}, {r.right(), r.top()}});
        painter->restore();
        return true;
    }
    case QStyle::PE_IndicatorTabClose: {
        const bool hover = option->state & (QStyle::State_MouseOver | QStyle::State_Raised), down = option->state & QStyle::State_Sunken;
        const QRectF r = QRectF(option->rect).adjusted(1, 1, -1, -1);
        painter->save(); painter->setRenderHint(QPainter::Antialiasing);
        if (hover || down) { painter->setPen(Qt::NoPen); painter->setBrush(down ? t.pressed : t.hover); painter->drawRoundedRect(r, 4, 4); }
        const auto c = r.center(); const qreal s = 3.2;
        painter->setPen(QPen(hover ? t.text : t.muted, 1.4, Qt::SolidLine, Qt::RoundCap));
        painter->drawLine(QPointF(c.x() - s, c.y() - s), QPointF(c.x() + s, c.y() + s)); painter->drawLine(QPointF(c.x() + s, c.y() - s), QPointF(c.x() - s, c.y() + s));
        painter->restore();
        return true;
    }
    case QStyle::PE_PanelItemViewRow:
        // Selection belongs to the item's rounded panel, not the indentation beside it.
        if (const auto* item = qstyleoption_cast<const QStyleOptionViewItem*>(option); item && (item->features & QStyleOptionViewItem::Alternate))
            painter->fillRect(option->rect, option->palette.brush(QPalette::AlternateBase));
        return true;
    case QStyle::PE_PanelItemViewItem: {
        const bool selected = option->state & QStyle::State_Selected, hover = option->state & QStyle::State_MouseOver;
        if (!selected && !hover) return true;
        painter->save(); painter->setRenderHint(QPainter::Antialiasing); painter->setPen(Qt::NoPen);
        painter->setBrush(selected ? option->palette.brush(QPalette::Highlight) : QBrush(t.hover));
        painter->drawRoundedRect(QRectF(option->rect).adjusted(0, 1, 0, -1), 6, 6);
        painter->restore();
        return true;
    }
    case QStyle::PE_FrameFocusRect:
        // Item views show focus through selection; the dotted rectangle is a Windows 95 leftover.
        return qobject_cast<const QAbstractItemView*>(widget) != nullptr;
    default:
        return false;
    }
}
}
