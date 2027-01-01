#include "MainWindow.h"
#include "RdpWorker.h"
#include "SessionPane.h"
#include "TlsServer.h"
#include "VncCertificateDialog.h"
#include <QDialog>
#include <QDir>
#include <QElapsedTimer>
#include <QFile>
#include <QFileInfo>
#include <QLabel>
#include <QLineEdit>
#include <QListWidget>
#include <QPushButton>
#include <QTemporaryDir>
#include <QTest>

namespace {
// Accepts the client's connection request and chooses TLS, then only records what it is sent.
struct FakeRdp final : TlsServer {
    FakeRdp() : TlsServer({}, {}, QByteArray::fromHex("030000130ed000001234000200080001000000")) {}
};
QString fixtureDirectory() {
    const auto build = qEnvironmentVariable("RM_BUILD_DIR");
    if (build.isEmpty()) qFatal("Run RDP certificate tests through scripts/env.py.");
    return build + "/test-data/rdp-certificates-XXXXXX";
}
QString status(SessionPane* pane) { return pane->findChild<QLabel*>("sessionStatus")->text(); }
void signIn(MainWindow& window) {
    auto* dialog = window.findChild<QDialog*>("CredentialsDialog"); if (!dialog) qFatal("No sign-in dialog");
    auto* username = dialog->findChild<QLineEdit*>("usernameEdit"); if (username->isEnabled()) username->setText("someone");
    dialog->findChild<QLineEdit*>("passwordEdit")->setText("synthetic-rdp-password"); dialog->accept();
    QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
}
VncCertificateDialog* question(MainWindow& window) { return window.findChild<VncCertificateDialog*>(); }
void answer(MainWindow& window, const char* button) {
    question(window)->findChild<QPushButton*>(button)->click(); QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
}
// A worker that answers every question the same way and keeps what it was asked.
struct Connection {
    explicit Connection(RdpConfig config, std::optional<bool> reply = false) : worker(std::move(config)) {
        QObject::connect(&worker, &RdpWorker::certificateReviewRequired, &context, [this, reply](bool gateway, const VncCertificateReview& review) {
            reviews << review; gateways << gateway; if (reply) worker.answerCertificate(*reply);
        });
        QObject::connect(&worker, &RdpWorker::credentialsRequired, &context, [this](bool, const QString&, const QString&, const QString&) {
            TransientCredentials credentials; credentials.username = "someone"; credentials.password = "synthetic-gateway-password"; worker.provideCredentials(std::move(credentials));
        });
        QObject::connect(&worker, &RdpWorker::stateChanged, &context, [this](const QString& state, const QString& detail) { if (state == "failed") failure = detail; });
        worker.start();
    }
    QObject context; RdpWorker worker; QList<VncCertificateReview> reviews; QList<bool> gateways; QString failure;
};
}

class RdpCertificatesTest : public QObject {
    Q_OBJECT
    RdpConfig config(const QString& directory, quint16 port, const QString& policy) {
        RdpConfig result; result.host = "localhost"; result.port = port; result.username = "someone"; result.password = "synthetic-rdp-password";
        result.configDirectory = directory; result.options.serverAuth = policy; return result;
    }
private slots:
    void initTestCase() { QVERIFY(QDir().mkpath(qEnvironmentVariable("RM_BUILD_DIR") + "/test-data")); }
    void unknownCertificateIsReviewedBeforeSignIn() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); FakeRdp server;
        const auto root = QFileInfo(directory.path()).canonicalFilePath();
        MainWindow window(root + "/connections.xml", true, nullptr, {}, {}, {}, root + "/preferences.json"); window.show(); QTRY_COMPARE(window.documentState(), MainWindow::DocumentState::Open);
        window.quickConnect("localhost:" + QString::number(server.port())); signIn(window);
        QTRY_VERIFY_WITH_TIMEOUT(question(window), 15000); auto* pane = window.findChild<SessionPane*>();
        QVERIFY(question(window)->text().contains("could not be verified")); QVERIFY(question(window)->text().contains("CN=localhost"));
        QVERIFY(status(pane).contains("review the server certificate"));
        // Nothing is sent while the certificate is in question, nor after it is refused.
        QTest::qWait(200); QVERIFY(server.latest.isEmpty()); answer(window, "vncTrustCancel");
        QTRY_COMPARE(status(pane), QString("RDP connection canceled: the server certificate was not trusted."));
        // The reason stays once the worker has ended, and is reported once.
        QTRY_VERIFY(!pane->findChild<RdpWorker*>()->isRunning()); QTest::qWait(50); QVERIFY(status(pane).contains("was not trusted")); QVERIFY(pane->disconnected()); int reports = 0;
        auto* messages = window.findChild<QListWidget*>("notificationsList"); for (int i = 0; i < messages->count(); ++i) reports += messages->item(i)->text().contains("was not trusted"); QCOMPARE(reports, 1); QVERIFY(server.latest.isEmpty());
        const auto reconnect = [&] { const auto before = server.accepted; window.reconnectCurrent(); QTRY_VERIFY(window.findChild<QDialog*>("CredentialsDialog")); signIn(window); QTRY_VERIFY_WITH_TIMEOUT(server.accepted > before, 15000); };
        // Once: the sign-in starts, and the next connection asks again.
        reconnect(); QTRY_VERIFY_WITH_TIMEOUT(question(window), 15000); answer(window, "vncTrustOnce");
        QTRY_VERIFY(!server.latest.isEmpty()); QVERIFY(!QFile::exists(root + "/vnc-certificates.json"));
        reconnect(); QTRY_VERIFY_WITH_TIMEOUT(question(window), 15000); QVERIFY(server.latest.isEmpty()); answer(window, "vncTrustAlways");
        QTRY_VERIFY(!server.latest.isEmpty()); QVERIFY(QFile::exists(root + "/vnc-certificates.json"));
        // Always: no question for this certificate, a warning for another one.
        reconnect(); QTRY_VERIFY_WITH_TIMEOUT(!server.latest.isEmpty(), 15000); QVERIFY(!question(window));
        server.renew(); reconnect(); QTRY_VERIFY_WITH_TIMEOUT(question(window), 15000);
        QVERIFY(question(window)->text().contains("is not the one you chose to trust")); QVERIFY(server.latest.isEmpty());
        // Closing the tab closes the question too, without waiting for an answer.
        QElapsedTimer elapsed; elapsed.start(); window.closeTab(0); QTRY_VERIFY(!question(window)); QVERIFY(elapsed.elapsed() < 5000);
        QVERIFY(server.latest.isEmpty()); QCOMPARE(window.sessionCount(), size_t(0));
        QVERIFY(!QFile::exists(root + "/freerdp/server"));
    }
    void requiredRefusesWithoutAsking() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); FakeRdp server;
        {   Connection unknown(config(directory.path(), server.port(), "required"), true); QTRY_VERIFY_WITH_TIMEOUT(!unknown.failure.isEmpty(), 15000);
            QVERIFY(unknown.failure.contains("Don't connect")); QVERIFY(unknown.reviews.isEmpty()); QVERIFY(server.received.isEmpty()); }
        // An always trusted certificate or an imported authority is authentication enough.
        {   auto pinned = config(directory.path(), server.port(), "required"); pinned.trustedServers << VncPinnedServer{"LOCALHOST", server.port(), *describeVncCertificate(server.der())};
            Connection trusted(std::move(pinned)); QTRY_VERIFY_WITH_TIMEOUT(!server.received.isEmpty(), 15000); QVERIFY(trusted.reviews.isEmpty()); }
        server.received.clear();
        {   auto imported = config(directory.path(), server.port(), "required"); imported.authorities << server.der();
            Connection trusted(std::move(imported)); QTRY_VERIFY_WITH_TIMEOUT(!server.received.isEmpty(), 15000); QVERIFY(trusted.reviews.isEmpty()); }
        // The same certificate at another port is another server.
        server.received.clear();
        {   auto elsewhere = config(directory.path(), server.port(), "required"); elsewhere.trustedServers << VncPinnedServer{"localhost", 3389, *describeVncCertificate(server.der())};
            Connection refused(std::move(elsewhere)); QTRY_VERIFY_WITH_TIMEOUT(!refused.failure.isEmpty(), 15000); QVERIFY(server.received.isEmpty()); }
    }
    void alwaysConnectSkipsTheCheck() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); FakeRdp server;
        Connection connection(config(directory.path(), server.port(), "always")); QTRY_VERIFY_WITH_TIMEOUT(!server.received.isEmpty(), 15000); QVERIFY(connection.reviews.isEmpty());
    }
    void certificateKeptByFreeRdpIsShownAsTheEarlierOne() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); FakeRdp server, former; const auto old = former.der();
        QVERIFY(QDir().mkpath(directory.filePath("server"))); QFile file(directory.filePath("server/localhost_" + QString::number(server.port()) + ".pem"));
        QVERIFY(file.open(QIODevice::WriteOnly));
        // PEM lines hold at most 64 characters.
        QByteArray wrapped = "-----BEGIN CERTIFICATE-----\n"; for (qsizetype i = 0; i < old.toBase64().size(); i += 64) wrapped += old.toBase64().mid(i, 64) + '\n';
        wrapped += "-----END CERTIFICATE-----\n"; QCOMPARE(file.write(wrapped), qint64(wrapped.size())); file.close();
        Connection connection(config(directory.path(), server.port(), "warn")); QTRY_COMPARE_WITH_TIMEOUT(connection.reviews.size(), 1, 15000);
        QVERIFY(connection.reviews.first().previous); QCOMPARE(connection.reviews.first().previous->der, old); QCOMPARE(connection.reviews.first().certificate.der, server.der());
        QTRY_VERIFY(!connection.failure.isEmpty()); QVERIFY(server.received.isEmpty());
        // Always trust replaces it: FreeRDP still reports a change, CMRemote's own list decides.
        auto trusted = config(directory.path(), server.port(), "warn"); trusted.trustedServers << VncPinnedServer{"localhost", server.port(), *describeVncCertificate(server.der())};
        Connection again(std::move(trusted)); QTRY_VERIFY_WITH_TIMEOUT(!server.received.isEmpty(), 15000); QVERIFY(again.reviews.isEmpty());
    }
    void gatewayCertificateIsReviewedToo() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid());
        TlsServer gateway("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        const auto through = [&](const QString& policy) {
            auto result = config(directory.path(), 3389, policy); result.host = "server.invalid";
            result.options.gatewayUsage = "always"; result.options.gatewayHost = "localhost"; result.options.gatewayPort = gateway.port(); return result;
        };
        {   Connection refused(through("warn")); QTRY_VERIFY_WITH_TIMEOUT(!refused.failure.isEmpty(), 15000);
            QVERIFY(!refused.reviews.isEmpty()); QVERIFY(refused.gateways.first()); QCOMPARE(refused.reviews.first().host, QString("localhost")); QCOMPARE(refused.reviews.first().port, gateway.port());
            QVERIFY2(gateway.received.isEmpty(), gateway.received.left(200).constData()); QCOMPARE(refused.reviews.size(), 1); }
        // Approved once, the other connections FreeRDP opens to the same gateway do not ask again.
        {   Connection once(through("warn"), true); QTRY_VERIFY_WITH_TIMEOUT(!once.failure.isEmpty(), 30000); QCOMPARE(once.reviews.size(), 1); QVERIFY(!gateway.received.isEmpty()); }
        gateway.received.clear();
        {   Connection required(through("required")); QTRY_VERIFY_WITH_TIMEOUT(!required.failure.isEmpty(), 15000); QVERIFY(required.reviews.isEmpty()); QVERIFY(gateway.received.isEmpty()); }
    }
    void stoppingEndsTheQuestion() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); FakeRdp server;
        Connection connection(config(directory.path(), server.port(), "warn"), std::nullopt); QTRY_COMPARE_WITH_TIMEOUT(connection.reviews.size(), 1, 15000);
        connection.worker.stop(); QVERIFY(connection.worker.wait(5000)); QVERIFY(server.received.isEmpty());
    }
};
QTEST_MAIN(RdpCertificatesTest)
#include "rdp_certificates.moc"
