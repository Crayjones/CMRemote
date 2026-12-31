#include "MainWindow.h"
#include "ClipboardDriver.h"
#include "ConnectionDefaults.h"
#include "ConnectionXml.h"
#include "GridDriver.h"
#include "ProfileEditor.h"
#include "SessionPane.h"
#include "SshCredentialsDialog.h"
#include "SshWorker.h"
#include "TerminalScreen.h"
#include "VncCertificateDialog.h"
#include "Views.h"
#include <QCheckBox>
#include <QFile>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonDocument>
#include <QLabel>
#include <QLineEdit>
#include <QPointer>
#include <QPushButton>
#include <QTcpServer>
#include <QTcpSocket>
#include <QTemporaryDir>
#include <QTest>
#include <memory>
#include <openssl/ssl.h>
#include <openssl/x509v3.h>

namespace {
const QString profileId = "e6683f1f-4e06-4200-9a17-89cd30c68b12";
QString fixtureDirectory() {
    const auto build = qEnvironmentVariable("RM_BUILD_DIR");
    if (build.isEmpty()) qFatal("Run WinRM session tests through scripts/env.py.");
    return build + "/test-data/winrm-sessions-XXXXXX";
}
bool fixture(const QString& path, quint16 port, bool https = true) {
    auto xml = ConnectionXml::create(); Secret master(QByteArray("mR3m"));
    const QJsonObject profile{{"id", profileId}, {"name", "Owned WinRM"}, {"kind", "connection"}, {"parent", QJsonValue()},
        {"overrides", QJsonObject{{"host", "localhost"}, {"username", "someone"}, {"domain", "EXAMPLE"}, {"protocol", "winrm"}, {"port", port}, {"winrm_https", https}}}};
    const auto projection = QJsonDocument(QJsonObject{{"schema_version", 2}, {"profiles", QJsonArray{profile}}}).toJson(QJsonDocument::Compact);
    if (!xml || !xml->unlock(master) || !xml->patch(master, projection)) return false;
    const auto output = xml->serialize(master); QFile file(path);
    return output && file.open(QIODevice::WriteOnly) && file.write(*output) == output->size();
}
struct KeyFree { void operator()(EVP_PKEY* key) const { EVP_PKEY_free(key); } };
struct X509Free { void operator()(X509* certificate) const { X509_free(certificate); } };
struct ContextFree { void operator()(SSL_CTX* context) const { SSL_CTX_free(context); } };
struct SslFree { void operator()(SSL* ssl) const { SSL_free(ssl); } };

// An HTTPS server on loopback with a self-signed certificate. It refuses every request with
// 401 and records what it received, so no sign-in can finish.
class FakeHttps final : public QObject {
public:
    FakeHttps() {
        renew(); server_.listen(QHostAddress::LocalHost);
        connect(&server_, &QTcpServer::newConnection, this, [this] {
            while (auto* socket = server_.nextPendingConnection()) {
                ++accepted; std::shared_ptr<SSL> ssl(SSL_new(context_.get()), SslFree{});
                SSL_set_bio(ssl.get(), BIO_new(BIO_s_mem()), BIO_new(BIO_s_mem())); SSL_set_accept_state(ssl.get());
                connect(socket, &QTcpSocket::readyRead, this, [this, socket, ssl] { step(socket, ssl.get()); });
                connect(socket, &QTcpSocket::disconnected, socket, &QObject::deleteLater);
            }
        });
    }
    void renew() {
        key_.reset(EVP_EC_gen("P-256")); certificate_.reset(X509_new()); auto* certificate = certificate_.get();
        static long serial = 1; X509_set_version(certificate, 2); ASN1_INTEGER_set(X509_get_serialNumber(certificate), ++serial);
        X509_gmtime_adj(X509_getm_notBefore(certificate), -3600); X509_gmtime_adj(X509_getm_notAfter(certificate), 86400);
        X509_NAME_add_entry_by_txt(X509_get_subject_name(certificate), "CN", MBSTRING_ASC, reinterpret_cast<const unsigned char*>("localhost"), -1, -1, 0);
        X509_set_issuer_name(certificate, X509_get_subject_name(certificate)); X509_set_pubkey(certificate, key_.get()); X509_sign(certificate, key_.get(), EVP_sha256());
        context_.reset(SSL_CTX_new(TLS_server_method())); SSL_CTX_use_certificate(context_.get(), certificate); SSL_CTX_use_PrivateKey(context_.get(), key_.get());
    }
    quint16 port() const { return server_.serverPort(); }
    int accepted = 0; QByteArray received;
private:
    void step(QTcpSocket* socket, SSL* ssl) {
        const auto bytes = socket->readAll(); BIO_write(SSL_get_rbio(ssl), bytes.constData(), int(bytes.size()));
        if (SSL_is_init_finished(ssl) || SSL_do_handshake(ssl) == 1) {
            char buffer[16384]; bool request = false;
            for (int length; (length = SSL_read(ssl, buffer, sizeof buffer)) > 0;) { received.append(buffer, length); request = true; }
            static const QByteArray reply("HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\n\r\n");
            if (request) SSL_write(ssl, reply.constData(), int(reply.size()));
        }
        QByteArray out(BIO_ctrl_pending(SSL_get_wbio(ssl)), Qt::Uninitialized);
        if (!out.isEmpty()) { BIO_read(SSL_get_wbio(ssl), out.data(), int(out.size())); socket->write(out); }
    }
    QTcpServer server_;
    std::unique_ptr<EVP_PKEY, KeyFree> key_; std::unique_ptr<X509, X509Free> certificate_; std::unique_ptr<SSL_CTX, ContextFree> context_;
};
QString status(SessionPane* pane) { return pane->findChild<QLabel*>("sessionStatus")->text(); }
void signIn(MainWindow& window) {
    auto* dialog = window.findChild<QDialog*>("CredentialsDialog"); if (!dialog) qFatal("No sign-in dialog");
    dialog->findChild<QLineEdit*>("passwordEdit")->setText("synthetic-winrm-password"); dialog->accept();
    QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
}
void answer(QWidget& window, const char* button) {
    window.findChild<VncCertificateDialog*>()->findChild<QPushButton*>(button)->click(); QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
}
}

class WinrmSessionsTest : public QObject {
    Q_OBJECT
private slots:
    void initTestCase() { QVERIFY(QDir().mkpath(qEnvironmentVariable("RM_BUILD_DIR") + "/test-data")); }
    void cleanup() { QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000); }
    void typedPortChoosesHttpsOrHttp() {
        struct Target { const char *input, *host; quint16 port; bool https; };
        for (const auto& example : {Target{"SERVER", "server", 5985, false}, Target{"server:5986", "server", 5986, true}, Target{"server:15985", "server", 15985, false}, Target{"server:443", "server", 443, true}, Target{"[::1]:5985", "::1", 5985, false}}) {
            const auto target = parseWinrmTarget(example.input); QVERIFY(target); QCOMPARE(target->protocol, QString("winrm"));
            QCOMPARE(target->host, QString(example.host)); QCOMPARE(target->port, example.port); QCOMPARE(target->winrmHttps, example.https);
            QVERIFY(sessionTarget(target->overrides()) == *target);
        }
        for (const auto* bad : {"", "https://server", "user@server", "server/wsman", "server:0"}) QVERIFY(!parseWinrmTarget(bad));
    }
    void quickConnectIsATerminalLabelledWinrm() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid());
        MainWindow window(directory.filePath("connections.xml"), true); window.show(); QTRY_COMPARE(window.documentState(), MainWindow::DocumentState::Open);
        window.setQuickConnectProtocol("winrm"); window.quickConnect("localhost:5985", true);
        auto* pane = window.findChild<SessionPane*>(); QVERIFY(pane); QCOMPARE(pane->target().protocol, QString("winrm")); QVERIFY(!pane->target().winrmHttps); QVERIFY(pane->findChild<TerminalView*>());
        window.closeTab(0);
        // A real connection signs in with a Windows account and needs a username.
        window.quickConnect("localhost:5985"); auto* dialog = window.findChild<QDialog*>("CredentialsDialog"); QVERIFY(dialog);
        QCOMPARE(dialog->windowTitle(), QString("WinRM session credentials")); QVERIFY(dialog->findChild<QCheckBox*>("clipboardCheck")->isHidden());
        signIn(window); QCOMPARE(window.sessionCount(), size_t(0)); QVERIFY2(window.lastError().contains("WinRM requires a username"), qPrintable(window.lastError()));
        window.quickConnect("localhost:5985"); window.findChild<QDialog*>("CredentialsDialog")->reject(); QCOMPARE(window.sessionCount(), size_t(0));
    }
    void portFollowsUseHttps() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); const auto path = directory.filePath("connections.xml"); QVERIFY(fixture(path, 5986));
        MainWindow window(path, true); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId}));
        QVERIFY(!gridRow(window, "winrm_https")->isHidden()); QVERIFY(!gridRow(window, "domain")->isHidden()); QVERIFY(gridRow(window, "ssh_auth")->isHidden());
        setGridChoice(window, "winrm_https", false); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 5985);
        setGridChoice(window, "winrm_https", true); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 5986);
        setGridChoice(window, "protocol", "ssh"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 22); QVERIFY(gridRow(window, "winrm_https")->isHidden());
        setGridChoice(window, "protocol", "winrm"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 5986);
        // Without HTTPS, which is the default, WinRM starts on its HTTP port.
        setGridChoice(window, "winrm_https", false); QVERIFY(waitGridSaved(window)); setGridChoice(window, "protocol", "rdp"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 3389);
        setGridChoice(window, "protocol", "winrm"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 5985); QVERIFY(!ConnectionDefaults().effective().value("winrm_https").toBool(true));
    }
    void unknownCertificateIsReviewedBeforeSignIn() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); FakeHttps server;
        const auto root = QFileInfo(directory.path()).canonicalFilePath(), path = root + "/connections.xml"; QVERIFY(fixture(path, server.port()));
        MainWindow window(path, true, nullptr, {}, {}, {}, root + "/preferences.json"); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId}));
        window.connectSelected(); QTRY_VERIFY(window.findChild<QDialog*>("CredentialsDialog")); signIn(window);
        QTRY_VERIFY_WITH_TIMEOUT(window.findChild<VncCertificateDialog*>(), 15000); auto* pane = window.findChild<SessionPane*>(); auto* review = window.findChild<VncCertificateDialog*>();
        QVERIFY(review->text().contains("could not be verified")); QVERIFY(review->text().contains("CN=localhost")); QVERIFY(status(pane).contains("review the server certificate"));
        // Nothing is sent while the certificate is in question, nor after it is refused.
        QVERIFY(server.received.isEmpty()); answer(window, "vncTrustCancel"); QTRY_COMPARE(status(pane), QString("The server certificate was not trusted."));
        QVERIFY(server.received.isEmpty()); QCOMPARE(server.accepted, 1);
        const auto reconnect = [&] { window.reconnectCurrent(); QTRY_VERIFY(window.findChild<QDialog*>("CredentialsDialog")); signIn(window); };
        // Once: the sign-in starts, and the next connection asks again.
        reconnect(); QTRY_VERIFY_WITH_TIMEOUT(window.findChild<VncCertificateDialog*>(), 15000); answer(window, "vncTrustOnce");
        QTRY_VERIFY(server.received.contains("POST /wsman")); QVERIFY(server.received.contains("Negotiate ")); QVERIFY(!server.received.contains("synthetic-winrm-password"));
        QTRY_VERIFY(!status(window.findChild<SessionPane*>()).contains("WinRM —")); QVERIFY(!QFile::exists(root + "/vnc-certificates.json"));
        reconnect(); QTRY_VERIFY_WITH_TIMEOUT(window.findChild<VncCertificateDialog*>(), 15000); server.received.clear(); answer(window, "vncTrustAlways");
        QTRY_VERIFY(server.received.contains("POST /wsman")); QTRY_VERIFY(!status(window.findChild<SessionPane*>()).contains("WinRM —")); QVERIFY(QFile::exists(root + "/vnc-certificates.json"));
        // Always: no question for this certificate, a warning for another one.
        server.received.clear(); reconnect(); QTRY_VERIFY_WITH_TIMEOUT(server.received.contains("POST /wsman"), 15000); QVERIFY(!window.findChild<VncCertificateDialog*>());
        QTRY_VERIFY(!status(window.findChild<SessionPane*>()).contains("WinRM —"));
        server.renew(); server.received.clear(); reconnect(); QTRY_VERIFY_WITH_TIMEOUT(window.findChild<VncCertificateDialog*>(), 15000);
        QVERIFY(window.findChild<VncCertificateDialog*>()->text().contains("is not the one you chose to trust")); QVERIFY(server.received.isEmpty());
        // Closing the tab closes the question too.
        window.closeTab(0); QTRY_VERIFY(!window.findChild<VncCertificateDialog*>()); QVERIFY(server.received.isEmpty()); QCOMPARE(window.sessionCount(), size_t(0));
    }
    void silentServerDoesNotBlockTheWindow() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); QTcpServer server; QVERIFY(server.listen(QHostAddress::LocalHost));
        for (const bool https : {true, false}) {
            const auto path = directory.filePath(https ? "https.xml" : "http.xml"); QVERIFY(fixture(path, server.serverPort(), https));
            MainWindow window(path, true); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId}));
            window.connectSelected(); QTRY_VERIFY(window.findChild<QDialog*>("CredentialsDialog")); signIn(window); QTRY_VERIFY(server.hasPendingConnections()); server.nextPendingConnection();
            QElapsedTimer timer; timer.start(); window.closeTab(0); QVERIFY(timer.elapsed() < 500); QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000);
        }
    }
    // On request only, like core/tests/winrm_live.rs and with the same variables.
    void liveSessionThroughShell() {
        const auto get = [](const char* name) { return qEnvironmentVariable(QByteArray("CMREMOTE_WINRM_") + name); };
        if (get("HOST").isEmpty()) QSKIP("Needs a Windows computer: set CMREMOTE_WINRM_HOST");
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid());
        auto host = std::make_shared<TestClipboardEndpoint>(); MainWindow window(directory.filePath("connections.xml"), true, nullptr, host); window.resize(1100, 700); window.show(); QTRY_COMPARE(window.documentState(), MainWindow::DocumentState::Open);
        window.setQuickConnectProtocol("winrm"); window.quickConnect(get("HOST") + (get("HTTPS") == "1" ? ":5986" : "")); auto* dialog = window.findChild<QDialog*>("CredentialsDialog"); QVERIFY(dialog);
        dialog->findChild<QLineEdit*>("usernameEdit")->setText(get("USER")); dialog->findChild<QLineEdit*>("passwordEdit")->setText(get("PASSWORD")); dialog->accept();
        auto* view = window.findChild<TerminalView*>(); QVERIFY(view); auto* screen = view->screen();
        const auto shows = [&](const QString& line) { for (int i = 0; i < screen->historyLines() + screen->cells().height(); ++i) if (screen->lineText(i).trimmed().endsWith(line)) return true; return false; };
        const auto command = [&](const QString& text) { QTest::keyClicks(view, text); QTest::keyClick(view, Qt::Key_Return); };
#ifdef Q_OS_MACOS
        constexpr auto control = Qt::MetaModifier; // Qt calls the Command key Control here
#else
        constexpr auto control = Qt::ControlModifier;
#endif
        QTRY_VERIFY_WITH_TIMEOUT(shows(">"), 30000);
        command("6 * 7"); QTRY_VERIFY_WITH_TIMEOUT(shows("42"), 10000);
        command("$Host.UI.RawUI.WindowSize.Width"); QTRY_VERIFY_WITH_TIMEOUT(shows(QString::number(screen->cells().width())), 10000);
        command("Start-Sleep 60"); QTest::qWait(400); QTest::keyClick(view, Qt::Key_C, control); QTRY_VERIFY_WITH_TIMEOUT(shows("^C"), 10000);
        command("Get-Item C:\\no-such-file"); QTRY_VERIFY_WITH_TIMEOUT(shows("GetItemCommand"), 10000);
        // A pasted block waits for Enter as one text and then runs as one command.
        host->text = "$total = 0\r\nforeach ($n in 1..4) {\r\n\t$total += $n\r\n}\r\n\"total $total\"\r\nGet-NoSuchThing\r\n";
        QVERIFY(view->pasteClipboard()); QTRY_VERIFY_WITH_TIMEOUT(shows(">> Get-NoSuchThing"), 10000); QTest::qWait(300); QVERIFY(!shows("total 10"));
        QTest::keyClick(view, Qt::Key_Return); QTRY_VERIFY_WITH_TIMEOUT(shows("total 10") && shows("CommandNotFoundException"), 10000);
        // Shift+Enter starts a line, and so does Enter while a quote is open.
        QTest::keyClicks(view, "1 +"); QTest::keyClick(view, Qt::Key_Return, Qt::ShiftModifier); QTest::keyClicks(view, "8"); QTRY_VERIFY_WITH_TIMEOUT(shows(">> 8"), 10000); QTest::keyClick(view, Qt::Key_Return); QTRY_VERIFY_WITH_TIMEOUT(shows("9"), 10000);
        command("Write-Host 'open"); QTRY_VERIFY_WITH_TIMEOUT(shows(">>"), 10000); QTest::keyClick(view, Qt::Key_Return); command("quote' -ForegroundColor Green # done"); QTRY_VERIFY_WITH_TIMEOUT(shows("quote"), 10000);
        if (const auto path = get("SCREENSHOT"); !path.isEmpty()) QVERIFY(window.grab().save(path));
        command("exit"); QTRY_VERIFY_WITH_TIMEOUT(status(window.findChild<SessionPane*>()).contains("disconnected"), 10000);
    }
};
QTEST_MAIN(WinrmSessionsTest)
#include "winrm_sessions.moc"
