#include "MainWindow.h"
#include "ConnectionXml.h"
#include "GridDriver.h"
#include "SessionPane.h"
#include "SshAuthentication.h"
#include "SshCredentialsDialog.h"
#include "SshHostKeyService.h"
#include "SshTransferDialog.h"
#include "SshWorker.h"
#include "SshServer.h"
#include "Views.h"
#include <QAction>
#include <QDir>
#include <QElapsedTimer>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QLabel>
#include <QListWidget>
#include <QProcess>
#include <QPushButton>
#include <QRegularExpression>
#include <QLineEdit>
#include <QStandardPaths>
#include <QTcpServer>
#include <QTcpSocket>
#include <QTemporaryDir>
#include <QTest>

namespace {
const QString Folder = "11111111-1111-4111-8111-111111111111", Near = "22222222-2222-4222-8222-222222222222", Far = "33333333-3333-4333-8333-333333333333",
              Target = "44444444-4444-4444-8444-444444444444";
QString fixtureDirectory() {
    const auto build = qEnvironmentVariable("RM_BUILD_DIR");
    if (build.isEmpty()) qFatal("Run SSH tunnel tests through scripts/env.py.");
    return build + "/test-data/ssh-tunnels-XXXXXX";
}
QJsonObject node(const QString& id, const QString& name, const QJsonObject& settings, const QString& parent = {}) {
    return {{"id", id}, {"name", name}, {"kind", id == Folder ? "folder" : "connection"}, {"parent", parent.isEmpty() ? QJsonValue() : QJsonValue(parent)}, {"overrides", settings}};
}
bool save(const QString& path, const QJsonArray& profiles) {
    auto xml = ConnectionXml::create(); Secret master(QByteArray("mR3m"));
    const auto projection = QJsonDocument(QJsonObject{{"schema_version", 2}, {"profiles", profiles}}).toJson(QJsonDocument::Compact);
    if (!xml || !xml->unlock(master) || !xml->patch(master, projection)) return false;
    const auto output = xml->serialize(master); QFile file(path);
    return output && file.open(QIODevice::WriteOnly) && file.write(*output) == output->size();
}
struct JumpHost : SshServer { JumpHost() : SshServer(fixtureDirectory()) {} };
class Server final : public QObject {
public:
    explicit Server(QByteArray greeting = {}) {
        server_.listen(QHostAddress::LocalHost);
        connect(&server_, &QTcpServer::newConnection, this, [this, greeting] {
            socket = server_.nextPendingConnection(); ++accepted; socket->write(greeting);
            connect(socket, &QTcpSocket::readyRead, this, [this, from = socket.data()] { received += from->readAll(); });
        });
    }
    quint16 port() const { return server_.serverPort(); }
    QPointer<QTcpSocket> socket; int accepted = 0; QByteArray received;
private:
    QTcpServer server_;
};
QString status(SessionPane* pane) { return pane ? pane->findChild<QLabel*>("sessionStatus")->text() : QString(); }
QString lastNotice(MainWindow& window) { const auto* item = window.findChild<QListWidget*>("notificationsList")->currentItem(); return item ? item->data(Qt::UserRole + 1).toString() : QString(); }
SessionPane* connectTarget(MainWindow& window) {
    window.show(); if (!QTest::qWaitFor([&] { return window.selectConnectionProfile({window.connectionFiles().first(), Target}); }, 5000)) return nullptr;
    window.connectSelected(); SessionPane* pane = nullptr; (void)QTest::qWaitFor([&] { return (pane = window.findChild<SessionPane*>()) != nullptr; }, 5000); return pane;
}
}
class SshTunnelsTest final : public QObject {
    Q_OBJECT
private slots:
    void everyProtocolGoesThroughTheTunnel_data() {
        QTest::addColumn<QString>("protocol"); QTest::addColumn<QByteArray>("greeting"); QTest::addColumn<QByteArray>("answer");
        QTest::newRow("raw") << "raw" << QByteArray("ready") << QByteArray();
        QTest::newRow("vnc") << "vnc" << QByteArray("RFB 003.008\n") << QByteArray("RFB 003.008\n");
        QTest::newRow("ssh") << "ssh" << QByteArray("SSH-2.0-Owned\r\n") << QByteArray("SSH-2.0-");
#ifdef RM_WITH_RDP
        QTest::newRow("rdp") << "rdp" << QByteArray() << QByteArray("\x03\x00\x00", 3);
#endif
    }
    void everyProtocolGoesThroughTheTunnel() {
        QFETCH(QString, protocol); QFETCH(QByteArray, greeting); QFETCH(QByteArray, answer);
        JumpHost jump; if (!jump.start()) QSKIP("Needs OpenSSH's sshd"); Server server(greeting); QTemporaryDir directory(fixtureDirectory()); const auto path = directory.filePath("connections.xml");
        // Proxy settings of this computer must not lead a connection around the tunnel.
        KeyAnswers answers; qputenv("NO_PROXY", "*"); qputenv("https_proxy", "http://127.0.0.1:9");
        QJsonObject target{{"protocol", protocol}, {"host", "127.0.0.1"}, {"port", server.port()}, {"ssh_tunnel", "Jump"}};
        // Sign-in with the key opens the target without a prompt; VNC and RAW have none before they connect.
        if (protocol == "ssh") { target["username"] = "someone"; target["ssh_auth"] = "private_key"; target["ssh_key_path"] = jump.key(); }
        QVERIFY(save(path, {node(Near, "Jump", jump.settings()), node(Target, "Server", target)}));
        MainWindow window(path, true, nullptr, {}, directory.filePath("ssh-host-keys.json")); window.show(); QTRY_COMPARE(window.documentState(), MainWindow::DocumentState::Open);
        if (protocol == "rdp") {
            // The credentials dialog of the target follows the tunnel's sign-in.
            QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), Target})); window.connectSelected();
            QDialog* dialog = nullptr; QTRY_VERIFY((dialog = window.findChild<QDialog*>()) && dialog->isVisible());
            for (auto* edit : dialog->findChildren<QLineEdit*>()) if (edit->isEnabled()) edit->setText("someone"); dialog->accept(); QTRY_VERIFY(window.findChild<SessionPane*>());
        } else QVERIFY(connectTarget(window));
        auto* pane = window.findChild<SessionPane*>(); QTRY_VERIFY2_WITH_TIMEOUT(server.accepted > 0 && server.received.startsWith(answer), qPrintable(status(pane) + server.received.toHex()), 15000);
        QTRY_VERIFY2(jump.opened(server.port()) > 0, jump.log);
        if (protocol == "raw") { auto* view = pane->findChild<TerminalView*>(); QTRY_COMPARE(status(pane), QString("RAW — connected, UNENCRYPTED")); QTest::keyClicks(view, "hello"); QTest::keyClick(view, Qt::Key_Return); QTRY_COMPARE(server.received, QByteArray("hello\r\n")); }
        if (protocol == "rdp") {
            // The server chooses TLS; FreeRDP answers with its handshake on the same connection.
            server.received.clear(); server.socket->write(QByteArray::fromHex("030000130ed000001234000200080001000000")); QTRY_VERIFY2(server.received.startsWith(QByteArray("\x16\x03", 2)), server.received.toHex());
        }
        // Closing the tab closes the tunnel, and never waits for it.
        QElapsedTimer timer; timer.start(); window.closeTab(0); QVERIFY(timer.elapsed() < 1000); QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000);
        qunsetenv("NO_PROXY"); qunsetenv("https_proxy");
    }
    void tunnelsChainAndTheirEndEndsTheSession() {
        JumpHost first, second; if (!first.start() || !second.start()) QSKIP("Needs OpenSSH's sshd"); Server server; QTemporaryDir directory(fixtureDirectory()); const auto path = directory.filePath("connections.xml");
        // The folder gives everything in it the tunnel; the jump host in that folder still connects directly.
        auto far = second.settings(); far["ssh_tunnel"] = "Near";
        QVERIFY(save(path, {node(Folder, "Site", {{"ssh_tunnel", "Near"}}), node(Near, "Near", first.settings(), Folder), node(Far, "Far", second.settings(), Folder),
            node(Target, "Server", {{"protocol", "raw"}, {"host", "127.0.0.1"}, {"port", server.port()}, {"ssh_tunnel", "Far"}}, Folder)}));
        KeyAnswers answers; MainWindow window(path, true, nullptr, {}, directory.filePath("ssh-host-keys.json")); auto* pane = connectTarget(window); QVERIFY(pane); QTRY_COMPARE_WITH_TIMEOUT(status(pane), QString("RAW — connected, UNENCRYPTED"), 15000);
        // Each jump host has a key of its own.
        QCOMPARE(answers.texts.size(), 2); QVERIFY(answers.texts[0].contains(QString("127.0.0.1:%1").arg(first.port))); QVERIFY(answers.texts[1].contains(QString("127.0.0.1:%1").arg(second.port)));
        QTRY_VERIFY2(first.opened(second.port) == 1, first.log); QTRY_COMPARE(second.opened(server.port()), 1); QCOMPARE(first.opened(server.port()), 0); QCOMPARE(SshWorker::activeWorkers(), 3);
        first.kill(); QTRY_VERIFY2_WITH_TIMEOUT(pane->disconnected(), qPrintable(status(pane)), 15000); QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 10000);
    }
    void namesAreFoundAsInMremoteng() {
        JumpHost first, second; if (!first.start() || !second.start()) QSKIP("Needs OpenSSH's sshd"); Server server; QTemporaryDir directory(fixtureDirectory()); const auto path = directory.filePath("connections.xml");
        // The target may have the name of its jump host, and the first of several with that name counts, folders included.
        auto options = first.settings(); QVERIFY(save(path, {node(Folder, "Site", {}), node(Far, "web01", options, Folder), node(Near, "web01", second.settings()),
            node(Target, "web01", {{"protocol", "raw"}, {"host", "127.0.0.1"}, {"port", server.port()}, {"ssh_tunnel", "web01"}})}));
        // mRemoteNG's guide suggests -N for jump hosts that allow no shell. A tunnel never opens one.
        QFile file(path); QVERIFY(file.open(QIODevice::ReadWrite)); auto xml = file.readAll(); const auto at = xml.indexOf("SSHOptions=\"\"", xml.indexOf(Far.toUtf8())); QVERIFY(at > 0);
        xml.replace(at, 13, "SSHOptions=\"-N\""); QVERIFY(file.resize(0) && file.seek(0) && file.write(xml) == xml.size()); file.close();
        KeyAnswers answers; MainWindow window(path, true, nullptr, {}, directory.filePath("ssh-host-keys.json")); auto* pane = connectTarget(window); QVERIFY2(pane, qPrintable(lastNotice(window))); QTRY_COMPARE_WITH_TIMEOUT(status(pane), QString("RAW — connected, UNENCRYPTED"), 15000);
        QTRY_COMPARE(first.opened(server.port()), 1); QCOMPARE(second.opened(server.port()), 0);
    }
    void refusalsAndFailuresNameTheTunnel() {
        Server server; QTemporaryDir directory(fixtureDirectory()); const auto path = directory.filePath("connections.xml");
        JumpHost jump; if (!jump.start("127.0.0.1:1")) QSKIP("Needs OpenSSH's sshd");
        QVERIFY(save(path, {node(Near, "Jump", jump.settings()), node(Target, "Server", {{"protocol", "raw"}, {"host", "127.0.0.1"}, {"port", server.port()}, {"ssh_tunnel", "Jump"}})}));
        for (const QString problem : {"The SSH tunnel's server does not allow connections to this address.", "SSH tunnel \"Jump\": The SSH server could not be reached."}) {
            KeyAnswers answers; MainWindow window(path, true, nullptr, {}, directory.filePath("ssh-host-keys.json")); auto* pane = connectTarget(window); QVERIFY(pane); QTRY_COMPARE_WITH_TIMEOUT(status(pane), problem, 15000); QVERIFY(pane->disconnected());
            QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000); jump.kill();
        }
        QCOMPARE(server.accepted, 0);
    }
    void aJumpHostIsUsedOnlyWithATrustedKey() {
        JumpHost jump; if (!jump.start()) QSKIP("Needs OpenSSH's sshd"); Server server; QTemporaryDir directory(fixtureDirectory()); const auto path = directory.filePath("connections.xml"), keys = directory.filePath("ssh-host-keys.json");
        QVERIFY(save(path, {node(Near, "Jump", jump.settings()), node(Target, "Server", {{"protocol", "raw"}, {"host", "127.0.0.1"}, {"port", server.port()}, {"ssh_tunnel", "Jump"}})}));
        const auto connected = QString("RAW — connected, UNENCRYPTED"), refused = QString("SSH tunnel \"Jump\": The SSH server key was not approved.");
        {   KeyAnswers answers("sshTrustCancel"); MainWindow window(path, true, nullptr, {}, keys); auto* pane = connectTarget(window); QVERIFY(pane); QTRY_COMPARE_WITH_TIMEOUT(status(pane), refused, 15000);
            QCOMPARE(answers.texts.size(), 1); QVERIFY(!jump.sawSignIn()); QCOMPARE(server.accepted, 0); QVERIFY(!QFile::exists(keys)); }
        {   KeyAnswers answers("sshTrustSave"); MainWindow window(path, true, nullptr, {}, keys); auto* pane = connectTarget(window); QVERIFY(pane); QTRY_COMPARE_WITH_TIMEOUT(status(pane), connected, 15000); QCOMPARE(answers.texts.size(), 1); QVERIFY(QFile::exists(keys)); }
        {   KeyAnswers answers("sshTrustCancel"); MainWindow window(path, true, nullptr, {}, keys); auto* pane = connectTarget(window); QVERIFY(pane); QTRY_COMPARE_WITH_TIMEOUT(status(pane), connected, 15000); QCOMPARE(answers.texts.size(), 0); }
        // Another key was trusted before: a warning, and no way through it unnoticed.
        { SshHostKeyStore store(keys); const auto seen = store.inspect(makeSshHostKey("127.0.0.1", jump.port, jump.publicKey("user"))); QVERIFY(store.decide(seen.inspection->ticket, SshHostKeyDecision::ReplaceAndConnect).allowed); }
        const int accepted = server.accepted; KeyAnswers answers("sshTrustCancel"); MainWindow window(path, true, nullptr, {}, keys); auto* pane = connectTarget(window); QVERIFY(pane); QTRY_COMPARE_WITH_TIMEOUT(status(pane), refused, 15000);
        QCOMPARE(answers.texts.size(), 1); QVERIFY(answers.texts.first().contains("has changed")); QCOMPARE(server.accepted, accepted);
        // A damaged list trusts nobody and says why.
        { QFile file(keys); QVERIFY(file.open(QIODevice::WriteOnly)); file.write("{"); }
        window.reconnectCurrent(); QTRY_VERIFY2_WITH_TIMEOUT(status(window.findChild<SessionPane*>()).startsWith("SSH tunnel \"Jump\": ") && status(window.findChild<SessionPane*>()) != refused && window.findChild<SessionPane*>()->disconnected(), qPrintable(status(window.findChild<SessionPane*>())), 15000);
        QCOMPARE(answers.texts.size(), 1); QCOMPARE(server.accepted, accepted);
    }
    void aJumpHostAsksForItsPasswordFirst() {
        JumpHost jump; if (!jump.start()) QSKIP("Needs OpenSSH's sshd"); Server server; QTemporaryDir directory(fixtureDirectory()); const auto path = directory.filePath("connections.xml");
        auto settings = jump.settings(); settings["ssh_auth"] = "password";
        QVERIFY(save(path, {node(Near, "Jump", settings), node(Target, "Server", {{"protocol", "raw"}, {"host", "127.0.0.1"}, {"port", server.port()}, {"ssh_tunnel", "Jump"}})}));
        KeyAnswers answers; MainWindow window(path, true, nullptr, {}, directory.filePath("ssh-host-keys.json")); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), Target}));
        for (const bool cancel : {true, false}) {
            window.connectSelected(); SshCredentialsDialog* dialog = nullptr; QTRY_VERIFY((dialog = window.findChild<SshCredentialsDialog*>()) && dialog->isVisible());
            bool named = false; for (auto* label : dialog->findChildren<QLabel*>()) named = named || label->text().contains(QString("127.0.0.1:%1 (SSH tunnel)").arg(jump.port)); QVERIFY(named);
            if (cancel) { dialog->reject(); QTRY_VERIFY(!window.findChild<SshCredentialsDialog*>()); QTest::qWait(50); QVERIFY(!window.findChild<SessionPane*>()); continue; }
            for (auto* edit : dialog->findChildren<QLineEdit*>()) if (edit->echoMode() == QLineEdit::Password) edit->setText("synthetic-password"); dialog->accept();
        }
        // This server takes keys only.
        QTRY_VERIFY(window.findChild<SessionPane*>()); QTRY_COMPARE_WITH_TIMEOUT(status(window.findChild<SessionPane*>()), QString("SSH tunnel \"Jump\": The SSH server did not accept the requested authentication."), 10000); QCOMPARE(server.accepted, 0);
    }
    void unusableTunnelsNeverConnectDirectly_data() {
        QTest::addColumn<QJsonArray>("jumps"); QTest::addColumn<QString>("problem"); const QJsonObject ssh{{"protocol", "ssh"}, {"host", "127.0.0.1"}, {"port", 1}, {"username", "someone"}};
        auto looped = ssh; looped["ssh_tunnel"] = "Other"; auto back = ssh; back["ssh_tunnel"] = "Jump";
        QTest::newRow("missing") << QJsonArray{} << "this file has no SSH connection with that name.";
        QTest::newRow("another protocol") << QJsonArray{node(Near, "Jump", {{"protocol", "rdp"}, {"host", "127.0.0.1"}})} << "this file has no SSH connection with that name.";
        QTest::newRow("loop") << QJsonArray{node(Near, "Jump", looped), node(Far, "Other", back)} << "the connections lead back to each other.";
    }
    void unusableTunnelsNeverConnectDirectly() {
        QFETCH(QJsonArray, jumps); QFETCH(QString, problem); Server server; QTemporaryDir directory(fixtureDirectory()); const auto path = directory.filePath("connections.xml");
        jumps.append(node(Target, "Server", {{"protocol", "raw"}, {"host", "127.0.0.1"}, {"port", server.port()}, {"ssh_tunnel", "Jump"}})); QVERIFY(save(path, jumps));
        MainWindow window(path, true, nullptr, {}, directory.filePath("ssh-host-keys.json")); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), Target})); window.connectSelected();
        QTRY_VERIFY2(lastNotice(window).contains("Cannot use the SSH tunnel \"Jump\": " + problem), qPrintable(lastNotice(window))); QTest::qWait(100); QVERIFY(!window.findChild<SessionPane*>()); QCOMPARE(server.accepted, 0);
    }
    void configOffersTheOtherSshConnections() {
        QTemporaryDir directory(fixtureDirectory()); const auto path = directory.filePath("connections.xml"); const QJsonObject ssh{{"protocol", "ssh"}, {"host", "127.0.0.1"}};
        QVERIFY(save(path, {node(Near, "b jump", ssh), node(Far, "A jump", ssh), node(Target, "Server", {{"protocol", "vnc"}, {"host", "127.0.0.1"}})}));
        MainWindow window(path, true, nullptr, {}, directory.filePath("ssh-host-keys.json")); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), Target}));
        for (const QString protocol : {"rdp", "ssh", "vnc", "winrm", "telnet", "raw"}) { setGridChoice(window, "protocol", protocol); QVERIFY(waitGridSaved(window)); QVERIFY2(!gridRow(window, "ssh_tunnel")->isHidden(), qPrintable(protocol)); }
        QCOMPARE(gridValue(window, "ssh_tunnel").toString(), QString()); setGridChoice(window, "ssh_tunnel", "A jump"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "ssh_tunnel").toString(), QString("A jump"));
        QFile file(path); QVERIFY(file.open(QIODevice::ReadOnly)); QCOMPARE(file.readAll().count("SSHTunnelConnectionName=\"A jump\""), 1);
    }
    void filesTransferThroughTheTunnel() {
        JumpHost jump; if (!jump.start()) QSKIP("Needs OpenSSH's sshd"); JumpHost inner; QVERIFY(inner.start()); QTemporaryDir directory(fixtureDirectory());
        QFile file(directory.filePath("sent.bin")); QVERIFY(file.open(QIODevice::WriteOnly)); const QByteArray content(300000, 'x'); file.write(content); file.close(); QVERIFY(QDir(directory.path()).mkdir("there"));
        const auto settings = [](const JumpHost& host) { SessionTarget target; target.protocol = "ssh"; target.host = "127.0.0.1"; target.port = host.port; target.username = QDir::home().dirName(); target.sshAuth = "private_key"; target.sshKeyPath = host.key(); return target; };
        SshHostKeyService trust(directory.filePath("host-keys.json")); SshTransferDialog dialog(settings(inner), &trust); auto hops = std::make_shared<std::vector<TunnelHop>>();
        hops->push_back({"Jump", settings(jump), sshPrivateKeyAuthentication(jump.key(), Secret(QByteArray()))}); dialog.setTunnel(std::move(hops)); dialog.setLocalFile(file.fileName()); dialog.setRemotePath(directory.filePath("there"));
        KeyAnswers answers; dialog.open(); QString result; bool ok = false; connect(&dialog, &SshTransferDialog::finished, this, [&](bool done, const QString& message) { ok = done; result = message; });
        for (int run = 1; run <= 2; ++run) {
            result.clear(); dialog.start();
            QTRY_VERIFY_WITH_TIMEOUT(!result.isEmpty(), 15000); QVERIFY2(ok, qPrintable(result)); QTRY_COMPARE(jump.opened(inner.port), run);
        }
        QCOMPARE(answers.texts.size(), 3); // the jump host once, and the server for each transfer
        QFile copied(directory.filePath("there/sent.bin")); QVERIFY(copied.open(QIODevice::ReadOnly)); QCOMPARE(copied.readAll(), content);
    }
};
QTEST_MAIN(SshTunnelsTest)
#include "ssh_tunnels.moc"
