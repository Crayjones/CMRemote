#include "MainWindow.h"
#include "ClipboardDriver.h"
#include "ConnectionXml.h"
#include "GridDriver.h"
#include "ProfileEditor.h"
#include "SessionPane.h"
#include "SshWorker.h"
#include "TerminalScreen.h"
#include "Views.h"
#include <QAction>
#include <QDialog>
#include <QDir>
#include <QElapsedTimer>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QLabel>
#include <QTcpServer>
#include <QTcpSocket>
#include <QTemporaryDir>
#include <QTest>

namespace {
const QString profileId = "e6683f1f-4e06-4200-9a17-89cd30c68b12";
QString fixtureDirectory() {
    const auto build = qEnvironmentVariable("RM_BUILD_DIR");
    if (build.isEmpty()) qFatal("Run Telnet session tests through scripts/env.py.");
    return build + "/test-data/telnet-sessions-XXXXXX";
}
bool fixture(const QString& path, const QString& protocol, quint16 port, bool localEcho = true) {
    auto xml = ConnectionXml::create(); Secret master(QByteArray("mR3m"));
    const QJsonObject profile{{"id", profileId}, {"name", "Owned switch"}, {"kind", "connection"}, {"parent", QJsonValue()},
        {"overrides", QJsonObject{{"host", "127.0.0.1"}, {"username", "private-account"}, {"protocol", protocol}, {"port", port}, {"local_echo", localEcho}}}};
    const auto projection = QJsonDocument(QJsonObject{{"schema_version", 2}, {"profiles", QJsonArray{profile}}}).toJson(QJsonDocument::Compact);
    if (!xml || !xml->unlock(master) || !xml->patch(master, projection)) return false;
    const auto output = xml->serialize(master); QFile file(path);
    return output && file.open(QIODevice::WriteOnly) && file.write(*output) == output->size();
}
// Accepts one connection at a time and records what it receives.
class Server final : public QObject {
public:
    Server() {
        server_.listen(QHostAddress::LocalHost);
        connect(&server_, &QTcpServer::newConnection, this, [this] {
            socket = server_.nextPendingConnection(); ++accepted; received.clear();
            connect(socket, &QTcpSocket::readyRead, this, [this, from = socket] { received += from->readAll(); });
        });
    }
    quint16 port() const { return server_.serverPort(); }
    QTcpSocket* socket = nullptr; int accepted = 0; QByteArray received;
private:
    QTcpServer server_;
};
QString status(SessionPane* pane) { return pane->findChild<QLabel*>("sessionStatus")->text(); }
bool shows(TerminalView* view, const QString& text) {
    auto* screen = view->screen();
    for (int i = 0; i < screen->historyLines() + screen->cells().height(); ++i) if (screen->lineText(i).contains(text)) return true;
    return false;
}
}

class TelnetSessionsTest : public QObject {
    Q_OBJECT
private slots:
    void initTestCase() { QVERIFY(QDir().mkpath(qEnvironmentVariable("RM_BUILD_DIR") + "/test-data")); }
    void cleanup() { QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000); }
    void typedEndpoints() {
        for (const auto* protocol : {"telnet", "raw"}) {
            const bool raw = QString(protocol) == "raw"; const auto parse = raw ? parseRawTarget : parseTelnetTarget;
            struct Target { const char *input, *host; quint16 port; };
            for (const auto& example : {Target{"SWITCH", "switch", 23}, Target{"switch:2001", "switch", 2001}, Target{"[::1]:9100", "::1", 9100}, Target{"::1", "::1", 23}}) {
                const auto target = parse(example.input); QVERIFY(target); QCOMPARE(target->protocol, QString(protocol));
                QCOMPARE(target->host, QString(example.host)); QCOMPARE(target->port, example.port); QVERIFY(sessionTarget(target->overrides()) == *target);
            }
            for (const auto* bad : {"", "telnet://switch", "user@switch", "switch:0"}) QVERIFY(!parse(bad));
            // An account is not part of these sessions, so it cannot split them into two tabs.
            auto account = *parse("switch"); account.username = "someone@example"; account.domain = "EXAMPLE"; QVERIFY(*normalizeSessionTarget(account) == *parse("switch"));
            auto keys = *parse("switch"); keys.localEcho = false; QCOMPARE(keys == *parse("switch"), !raw);
        }
    }
    void quickConnectOpensWithoutAsking() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); Server server;
        MainWindow window(directory.filePath("connections.xml"), true); window.resize(1000, 650); window.show(); QTRY_COMPARE(window.documentState(), MainWindow::DocumentState::Open);
        window.setQuickConnectProtocol("telnet"); window.quickConnect("127.0.0.1:" + QString::number(server.port()));
        QVERIFY(!window.findChild<QDialog*>("CredentialsDialog")); QVERIFY(!window.findChild<QDialog*>("SshCredentialsDialog"));
        auto* pane = window.findChild<SessionPane*>(); QVERIFY(pane); auto* view = pane->findChild<TerminalView*>(); QVERIFY(view);
        QTRY_COMPARE(status(pane), QString("Telnet — connected, UNENCRYPTED"));
        // The server asks for the account on the terminal and echoes for itself.
        server.socket->write("\xff\xfb\x01\xff\xfb\x03\xff\xfd\x1flogin: "); QTRY_VERIFY(shows(view, "login:")); QVERIFY(!shows(view, "\xff"));
        const auto cells = view->screen()->cells(); const char size[] = {'\xff', '\xfa', 31, char(cells.width() >> 8), char(cells.width()), char(cells.height() >> 8), char(cells.height()), '\xff', '\xf0'};
        QTRY_VERIFY(server.received.endsWith(QByteArray(size, sizeof size))); server.received.clear();
        QTest::keyClicks(view, "someone"); QTest::keyClick(view, Qt::Key_Return); QTRY_COMPARE(server.received, QByteArray("someone\r\n")); QVERIFY(!shows(view, "someone"));
        server.socket->write("\r\nbye\r\n"); server.socket->disconnectFromHost(); QTRY_VERIFY(status(pane).contains("disconnected")); QVERIFY(shows(view, "bye"));
        window.reconnectCurrent(); QTRY_COMPARE(server.accepted, 2); QVERIFY(!window.findChild<QDialog*>("CredentialsDialog"));
        QTRY_COMPARE(status(window.findChild<SessionPane*>()), QString("Telnet — connected, UNENCRYPTED"));
    }
    void savedRawConnectionFollowsLocalEcho() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); Server server;
        for (const bool echo : {true, false}) {
            const auto path = directory.filePath(echo ? "lines.xml" : "keys.xml"); QVERIFY(fixture(path, "raw", server.port(), echo));
            MainWindow window(path, true); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId})); server.accepted = 0;
            // The file's passwords stay locked: this connection has none.
            window.connectSelected(); QTRY_COMPARE(server.accepted, 1); auto* pane = window.findChild<SessionPane*>(); auto* view = pane->findChild<TerminalView*>();
            QTRY_COMPARE(status(pane), QString("RAW — connected, UNENCRYPTED")); QCOMPARE(pane->target().localEcho, echo); QVERIFY(pane->target().username.isEmpty());
            QTest::keyClicks(view, "helpx"); QTest::keyClick(view, Qt::Key_Backspace);
            if (echo) { QTRY_VERIFY(shows(view, "help") && !shows(view, "helpx")); QVERIFY(server.received.isEmpty()); }
            QTest::keyClick(view, Qt::Key_Return); QTRY_COMPARE(server.received, QByteArray(echo ? "help\r\n" : "helpx\x7f\r")); if (!echo) QVERIFY(!shows(view, "help"));
            server.socket->write("one\ntwo"); QTRY_VERIFY(shows(view, "two"));
            QElapsedTimer timer; timer.start(); window.closeTab(0); QVERIFY(timer.elapsed() < 500); QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000);
        }
    }
    void pastedLinesArriveAsReturns() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); Server server; auto host = std::make_shared<TestClipboardEndpoint>();
        for (const bool echo : {true, false}) {
            const auto path = directory.filePath(echo ? "lines.xml" : "keys.xml"); QVERIFY(fixture(path, "raw", server.port(), echo));
            MainWindow window(path, true, nullptr, host); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId}));
            window.connectSelected(); auto* pane = window.findChild<SessionPane*>(); QTRY_COMPARE(status(pane), QString("RAW — connected, UNENCRYPTED")); server.received.clear();
            // Devices take a configuration line by line, whichever system it was copied on.
            host->text = "vlan 10\n name one\r\nexit\r"; QVERIFY(pane->findChild<TerminalView*>()->pasteClipboard());
            QTRY_COMPARE(server.received, QByteArray(echo ? "vlan 10\r\n name one\r\nexit\r\n" : "vlan 10\r name one\rexit\r"));
        }
    }
    void configShowsOnlyWhatApplies() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); const auto path = directory.filePath("connections.xml"); QVERIFY(fixture(path, "telnet", 23));
        MainWindow window(path, true); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId}));
        for (const auto* key : {"username", "password", "domain", "ssh_auth", "winrm_https", "local_echo"}) QVERIFY2(gridRow(window, key)->isHidden(), key);
        QVERIFY(!window.findChild<ProfileEditor*>()->canEditPassword()); QVERIFY(!window.findChild<QAction*>("actionDifferentCredentials")->isEnabled());
        setGridChoice(window, "protocol", "raw"); QVERIFY(waitGridSaved(window)); QVERIFY(!gridRow(window, "local_echo")->isHidden()); QCOMPARE(gridValue(window, "port").toInt(), 23);
        setGridChoice(window, "local_echo", false); QVERIFY(waitGridSaved(window));
        setGridChoice(window, "protocol", "ssh"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 22); QVERIFY(gridRow(window, "local_echo")->isHidden()); QVERIFY(!gridRow(window, "password")->isHidden());
        QCOMPARE(gridValue(window, "username").toString(), QString("private-account"));
    }
    void failuresAreExplained() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); quint16 port = 0; { QTcpServer unused; QVERIFY(unused.listen(QHostAddress::LocalHost)); port = unused.serverPort(); }
        MainWindow window(directory.filePath("connections.xml"), true); window.show(); QTRY_COMPARE(window.documentState(), MainWindow::DocumentState::Open);
        window.setQuickConnectProtocol("raw"); window.quickConnect("127.0.0.1:" + QString::number(port)); QTRY_COMPARE_WITH_TIMEOUT(status(window.findChild<SessionPane*>()), QString("The server could not be reached."), 10000);
    }
    // On request only: a Telnet server whose account has a shell prompt ending in "$".
    void liveSessionThroughShell() {
        const auto get = [](const char* name) { return qEnvironmentVariable(QByteArray("CMREMOTE_TELNET_") + name); };
        if (get("ADDRESS").isEmpty()) QSKIP("Needs a Telnet server: set CMREMOTE_TELNET_ADDRESS, _USER and _PASSWORD");
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); MainWindow window(directory.filePath("connections.xml"), true); window.resize(1100, 700); window.show(); QTRY_COMPARE(window.documentState(), MainWindow::DocumentState::Open);
        window.setQuickConnectProtocol("telnet"); window.quickConnect(get("ADDRESS")); auto* pane = window.findChild<SessionPane*>(); QVERIFY(pane); auto* view = pane->findChild<TerminalView*>(); QVERIFY(view);
        const auto type = [&](const QString& text) { QTest::keyClicks(view, text); QTest::keyClick(view, Qt::Key_Return); };
        const auto count = [&](const QString& text) { int found = 0; auto* screen = view->screen(); for (int i = 0; i < screen->historyLines() + screen->cells().height(); ++i) found += screen->lineText(i).trimmed() == text; return found; };
#ifdef Q_OS_MACOS
        constexpr auto control = Qt::MetaModifier; // Qt calls the Command key Control here
#else
        constexpr auto control = Qt::ControlModifier;
#endif
        QTRY_VERIFY_WITH_TIMEOUT(shows(view, "login:"), 15000); type(get("USER")); QTRY_VERIFY_WITH_TIMEOUT(shows(view, "assword:"), 10000); type(get("PASSWORD"));
        const auto text = [&] { QStringList lines; auto* screen = view->screen(); for (int i = 0; i < screen->historyLines() + screen->cells().height(); ++i) lines << screen->lineText(i); return lines.join('\n').trimmed(); };
        QTRY_VERIFY2_WITH_TIMEOUT(text().endsWith('$'), qPrintable(text()), 15000); QVERIFY(!shows(view, get("PASSWORD")));
        // Backspace, the arrow keys and the window size work as in SSH.
        QTest::keyClicks(view, "echo $((6*7))x"); QTest::keyClick(view, Qt::Key_Backspace); QTest::keyClick(view, Qt::Key_Return); QTRY_COMPARE_WITH_TIMEOUT(count("42"), 1, 10000);
        QTest::keyClick(view, Qt::Key_Up); QTest::keyClick(view, Qt::Key_Return); QTRY_COMPARE_WITH_TIMEOUT(count("42"), 2, 10000);
        window.resize(900, 600); QTest::qWait(300); const auto cells = view->screen()->cells(); type("stty size"); QTRY_COMPARE_WITH_TIMEOUT(count(QString("%1 %2").arg(cells.height()).arg(cells.width())), 1, 10000);
        // Interrupting a flood of output, which a server may follow with an urgent data mark.
        for (int i = 0; i < 5; ++i) {
            type("yes"); QTest::qWait(300); QTest::keyClick(view, Qt::Key_C, control); const auto mark = QString("after-%1").arg(i);
            QTest::qWait(150); type("echo " + mark); QTRY_VERIFY2_WITH_TIMEOUT(count(mark) == 1, qPrintable(mark + ": " + text().right(400)), 20000); QVERIFY(!shows(view, QString(QChar(0xfffd))));
        }
        type("exit"); QTRY_VERIFY_WITH_TIMEOUT(status(pane).contains("disconnected") || status(pane).contains("lost"), 10000);
    }
};
QTEST_MAIN(TelnetSessionsTest)
#include "telnet_sessions.moc"
