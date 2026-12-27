/* A port of app/VncCertificates.cpp: describing an X.509 certificate for review, and
 * verifying a VNC server's certificate as a browser does (imported authorities and the
 * platform trust store, with the host name or IP address checked), with OpenSSL and,
 * on macOS, the Keychain's trust settings. */
#include "remote_shim.h"
#include <arpa/inet.h>
#include <openssl/asn1.h>
#include <openssl/bio.h>
#include <openssl/evp.h>
#include <openssl/pem.h>
#include <openssl/x509.h>
#include <openssl/x509v3.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#ifdef __APPLE__
#include <Security/Security.h>
#endif

static X509* parse(const uint8_t* der, int length) {
    if (!der || length <= 0) return NULL;
    const unsigned char* p = der;
    X509* certificate = d2i_X509(NULL, &p, length);
    /* Exactly one certificate and nothing after it. */
    if (certificate && p != der + length) { X509_free(certificate); return NULL; }
    return certificate;
}

static char* name_text(const X509_NAME* value) {
    if (!value) return strdup("");
    BIO* bio = BIO_new(BIO_s_mem());
    if (!bio) return strdup("");
    char* result = NULL;
    if (X509_NAME_print_ex(bio, value, 0, XN_FLAG_RFC2253 & ~ASN1_STRFLGS_ESC_MSB) >= 0) {
        char* data = NULL;
        long size = BIO_get_mem_data(bio, &data);
        result = malloc((size_t)size + 1);
        if (result) { memcpy(result, data, (size_t)size); result[size] = 0; }
    }
    BIO_free(bio);
    return result ? result : strdup("");
}

static long long unix_time(const ASN1_TIME* value) {
    struct tm parts;
    memset(&parts, 0, sizeof parts);
    if (!value || ASN1_TIME_to_tm(value, &parts) != 1) return -1;
    return (long long)timegm(&parts);
}

int cmr_x509_describe(const uint8_t* der, int length, cmr_certificate* out) {
    memset(out, 0, sizeof *out);
    X509* certificate = parse(der, length);
    if (!certificate) return 0;
    unsigned int digest = 0;
    EVP_Digest(der, (size_t)length, out->sha256, &digest, EVP_sha256(), NULL);
    out->subject = name_text(X509_get_subject_name(certificate));
    out->issuer = name_text(X509_get_issuer_name(certificate));
    out->not_before = unix_time(X509_get0_notBefore(certificate));
    out->not_after = unix_time(X509_get0_notAfter(certificate));
    out->authority = X509_check_ca(certificate) > 0;
    X509_free(certificate);
    return 1;
}

void cmr_certificate_free(cmr_certificate* certificate) {
    free(certificate->subject);
    free(certificate->issuer);
    memset(certificate, 0, sizeof *certificate);
}

int cmr_x509_read(const uint8_t* bytes, int length, cmr_der_visitor visit, void* user) {
    if (!bytes || length <= 0) return 0;
    if (!memmem(bytes, (size_t)length, "-----BEGIN", 10)) {
        X509* certificate = parse(bytes, length);
        if (!certificate) return 0;
        X509_free(certificate);
        visit(user, bytes, length);
        return 1;
    }
    BIO* bio = BIO_new_mem_buf(bytes, length);
    int count = 0;
    while (bio) {
        X509* certificate = PEM_read_bio_X509(bio, NULL, NULL, NULL);
        if (!certificate) break;
        unsigned char* der = NULL;
        int size = i2d_X509(certificate, &der);
        X509_free(certificate);
        if (size <= 0) break;
        visit(user, der, size);
        OPENSSL_free(der);
        ++count;
    }
    BIO_free(bio);
    return count;
}

/* Chain-building failures: the platform verifier (which knows Keychain trust) explains these better. */
static int untrusted_issuer(int error) {
    return error == X509_V_ERR_UNABLE_TO_GET_ISSUER_CERT_LOCALLY || error == X509_V_ERR_UNABLE_TO_GET_ISSUER_CERT ||
        error == X509_V_ERR_DEPTH_ZERO_SELF_SIGNED_CERT || error == X509_V_ERR_SELF_SIGNED_CERT_IN_CHAIN ||
        error == X509_V_ERR_UNABLE_TO_VERIFY_LEAF_SIGNATURE;
}

static void reason_text(char* reason, int size, const char* text) {
    if (reason && size > 0) snprintf(reason, (size_t)size, "%s", text ? text : "");
}

static int is_ip(const char* host) {
    unsigned char buffer[16];
    return inet_pton(AF_INET, host, buffer) == 1 || inet_pton(AF_INET6, host, buffer) == 1;
}

static int verify_openssl(const char* host, const cmr_der* leaf, const cmr_der* chain, int chain_count,
                          const cmr_der* authorities, int authority_count, int* error, char* reason, int size) {
    *error = X509_V_OK;
    X509_STORE* store = X509_STORE_new();
    STACK_OF(X509)* untrusted = sk_X509_new_null();
    X509_STORE_CTX* context = X509_STORE_CTX_new();
    X509* target = parse(leaf->bytes, leaf->length);
    int trusted = 0;
    if (!store || !untrusted || !context || !target) { reason_text(reason, size, "The certificate could not be read."); goto done; }
    for (int i = 0; i < authority_count; i++) {
        X509* authority = parse(authorities[i].bytes, authorities[i].length);
        if (authority) { X509_STORE_add_cert(store, authority); X509_free(authority); }
    }
#ifndef __APPLE__
    /* The bundled OpenSSL's own directory is the build prefix, so use the distribution's. */
    const char* file = getenv("SSL_CERT_FILE");
    if (file && *file) X509_STORE_load_file(store, file);
    static const char* bundles[] = {"/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/ca-bundle.pem",
                                    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem", "/etc/ssl/cert.pem"};
    for (size_t i = 0; i < sizeof bundles / sizeof *bundles; i++)
        if (X509_STORE_load_file(store, bundles[i]) == 1) break;
    const char* directory = getenv("SSL_CERT_DIR");
    X509_STORE_load_path(store, directory && *directory ? directory : "/etc/ssl/certs");
#endif
    for (int i = 0; i < chain_count; i++) {
        X509* certificate = parse(chain[i].bytes, chain[i].length);
        if (certificate && !sk_X509_push(untrusted, certificate)) X509_free(certificate);
    }
    if (X509_STORE_CTX_init(context, store, target, untrusted) != 1) { reason_text(reason, size, "The certificate could not be checked."); goto done; }
    X509_VERIFY_PARAM* parameters = X509_STORE_CTX_get0_param(context);
    X509_VERIFY_PARAM_set_purpose(parameters, X509_PURPOSE_SSL_SERVER);
    if (is_ip(host) ? X509_VERIFY_PARAM_set1_ip_asc(parameters, host) != 1 : X509_VERIFY_PARAM_set1_host(parameters, host, strlen(host)) != 1) {
        reason_text(reason, size, "The host name could not be checked.");
        goto done;
    }
    if (X509_verify_cert(context) == 1) { trusted = 1; reason_text(reason, size, ""); goto done; }
    *error = X509_STORE_CTX_get_error(context);
    reason_text(reason, size, X509_verify_cert_error_string(*error));
done:
    if (target) X509_free(target);
    if (context) X509_STORE_CTX_free(context);
    if (untrusted) sk_X509_pop_free(untrusted, X509_free);
    if (store) X509_STORE_free(store);
    return trusted;
}

#ifdef __APPLE__
static int verify_keychain(const char* host, const cmr_der* leaf, const cmr_der* chain, int chain_count, char* reason, int size) {
    int trusted = 0;
    reason_text(reason, size, "");
    CFMutableArrayRef certificates = CFArrayCreateMutable(NULL, 0, &kCFTypeArrayCallBacks);
    if (!certificates) return 0;
    for (int i = -1; i < chain_count; i++) {
        const cmr_der* der = i < 0 ? leaf : &chain[i];
        CFDataRef data = CFDataCreate(NULL, der->bytes, der->length);
        SecCertificateRef certificate = data ? SecCertificateCreateWithData(NULL, data) : NULL;
        if (data) CFRelease(data);
        if (!certificate) { reason_text(reason, size, "The certificate could not be read."); CFRelease(certificates); return 0; }
        CFArrayAppendValue(certificates, certificate);
        CFRelease(certificate);
    }
    CFStringRef hostname = CFStringCreateWithCString(NULL, host, kCFStringEncodingUTF8);
    SecPolicyRef policy = SecPolicyCreateSSL(true, hostname);
    SecTrustRef trust = NULL;
    if (policy && SecTrustCreateWithCertificates(certificates, policy, &trust) == errSecSuccess) {
        CFErrorRef error = NULL;
        if (SecTrustEvaluateWithError(trust, &error)) trusted = 1;
        else if (error) {
            CFStringRef description = CFErrorCopyDescription(error);
            if (description) {
                char text[512];
                if (CFStringGetCString(description, text, sizeof text, kCFStringEncodingUTF8)) reason_text(reason, size, text);
                CFRelease(description);
            }
        }
        if (error) CFRelease(error);
    }
    if (trust) CFRelease(trust);
    if (policy) CFRelease(policy);
    if (hostname) CFRelease(hostname);
    CFRelease(certificates);
    return trusted;
}
#endif

int cmr_x509_verify(const char* host, const cmr_der* leaf, const cmr_der* chain, int chain_count,
                    const cmr_der* authorities, int authority_count, char* reason, int size) {
    int error = X509_V_OK;
    int trusted = verify_openssl(host, leaf, chain, chain_count, authorities, authority_count, &error, reason, size);
#ifdef __APPLE__
    if (!trusted) {
        char keychain[512];
        if (verify_keychain(host, leaf, chain, chain_count, keychain, sizeof keychain)) { reason_text(reason, size, ""); return 1; }
        if (untrusted_issuer(error) && keychain[0]) reason_text(reason, size, keychain);
    }
#else
    (void)untrusted_issuer;
#endif
    return trusted;
}
