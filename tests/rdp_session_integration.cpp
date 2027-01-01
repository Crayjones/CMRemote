#include "MainWindow.h"
#include "SessionPane.h"
#include "RdpWorker.h"
#include "Views.h"
#include "VncCertificateDialog.h"
#include "Appearance.h"
#include "ConnectionXml.h"
#include "DocumentService.h"
#include "ClipboardDriver.h"
#include "GridDriver.h"
#include <QAction>
#include <QContextMenuEvent>
#include <QDialog>
#include <QDir>
#include <QFile>
#include <QFileDialog>
#include <QProgressDialog>
#include <QJsonArray>
#include <QJsonDocument>
#include <QLabel>
#include <QMenu>
#include <QMessageBox>
#include <QAbstractButton>
#include <QPushButton>
#include <QSignalSpy>
#include <QTabBar>
#include "SessionTabs.h"
#include <QTemporaryDir>
#include <QTest>

class SessionIntegration : public QObject {
    Q_OBJECT
    const QString profile_ = "b5a39219-b8ee-44fa-8728-8d18a577b4c5";
    bool createConnection(const QString& path, bool clipboard = false) {
        const auto password = qgetenv("RM_RDP_TEST_PASSWORD"); const int port = qEnvironmentVariableIntValue("RM_RDP_TEST_PORT");
        if (password.isEmpty() || port <= 0 || port > 65535) return false;
        const Secret master(QByteArray("mR3m")); auto xml = ConnectionXml::create(); if (!xml) return false;
        SessionTarget target{"127.0.0.1", quint16(port), "rdpfixture"}; target.options.resolution = "800x600"; target.options.automaticResize = false;
        const QJsonObject profile{{"id", profile_}, {"name", "Owned session fixture"}, {"kind", "connection"}, {"parent", QJsonValue::Null},
            {"overrides", QJsonObject{{"protocol", "rdp"}, {"host", target.host}, {"port", port}, {"username", target.username},
                {"resolution", "800x600"}, {"automatic_resize", false}, {"clipboard", clipboard}}}};
        if (!xml->patch(master, QJsonDocument(QJsonObject{{"schema_version", 2}, {"profiles", QJsonArray{profile}}}).toJson(QJsonDocument::Compact)) ||
            !xml->setPassword(master, profile_, Secret(password)) || !xml->authorizePasswords(master, profile_, {{profile_, target}})) return false;
        auto bytes = xml->serialize(master); if (!bytes || bytes->contains(password)) return false;
        QFile file(path); return file.open(QIODevice::WriteOnly) && file.write(*bytes) == bytes->size();
    }
    bool show(QWidget& window) {
        window.resize(1100, 850); window.show();
        if (QGuiApplication::platformName() == "offscreen") return true;
        if (!QTest::qWaitForWindowExposed(&window)) return false;
#ifdef Q_OS_MACOS
        activateNativeTestApplication(&window);
#endif
        window.raise(); window.activateWindow(); return QTest::qWaitForWindowActive(&window);
    }
    SessionPane* connectSaved(MainWindow& window) {
        if (!QTest::qWaitFor([&] { return !window.connectionFiles().isEmpty() &&
            window.findChild<DocumentService*>()->status(window.connectionFiles().first())->metadataAvailable; }, 15000)) return nullptr;
        if (!window.selectConnectionProfile({window.connectionFiles().first(), profile_})) return nullptr;
        window.connectSelected();
        auto tabs = sessionTabs(window);
        if (!QTest::qWaitFor([&] { return tabs->count() == 1 || window.findChild<QDialog*>("CredentialsDialog"); }, 15000) ||
            window.findChild<QDialog*>("CredentialsDialog")) return nullptr;
        auto* pane = qobject_cast<SessionPane*>(tabs->currentWidget());
        // Opening the first desktop leaves the window active, whatever Qt does to it.
        if (QGuiApplication::platformName() != "offscreen" && !QTest::qWaitForWindowActive(&window)) return nullptr;
        if (!pane || !acceptCertificate(pane)) return nullptr;
        return ready(pane) ? pane : nullptr;
    }
    bool acceptCertificate(SessionPane* pane) {
        // The fixture's certificate is self-signed, so connecting asks about it.
        auto* view = pane->findChild<DesktopView*>();
        if (!QTest::qWaitFor([&] { return pane->findChild<VncCertificateDialog*>() || !view->frame().isNull(); }, 20000)) return false;
        auto* review = pane->findChild<VncCertificateDialog*>(); if (!review) return true;
        // A window manager returns to the window once its dialog closes; the test display has none.
        review->findChild<QPushButton*>("vncTrustOnce")->click(); return show(*pane->window());
    }
    bool ready(SessionPane* pane) {
        auto* view = pane->findChild<DesktopView*>();
        if (!QTest::qWaitFor([&] { return pane->clipboardSharingAvailable() && view->frame().size() == QSize(800, 600) &&
            view->frame().pixelColor(0, 0).green() >= 70; }, 20000)) return false;
        view->setFocus();
        if (QGuiApplication::platformName() != "offscreen") {
            QSignalSpy frames(view, &DesktopView::framePresented);
            if (!QTest::qWaitFor([&] { return !frames.isEmpty(); }, 10000) || !view->rendererAvailable()) return false;
        }
        return true;
    }
    bool sharing(MainWindow& window, SessionPane* pane, bool enabled) {
        auto tabs = sessionTabs(window); openTabMenu(tabs, tabs->indexOf(pane));
        auto* menu = window.findChild<QMenu*>("sessionContextMenu"); if (!menu) return false;
        auto* action = menu->findChild<QAction*>("actionSessionClipboard");
        const bool valid = action && action->isCheckable() && action->isEnabled() && action->isChecked() == pane->clipboardSharingEnabled();
        if (valid && action->isChecked() != enabled) action->trigger();
        menu->close(); QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
        if (!show(window)) return false;
        auto* view = pane->findChild<DesktopView*>(); view->setFocus();
        if (QGuiApplication::platformName() != "offscreen" && !QTest::qWaitFor([&] {
            return view->hasFocus() && view->isActiveWindow() && QGuiApplication::applicationState() == Qt::ApplicationActive;
        }, 5000)) return false;
        return valid && pane->clipboardSharingEnabled() == enabled;
    }
    QPoint position(DesktopView* view, QPoint remote) {
        const QSize size = view->frame().size().scaled(view->size(), Qt::KeepAspectRatio);
        const QPoint origin((view->width() - size.width()) / 2, (view->height() - size.height()) / 2);
        return origin + QPoint(qRound(qreal(remote.x()) * size.width() / 800), qRound(qreal(remote.y()) * size.height() / 600));
    }
    void move(DesktopView* view, QPoint remote) {
        const auto local = position(view, remote);
        QTest::mouseMove(view->window()->windowHandle(), view->mapTo(view->window(), local));
    }
private slots:
    void initTestCase() { applyAppearance(*qApp); qApp->setQuitOnLastWindowClosed(false); }
    void remoteCursorsThroughShell() {
        QTemporaryDir dir; QVERIFY(dir.isValid()); const auto path = dir.filePath("confCons.xml"); QVERIFY(createConnection(path));
        auto host = std::make_shared<TestClipboardEndpoint>(); MainWindow window(path, false, nullptr, host); QVERIFY(show(window));
        auto* pane = connectSaved(window); QVERIFY(pane); auto* view = pane->findChild<DesktopView*>();
        move(view, {760, 560}); QTest::qWait(200);
        QList<QImage> images;
        for (QPoint remote : {QPoint(150, 140), QPoint(370, 140), QPoint(630, 140), QPoint(150, 280), QPoint(370, 280)}) {
            move(view, remote); QTest::qWait(200);
            QCursor cursor; QImage image;
            QVERIFY(QTest::qWaitFor([&] {
                cursor = view->cursor(); image = cursor.pixmap().toImage();
                return cursor.shape() == Qt::BitmapCursor && !image.isNull() && (images.isEmpty() || image != images.last());
            }, 10000));
            QVERIFY(image.width() > 0 && image.height() > 0); QVERIFY(cursor.hotSpot().x() >= 0 && cursor.hotSpot().y() >= 0);
            QVERIFY(cursor.hotSpot().x() < image.width() / image.devicePixelRatio() && cursor.hotSpot().y() < image.height() / image.devicePixelRatio());
            images.append(image);
        }
        move(view, {150, 140}); QTRY_COMPARE_WITH_TIMEOUT(view->cursor().pixmap().toImage(), images.first(), 10000);
        QCOMPARE(host->reads, 0); QCOMPARE(host->writes, 0); QCOMPARE(host->watches, 0);
        window.disconnectCurrent(); QCOMPARE(view->cursor().shape(), Qt::ArrowCursor);
        QTest::qWait(100); QCOMPARE(view->cursor().shape(), Qt::ArrowCursor);
        window.closeTab(0); QCOMPARE(window.sessionCount(), size_t(0)); window.close();
    }
    void bidirectionalTextClipboardThroughShell() {
        QTemporaryDir dir; QVERIFY(dir.isValid()); const auto path = dir.filePath("confCons.xml"); QVERIFY(createConnection(path));
        auto host = std::make_shared<TestClipboardEndpoint>();
        host->text = QString::fromUtf8("host-session-clipboard\nemoji: \xf0\x9f\x98\x80");
        MainWindow window(path, false, nullptr, host); QVERIFY(show(window)); auto* pane = connectSaved(window); QVERIFY(pane);
        auto* view = pane->findChild<DesktopView*>(); QVERIFY(!pane->clipboardSharingEnabled());
        QCOMPARE(host->reads, 0); QCOMPARE(host->writes, 0); QCOMPARE(host->watches, 0);
        QVERIFY(sharing(window, pane, true)); QTRY_VERIFY(host->reads > 0);
        QTest::mouseClick(view, Qt::LeftButton, Qt::NoModifier, position(view, {400, 400}));
        QTest::qWait(500); // Let the server receive the initial format offer before asking its widget to paste.
        QSignalSpy keys(view, &DesktopView::keyInput); QTest::keyClick(view, Qt::Key_F8); QCOMPARE(keys.count(), 2);
        QVERIFY2(QTest::qWaitFor([&] { return host->text == std::optional<QString>("paste-verified"); }, 15000),
            qPrintable(QString("Clipboard paste failed: reads=%1 writes=%2 focused=%3 active=%4 connected=%5")
                .arg(host->reads).arg(host->writes).arg(view->hasFocus()).arg(view->isActiveWindow()).arg(pane->clipboardSharingAvailable()) +
                QString(" initial=%1 host-copy=%2 mismatch=%3 unavailable=%4")
                    .arg(host->text == std::optional<QString>("server-session-initial"))
                    .arg(host->text == std::optional<QString>(QString::fromUtf8("host-session-clipboard\nemoji: \xf0\x9f\x98\x80")))
                    .arg(host->text == std::optional<QString>("paste-mismatch")).arg(host->text == std::optional<QString>("paste-unavailable"))));
        QTest::keyClick(view, Qt::Key_F6);
        QTRY_VERIFY_WITH_TIMEOUT(host->text == std::optional<QString>(QString::fromUtf8("server-session-clipboard\nemoji: \xf0\x9f\x98\x80")), 15000);
        const auto writes = host->writes; emit host->changed(); QTest::qWait(250); QCOMPARE(host->writes, writes);
        QVERIFY(sharing(window, pane, false)); const auto reads = host->reads;
        QTest::keyClick(view, Qt::Key_F7); QTest::qWait(500); QCOMPARE(host->reads, reads); QCOMPARE(host->writes, writes);
        window.disconnectCurrent(); QVERIFY(!pane->clipboardSharingEnabled()); QVERIFY(!pane->clipboardSharingAvailable());
        QPointer<SessionPane> retired = pane;
        QTest::qWait(1000); // The owned xrdp desktop survives transport closure.
        window.reconnectCurrent(); auto tabs = sessionTabs(window);
        QTRY_VERIFY(tabs->count() == 1 && tabs->currentWidget() != retired.data());
        pane = qobject_cast<SessionPane*>(tabs->currentWidget()); QVERIFY(pane);
        QVERIFY(acceptCertificate(pane)); QVERIFY(ready(pane)); QVERIFY(!pane->clipboardSharingEnabled());
        QCOMPARE(host->reads, reads); QCOMPARE(host->writes, writes);
        QVERIFY(sharing(window, pane, true)); window.closeTab(0); QCOMPARE(window.sessionCount(), size_t(0));
        const auto closedReads = host->reads; host->copy("synthetic after close"); QCOMPARE(host->reads, closedReads); window.close();
    }
    void savedClipboardSettingStartsSharingThroughShell() {
        // Redirect → Clipboard on a saved connection shares text from the start.
        QTemporaryDir dir; QVERIFY(dir.isValid()); const auto path = dir.filePath("confCons.xml"); QVERIFY(createConnection(path, true));
        auto host = std::make_shared<TestClipboardEndpoint>(); const auto text = QString::fromUtf8("host-session-clipboard\nemoji: \xf0\x9f\x98\x80"); host->text = text;
        MainWindow window(path, false, nullptr, host); QVERIFY(show(window)); auto* pane = connectSaved(window); QVERIFY(pane);
        QVERIFY(pane->target().options.clipboard); QTRY_VERIFY(pane->clipboardSharingEnabled()); QTRY_VERIFY(host->reads > 0);
        // The remote program copies text of its own when it starts, which may replace what was offered: copy again then.
        auto* view = pane->findChild<DesktopView*>(); bool pasted = false;
        for (int attempt = 0; attempt < 5 && !pasted; ++attempt) {
            if (host->text != std::optional<QString>(text)) host->copy(text);
            QTest::mouseClick(view, Qt::LeftButton, Qt::NoModifier, position(view, {400, 400})); QTest::qWait(500); QTest::keyClick(view, Qt::Key_F8);
            pasted = QTest::qWaitFor([&] { return host->text == std::optional<QString>("paste-verified"); }, 3000);
        }
        QVERIFY2(pasted, qPrintable(host->text.value_or("no text")));
        window.closeTab(0); QCOMPARE(window.sessionCount(), size_t(0)); window.close();
    }
    void remoteFilesLandOnHostClipboardThroughShell() {
        // Files copied on the remote computer are saved to a temporary folder and put on the host clipboard.
        QTemporaryDir dir; QVERIFY(dir.isValid());
        const auto path = dir.filePath("confCons.xml"); QVERIFY(createConnection(path));
        auto host = std::make_shared<TestClipboardEndpoint>();
        MainWindow window(path, false, nullptr, host); QVERIFY(show(window)); auto* pane = connectSaved(window); QVERIFY(pane);
        QVERIFY(sharing(window, pane, true)); auto* view = pane->findChild<DesktopView*>();
        QTest::mouseClick(view, Qt::LeftButton, Qt::NoModifier, position(view, {400, 400})); QTest::qWait(500);
        QSignalSpy notices(pane, &SessionPane::fileTransferNotice);
        QTest::keyClick(view, Qt::Key_F9);
        QVERIFY(QTest::qWaitFor([&] { return host->fileWrites > 0 || !notices.isEmpty(); }, 60000));
        QVERIFY2(notices.isEmpty(), notices.isEmpty() ? "" : qPrintable(notices.last()[0].toString()));
        QCOMPARE(host->fileWrites, 1); QCOMPARE(host->files.size(), 2);
        const auto read = [](const QString& file) { QFile f(file); return f.open(QIODevice::ReadOnly) ? f.readAll() : QByteArray("<missing>"); };
        QByteArray blocks(1500000, '\0'); for (int i = 0; i < blocks.size(); ++i) blocks[i] = char(i % 251);
        const QDir staged = QFileInfo(host->files[0]).dir();
        QCOMPARE(host->files, QStringList({staged.filePath("blocks.bin"), staged.filePath("report.txt")}));
        QCOMPARE(read(staged.filePath("report.txt")), QByteArray("remote-file-fixture\n"));
        QVERIFY(read(staged.filePath("blocks.bin")) == blocks);
        QCOMPARE(staged.entryList(QDir::Files | QDir::Hidden).size(), 2); // no partial files left behind
        QVERIFY(!pane->findChild<QProgressDialog*>("remoteFilesProgress"));
        // The saved files are this session's own copy: never offered back to the remote computer.
        QTest::qWait(1000); QCOMPARE(host->fileWrites, 1);
        window.closeTab(0); QCOMPARE(window.sessionCount(), size_t(0));
        QVERIFY(QFileInfo::exists(staged.filePath("report.txt"))); // still pasteable after the tab closes
        window.close();
    }
};
QTEST_MAIN(SessionIntegration)
#include "rdp_session_integration.moc"
