#include "VncArdAuthentication.h"
#include "VncAuthentication.h"
#include "VncWorker.h"
#include <QPointer>
#include <QSignalSpy>
#include <QTcpServer>
#include <QTcpSocket>
#include <QTest>
#include <memory>
#include <openssl/bn.h>
#include <openssl/evp.h>

namespace {
// RFC 2409 Oakley group 2 (1024-bit), generator 2: the 128-byte key length macOS uses.
const QByteArray Prime = QByteArray::fromHex(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DD"
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED"
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381FFFFFFFFFFFFFFFF");
const QByteArray Generator = QByteArray::fromHex("0002");

struct BnFree { void operator()(BIGNUM* value) const { BN_clear_free(value); } };
using Bn = std::unique_ptr<BIGNUM, BnFree>;
Bn number(const QByteArray& bytes) { return Bn(BN_bin2bn(reinterpret_cast<const uchar*>(bytes.constData()), int(bytes.size()), nullptr)); }
QByteArray bytesOf(const BIGNUM* value, int size) {
    QByteArray out(size, '\0'); BN_bn2binpad(value, reinterpret_cast<uchar*>(out.data()), size); return out;
}
QByteArray minus(const QByteArray& value, BN_ULONG amount) {
    auto n = number(value); BN_sub_word(n.get(), amount); return bytesOf(n.get(), int(value.size()));
}

// The server half of the exchange, as macOS performs it.
struct ArdServerKey {
    Bn secret{BN_new()};
    QByteArray publicKey;
    ArdServerKey() {
        auto p = number(Prime), g = number(Generator); Bn y(BN_new()); BN_CTX* context = BN_CTX_new();
        BN_rand_range(secret.get(), p.get()); BN_mod_exp(y.get(), g.get(), secret.get(), p.get(), context);
        BN_CTX_free(context); publicKey = bytesOf(y.get(), int(Prime.size()));
    }
    // Returns {username, password} as the server reads them, or nothing if the block is malformed.
    std::optional<std::pair<QByteArray, QByteArray>> decrypt(const QByteArray& credentials, const QByteArray& clientKey) const {
        auto p = number(Prime), x = number(clientKey); Bn shared(BN_new()); BN_CTX* context = BN_CTX_new();
        BN_mod_exp(shared.get(), x.get(), secret.get(), p.get(), context); BN_CTX_free(context);
        const auto secretBytes = bytesOf(shared.get(), int(Prime.size()));
        uchar key[16]; unsigned int keySize = 0;
        EVP_Digest(secretBytes.constData(), size_t(secretBytes.size()), key, &keySize, EVP_md5(), nullptr);
        QByteArray plain(128, '\0'); int written = 0, finished = 0;
        auto* cipher = EVP_CIPHER_CTX_new();
        EVP_DecryptInit_ex(cipher, EVP_aes_128_ecb(), nullptr, key, nullptr); EVP_CIPHER_CTX_set_padding(cipher, 0);
        EVP_DecryptUpdate(cipher, reinterpret_cast<uchar*>(plain.data()), &written, reinterpret_cast<const uchar*>(credentials.constData()), 128);
        EVP_DecryptFinal_ex(cipher, reinterpret_cast<uchar*>(plain.data()) + written, &finished); EVP_CIPHER_CTX_free(cipher);
        const auto username = plain.left(64), password = plain.mid(64);
        if (credentials.size() != 128 || !username.contains('\0') || !password.contains('\0')) return std::nullopt;
        return std::make_pair(username.left(username.indexOf('\0')), password.left(password.indexOf('\0')));
    }
};

// Owned loopback RFB server shaped like macOS Screen Sharing: "RFB 003.889", security types
// 30, 33, 36 and 35, then ARD and a 64×48 ServerInit.
class FakeScreenSharing final : public QObject {
public:
    FakeScreenSharing(QByteArray username, QByteArray password) : username_(std::move(username)), password_(std::move(password)) {
        server_.listen(QHostAddress::LocalHost);
        connect(&server_, &QTcpServer::newConnection, this, [this] {
            socket_ = server_.nextPendingConnection(); socket_->write("RFB 003.889\n");
            connect(socket_, &QTcpSocket::readyRead, this, [this] { buffer_ += socket_->readAll(); step(); });
        });
    }
    SessionTarget target() const {
        SessionTarget target; target.protocol = "vnc"; target.host = "127.0.0.1"; target.port = server_.serverPort(); return target;
    }
    int selected = -1; bool answered = false, initialized = false;
    std::optional<std::pair<QByteArray, QByteArray>> received;
private:
    bool take(qsizetype size, QByteArray& out) { if (buffer_.size() < size) return false; out = buffer_.left(size); buffer_.remove(0, size); return true; }
    void step() {
        QByteArray part;
        if (stage_ == 0 && take(12, part)) { socket_->write(QByteArray::fromHex("041e212423")); stage_ = 1; }
        if (stage_ == 1 && take(1, part)) {
            selected = quint8(part[0]);
            socket_->write(Generator + QByteArray::fromHex("0080") + Prime + key_.publicKey); stage_ = 2;
        }
        if (stage_ == 2 && take(128 + Prime.size(), part)) {
            answered = true; received = key_.decrypt(part.left(128), part.mid(128));
            if (received && received->first == username_ && received->second == password_) { socket_->write(QByteArray(4, '\0')); stage_ = 3; }
            else {
                socket_->write(QByteArray::fromHex("00000001") + QByteArray::fromHex("00000015") + "Authentication failed");
                socket_->disconnectFromHost(); stage_ = 5;
            }
        }
        if (stage_ == 3 && take(1, part)) {
            QByteArray init = QByteArray::fromHex("00400030" "20180001" "00ff00ff00ff1008" "00000000" "00000005") + "owned";
            socket_->write(init); initialized = true; stage_ = 4;
        }
        if (stage_ == 4) buffer_.clear();
    }
    QTcpServer server_; QPointer<QTcpSocket> socket_; QByteArray buffer_; int stage_ = 0;
    ArdServerKey key_; const QByteArray username_, password_;
};
QString lastError(const QSignalSpy& spy) { return spy.isEmpty() ? QString() : spy.last().at(1).toString(); }
VncWorker::Options withUsername(const QString& username) { VncWorker::Options options; options.username = username; return options; }
}

class VncArdTest final : public QObject {
    Q_OBJECT
private slots:
    void cleanup() { QTRY_COMPARE_WITH_TIMEOUT(VncWorker::activeWorkers(), 0, 5000); }
    void serverRecoversTheCredentials() {
        ArdServerKey server; QString error;
        const auto response = VncArd::respond(Generator, Prime, server.publicKey, "operator", Secret(QByteArray("correct horse")), &error);
        QVERIFY2(response, qPrintable(error));
        QCOMPARE(response->credentials.size(), 128); QCOMPARE(response->publicKey.size(), Prime.size());
        const auto received = server.decrypt(response->credentials, response->publicKey); QVERIFY(received);
        QCOMPARE(received->first, QByteArray("operator")); QCOMPARE(received->second, QByteArray("correct horse"));
        // Fresh key pair and random padding every time.
        const auto again = VncArd::respond(Generator, Prime, server.publicKey, "operator", Secret(QByteArray("correct horse")));
        QVERIFY(again); QVERIFY(again->publicKey != response->publicKey); QVERIFY(again->credentials != response->credentials);
    }
    void longestCredentialsFitWithoutTruncation() {
        ArdServerKey server; const QByteArray username(63, 'u'), password(63, 'p');
        const auto response = VncArd::respond(Generator, Prime, server.publicKey, username, Secret(password)); QVERIFY(response);
        const auto received = server.decrypt(response->credentials, response->publicKey); QVERIFY(received);
        QCOMPARE(received->first, username); QCOMPARE(received->second, password);
        // UTF-8 account names pass through unchanged.
        const auto unicode = QString::fromUtf8("José").toUtf8();
        const auto named = VncArd::respond(Generator, Prime, server.publicKey, unicode, Secret(QByteArray("pw"))); QVERIFY(named);
        QCOMPARE(server.decrypt(named->credentials, named->publicKey)->first, unicode);
    }
    void invalidCredentialsAreRejectedNotTruncated() {
        ArdServerKey server;
        for (const auto& [username, password] : std::initializer_list<std::pair<QByteArray, QByteArray>>{
                 {QByteArray(64, 'u'), "pw"}, {"user", QByteArray(64, 'p')}, {{}, "pw"}, {"user", {}},
                 {QByteArray("us\0er", 5), "pw"}, {"user", QByteArray("p\0w", 3)}}) {
            QString error;
            QVERIFY(!VncArd::respond(Generator, Prime, server.publicKey, username, Secret(password), &error));
            QVERIFY(error.contains("1–63 bytes"));
        }
    }
    void degenerateServerParametersAreRejected() {
        ArdServerKey server; const auto size = int(Prime.size());
        const auto one = bytesOf(BN_value_one(), size), zero = QByteArray(size, '\0');
        const auto pMinus1 = minus(Prime, 1);
        const QByteArray even = minus(Prime, 1);
        struct Case { QByteArray generator, prime, key; } cases[] = {
            {Generator, Prime, zero}, {Generator, Prime, one}, {Generator, Prime, pMinus1}, {Generator, Prime, Prime},
            {QByteArray::fromHex("0001"), Prime, server.publicKey}, {QByteArray::fromHex("0000"), Prime, server.publicKey},
            {Generator, even, server.publicKey}, {Generator, Prime, server.publicKey.left(size - 1)},
            {Generator, {}, {}}, {{}, Prime, server.publicKey},
            {Generator, QByteArray(1025, char(0xff)), QByteArray(1025, '\x02')},
        };
        for (const auto& value : cases) {
            QString error;
            QVERIFY(!VncArd::respond(value.generator, value.prime, value.key, "user", Secret(QByteArray("pw")), &error));
            QVERIFY(error.contains("invalid Apple Remote Desktop key parameters"));
        }
    }
    void savedCredentialsConnectToScreenSharing() {
        FakeScreenSharing server("operator", "secret pass");
        VncWorker worker(server.target(), vncPasswordAuthentication(Secret(QByteArray("secret pass"))), 51, withUsername("operator"));
        QTRY_COMPARE_WITH_TIMEOUT(worker.phase(), VncWorker::Phase::Connected, 5000);
        QCOMPARE(server.selected, 30); QVERIFY(server.initialized);
        QCOMPARE(worker.security(), QString("Apple Remote Desktop")); QVERIFY(!worker.encrypted()); QVERIFY(worker.identity().isEmpty());
        worker.stop();
    }
    void promptAsksForUsernameAndPassword() {
        FakeScreenSharing server("operator", "secret pass");
        VncWorker worker(server.target(), vncPromptAuthentication(), 52);
        QTRY_COMPARE_WITH_TIMEOUT(worker.phase(), VncWorker::Phase::PasswordRequired, 5000);
        QCOMPARE(worker.prompt(), VncWorker::Prompt::UsernamePassword); QVERIFY(!server.answered);
        QString error; QVERIFY(!worker.credentials({}, Secret(QByteArray("secret pass")), 52, &error)); QVERIFY(error.contains("username"));
        QVERIFY(worker.credentials("operator", Secret(QByteArray("secret pass")), 52));
        QTRY_COMPARE_WITH_TIMEOUT(worker.phase(), VncWorker::Phase::Connected, 5000);
        QCOMPARE(worker.promptUsername(), QString("operator"));
        worker.stop();
    }
    // A saved password without a username still prompts, keeping the saved password.
    void savedPasswordWithoutUsernameAsksOnlyForTheUsername() {
        FakeScreenSharing server("operator", "secret pass");
        VncWorker worker(server.target(), vncPasswordAuthentication(Secret(QByteArray("secret pass"))), 53);
        QTRY_COMPARE_WITH_TIMEOUT(worker.phase(), VncWorker::Phase::PasswordRequired, 5000);
        QCOMPARE(worker.prompt(), VncWorker::Prompt::UsernamePassword);
        QVERIFY(worker.credentials("operator", std::nullopt, 53));
        QTRY_COMPARE_WITH_TIMEOUT(worker.phase(), VncWorker::Phase::Connected, 5000);
        worker.stop();
    }
    void rejectedCredentialsAreReported() {
        FakeScreenSharing server("operator", "secret pass");
        VncWorker worker(server.target(), vncPasswordAuthentication(Secret(QByteArray("wrong"))), 54, withUsername("operator"));
        QSignalSpy phases(&worker, &VncWorker::phaseChanged);
        QTRY_COMPARE_WITH_TIMEOUT(worker.phase(), VncWorker::Phase::Failed, 5000);
        QVERIFY(server.answered); QVERIFY(server.received); QCOMPARE(server.received->second, QByteArray("wrong"));
        QVERIFY2(lastError(phases).contains("rejected the username or password"), qPrintable(lastError(phases)));
        QVERIFY(!server.initialized);
    }
    void overlongSavedPasswordIsNeverSent() {
        FakeScreenSharing server("operator", "secret pass");
        VncWorker worker(server.target(), vncPasswordAuthentication(Secret(QByteArray(64, 'p'))), 55, withUsername("operator"));
        QSignalSpy phases(&worker, &VncWorker::phaseChanged);
        QTRY_COMPARE_WITH_TIMEOUT(worker.phase(), VncWorker::Phase::Failed, 5000);
        QVERIFY2(lastError(phases).contains("1–63 bytes"), qPrintable(lastError(phases)));
        QVERIFY(!server.answered);
    }
};
QTEST_MAIN(VncArdTest)
#include "vnc_ard.moc"
