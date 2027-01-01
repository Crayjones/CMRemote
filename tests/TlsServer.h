#pragma once
#include <QTcpServer>
#include <QTcpSocket>
#include <memory>
#include <openssl/ssl.h>
#include <openssl/x509v3.h>

struct KeyFree { void operator()(EVP_PKEY* key) const { EVP_PKEY_free(key); } };
struct X509Free { void operator()(X509* certificate) const { X509_free(certificate); } };
struct ContextFree { void operator()(SSL_CTX* context) const { SSL_CTX_free(context); } };
struct SslFree { void operator()(SSL* ssl) const { SSL_free(ssl); } };

// A server on loopback with a self-signed certificate. It sends the greeting after the TLS
// handshake, answers everything with the same reply and records what it received. With a preface
// it first answers one unencrypted message with it, as RDP does before TLS.
class TlsServer : public QObject {
public:
    explicit TlsServer(QByteArray reply, QByteArray greeting = {}, QByteArray preface = {}) : reply_(std::move(reply)), greeting_(std::move(greeting)), preface_(std::move(preface)) {
        renew(); server_.listen(QHostAddress::LocalHost);
        connect(&server_, &QTcpServer::newConnection, this, [this] {
            while (auto* socket = server_.nextPendingConnection()) {
                ++accepted; newest_ = socket; latest.clear(); std::shared_ptr<SSL> ssl(SSL_new(context_.get()), SslFree{});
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
    QByteArray der() const {
        QByteArray bytes(i2d_X509(certificate_.get(), nullptr), Qt::Uninitialized); auto* out = reinterpret_cast<unsigned char*>(bytes.data()); i2d_X509(certificate_.get(), &out); return bytes;
    }
    quint16 port() const { return server_.serverPort(); }
    int accepted = 0; QByteArray received, latest; // everything, and the newest connection's part
private:
    void step(QTcpSocket* socket, SSL* ssl) {
        if (!preface_.isEmpty() && !socket->property("prefaced").toBool()) { socket->readAll(); socket->setProperty("prefaced", true); socket->write(preface_); return; }
        const auto bytes = socket->readAll(); BIO_write(SSL_get_rbio(ssl), bytes.constData(), int(bytes.size()));
        const bool before = SSL_is_init_finished(ssl);
        if (before || SSL_do_handshake(ssl) == 1) {
            if (!before && !greeting_.isEmpty()) SSL_write(ssl, greeting_.constData(), int(greeting_.size()));
            char buffer[16384]; bool request = false;
            for (int length; (length = SSL_read(ssl, buffer, sizeof buffer)) > 0;) { received.append(buffer, length); if (socket == newest_) latest.append(buffer, length); request = true; }
            if (request) SSL_write(ssl, reply_.constData(), int(reply_.size()));
        }
        QByteArray out(BIO_ctrl_pending(SSL_get_wbio(ssl)), Qt::Uninitialized);
        if (!out.isEmpty()) { BIO_read(SSL_get_wbio(ssl), out.data(), int(out.size())); socket->write(out); }
    }
    const QByteArray reply_, greeting_, preface_;
    QTcpServer server_;
    const QTcpSocket* newest_ = nullptr;
    std::unique_ptr<EVP_PKEY, KeyFree> key_; std::unique_ptr<X509, X509Free> certificate_; std::unique_ptr<SSL_CTX, ContextFree> context_;
};
