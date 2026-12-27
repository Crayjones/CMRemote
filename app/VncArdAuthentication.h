#pragma once
#include "Secret.h"
#include <QByteArray>
#include <QString>
#include <optional>

// Apple Remote Desktop authentication (RFB security type 30), offered by macOS Screen Sharing.
// The client answers the server's anonymous Diffie-Hellman offer, then sends the macOS account
// username and password AES-128-ECB encrypted under MD5 of the shared secret. That hides the
// credentials from a passive observer only: the server is not authenticated, so an active
// attacker can read them, and the session after authentication is unencrypted.
namespace VncArd {
constexpr qsizetype MaxKeyLength = 1024;   // bytes of the server's prime (8192 bits)
constexpr qsizetype MaxCredential = 63;    // bytes; each field is NUL-terminated within 64
constexpr qsizetype CredentialsSize = 128;
struct Response {
    QByteArray credentials; // CredentialsSize bytes
    QByteArray publicKey;   // the prime's length
};
// Validates the server's generator, prime and public key, and the credentials (1–63 bytes
// each, no NUL; nothing is truncated). Returns nullopt and sets *error otherwise.
std::optional<Response> respond(const QByteArray& generator, const QByteArray& prime, const QByteArray& serverKey,
                                const QByteArray& username, const Secret& password, QString* error = nullptr);
}
