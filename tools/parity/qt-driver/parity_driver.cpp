// Qt reference driver for GPUI parity captures. Builds the production MainWindow
// exactly as app/main.cpp does (same appearance, same data layout), then accepts
// scenario commands on a local socket so tools/parity/capture.py can put the
// window into a deterministic state before screenshotting it from outside.
//
// The GPUI app implements the same line protocol behind --parity-control, so a
// single scenario file drives both implementations. Never connects to a network.
//
//   qt_parity_driver --data DIR --control SOCKET [--theme light|dark]
//
// Commands (one per line, reply "ok" or "error <text>"):
//   wait-ready                     document loaded
//   size W H                       resize the window (points)
//   select TEXT                    select the tree item showing TEXT (expands its ancestors)
//   expand TEXT | collapse TEXT
//   action OBJECTNAME              trigger a QAction by objectName (menus, toolbars)
//   menu tree|config|notifications [TEXT]  open that surface's context menu (at TEXT's row for tree)
//   dialog options|about           open a dialog non-modally
//   close-popups                   close menus and dialogs
//   hover OBJECTNAME               (reserved; hover needs a real pointer, see capture.py)
//   windows                        list top-level windows "title|x,y,w,h" for capture
//   widgets                        list visible widgets "class|name|x,y,w,h[|label text]"
//   quit
#include "Appearance.h"
#include "Branding.h"
#include "DataPaths.h"
#include "MainWindow.h"
#include "UpdateCheck.h"
#include <QAction>
#include <QApplication>
#include <QCommandLineParser>
#include <QContextMenuEvent>
#include <QDir>
#include <QLabel>
#include <QFile>
#include <QLocalServer>
#include <QLocalSocket>
#include <QMenu>
#include <QTimer>
#include <QTreeWidget>
#include <QWidget>
#include <iostream>

namespace {
QTreeWidgetItem* findItem(QTreeWidget* tree, const QString& text) {
    const auto found = tree->findItems(text, Qt::MatchExactly | Qt::MatchRecursive);
    return found.isEmpty() ? nullptr : found.first();
}
void contextMenu(QWidget* target, QPoint at) {
    QContextMenuEvent event(QContextMenuEvent::Mouse, at, target->mapToGlobal(at));
    QApplication::sendEvent(target, &event);
}
}

int main(int argc, char** argv) {
    QApplication app(argc, argv);
    applyAppearance(app);
    QCoreApplication::setOrganizationName("RemoteManager");
    QCoreApplication::setApplicationName("RemoteManager");
    QCoreApplication::setApplicationVersion(Updates::currentVersion());
    Branding::initialize();
    QCommandLineParser parser;
    parser.addOption({"data", "Application data directory (isolated).", "DIR"});
    parser.addOption({"control", "Local socket path for scenario commands.", "SOCKET"});
    parser.addOption({"theme", "light, dark or system.", "THEME", "light"});
    parser.process(app);
    const QString directory = parser.value("data");
    if (directory.isEmpty() || !QDir::isAbsolutePath(directory) || parser.value("control").isEmpty()) {
        std::cerr << "--data (absolute) and --control are required\n"; return 2;
    }
    QDir().mkpath(directory);
    applyTheme(app, parser.value("theme"));
    // Deterministic captures: a solid caret instead of a blinking one (GPUI parity mode matches).
    QApplication::setCursorFlashTime(0);

    MainWindow window(applicationConnectionPath(directory), false, nullptr, {}, applicationSshHostKeyPath(directory),
                      applicationTerminalAppearancePath(directory), QDir(directory).filePath("preferences.json"));
    bool ready = false;
    QObject::connect(&window, &MainWindow::documentReady, &window, [&ready] { ready = true; });
    window.setUpdatesUnavailable("Parity driver");
    window.show();

    QLocalServer::removeServer(parser.value("control"));
    QLocalServer server;
    if (!server.listen(parser.value("control"))) { std::cerr << "cannot listen\n"; return 2; }
    auto* tree = window.findChild<QTreeWidget*>("connectionTree");

    const auto run = [&](const QString& line) -> QString {
        const auto words = line.split(' ', Qt::SkipEmptyParts);
        if (words.isEmpty()) return "error empty";
        const auto command = words.first();
        const auto rest = line.section(' ', 1);
        // documentReady fires before the async load has filled the tree; wait for the
        // fixture's folders so later selections are not reset by the load.
        if (command == "wait-ready") {
            const bool filled = tree && tree->topLevelItemCount() > 0 && tree->topLevelItem(0)->childCount() > 0;
            return ready && filled ? "ok" : "error not-ready";
        }
        if (command == "size" && words.size() == 3) { window.resize(words[1].toInt(), words[2].toInt()); return "ok"; }
        if (command == "select" || command == "expand" || command == "collapse") {
            auto* item = findItem(tree, rest); if (!item) return "error no-item " + rest;
            if (command == "collapse") { item->setExpanded(false); return "ok"; }
            for (auto* parent = item->parent(); parent; parent = parent->parent()) parent->setExpanded(true);
            if (command == "expand") item->setExpanded(true); else tree->setCurrentItem(item);
            return "ok";
        }
        if (command == "action") {
            auto* action = window.findChild<QAction*>(rest); if (!action) return "error no-action " + rest;
            QTimer::singleShot(0, action, &QAction::trigger); return "ok";
        }
        if (command == "menu" && words.size() >= 2) {
            QWidget* target = nullptr; QPoint at(10, 10);
            if (words[1] == "tree") {
                target = tree->viewport();
                if (words.size() > 2) { auto* item = findItem(tree, line.section(' ', 2)); if (!item) return "error no-item"; tree->setCurrentItem(item); at = tree->visualItemRect(item).center(); }
            } else if (words[1] == "config") target = window.findChild<QWidget*>("configGrid");
            else if (words[1] == "notifications") target = window.findChild<QWidget*>("notificationsList");
            if (!target) return "error no-target";
            QTimer::singleShot(0, target, [target, at] { contextMenu(target, at); });
            return "ok";
        }
        if (command == "close-popups") {
            for (auto* widget : QApplication::topLevelWidgets()) if (widget != &window && widget->isVisible()) widget->close();
            return "ok";
        }
        if (command == "windows") {
            QStringList out;
            for (auto* widget : QApplication::topLevelWidgets()) if (widget->isVisible()) {
                const auto g = widget->frameGeometry();
                out << widget->metaObject()->className() + QString("|") + widget->windowTitle() + QString("|%1,%2,%3,%4").arg(g.x()).arg(g.y()).arg(g.width()).arg(g.height());
            }
            return "ok " + out.join(";");
        }
        if (command == "widgets") {
            // Every visible widget's class, objectName and geometry in window
            // coordinates, so the GPUI port can take exact layout from Qt.
            QStringList out;
            for (auto* widget : window.findChildren<QWidget*>()) if (widget->isVisible()) {
                const auto origin = widget->mapTo(&window, QPoint(0, 0));
                QString extra;
                if (auto* label = qobject_cast<QLabel*>(widget)) extra = "|" + label->text();
                out << widget->metaObject()->className() + QString("|") + widget->objectName()
                       + QString("|%1,%2,%3,%4").arg(origin.x()).arg(origin.y()).arg(widget->width()).arg(widget->height()) + extra;
            }
            return "ok " + out.join(";");
        }
        if (command == "quit") { QTimer::singleShot(0, &window, &QWidget::close); return "ok"; }
        return "error unknown " + command;
    };
    QObject::connect(&server, &QLocalServer::newConnection, &server, [&] {
        auto* socket = server.nextPendingConnection();
        QObject::connect(socket, &QLocalSocket::readyRead, socket, [socket, &run] {
            while (socket->canReadLine()) {
                const auto reply = run(QString::fromUtf8(socket->readLine()).trimmed());
                socket->write(reply.toUtf8() + "\n"); socket->flush();
            }
        });
        QObject::connect(socket, &QLocalSocket::disconnected, socket, &QObject::deleteLater);
    });
    QObject::connect(&app, &QGuiApplication::lastWindowClosed, &app, [] { QCoreApplication::exit(0); });
    return app.exec();
}
