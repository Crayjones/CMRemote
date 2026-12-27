#include "VncArdAuthentication.h"
#include <cstring>
#include <memory>
#include <vector>
#include <openssl/bn.h>
#include <openssl/crypto.h>
#include <openssl/evp.h>
#include <openssl/rand.h>

namespace {
struct BnFree { void operator()(BIGNUM* value) const { BN_clear_free(value); } };
struct BnContextFree { void operator()(BN_CTX* value) const { BN_CTX_free(value); } };
struct CipherFree { void operator()(EVP_CIPHER_CTX* value) const { EVP_CIPHER_CTX_free(value); } };
using Bn = std::unique_ptr<BIGNUM, BnFree>;
// Key material, cleansed on every exit.
struct Scrubbed {
    std::vector<unsigned char> bytes;
    explicit Scrubbed(size_t size) : bytes(size) {}
    ~Scrubbed() { if (!bytes.empty()) OPENSSL_cleanse(bytes.data(), bytes.size()); }
    unsigned char* data() { return bytes.data(); }
    int size() const { return int(bytes.size()); }
};
Bn number(const QByteArray& bytes) {
    return Bn(BN_bin2bn(reinterpret_cast<const unsigned char*>(bytes.constData()), int(bytes.size()), nullptr));
}
bool credentialValid(const unsigned char* data, size_t size) {
    return size >= 1 && size <= size_t(VncArd::MaxCredential) && !std::memchr(data, 0, size);
}
}

namespace VncArd {
std::optional<Response> respond(const QByteArray& generator, const QByteArray& prime, const QByteArray& serverKey,
                                const QByteArray& username, const Secret& password, QString* error) {
    const auto fail = [error](const char* message) -> std::optional<Response> { if (error) *error = message; return std::nullopt; };
    const auto invalid = [&] { return fail("The VNC server sent invalid Apple Remote Desktop key parameters."); };
    const auto internal = [&] { return fail("Apple Remote Desktop authentication failed in the crypto library."); };
    const auto keyLength = prime.size();
    if (keyLength < 1 || keyLength > MaxKeyLength || serverKey.size() != keyLength || generator.isEmpty() || generator.size() > keyLength)
        return invalid();
    if (!credentialValid(reinterpret_cast<const unsigned char*>(username.constData()), size_t(username.size())) ||
        !credentialValid(password.data(), password.size()))
        return fail("Apple Remote Desktop accepts a username and a password of 1–63 bytes each; nothing is truncated.");

    std::unique_ptr<BN_CTX, BnContextFree> context(BN_CTX_secure_new());
    auto p = number(prime), g = number(generator), y = number(serverKey);
    Bn two(BN_new()), pMinus1(BN_new()), pMinus2(BN_new()), pMinus3(BN_new());
    Bn x(BN_secure_new()), publicKey(BN_new()), shared(BN_secure_new());
    if (!context || !p || !g || !y || !two || !pMinus1 || !pMinus2 || !pMinus3 || !x || !publicKey || !shared ||
        !BN_set_word(two.get(), 2) || !BN_sub(pMinus1.get(), p.get(), BN_value_one()) ||
        !BN_sub(pMinus2.get(), p.get(), two.get()) || !BN_sub(pMinus3.get(), pMinus2.get(), BN_value_one()))
        return internal();
    // An odd modulus with 2 ≤ g, y ≤ p − 2 (so p ≥ 5). Choosing a sound group is the server's;
    // these checks stop degenerate values that would fix the shared secret.
    const auto inRange = [&](const BIGNUM* value) { return BN_cmp(value, two.get()) >= 0 && BN_cmp(value, pMinus2.get()) <= 0; };
    if (!BN_is_odd(p.get()) || !inRange(g.get()) || !inRange(y.get())) return invalid();

    // Private exponent uniform in [2, p − 2]; constant-time exponentiation with the secret.
    if (!BN_priv_rand_range(x.get(), pMinus3.get()) || !BN_add_word(x.get(), 2)) return internal();
    BN_set_flags(x.get(), BN_FLG_CONSTTIME);
    if (!BN_mod_exp_mont_consttime(publicKey.get(), g.get(), x.get(), p.get(), context.get(), nullptr) ||
        !BN_mod_exp_mont_consttime(shared.get(), y.get(), x.get(), p.get(), context.get(), nullptr))
        return internal();
    if (BN_is_zero(shared.get()) || BN_is_one(shared.get()) || BN_cmp(shared.get(), pMinus1.get()) == 0) return invalid();

    Scrubbed secret{size_t(keyLength)}, key{EVP_MAX_MD_SIZE}, plain{size_t(CredentialsSize)};
    Response response; response.publicKey.resize(keyLength); response.credentials.resize(CredentialsSize);
    unsigned int digestSize = 0;
    if (BN_bn2binpad(shared.get(), secret.data(), secret.size()) != secret.size() ||
        BN_bn2binpad(publicKey.get(), reinterpret_cast<unsigned char*>(response.publicKey.data()), int(keyLength)) != int(keyLength) ||
        !EVP_Digest(secret.data(), secret.bytes.size(), key.data(), &digestSize, EVP_md5(), nullptr) || digestSize != 16)
        return internal();

    // { username[64], password[64] }, each NUL-terminated, the rest random.
    if (RAND_bytes(plain.data(), plain.size()) != 1) return internal();
    std::memcpy(plain.data(), username.constData(), size_t(username.size())); plain.data()[username.size()] = 0;
    std::memcpy(plain.data() + 64, password.data(), password.size()); plain.data()[64 + password.size()] = 0;

    std::unique_ptr<EVP_CIPHER_CTX, CipherFree> cipher(EVP_CIPHER_CTX_new());
    auto* out = reinterpret_cast<unsigned char*>(response.credentials.data());
    int written = 0, finished = 0;
    if (!cipher || !EVP_EncryptInit_ex(cipher.get(), EVP_aes_128_ecb(), nullptr, key.data(), nullptr) ||
        !EVP_CIPHER_CTX_set_padding(cipher.get(), 0) || !EVP_EncryptUpdate(cipher.get(), out, &written, plain.data(), plain.size()) ||
        !EVP_EncryptFinal_ex(cipher.get(), out + written, &finished) || written + finished != CredentialsSize)
        return internal();
    return response;
}
}
