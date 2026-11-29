/* VNC sessions for the GPUI port: a C port of app/VncWorker.cpp's transport thread
 * (with app/VncSocket.cpp), over the same patched LibVNCClient.
 *
 * Phases and texts follow VncWorker and SessionPane: resolve, connect (5 s per address,
 * cancellable), handshake, then the message loop. The whole attempt is bounded by a 30 s
 * stage deadline that pauses while the user answers a prompt. Failures are explained from
 * LibVNCClient's log lines as VncWorker::handshakeFailure does.
 *
 * POSIX only for now (the Qt worker also builds on Windows; see 03-architecture.md). */
#include "remote_shim.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#include <openssl/ssl.h>
#include <rfb/rfbclient.h>

enum { MAX_PASSWORD = 4096, MAX_SIDE = 8192, STAGE_TIMEOUT_MS = 30000, CONNECT_TIMEOUT_MS = 5000 };
#define MAX_PIXELS 8294400ULL

/* ---- log capture (VncWorker: thread_local recentLog) -------------------- */

#define LOG_LINES 24
static _Thread_local char recent_log[LOG_LINES][512];
static _Thread_local int recent_count, recent_head;

static void log_line(const char* format, ...) {
    char buffer[512];
    va_list arguments;
    va_start(arguments, format);
    vsnprintf(buffer, sizeof buffer, format, arguments);
    va_end(arguments);
    size_t n = strlen(buffer);
    while (n && (buffer[n - 1] == '\n' || buffer[n - 1] == '\r')) buffer[--n] = 0;
    if (!n) return;
    int slot = (recent_head + recent_count) % LOG_LINES;
    if (recent_count == LOG_LINES) recent_head = (recent_head + 1) % LOG_LINES;
    else recent_count++;
    memcpy(recent_log[slot], buffer, n + 1);
}

/* The most recent line starting with `prefix`, or NULL. */
static const char* logged_line(const char* prefix) {
    for (int i = recent_count - 1; i >= 0; i--) {
        const char* line = recent_log[(recent_head + i) % LOG_LINES];
        if (strncmp(line, prefix, strlen(prefix)) == 0) return line;
    }
    return NULL;
}

static const char* last_log_line(void) { return recent_count ? recent_log[(recent_head + recent_count - 1) % LOG_LINES] : NULL; }

static pthread_once_t hooks_once = PTHREAD_ONCE_INIT;
static int verify_server_certificate(int ok, X509_STORE_CTX* context);
static void install_hooks(void) { rfbClientLog = log_line; rfbClientErr = log_line; rfbClientTlsVerify = verify_server_certificate; }

/* ---- session state ------------------------------------------------------ */

typedef struct command {
    int kind; /* 0 key, 1 pointer, 2 clipboard, 3 resize */
    int a, b, c;
    char* text;
    int length;
} command;
enum { COMMAND_KEY, COMMAND_POINTER, COMMAND_CLIPBOARD, COMMAND_RESIZE };
#define COMMAND_CAPACITY 512

struct cmr_vnc {
    cmr_sink sink;
    char* host;
    int port;
    pthread_mutex_t lock;
    pthread_cond_t changed;
    atomic_int cancelled;
    int wake[2];
    int socket;
    /* Credentials: the saved password and username, and the prompt's answer. */
    char* password;
    char* username;
    int prompt;             /* CMR_PASSWORD_REQUIRED or CMR_CREDENTIALS_REQUIRED */
    int waiting, answered, prompt_cancelled;
    char* answer;           /* NULL with answered: use the saved password */
    /* Deadline (VncWorker::deadline_): 0 = paused. */
    long long deadline_ms;
    int finished;
    char* abort_reason;
    pthread_t watchdog;
    int watchdog_started;
    /* Commands from the UI thread. */
    command commands[COMMAND_CAPACITY];
    int head, count;
    atomic_uint geometry;   /* width << 16 | height */
    atomic_int resizable;
    /* Transport thread only. */
    int credentials_used, plain_requested, graphics_failed;
    /* Certificates (VncWorker::Options and the review). */
    cmr_der* authorities;
    int authority_count;
    uint8_t* pinned;
    int pinned_length;
    uint8_t* review_leaf;
    int review_leaf_length;
    char review_reason[512];
    int reviewing, certificate_answered, certificate_answer;
    int certificate_accepted;   /* -1 undecided, 0 or 1: decided once per connection */
    int certificate_rejected;
    char identity[64];
    int damage_x0, damage_y0, damage_x1, damage_y1;
    char exposed[INET6_ADDRSTRLEN];
};

static int vnc_tag;
static struct cmr_vnc* state_of(rfbClient* client) { return (struct cmr_vnc*)rfbClientGetClientData(client, &vnc_tag); }

static long long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (long long)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void wipe(char* text) {
    if (!text) return;
    memset(text, 0, strlen(text));
    free(text);
}

static void wake(struct cmr_vnc* s) {
    char byte = 1;
    if (s->wake[1] >= 0) (void)!write(s->wake[1], &byte, 1);
}

static void drain(struct cmr_vnc* s) {
    char buffer[64];
    while (read(s->wake[0], buffer, sizeof buffer) > 0) {}
}

static void report(struct cmr_vnc* s, int state, const char* message) {
    if (s->sink.state) s->sink.state(s->sink.user, state, message);
}

static void set_deadline(struct cmr_vnc* s, int running) {
    pthread_mutex_lock(&s->lock);
    s->deadline_ms = running ? now_ms() + STAGE_TIMEOUT_MS : 0;
    pthread_cond_broadcast(&s->changed);
    pthread_mutex_unlock(&s->lock);
}

/* VncWorker::State::abort: ends the attempt with `reason` and unblocks every wait. */
static void abort_locked(struct cmr_vnc* s, const char* reason) {
    if (!s->abort_reason && !atomic_load(&s->cancelled)) s->abort_reason = strdup(reason);
    atomic_store(&s->cancelled, 1);
    if (s->socket >= 0) shutdown(s->socket, SHUT_RDWR);
    pthread_cond_broadcast(&s->changed);
    wake(s);
}

/* The stage deadline, on its own thread because the transport blocks in LibVNCClient. */
static void* watchdog_main(void* argument) {
    struct cmr_vnc* s = argument;
    pthread_mutex_lock(&s->lock);
    while (!s->finished) {
        if (s->deadline_ms && now_ms() >= s->deadline_ms) {
            abort_locked(s, "The VNC connection timed out.");
            s->deadline_ms = 0;
            continue;
        }
        if (s->deadline_ms) {
            long long until = s->deadline_ms;
            struct timespec t;
            clock_gettime(CLOCK_REALTIME, &t);
            long long wait = until - now_ms();
            t.tv_sec += wait / 1000;
            t.tv_nsec += (wait % 1000) * 1000000;
            if (t.tv_nsec >= 1000000000) { t.tv_sec++; t.tv_nsec -= 1000000000; }
            pthread_cond_timedwait(&s->changed, &s->lock, &t);
        } else {
            pthread_cond_wait(&s->changed, &s->lock);
        }
    }
    pthread_mutex_unlock(&s->lock);
    return NULL;
}

/* VncWorker::State::credentials: the saved values, or wait (unbounded, cancellable) for the
 * user. Returns the password to use (caller frees) and sets *username for the Plain types. */
static char* credentials(struct cmr_vnc* s, int kind, char** username) {
    pthread_mutex_lock(&s->lock);
    if (s->password && *s->password && (kind == CMR_PASSWORD_REQUIRED || (s->username && *s->username))) {
        char* password = strdup(s->password);
        if (username) *username = strdup(s->username ? s->username : "");
        pthread_mutex_unlock(&s->lock);
        return password;
    }
    s->prompt = kind;
    s->waiting = 1; s->answered = 0; s->prompt_cancelled = 0;
    wipe(s->answer); s->answer = NULL;
    s->deadline_ms = 0; /* time in the prompt is not bounded */
    pthread_cond_broadcast(&s->changed);
    pthread_mutex_unlock(&s->lock);
    report(s, kind, kind == CMR_CREDENTIALS_REQUIRED ? "VNC — username and password required" : "VNC — password required");
    pthread_mutex_lock(&s->lock);
    while (!atomic_load(&s->cancelled) && !s->answered && !s->prompt_cancelled) pthread_cond_wait(&s->changed, &s->lock);
    s->waiting = 0;
    char* answer = s->answer; s->answer = NULL;
    int ok = s->answered && !atomic_load(&s->cancelled) && !s->prompt_cancelled;
    if (ok && !answer && s->password && *s->password) answer = strdup(s->password);
    if (ok && answer && username) *username = strdup(s->username ? s->username : "");
    if (ok && answer) s->deadline_ms = now_ms() + STAGE_TIMEOUT_MS;
    if (s->prompt_cancelled) atomic_store(&s->cancelled, 1);
    pthread_cond_broadcast(&s->changed);
    pthread_mutex_unlock(&s->lock);
    if (!ok || !answer) { wipe(answer); return NULL; }
    report(s, CMR_CONNECTING, "VNC — authenticating");
    return answer;
}

/* ---- certificates (VncWorker's verifyServerCertificate) --------------------- */

static int der_of(X509* certificate, uint8_t** out) {
    *out = NULL;
    unsigned char* der = NULL;
    int size = certificate ? i2d_X509(certificate, &der) : 0;
    if (size <= 0) return 0;
    *out = malloc((size_t)size);
    if (*out) memcpy(*out, der, (size_t)size);
    OPENSSL_free(der);
    return *out ? size : 0;
}

/* Transport thread, inside the TLS handshake: wait (unbounded, cancellable) for the user.
 * Returns the answer, or -1 when the attempt was cancelled. */
static int review_certificate(struct cmr_vnc* s, const uint8_t* leaf, int length, const char* reason) {
    pthread_mutex_lock(&s->lock);
    free(s->review_leaf);
    s->review_leaf = malloc((size_t)length);
    if (s->review_leaf) memcpy(s->review_leaf, leaf, (size_t)length);
    s->review_leaf_length = s->review_leaf ? length : 0;
    snprintf(s->review_reason, sizeof s->review_reason, "%s", reason ? reason : "");
    s->reviewing = 1; s->certificate_answered = 0;
    s->deadline_ms = 0; /* time in the prompt is not bounded */
    pthread_cond_broadcast(&s->changed);
    pthread_mutex_unlock(&s->lock);
    report(s, CMR_CERTIFICATE_REVIEW, "VNC — review the server certificate");
    pthread_mutex_lock(&s->lock);
    while (!atomic_load(&s->cancelled) && !s->certificate_answered) pthread_cond_wait(&s->changed, &s->lock);
    s->reviewing = 0;
    int answer = atomic_load(&s->cancelled) ? -1 : s->certificate_answer;
    if (answer >= 0) s->deadline_ms = now_ms() + STAGE_TIMEOUT_MS;
    pthread_cond_broadcast(&s->changed);
    pthread_mutex_unlock(&s->lock);
    if (answer >= 0) report(s, CMR_CONNECTING, "VNC — authenticating");
    return answer;
}

/* OpenSSL's verify callback for the X509 types, for every certificate in the chain; the
 * first failure decides for the whole connection: platform trust store or imported
 * authority, then a pinned certificate, then the user. */
static int verify_server_certificate(int ok, X509_STORE_CTX* context) {
    SSL* ssl = X509_STORE_CTX_get_ex_data(context, SSL_get_ex_data_X509_STORE_CTX_idx());
    rfbClient* client = ssl ? SSL_CTX_get_app_data(SSL_get_SSL_CTX(ssl)) : NULL;
    struct cmr_vnc* s = client ? state_of(client) : NULL;
    if (!s) return ok;
    if (s->certificate_accepted >= 0) return s->certificate_accepted;
    if (ok) return 1;
    uint8_t* leaf = NULL;
    int leaf_length = der_of(X509_STORE_CTX_get0_cert(context), &leaf);
    cmr_certificate described;
    if (!leaf_length || !cmr_x509_describe(leaf, leaf_length, &described)) { free(leaf); s->certificate_accepted = 0; return 0; }
    cmr_der chain[16];
    uint8_t* owned[16];
    int chain_count = 0;
    STACK_OF(X509)* sent = X509_STORE_CTX_get0_untrusted(context);
    for (int i = 0; sent && i < sk_X509_num(sent) && chain_count < 16; i++) {
        uint8_t* der = NULL;
        int length = der_of(sk_X509_value(sent, i), &der);
        if (!length || (length == leaf_length && !memcmp(der, leaf, (size_t)length))) { free(der); continue; }
        owned[chain_count] = der;
        chain[chain_count++] = (cmr_der){der, length};
    }
    char reason[512] = "";
    cmr_der leaf_der = {leaf, leaf_length};
    int accepted;
    if (cmr_x509_verify(s->host, &leaf_der, chain, chain_count, s->authorities, s->authority_count, reason, sizeof reason)) {
        snprintf(s->identity, sizeof s->identity, "certificate verified");
        accepted = 1;
    } else if (s->pinned && s->pinned_length == leaf_length && !memcmp(s->pinned, leaf, (size_t)leaf_length)) {
        snprintf(s->identity, sizeof s->identity, "trusted certificate");
        accepted = 1;
    } else {
        int answer = review_certificate(s, leaf, leaf_length, reason);
        accepted = answer == CMR_TRUST_ONCE || answer == CMR_TRUST_ALWAYS;
        s->certificate_rejected = answer >= 0 && !accepted;
        snprintf(s->identity, sizeof s->identity, "%s", answer == CMR_TRUST_ALWAYS ? "certificate trusted now" : "certificate accepted for this session");
    }
    s->certificate_accepted = accepted;
    for (int i = 0; i < chain_count; i++) free(owned[i]);
    cmr_certificate_free(&described);
    free(leaf);
    return accepted;
}

int cmr_vnc_set_trust(cmr_vnc* s, const cmr_der* authorities, int count, const cmr_der* pinned) {
    if (count > 0) {
        s->authorities = calloc((size_t)count, sizeof *s->authorities);
        if (!s->authorities) return 0;
        for (int i = 0; i < count; i++) {
            uint8_t* copy = malloc((size_t)authorities[i].length);
            if (!copy) continue;
            memcpy(copy, authorities[i].bytes, (size_t)authorities[i].length);
            s->authorities[s->authority_count++] = (cmr_der){copy, authorities[i].length};
        }
    }
    if (pinned && pinned->length > 0) {
        s->pinned = malloc((size_t)pinned->length);
        if (s->pinned) { memcpy(s->pinned, pinned->bytes, (size_t)pinned->length); s->pinned_length = pinned->length; }
    }
    return 1;
}

int cmr_vnc_review(cmr_vnc* s, cmr_vnc_review_info* out) {
    memset(out, 0, sizeof *out);
    pthread_mutex_lock(&s->lock);
    int open = s->reviewing && s->review_leaf;
    if (open) {
        out->leaf = malloc((size_t)s->review_leaf_length);
        if (out->leaf) { memcpy(out->leaf, s->review_leaf, (size_t)s->review_leaf_length); out->leaf_length = s->review_leaf_length; }
        if (s->pinned) {
            out->previous = malloc((size_t)s->pinned_length);
            if (out->previous) { memcpy(out->previous, s->pinned, (size_t)s->pinned_length); out->previous_length = s->pinned_length; }
        }
        out->reason = strdup(s->review_reason);
    }
    pthread_mutex_unlock(&s->lock);
    return open && out->leaf;
}

void cmr_vnc_review_free(cmr_vnc_review_info* review) {
    free(review->leaf);
    free(review->previous);
    free(review->reason);
    memset(review, 0, sizeof *review);
}

int cmr_vnc_trust_certificate(cmr_vnc* s, int trust) {
    pthread_mutex_lock(&s->lock);
    int open = s->reviewing && !s->certificate_answered;
    if (open) {
        s->certificate_answer = trust;
        s->certificate_answered = 1;
        pthread_cond_broadcast(&s->changed);
    }
    pthread_mutex_unlock(&s->lock);
    return open;
}

int cmr_vnc_identity(cmr_vnc* s, char* out, int size) {
    pthread_mutex_lock(&s->lock);
    snprintf(out, (size_t)size, "%s", s->identity);
    pthread_mutex_unlock(&s->lock);
    return 1;
}

/* ---- LibVNCClient callbacks --------------------------------------------- */

static rfbBool malloc_framebuffer(rfbClient* client) {
    struct cmr_vnc* s = state_of(client);
    int w = client->width, h = client->height;
    if (w <= 0 || h <= 0 || w > MAX_SIDE || h > MAX_SIDE || (unsigned long long)w * (unsigned long long)h > MAX_PIXELS) {
        s->graphics_failed = 1;
        return FALSE;
    }
    free(client->frameBuffer);
    client->frameBuffer = calloc((size_t)w * (size_t)h, 4);
    if (!client->frameBuffer) { s->graphics_failed = 1; return FALSE; }
    atomic_store(&s->geometry, ((unsigned)w << 16) | (unsigned)h);
    s->damage_x0 = 0; s->damage_y0 = 0; s->damage_x1 = w; s->damage_y1 = h;
    return TRUE;
}

static void got_update(rfbClient* client, int x, int y, int w, int h) {
    if (w <= 0 || h <= 0) return;
    struct cmr_vnc* s = state_of(client);
    if (s->damage_x1 <= s->damage_x0) { s->damage_x0 = x; s->damage_y0 = y; s->damage_x1 = x + w; s->damage_y1 = y + h; return; }
    if (x < s->damage_x0) s->damage_x0 = x;
    if (y < s->damage_y0) s->damage_y0 = y;
    if (x + w > s->damage_x1) s->damage_x1 = x + w;
    if (y + h > s->damage_y1) s->damage_y1 = y + h;
}

/* One delivery per server update (VncGraphics::commit). */
static void finished_update(rfbClient* client) {
    struct cmr_vnc* s = state_of(client);
    if (s->damage_x1 <= s->damage_x0 || !client->frameBuffer || !s->sink.frame) return;
    s->sink.frame(s->sink.user, client->frameBuffer, client->width, client->height, client->width * 4,
                  s->damage_x0, s->damage_y0, s->damage_x1 - s->damage_x0, s->damage_y1 - s->damage_y0);
    s->damage_x0 = s->damage_x1 = s->damage_y0 = s->damage_y1 = 0;
}

static void got_cursor(rfbClient* client, int xhot, int yhot, int width, int height, int bytes_per_pixel) {
    struct cmr_vnc* s = state_of(client);
    if (!s->sink.cursor) return;
    if (width <= 0 || height <= 0 || !client->rcSource || !client->rcMask) { s->sink.cursor(s->sink.user, 0, 0, 0, 0, NULL); return; }
    if (bytes_per_pixel != 4 || width > 384 || height > 384) { s->graphics_failed = 1; return; }
    /* Cursor pixels use the session format (B,G,R,X); the mask is one byte per pixel. */
    size_t n = (size_t)width * (size_t)height;
    uint8_t* bgra = malloc(n * 4);
    if (!bgra) { s->graphics_failed = 1; return; }
    for (size_t i = 0; i < n; i++) {
        memcpy(bgra + i * 4, client->rcSource + i * 4, 3);
        bgra[i * 4 + 3] = client->rcMask[i] ? 0xff : 0x00;
    }
    xhot = xhot < 0 ? 0 : xhot >= width ? width - 1 : xhot;
    yhot = yhot < 0 ? 0 : yhot >= height ? height - 1 : yhot;
    s->sink.cursor(s->sink.user, xhot, yhot, width, height, bgra);
    free(bgra);
}

static void got_cut_text(rfbClient* client, const char* text, int length) {
    struct cmr_vnc* s = state_of(client);
    if (length < 0 || length > 1 << 20 || !s->sink.clipboard) return;
    s->sink.clipboard(s->sink.user, text, length);
}

static char* get_password(rfbClient* client) {
    struct cmr_vnc* s = state_of(client);
    char* password = credentials(s, CMR_PASSWORD_REQUIRED, NULL);
    if (password) s->credentials_used = 1;
    return password; /* LibVNCClient frees it */
}

static rfbCredential* get_credential(rfbClient* client, int type) {
    struct cmr_vnc* s = state_of(client);
    rfbCredential* credential = calloc(1, sizeof *credential);
    if (!credential) return NULL;
    if (type == rfbCredentialTypeX509) {
        credential->x509Credential.x509CrlVerifyMode = rfbX509CrlVerifyNone;
        return credential;
    }
    if (type != rfbCredentialTypeUser) { free(credential); return NULL; }
    s->plain_requested = 1;
    char* username = NULL;
    char* password = credentials(s, CMR_CREDENTIALS_REQUIRED, &username);
    if (!password) { free(username); free(credential); return NULL; }
    s->credentials_used = 1;
    credential->userCredential.username = username;
    credential->userCredential.password = password;
    return credential;
}

/* ---- failure texts (VncWorker::handshakeFailure) ------------------------- */

static void handshake_failure(struct cmr_vnc* s, char* out, size_t size) {
    const char* line;
    if (s->certificate_rejected) { snprintf(out, size, "The VNC server certificate was not trusted, so the connection was canceled."); return; }
    if ((line = logged_line("Could not verify server certificate: "))) {
        char detail[512];
        snprintf(detail, sizeof detail, "%s", line + 37);
        size_t n = strlen(detail);
        if (n && detail[n - 1] == '.') detail[n - 1] = 0;
        snprintf(out, size, "The VNC server certificate could not be verified (%s).", detail);
        return;
    }
    if (logged_line("Unknown authentication scheme") || logged_line("Unknown VeNCrypt authentication scheme") ||
        logged_line("Unknown sub authentication scheme")) {
        snprintf(out, size, "The VNC server requires a security type CMRemote does not support (it supports None, VncAuth and VeNCrypt).");
        return;
    }
    const char* reason = logged_line("VNC connection failed: ");
    if (s->credentials_used && (reason || logged_line("VNC authentication failed"))) {
        const char* rejected = s->plain_requested ? "The VNC server rejected the username or password." : "The VNC server rejected the password.";
        if (reason) snprintf(out, size, "%s (%s)", rejected, reason + 23);
        else snprintf(out, size, "%s", rejected);
        return;
    }
    if (reason) { snprintf(out, size, "The VNC server refused the connection: %s", reason + 23); return; }
    if (logged_line("Server refused VeNCrypt")) { snprintf(out, size, "The VNC server refused the VeNCrypt security type."); return; }
    if (logged_line("Not a valid VNC server")) { snprintf(out, size, "The server is not a VNC server."); return; }
    if ((line = last_log_line())) { snprintf(out, size, "The VNC handshake failed: %s", line); return; }
    snprintf(out, size, "The VNC handshake failed.");
}

static void security_name(rfbClient* client, char* out, size_t size) {
    uint32_t scheme = client->authScheme, sub = client->subAuthScheme;
    switch (sub) {
    case rfbVeNCryptPlain: snprintf(out, size, "VeNCrypt Plain"); return;
    case rfbVeNCryptTLSNone: snprintf(out, size, "VeNCrypt TLSNone"); return;
    case rfbVeNCryptTLSVNC: snprintf(out, size, "VeNCrypt TLSVnc"); return;
    case rfbVeNCryptTLSPlain: snprintf(out, size, "VeNCrypt TLSPlain"); return;
    case rfbVeNCryptX509None: snprintf(out, size, "VeNCrypt X509None"); return;
    case rfbVeNCryptX509VNC: snprintf(out, size, "VeNCrypt X509Vnc"); return;
    case rfbVeNCryptX509Plain: snprintf(out, size, "VeNCrypt X509Plain"); return;
    default: break;
    }
    char plain[32];
    uint32_t type = scheme == rfbVeNCrypt || scheme == rfbTLS ? sub : scheme;
    if (type == rfbVncAuth) snprintf(plain, sizeof plain, "VncAuth");
    else if (type == rfbNoAuth) snprintf(plain, sizeof plain, "None");
    else snprintf(plain, sizeof plain, "%u", type);
    if (scheme == rfbVeNCrypt) snprintf(out, size, "VeNCrypt %s", plain);
    else if (scheme == rfbTLS) snprintf(out, size, "Anonymous TLS %s", plain);
    else snprintf(out, size, "%s", plain);
}

/* ---- name resolution and connect (VncWorker lookup, connectVncSocket) ---- */

/* VncWorker's localNetwork: loopback, link-local, private and unique-local addresses,
 * and 100.64.0.0/10 (Tailscale and other CGNAT overlays). */
static int local_network(const struct sockaddr* address) {
    if (address->sa_family == AF_INET) {
        uint32_t v4 = ntohl(((const struct sockaddr_in*)address)->sin_addr.s_addr);
        return (v4 >> 24) == 127 || (v4 >> 16) == 0xa9fe || (v4 >> 24) == 10 || (v4 >> 20) == 0xac1 ||
               (v4 >> 16) == 0xc0a8 || (v4 >> 22) == ((100u << 2) | 1u);
    }
    const uint8_t* b = ((const struct sockaddr_in6*)address)->sin6_addr.s6_addr;
    static const uint8_t loopback[16] = {[15] = 1};
    if (memcmp(b, loopback, 16) == 0) return 1;
    if (b[0] == 0xfe && (b[1] & 0xc0) == 0x80) return 1; /* link-local */
    if (b[0] == 0xfe && (b[1] & 0xc0) == 0xc0) return 1; /* site-local */
    if ((b[0] & 0xfe) == 0xfc) return 1;                 /* unique local */
    return 0;
}

static int non_blocking(int fd) {
    int flags = fcntl(fd, F_GETFL, 0);
    return flags >= 0 && fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0 && fcntl(fd, F_SETFD, FD_CLOEXEC) == 0;
}

/* Up to 16 distinct addresses, each tried for 5 s. Returns the socket or -1. */
static int connect_socket(struct cmr_vnc* s, struct addrinfo* list) {
    char seen[16][INET6_ADDRSTRLEN];
    int seen_count = 0;
    for (struct addrinfo* entry = list; entry && seen_count < 16; entry = entry->ai_next) {
        if (atomic_load(&s->cancelled)) return -1;
        if (entry->ai_family != AF_INET && entry->ai_family != AF_INET6) continue;
        char text[INET6_ADDRSTRLEN];
        const void* raw = entry->ai_family == AF_INET ? (const void*)&((struct sockaddr_in*)entry->ai_addr)->sin_addr
                                                      : (const void*)&((struct sockaddr_in6*)entry->ai_addr)->sin6_addr;
        if (!inet_ntop(entry->ai_family, raw, text, sizeof text)) continue;
        int duplicate = 0;
        for (int i = 0; i < seen_count; i++) duplicate |= strcmp(seen[i], text) == 0;
        if (duplicate) continue;
        memcpy(seen[seen_count++], text, sizeof text);
        if (!s->exposed[0] && !local_network(entry->ai_addr)) memcpy(s->exposed, text, sizeof text);
        int fd = socket(entry->ai_family, SOCK_STREAM, IPPROTO_TCP);
        if (fd < 0) continue;
        int ok = non_blocking(fd);
#ifdef SO_NOSIGPIPE
        int on = 1;
        ok = ok && setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof on) == 0;
#endif
        if (ok && connect(fd, entry->ai_addr, entry->ai_addrlen) != 0) {
            ok = errno == EINPROGRESS || errno == EINTR;
            long long started = now_ms();
            while (ok) {
                int remaining = CONNECT_TIMEOUT_MS - (int)(now_ms() - started);
                if (remaining <= 0 || atomic_load(&s->cancelled)) { ok = 0; break; }
                struct pollfd fds[2] = {{fd, POLLOUT, 0}, {s->wake[0], POLLIN, 0}};
                int result = poll(fds, 2, remaining);
                if (result < 0 && errno == EINTR) continue;
                if (result <= 0) { ok = 0; break; }
                if (fds[1].revents) { drain(s); continue; }
                int error = 0;
                socklen_t length = sizeof error;
                ok = getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &length) == 0 && error == 0;
                break;
            }
        }
        if (ok) {
            /* LibVNCClient reads and writes blocking sockets. */
            int flags = fcntl(fd, F_GETFL, 0);
            ok = flags >= 0 && fcntl(fd, F_SETFL, flags & ~O_NONBLOCK) == 0;
        }
        if (ok) return fd;
        close(fd);
    }
    return -1;
}

/* ---- public API ---------------------------------------------------------- */

cmr_vnc* cmr_vnc_new(const char* host, int port, const char* username, const char* password, cmr_sink sink) {
    struct cmr_vnc* s = calloc(1, sizeof *s);
    if (!s) return NULL;
    s->sink = sink;
    s->host = strdup(host ? host : "");
    s->port = port;
    s->password = password && *password ? strdup(password) : NULL;
    s->username = strdup(username ? username : "");
    s->socket = -1;
    s->wake[0] = s->wake[1] = -1;
    s->certificate_accepted = -1;
    pthread_mutex_init(&s->lock, NULL);
    pthread_cond_init(&s->changed, NULL);
    if (pipe(s->wake) != 0 || !non_blocking(s->wake[0]) || !non_blocking(s->wake[1])) {
        cmr_vnc_free(s);
        return NULL;
    }
    return s;
}

int cmr_vnc_run(cmr_vnc* s) {
    pthread_once(&hooks_once, install_hooks);
    recent_count = recent_head = 0;
    /* Blocked for this thread only: SIGPIPE stays pending and the write reports EPIPE. */
    sigset_t pipe_signal;
    sigemptyset(&pipe_signal);
    sigaddset(&pipe_signal, SIGPIPE);
    pthread_sigmask(SIG_BLOCK, &pipe_signal, NULL);

    char failure[640] = "";
    rfbClient* client = NULL;
    set_deadline(s, 1);
    s->watchdog_started = pthread_create(&s->watchdog, NULL, watchdog_main, s) == 0;

    report(s, CMR_CONNECTING, "VNC — resolving host");
    struct addrinfo hints = {0}, *addresses = NULL;
    hints.ai_socktype = SOCK_STREAM;
    char port_text[16];
    snprintf(port_text, sizeof port_text, "%d", s->port);
    if (!atomic_load(&s->cancelled) && (getaddrinfo(s->host, port_text, &hints, &addresses) != 0 || !addresses)) {
        snprintf(failure, sizeof failure, "The VNC hostname could not be resolved.");
        goto finish;
    }
    if (atomic_load(&s->cancelled)) goto finish;
    report(s, CMR_CONNECTING, "VNC — connecting");
    int fd = connect_socket(s, addresses);
    freeaddrinfo(addresses);
    if (fd < 0) {
        if (!atomic_load(&s->cancelled)) snprintf(failure, sizeof failure, "The VNC server could not be reached.");
        goto finish;
    }
    pthread_mutex_lock(&s->lock);
    if (atomic_load(&s->cancelled)) { close(fd); fd = -1; }
    else s->socket = fd;
    pthread_mutex_unlock(&s->lock);
    if (fd < 0) goto finish;

    report(s, CMR_CONNECTING, "VNC — authenticating");
    client = rfbGetClient(8, 3, 4);
    if (!client) { snprintf(failure, sizeof failure, "The VNC worker could not start."); goto finish; }
    client->sock = fd;
    rfbClientSetClientData(client, &vnc_tag, s);
    free(client->serverHost);
    /* X509 types verify the certificate against the name the user entered. */
    client->serverHost = strdup(s->host);
    client->serverPort = s->port;
    /* B,G,R,X in memory: what GPUI's RenderImage takes. */
    client->format.redShift = 16; client->format.greenShift = 8; client->format.blueShift = 0;
    /* VncWorker's session settings: lossless encodings only (no JPEG), the same preference
       order and compression, a shared desktop, and the cursor sent as a shape. */
    client->appData.shareDesktop = TRUE; client->appData.useRemoteCursor = TRUE; client->appData.enableJPEG = FALSE;
    client->appData.encodingsString = "zrle tight trle copyrect hextile zlib raw";
    client->appData.compressLevel = 6;
    client->canHandleNewFBSize = TRUE;
    /* Bounds a server that stalls mid-message; idle desktops never time out. */
    client->readTimeout = 30;
    client->MallocFrameBuffer = malloc_framebuffer;
    client->GotFrameBufferUpdate = got_update;
    client->FinishedFrameBufferUpdate = finished_update;
    client->GotCursorShape = got_cursor;
    client->GotXCutText = got_cut_text;
    client->GetPassword = get_password;
    client->GetCredential = get_credential;
    /* ARD and MS-Logon need crypto this build omits; anonymous TLS and VeNCrypt carry their own subtypes. */
    const uint32_t schemes[] = {rfbNoAuth, rfbVncAuth, rfbVeNCrypt, rfbTLS, 0};
    SetClientAuthSchemes(client, schemes, -1);
    rfbBool initialized = InitialiseRFBConnection(client);
    if (atomic_load(&s->cancelled)) goto finish;
    if (!initialized) { handshake_failure(s, failure, sizeof failure); goto finish; }
    client->width = client->si.framebufferWidth;
    client->height = client->si.framebufferHeight;
    if (!client->MallocFrameBuffer(client)) { snprintf(failure, sizeof failure, "The VNC desktop size exceeds supported limits."); goto finish; }
    client->updateRect.x = 0; client->updateRect.y = 0; client->updateRect.w = client->width; client->updateRect.h = client->height;
    client->isUpdateRectManagedByLib = TRUE;
    if (!SetFormatAndEncodings(client) || !SendFramebufferUpdateRequest(client, 0, 0, client->width, client->height, FALSE)) {
        if (!atomic_load(&s->cancelled)) snprintf(failure, sizeof failure, "The VNC server closed the connection during setup.");
        goto finish;
    }
    set_deadline(s, 0);
    char security[64];
    security_name(client, security, sizeof security);
    int encrypted = client->tlsSession != NULL;
    report(s, CMR_CONNECTED, "VNC connected");
    if (!encrypted && s->exposed[0] && s->sink.notice) {
        char warning[640];
        snprintf(warning, sizeof warning,
                 "VNC to %s (%s) uses %s, which crosses the internet unencrypted: the screen, keystrokes and password can be read in transit. "
                 "Use a VeNCrypt TLS type, a VPN or an SSH tunnel outside your local network.", s->host, s->exposed, security);
        s->sink.notice(s->sink.user, warning);
    }

    long long resize_sent = 0;
    command batch[COMMAND_CAPACITY];
    while (!atomic_load(&s->cancelled)) {
        pthread_mutex_lock(&s->lock);
        int n = s->count;
        for (int i = 0; i < n; i++) batch[i] = s->commands[(s->head + i) % COMMAND_CAPACITY];
        s->head = (s->head + n) % COMMAND_CAPACITY; s->count = 0;
        pthread_mutex_unlock(&s->lock);
        unsigned geometry = atomic_load(&s->geometry);
        rfbBool sent = TRUE;
        for (int i = 0; i < n; i++) {
            command* c = &batch[i];
            if (sent) switch (c->kind) {
            case COMMAND_KEY: sent = SendKeyEvent(client, (uint32_t)c->b, c->a ? TRUE : FALSE); break;
            case COMMAND_POINTER: {
                /* A server-driven shrink can race GUI pointer mapping; clamp, never fail. */
                int max_x = (int)(geometry >> 16) - 1, max_y = (int)(geometry & 0xffff) - 1;
                sent = SendPointerEvent(client, c->a < max_x ? c->a : max_x, c->b < max_y ? c->b : max_y, c->c);
                break;
            }
            case COMMAND_CLIPBOARD: sent = SendClientCutText(client, c->text, c->length); break;
            case COMMAND_RESIZE:
                if (client->screen.width) { sent = SendExtDesktopSize(client, (uint16_t)c->a, (uint16_t)c->b); resize_sent = now_ms(); }
                break;
            }
            free(c->text);
        }
        if (!sent) {
            if (!atomic_load(&s->cancelled)) snprintf(failure, sizeof failure, "The VNC connection was lost while sending input.");
            break;
        }
        /* Bytes already buffered by LibVNCClient or OpenSSL never wake poll(). */
        int buffered = client->buffered > 0 || (client->tlsSession && SSL_pending((SSL*)client->tlsSession) > 0);
        if (!buffered) {
            struct pollfd fds[2] = {{client->sock, POLLIN, 0}, {s->wake[0], POLLIN, 0}};
            int result = poll(fds, 2, 1000);
            if (result < 0 && errno == EINTR) continue;
            if (result < 0) { snprintf(failure, sizeof failure, "The VNC connection failed."); break; }
            if (fds[1].revents) { drain(s); continue; }
            if (result == 0) {
                /* A server that ignores SetDesktopSize must not freeze updates forever. */
                if (client->requestedResize && resize_sent && now_ms() - resize_sent > 3000) {
                    client->requestedResize = FALSE; resize_sent = 0;
                    if (!SendIncrementalFramebufferUpdateRequest(client)) { snprintf(failure, sizeof failure, "The VNC connection was lost."); break; }
                }
                continue;
            }
        }
        if (!HandleRFBServerMessage(client)) {
            const char* last = last_log_line();
            if (s->graphics_failed) snprintf(failure, sizeof failure, "VNC graphics exceed supported bounds.");
            else if (!atomic_load(&s->cancelled) && !logged_line("VNC server closed connection")) {
                if (last) snprintf(failure, sizeof failure, "The VNC connection failed: %s", last);
                else snprintf(failure, sizeof failure, "The VNC server sent invalid or unsupported data.");
            }
            break;
        }
        if (s->graphics_failed) { snprintf(failure, sizeof failure, "VNC graphics exceed supported bounds."); break; }
        if (!client->requestedResize) resize_sent = 0;
        if (client->screen.width && !atomic_load(&s->resizable)) {
            atomic_store(&s->resizable, 1);
            if (s->sink.resizable) s->sink.resizable(s->sink.user, 1);
        }
    }

finish:
    pthread_mutex_lock(&s->lock);
    int open_socket = s->socket;
    s->socket = -1; /* never shut down a closed (possibly reused) descriptor from the UI thread */
    pthread_mutex_unlock(&s->lock);
    if (client) {
        uint8_t* framebuffer = client->frameBuffer;
        client->frameBuffer = NULL;
        rfbClientCleanup(client); /* closes the socket; the framebuffer is ours */
        free(framebuffer);
    } else if (open_socket >= 0) {
        close(open_socket);
    }
    pthread_mutex_lock(&s->lock);
    s->finished = 1;
    char* reason = s->abort_reason; s->abort_reason = NULL;
    pthread_cond_broadcast(&s->changed);
    pthread_mutex_unlock(&s->lock);
    if (s->watchdog_started) pthread_join(s->watchdog, NULL);
    if (atomic_load(&s->resizable) && s->sink.resizable) s->sink.resizable(s->sink.user, 0);
    if (reason) { report(s, CMR_FAILED, reason); free(reason); }
    else if (atomic_load(&s->cancelled)) report(s, CMR_DISCONNECTED, "VNC — disconnected; use Reconnect or close this tab");
    else if (failure[0]) report(s, CMR_FAILED, failure);
    else report(s, CMR_DISCONNECTED, "VNC — disconnected; use Reconnect or close this tab");
    return failure[0] == 0;
}

void cmr_vnc_stop(cmr_vnc* s) {
    pthread_mutex_lock(&s->lock);
    atomic_store(&s->cancelled, 1);
    if (s->socket >= 0) shutdown(s->socket, SHUT_RDWR);
    pthread_cond_broadcast(&s->changed);
    pthread_mutex_unlock(&s->lock);
    wake(s);
}

static int push(struct cmr_vnc* s, command c) {
    pthread_mutex_lock(&s->lock);
    int ok = s->count < COMMAND_CAPACITY;
    if (ok) { s->commands[(s->head + s->count) % COMMAND_CAPACITY] = c; s->count++; }
    pthread_mutex_unlock(&s->lock);
    if (ok) wake(s);
    else free(c.text);
    return ok;
}

int cmr_vnc_pointer(cmr_vnc* s, int x, int y, int buttons) { return push(s, (command){COMMAND_POINTER, x, y, buttons, NULL, 0}); }

int cmr_vnc_key(cmr_vnc* s, int down, uint32_t keysym) { return push(s, (command){COMMAND_KEY, down, (int)keysym, 0, NULL, 0}); }

int cmr_vnc_clipboard(cmr_vnc* s, const char* latin1, int length) {
    if (length < 0) return 0;
    char* copy = malloc((size_t)length + 1);
    if (!copy) return 0;
    memcpy(copy, latin1, (size_t)length);
    copy[length] = 0;
    return push(s, (command){COMMAND_CLIPBOARD, 0, 0, 0, copy, length});
}

int cmr_vnc_resize(cmr_vnc* s, int width, int height) {
    if (width <= 0 || height <= 0 || width > MAX_SIDE || height > MAX_SIDE) return 0;
    return push(s, (command){COMMAND_RESIZE, width, height, 0, NULL, 0});
}

int cmr_vnc_credentials(cmr_vnc* s, const char* username, const char* password) {
    if (password) {
        size_t n = strlen(password);
        if (n == 0 || n > MAX_PASSWORD) return CMR_CREDENTIALS_INVALID_PASSWORD;
    }
    pthread_mutex_lock(&s->lock);
    int result = 0;
    if (!s->waiting || s->answered) result = 0;
    else if (!password && !(s->password && *s->password)) result = CMR_CREDENTIALS_PASSWORD_NEEDED;
    else if (s->prompt == CMR_CREDENTIALS_REQUIRED && (!username || !*username)) result = CMR_CREDENTIALS_USERNAME_NEEDED;
    else {
        if (s->prompt == CMR_CREDENTIALS_REQUIRED) { wipe(s->username); s->username = strdup(username); }
        wipe(s->answer);
        s->answer = password ? strdup(password) : NULL;
        s->answered = 1;
        result = 1;
        pthread_cond_broadcast(&s->changed);
    }
    pthread_mutex_unlock(&s->lock);
    return result;
}

int cmr_vnc_cancel_credentials(cmr_vnc* s) {
    pthread_mutex_lock(&s->lock);
    int waiting = s->waiting;
    if (waiting) { s->prompt_cancelled = 1; pthread_cond_broadcast(&s->changed); }
    pthread_mutex_unlock(&s->lock);
    return waiting;
}

int cmr_vnc_prompt(cmr_vnc* s, char* username, int size, int* saved_password) {
    pthread_mutex_lock(&s->lock);
    int prompt = s->waiting ? s->prompt : 0;
    if (username && size > 0) snprintf(username, (size_t)size, "%s", s->username ? s->username : "");
    if (saved_password) *saved_password = s->password && *s->password;
    pthread_mutex_unlock(&s->lock);
    return prompt;
}

int cmr_vnc_resizable(cmr_vnc* s) { return atomic_load(&s->resizable); }

void cmr_vnc_free(cmr_vnc* s) {
    if (!s) return;
    for (int i = 0; i < s->authority_count; i++) free((void*)s->authorities[i].bytes);
    free(s->authorities);
    free(s->pinned);
    free(s->review_leaf);
    for (int i = 0; i < s->count; i++) free(s->commands[(s->head + i) % COMMAND_CAPACITY].text);
    wipe(s->password);
    wipe(s->answer);
    wipe(s->username);
    free(s->abort_reason);
    free(s->host);
    if (s->wake[0] >= 0) close(s->wake[0]);
    if (s->wake[1] >= 0) close(s->wake[1]);
    pthread_mutex_destroy(&s->lock);
    pthread_cond_destroy(&s->changed);
    free(s);
}
