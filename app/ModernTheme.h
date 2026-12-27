#pragma once
#include <QColor>
#include <QIcon>
#include <QPalette>
#include <QStyle>
class QPainter;
class QWidget;

// The Modern look: soft neutral surfaces, rounded controls, one accent color and
// line icons drawn in code (no SVG module in the SDK). Classic stays in Appearance.h.
namespace ModernTheme {
struct Tokens {
    QColor chrome;    // window, toolbars, tab strip
    QColor sidebar;   // docked panels
    QColor surface;   // inputs, session area, selected tab
    QColor raised;    // menus, tooltips
    QColor border, borderStrong;
    QColor text, muted, faint;
    QColor hover, pressed;
    QColor accent, accentHover, accentText, accentSoft, accentSoftText;
    QColor danger;
};
const Tokens& tokens(bool dark);
QPalette palette(bool dark);
QString styleSheet(bool dark);

// A line icon by name, stroked in color (default: the theme's icon color, read at paint time
// so light/dark switches need no new icons). Unknown names return a null icon.
QIcon icon(const QString& name, const QColor& color = {});
// The line icon that replaces a Designer action's icon, by action object name.
QString actionIconName(const QString& actionName);

// Modern indicators the stylesheet cannot draw without image files.
bool drawPrimitive(QStyle::PrimitiveElement element, const QStyleOption* option, QPainter* painter, const QWidget* widget);
}
