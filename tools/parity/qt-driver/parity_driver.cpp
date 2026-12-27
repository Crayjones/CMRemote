// Qt reference driver for GPUI parity captures. Builds the production MainWindow
// exactly as app/main.cpp does (same appearance, same data layout), then accepts
// scenario commands on a local socket so tools/parity/capture.py can put the
// window into a deterministic state before screenshotting it from outside.
//
// The GPUI app implements the same line protocol behind --parity-control, so a
// single scenario file drives both implementations. Captures never connect to a
// network; the session commands (Phase 7 benchmarks) reach loopback fixtures only.
//
//   qt_parity_driver --data DIR --control SOCKET [--theme light|dark]
//   qt_parity_driver --save-passwords IN OUT SECRETFILE ID...
//       Writes OUT: IN (default master) with the secret saved as the password of each
//       profile ID and the connections among them reviewed (bound), exactly as the app saves a
//       password set in the property grid. Fixture files for the GPUI saved-password port.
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
//   widgets [WINDOWCLASS]          list visible widgets "class|name|x,y,w,h[|label text]" of the
//                                  main window, or of the visible top-level of that class
//   grab CLASS PATH                QWidget::grab() of the visible top-level of that class (the
//                                  widget's own pixels at the device pixel ratio, no window chrome)
//   grab-widget OBJECTNAME PATH    QWidget::grab() of the first widget with that objectName in any
//                                  top-level (e.g. fullscreenBar of an off-screen fullscreen window)
//   row OBJECTNAME N               setCurrentRow(N) on that QListWidget (any top-level)
//   menu-dump                      the open popup menu: its screen frame, then per action
//                                  "name|text|shortcut|flags|x,y,w,h" (flags: e enabled, s separator, m submenu, i icon)
//   connect TEXT                   select that tree item and trigger actionTreeConnect
//   dialog-password PATH           fill the visible credentials dialog's password from a file, press OK
//   dialog-username [TEXT]         replace the visible credentials dialog's username (empty without TEXT)
//   dialog-accept                  press OK on the visible credentials dialog as it is
//   dialog-cancel                  press Cancel on the visible credentials dialog
//   notices                        the notification list, oldest first: "LEVEL|TEXT" joined by U+001F
//   text-width TEXT                the font's advance, QFontMetrics::size width and a QPushButton's size hint width
//   credential-request USERNAME ENDPOINT...   show the in-session RDP credentials prompt (no clipboard option)
//   certificate-review DER HOST PORT [PREVIOUS]   show VncCertificateDialog for that certificate
//   icon-sources warning|critical|question DIR   save the icon's available sizes as DIR/SIZE.png
//   icon-pixmap warning|critical|question SIZE PATH   save style()->standardIcon(SP_MessageBox…).pixmap(SIZE) at 2x as PNG
//   icon-of OBJECTNAME SIZE PATH   save that button's icon (any top-level) .pixmap(SIZE) at 2x as PNG
//   message-button TEXT            press the button showing TEXT (mnemonic '&' ignored) on the visible QMessageBox
//   click OBJECTNAME               click the visible QPushButton with that objectName (e.g. sshTrustSave)
//   session-text                   the first terminal's visible rows, joined by U+001F
//   session-stats                  "terminal REVISION" or "desktop WxH FRAMES PRESENTED" for the first session view
//   type TEXT                      send TEXT to the first terminal ("\n" is Enter)
//   disconnect TEXT                select that tree item and trigger actionTreeDisconnect
//   raise                          float the window above others without activating the app
//                                  (benchmarks: neither app renders a fully covered window)
//   quit
#include "Appearance.h"
#include "DockWidget.h"
#include "DockWidgetTab.h"
#include "SessionPane.h"
#include "ConnectionXml.h"
#include "Branding.h"
#include "DataPaths.h"
#include "MainWindow.h"
#include "TerminalScreen.h"
#include "Views.h"
#include "UpdateCheck.h"
#include "VncCertificateDialog.h"
#include "Credentials.h"
#include <QAbstractButton>
#include <QAction>
#include <QApplication>
#include <QCommandLineParser>
#include <QContextMenuEvent>
#include <QDialog>
#include <QDialogButtonBox>
#include <QLineEdit>
#include <QPushButton>
#include <QDir>
#include <QLabel>
#include <QListWidget>
#include <QFile>
#include <QFontMetrics>
#include <QLocalServer>
#include <QLocalSocket>
#include <QMenu>
#include <QMessageBox>
#include <QStyle>
#include <QTimer>
#include <QTreeWidget>
#include <QWidget>
#include <iostream>
#include <objc/message.h>
#include <objc/runtime.h>

namespace {
QTreeWidgetItem* findItem(QTreeWidget* tree, const QString& text) {
    const auto found = tree->findItems(text, Qt::MatchExactly | Qt::MatchRecursive);
    return found.isEmpty() ? nullptr : found.first();
}
// --save-passwords: ConnectionXml::setPassword + reviewPasswords + serialize.
int savePasswords(const QStringList& args) {
    if (args.size() < 4) { std::cerr << "--save-passwords IN OUT SECRETFILE ID...\n"; return 2; }
    QFile in(args[0]), secretFile(args[2]);
    if (!in.open(QIODevice::ReadOnly) || !secretFile.open(QIODevice::ReadOnly)) { std::cerr << "cannot read input\n"; return 2; }
    const Secret master(QByteArray("mR3m"));
    auto xml = ConnectionXml::read(in.readAll(), &master); if (!xml) { std::cerr << "cannot unlock input\n"; return 1; }
    auto value = secretFile.readAll(); while (value.endsWith('\n') || value.endsWith('\r')) value.chop(1);
    std::vector<PasswordAuthorization> reviewed;
    for (const auto& id : args.mid(3)) {
        if (!xml->setPassword(master, id, Secret(value))) { std::cerr << "setPassword failed\n"; return 1; }
    }
    for (const auto& id : args.mid(3)) {
        // Folders hold a password for folder connect but are not consumers themselves.
        if (const auto target = xml->committedAccount(id)) reviewed.push_back({id, *target});
    }
    value.fill('\0');
    if (!xml->reviewPasswords(master, reviewed)) { std::cerr << "review failed\n"; return 1; }
    const auto bytes = xml->serialize(master); QFile out(args[1]);
    if (!bytes || !out.open(QIODevice::WriteOnly | QIODevice::Truncate) || out.write(*bytes) != bytes->size()) { std::cerr << "cannot write\n"; return 1; }
    return 0;
}
// --change-master: ConnectionXml::changeMaster from the default master to SECRETFILE's.
int changeMaster(const QStringList& args) {
    if (args.size() != 3) { std::cerr << "--change-master IN OUT SECRETFILE\n"; return 2; }
    QFile in(args[0]), secretFile(args[2]);
    if (!in.open(QIODevice::ReadOnly) || !secretFile.open(QIODevice::ReadOnly)) { std::cerr << "cannot read input\n"; return 2; }
    const Secret previous(QByteArray("mR3m"));
    auto xml = ConnectionXml::read(in.readAll(), &previous); if (!xml) { std::cerr << "cannot unlock input\n"; return 1; }
    auto value = secretFile.readAll(); while (value.endsWith('\n') || value.endsWith('\r')) value.chop(1);
    const Secret replacement(value); value.fill('\0');
    if (!xml->changeMaster(previous, replacement)) { std::cerr << "changeMaster failed\n"; return 1; }
    const auto bytes = xml->serialize(replacement); QFile out(args[1]);
    if (!bytes || !out.open(QIODevice::WriteOnly | QIODevice::Truncate) || out.write(*bytes) != bytes->size()) { std::cerr << "cannot write\n"; return 1; }
    return 0;
}
// MainWindow::fullscreenPane opens a FullscreenWindow and calls showFullScreen (a new
// Space on macOS). The driver keeps that window off screen: it still lays out, paints
// and grabs, so fullscreen scenarios never take over the display. The window names
// itself before its first child (DesktopView::prepareWindow's placeholder) is added.
class OffscreenFullscreen : public QObject {
public:
    using QObject::QObject;
    bool eventFilter(QObject* watched, QEvent* event) override {
        if (event->type() == QEvent::ChildAdded)
            if (auto* widget = qobject_cast<QWidget*>(watched); widget && widget->isWindow() && widget->objectName() == "fullscreenWindow")
                widget->setAttribute(Qt::WA_DontShowOnScreen);
        return false;
    }
};
void contextMenu(QWidget* target, QPoint at) {
    QContextMenuEvent event(QContextMenuEvent::Mouse, at, target->mapToGlobal(at));
    QApplication::sendEvent(target, &event);
}
}

int main(int argc, char** argv) {
    if (argc > 1 && QByteArray(argv[1]) == "--save-passwords") {
        QCoreApplication core(argc, argv); QStringList args;
        for (int i = 2; i < argc; ++i) args << QString::fromLocal8Bit(argv[i]);
        return savePasswords(args);
    }
    if (argc > 1 && QByteArray(argv[1]) == "--change-master") {
        QCoreApplication core(argc, argv); QStringList args;
        for (int i = 2; i < argc; ++i) args << QString::fromLocal8Bit(argv[i]);
        return changeMaster(args);
    }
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
    app.installEventFilter(new OffscreenFullscreen(&app));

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
            else if (words[1] == "session") {
                // The open session's dock tab (MainWindow::sessionMenu).
                for (auto* pane : window.findChildren<SessionPane*>()) {
                    if (!pane->isVisible()) continue;
                    for (QWidget* w = pane; w; w = w->parentWidget())
                        if (auto* dock = qobject_cast<ads::CDockWidget*>(w)) { target = dock->tabWidget(); break; }
                    if (target) break;
                }
                if (target) at = target->rect().center();
            }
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
        if (command == "grab" && words.size() == 3) {
            for (auto* widget : QApplication::topLevelWidgets())
                if (widget->isVisible() && widget->metaObject()->className() == words[1])
                    return widget->grab().save(words[2], "PNG") ? "ok" : "error save";
            return "error no-window " + words[1];
        }
        if (command == "grab-widget" && words.size() == 3) {
            for (auto* top : QApplication::topLevelWidgets())
                if (auto* widget = top->objectName() == words[1] ? top : top->findChild<QWidget*>(words[1]))
                    return widget->grab().save(words[2], "PNG") ? "ok" : "error save";
            return "error no-widget " + words[1];
        }
        if (command == "row" && words.size() == 3) {
            for (auto* top : QApplication::topLevelWidgets())
                if (auto* list = top->findChild<QListWidget*>(words[1])) { list->setCurrentRow(words[2].toInt()); return "ok"; }
            return "error no-list " + words[1];
        }
        if (command == "menu-pick" && words.size() == 2) {
            // Triggers the open popup's action with that object name, as a click does.
            auto* menu = qobject_cast<QMenu*>(QApplication::activePopupWidget()); if (!menu) return "error no-menu";
            for (auto* action : menu->actions())
                if (action->objectName() == words[1]) {
                    if (!action->isEnabled()) return "error disabled";
                    // The popup deletes itself (and its actions) once hidden: trigger, then close.
                    QTimer::singleShot(0, menu, [menu, action] { action->trigger(); menu->close(); }); return "ok";
                }
            return "error no-item " + words[1];
        }
        if (command == "menu-dump") {
            auto* menu = qobject_cast<QMenu*>(QApplication::activePopupWidget()); if (!menu) return "error no-menu";
            const auto g = menu->geometry();
            QStringList out{QString("%1,%2,%3,%4").arg(g.x()).arg(g.y()).arg(g.width()).arg(g.height())};
            for (auto* action : menu->actions()) {
                const auto r = menu->actionGeometry(action);
                QString flags; if (action->isEnabled()) flags += 'e'; if (action->isSeparator()) flags += 's';
                if (action->menu()) flags += 'm'; if (!action->icon().isNull()) flags += 'i';
                if (action->isCheckable()) flags += action->isChecked() ? "cx" : "c";
                out << action->objectName() + "|" + action->text() + "|" + action->shortcut().toString(QKeySequence::NativeText) + "|" + flags
                       + QString("|%1,%2,%3,%4").arg(r.x()).arg(r.y()).arg(r.width()).arg(r.height());
            }
            return "ok " + out.join(";");
        }
        if (command == "widgets") {
            // Every visible widget's class, objectName and geometry in window
            // coordinates, so the GPUI port can take exact layout from Qt.
            QWidget* root = &window;
            if (words.size() > 1) for (auto* widget : QApplication::topLevelWidgets())
                if (widget->isVisible() && widget->metaObject()->className() == words[1]) root = widget;
            QStringList out;
            for (auto* widget : root->findChildren<QWidget*>()) if (widget->isVisible()) {
                const auto origin = widget->mapTo(root, QPoint(0, 0));
                QString extra;
                if (auto* label = qobject_cast<QLabel*>(widget)) extra = "|" + QString(label->text()).replace(QLatin1Char('\n'), "\\n"); // one reply line
                out << widget->metaObject()->className() + QString("|") + widget->objectName()
                       + QString("|%1,%2,%3,%4").arg(origin.x()).arg(origin.y()).arg(widget->width()).arg(widget->height()) + extra;
            }
            return "ok " + out.join(";");
        }
        if (command == "connect") {
            auto* item = findItem(tree, rest); if (!item) return "error no-item " + rest;
            for (auto* parent = item->parent(); parent; parent = parent->parent()) parent->setExpanded(true);
            tree->setCurrentItem(item);
            auto* action = window.findChild<QAction*>("actionTreeConnect"); if (!action) return "error no-action";
            QTimer::singleShot(0, action, &QAction::trigger); return "ok";
        }
        if (command == "dialog-username") {
            for (auto* top : QApplication::topLevelWidgets()) {
                auto* dialog = qobject_cast<QDialog*>(top); if (!dialog || !dialog->isVisible()) continue;
                auto* edit = dialog->findChild<QLineEdit*>("usernameEdit"); if (!edit) continue;
                edit->setText(line.section(' ', 1)); return "ok";
            }
            return "error no-dialog";
        }
        if (command == "dialog-password" && words.size() == 2) {
            for (auto* top : QApplication::topLevelWidgets()) {
                auto* dialog = qobject_cast<QDialog*>(top); if (!dialog || !dialog->isVisible()) continue;
                // passwordEdit (RDP, VNC), authenticationEdit (SSH password or key passphrase) or
                // masterEdit (a connection file's password).
                auto* edit = dialog->findChild<QLineEdit*>("passwordEdit");
                if (!edit) edit = dialog->findChild<QLineEdit*>("authenticationEdit");
                if (!edit) edit = dialog->findChild<QLineEdit*>("masterEdit");
                if (!edit) continue;
                QFile file(words[1]); if (!file.open(QIODevice::ReadOnly)) return "error secret";
                edit->setText(QString::fromUtf8(file.readAll()).trimmed());
                auto* box = dialog->findChild<QDialogButtonBox*>(); auto* ok = box ? box->button(QDialogButtonBox::Ok) : nullptr;
                if (!ok) return "error no-ok";
                QTimer::singleShot(0, ok, &QPushButton::click); return "ok";
            }
            return "error no-dialog";
        }
        if (command == "notices") {
            auto* list = window.findChild<QListWidget*>("notificationsList"); if (!list) return "error no-list";
            QStringList out;
            for (int i = 0; i < list->count(); ++i)
                out << list->item(i)->data(Qt::UserRole + 2).toString() + "|" + list->item(i)->data(Qt::UserRole + 1).toString();
            return "ok " + out.join(QChar(0x1f));
        }
        if (command == "icon-of" && words.size() == 4) {
            for (auto* top : QApplication::topLevelWidgets())
                if (auto* button = top->findChild<QAbstractButton*>(words[1])) {
                    const int side = words[2].toInt();
                    return button->icon().pixmap(QSize(side, side), 2.0).save(words[3], "PNG") ? "ok" : "error save";
                }
            return "error no-button " + words[1];
        }
        if (command == "credential-request" && words.size() >= 3) {
            // SessionPane's in-session RDP prompt (RdpWorker::credentialsRequired); the answer is discarded.
            PromptCredentialProvider provider;
            auto* dialog = provider.request(&window, {line.section(' ', 2), words[1], true, QString(), false}, [](std::optional<TransientCredentials>) {});
            if (dialog) dialog->setObjectName("rdpGatewayCredentials");
            return dialog ? "ok" : "error open";
        }
        if (command == "certificate-review" && (words.size() == 4 || words.size() == 5)) {
            // VncCertificateDialog for a fixed certificate (the fixture's changes at each start),
            // with the reason the verifier gives for it; the answer is discarded.
            auto read = [](const QString& path) { QFile file(path); return file.open(QIODevice::ReadOnly) ? file.readAll() : QByteArray(); };
            const auto leaf = describeVncCertificate(read(words[1]));
            if (!leaf) return "error certificate";
            VncCertificateReview review{words[2], quint16(words[3].toUInt()), *leaf, verifyVncCertificate(words[2], leaf->der, {}, {}).reason, std::nullopt};
            if (words.size() == 5) {
                review.previous = describeVncCertificate(read(words[4]));
                if (!review.previous) return "error previous";
            }
            auto* dialog = new VncCertificateDialog(review, [](VncWorker::CertificateTrust) {}, &window);
            dialog->show();
            return "ok";
        }
        if (command == "text-width" && words.size() >= 2) {
            // The application font's advance, QFontMetrics::size (as QPushButton::sizeHint) and a
            // push button's size hint for TEXT.
            const auto text = line.section(' ', 1);
            QPushButton button(text);
            return "ok " + QString::number(QFontMetricsF(QApplication::font()).horizontalAdvance(text)) + " " +
                QString::number(QFontMetrics(QApplication::font()).size(Qt::TextShowMnemonic, text).width()) + " " +
                QString::number(button.sizeHint().width());
        }
        if (command == "icon-sources" && words.size() == 3) {
            const auto which = words[1] == "critical" ? QStyle::SP_MessageBoxCritical : words[1] == "question" ? QStyle::SP_MessageBoxQuestion : QStyle::SP_MessageBoxWarning;
            const auto icon = QApplication::style()->standardIcon(which);
            QStringList sizes;
            for (const auto& size : icon.availableSizes()) {
                icon.pixmap(size, 1.0).save(words[2] + "/" + QString::number(size.width()) + ".png", "PNG");
                sizes << QString::number(size.width());
            }
            return "ok " + icon.name() + " " + sizes.join(',');
        }
        if (command == "icon-pixmap" && words.size() == 4) {
            const auto which = words[1] == "critical" ? QStyle::SP_MessageBoxCritical : words[1] == "question" ? QStyle::SP_MessageBoxQuestion : QStyle::SP_MessageBoxWarning;
            const int side = words[2].toInt();
            const auto pixmap = QApplication::style()->standardIcon(which).pixmap(QSize(side, side), 2.0);
            return pixmap.save(words[3], "PNG") ? "ok" : "error save";
        }
        if (command == "message-button" && words.size() == 2) {
            for (auto* top : QApplication::topLevelWidgets()) {
                auto* box = qobject_cast<QMessageBox*>(top); if (!box || !box->isVisible()) continue;
                for (auto* button : box->buttons()) if (button->text().remove('&') == words[1]) {
                    QTimer::singleShot(0, button, &QAbstractButton::click); return "ok";
                }
                return "error no-button";
            }
            return "error no-dialog";
        }
        if (command == "dialog-cancel") {
            for (auto* top : QApplication::topLevelWidgets()) {
                auto* dialog = qobject_cast<QDialog*>(top); if (!dialog || !dialog->isVisible() || !dialog->findChild<QLineEdit*>()) continue;
                QTimer::singleShot(0, dialog, &QDialog::reject); return "ok";
            }
            return "error no-dialog";
        }
        if (command == "dialog-accept") {
            for (auto* top : QApplication::topLevelWidgets()) {
                auto* dialog = qobject_cast<QDialog*>(top); if (!dialog || !dialog->isVisible() || !dialog->findChild<QLineEdit*>()) continue;
                auto* box = dialog->findChild<QDialogButtonBox*>(); auto* ok = box ? box->button(QDialogButtonBox::Ok) : nullptr;
                if (!ok) return "error no-ok";
                QTimer::singleShot(0, ok, &QPushButton::click); return "ok";
            }
            return "error no-dialog";
        }
        if (command == "click" && words.size() == 2) {
            for (auto* top : QApplication::topLevelWidgets())
                if (auto* button = top->findChild<QPushButton*>(words[1]); button && button->isVisible()) {
                    QTimer::singleShot(0, button, &QPushButton::click); return "ok";
                }
            return "error no-button " + words[1];
        }
        if (command == "session-text" || command == "type") {
            const auto views = window.findChildren<TerminalView*>(); if (views.isEmpty() || !views.first()->screen()) return "error no-terminal";
            auto* view = views.first(); auto* screen = view->screen();
            if (command == "type") return view->sendText(QString(rest).replace("\\n", "\r")) ? "ok" : "error send";
            QStringList rows;
            for (int row = 0; row < screen->cells().height(); ++row) rows << screen->lineText(screen->historyLines() + row);
            return "ok " + rows.join(QChar(0x1f));
        }
        if (command == "disconnect") {
            auto* item = findItem(tree, rest); if (!item) return "error no-item " + rest;
            tree->setCurrentItem(item);
            auto* action = window.findChild<QAction*>("actionTreeDisconnect"); if (!action) return "error no-action";
            QTimer::singleShot(0, action, &QAction::trigger); return "ok";
        }
        if (command == "raise") {
            // [[view window] orderFrontRegardless]: in front of other apps' windows, no activation.
            auto view = reinterpret_cast<id>(window.winId());
            auto native = reinterpret_cast<id (*)(id, SEL)>(objc_msgSend)(view, sel_registerName("window"));
            if (!native) return "error no-native-window";
            // Floating level (3) keeps it uncovered for the measurement: covered windows stop rendering in both apps.
            reinterpret_cast<void (*)(id, SEL, long)>(objc_msgSend)(native, sel_registerName("setLevel:"), 3);
            reinterpret_cast<void (*)(id, SEL)>(objc_msgSend)(native, sel_registerName("orderFrontRegardless"));
            return "ok";
        }
        if (command == "session-stats") {
            if (const auto views = window.findChildren<TerminalView*>(); !views.isEmpty() && views.first()->screen())
                return QString("ok terminal %1").arg(views.first()->screen()->contentRevision());
            if (const auto views = window.findChildren<DesktopView*>(); !views.isEmpty()) {
                const auto* view = views.first();
                return QString("ok desktop %1x%2 %3 %4").arg(view->frame().width()).arg(view->frame().height())
                    .arg(view->frameRevision()).arg(view->presentedRevision());
            }
            return "error no-session";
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
