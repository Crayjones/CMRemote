#pragma once
#include "SessionFullscreenController.h"
#include <QMainWindow>
#include <QTest>
#include <QToolButton>

// Session fullscreen controls as the user reaches them: the floating bar's
// buttons or, on macOS, where the native title bar replaces the bar, the
// controller calls those controls make.
enum class FullscreenControl { Minimize, Exit, Close };
inline bool pressFullscreenControl(QMainWindow* full, FullscreenControl control) {
    auto* controller = full ? full->findChild<SessionFullscreenController*>("sessionFullscreenController") : nullptr;
    if (!controller) return false;
    if (SessionFullscreenController::hasBar()) {
        static const char* const names[] = {"minimizeFullscreenConnection", "exitSessionFullscreen", "closeFullscreenConnection"};
        auto* button = full->findChild<QToolButton*>(names[int(control)]);
        if (!button) return false;
        QTest::mouseClick(button, Qt::LeftButton); return true;
    }
    switch (control) {
    case FullscreenControl::Minimize: controller->minimize(); break;
    case FullscreenControl::Exit: controller->exit(); break;
    case FullscreenControl::Close: controller->closeSession(); break;
    }
    return true;
}
// The floating bar is up, or this platform has none.
inline bool fullscreenBarShown(QMainWindow* full) {
    auto* bar = full ? full->findChild<QWidget*>("fullscreenBar") : nullptr;
    return SessionFullscreenController::hasBar() ? bar && bar->isVisible() : !bar;
}
