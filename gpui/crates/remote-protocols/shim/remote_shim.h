/* C ABI over FreeRDP 3 and LibVNCClient for the GPUI port.
 *
 * Phase 3 prototype boundary (docs/gpui-migration/03-architecture.md). The
 * protocol libraries are used unchanged. Each session runs on the thread that
 * calls *_run(); every other function is thread-safe. Input is queued and sent
 * from the session thread, as app/RdpWorker.cpp does.
 */
#ifndef CMR_REMOTE_SHIM_H
#define CMR_REMOTE_SHIM_H
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum { CMR_CONNECTING = 0, CMR_CONNECTED = 1, CMR_DISCONNECTED = 2, CMR_FAILED = 3,
       /* VNC: the server asked for a password and none was given; the session thread waits
        * for cmr_vnc_credentials() or cmr_vnc_cancel_credentials() (VncWorker::PasswordRequired). */
       CMR_PASSWORD_REQUIRED = 4,
       /* VNC VeNCrypt Plain types: username and password (VncWorker::Prompt::UsernamePassword). */
       CMR_CREDENTIALS_REQUIRED = 5,
       /* VNC: the server certificate could not be verified; cmr_vnc_review describes it
        * and cmr_vnc_trust_certificate answers (VncWorker::Phase::CertificateReview). */
       CMR_CERTIFICATE_REVIEW = 6,
       /* RDP: FreeRDP asks for a missing username or password (RdpWorker::credentialsRequired,
        * not a state change). The message is "gateway\x1fendpoint\x1fusername\x1fdomain"
        * ("1" or "0" for gateway); answer with cmr_rdp_credentials. */
       CMR_RDP_CREDENTIALS = 7 };
/* cmr_vnc_credentials results besides 1 (delivered) and 0 (not waiting). */
enum { CMR_CREDENTIALS_INVALID_PASSWORD = -1, CMR_CREDENTIALS_PASSWORD_NEEDED = -2, CMR_CREDENTIALS_USERNAME_NEEDED = -3 };

/* ClipboardStamp: the permission, route and host revision a clipboard transfer was
 * made under (SessionClipboard rejects stale ones). */
typedef struct cmr_clipboard_stamp { uint64_t permission, route, host; } cmr_clipboard_stamp;

typedef struct cmr_sink {
    void* user;
    /* Called on the session thread after each paint batch. `data` is the whole
     * BGRA framebuffer (`stride` bytes per row), valid only during the call;
     * (x, y, w, h) is the damaged rectangle. */
    void (*frame)(void* user, const uint8_t* data, int width, int height, int stride, int x, int y, int w, int h);
    void (*state)(void* user, int state, const char* message);
    /* Optional. Remote clipboard text (VNC: ISO 8859-1, `length` bytes). */
    void (*clipboard)(void* user, const char* text, int length);
    /* Optional. A notice for the user (VNC: unencrypted traffic leaving the local network). */
    void (*notice)(void* user, const char* message);
    /* Optional. The server supports desktop resizing (1) or no longer does (0). */
    void (*resizable)(void* user, int resizable);
    /* Optional. The server cursor (BGRA, w*h*4 bytes, straight alpha); w = 0 hides it,
     * w = -1 restores the default (local) cursor. */
    void (*cursor)(void* user, int hot_x, int hot_y, int w, int h, const uint8_t* bgra);
    /* Optional. RDP: the server's CF_UNICODETEXT data (UTF-16LE, `length` bytes,
     * undecoded) for a request made under `stamp`. */
    void (*rdp_clipboard)(void* user, const uint8_t* utf16, int length, cmr_clipboard_stamp stamp);
    /* Optional. RDP: whether the server takes relative mouse input (HasRelativeMouseEvent),
     * reported once connected. */
    void (*relative_pointer)(void* user, int available);
    /* Optional. RDP: the server moved the pointer (Pointer SetPosition), desktop pixels. */
    void (*pointer_position)(void* user, int x, int y);
} cmr_sink;

typedef struct cmr_rdp cmr_rdp;
/* RdpWorker's configuration: the profile's RdpOptions (Rust model names) and the
 * initial desktop size (RdpOptions::initialSize). Strings are copied. */
typedef struct cmr_rdp_config {
    const char* host; int port;
    const char* username; const char* domain; const char* password;
    int width, height;
    /* FreeRDP's own state (certificate store); like Qt, <app data>/freerdp. Required,
     * so FreeRDP never falls back to the user's ~/.config/freerdp. */
    const char* config_dir;
    int color_depth;
    int console_session, cache_bitmaps, wallpaper, themes, font_smoothing;
    /* RdpOptions::dynamicResize(): DISP resizing to the panel. */
    int dynamic_resize;
    const char* security_protocol; /* auto | nla | ext | tls | rdp */
    const char* server_auth;       /* warn | always | required */
    int use_credssp;
    int idle_minutes;
    const char* load_balance_info;
    const char* gateway_usage;     /* never | always | detect */
    const char* gateway_host; int gateway_port;
    const char* gateway_username; const char* gateway_domain;
    const char* gateway_credentials; /* same | separate */
    const char* sound;             /* local | remote | none */
    const char* shared_folder;
    /* RdpGraphicsPolicy::Gfx (H.264 when the OpenH264 decoder loads). */
    int gfx;
} cmr_rdp_config;
cmr_rdp* cmr_rdp_new(const cmr_rdp_config* config, cmr_sink sink);
int cmr_rdp_run(cmr_rdp* session);
void cmr_rdp_stop(cmr_rdp* session);
/* RdpWorker::provideCredentials: the answer to CMR_RDP_CREDENTIALS, used for this session
 * only. A NULL password cancels (the connection then fails as FreeRDP reports it). Returns 0
 * when nothing is waiting. */
int cmr_rdp_credentials(cmr_rdp* session, const char* username, const char* domain, const char* password);
/* FreeRDP PTR_FLAGS_* and desktop coordinates. 0 if the queue is full. */
int cmr_rdp_mouse(cmr_rdp* session, uint16_t flags, uint16_t x, uint16_t y);
/* Relative motion (PTR_FLAGS_MOVE) or a button (PTR_FLAGS_BUTTON*), sent only when the
 * server takes relative mouse input (RdpWorker::relativePointer). 0 if the queue is full. */
int cmr_rdp_rel_mouse(cmr_rdp* session, uint16_t flags, int16_t dx, int16_t dy);
/* Scancode with KBDEXT (0x100) for extended keys. */
int cmr_rdp_key(cmr_rdp* session, int down, uint16_t scancode, int repeat);
/* One UTF-16 code unit as a Unicode keyboard event (press and release). */
int cmr_rdp_unicode(cmr_rdp* session, uint16_t code_unit);
/* DISP monitor layout for the panel size (dynamic resize sessions). */
int cmr_rdp_resize(cmr_rdp* session, int width, int height);
/* ClipboardControl for the clipboard channel (RdpWorker::configureClipboard). */
int cmr_rdp_clipboard_control(cmr_rdp* session, int enabled, int focused, cmr_clipboard_stamp stamp);
/* The host clipboard's text as CF_UNICODETEXT (encodeClipboardText), or NULL with
 * length -1 when it cannot be carried (RdpWorker::clipboardText). */
int cmr_rdp_clipboard_text(cmr_rdp* session, const uint8_t* utf16, int length, cmr_clipboard_stamp stamp);
void cmr_rdp_free(cmr_rdp* session);

/* vnc_certificates.c (app/VncCertificates.cpp). */
typedef struct cmr_der { const uint8_t* bytes; int length; } cmr_der;
typedef struct cmr_certificate {
    char* subject;            /* RFC 2253 */
    char* issuer;
    long long not_before;     /* Unix seconds, -1 unknown */
    long long not_after;
    uint8_t sha256[32];
    int authority;            /* basicConstraints CA:TRUE */
} cmr_certificate;
/* 1 and `out` filled (free with cmr_certificate_free), or 0 for anything but one DER certificate. */
int cmr_x509_describe(const uint8_t* der, int length, cmr_certificate* out);
void cmr_certificate_free(cmr_certificate* certificate);
typedef void (*cmr_der_visitor)(void* user, const uint8_t* der, int length);
/* Every certificate in PEM text, or one DER certificate; returns how many were visited. */
int cmr_x509_read(const uint8_t* bytes, int length, cmr_der_visitor visit, void* user);
/* verifyVncCertificate: 1 trusted; else 0 and `reason`. Blocking. */
int cmr_x509_verify(const char* host, const cmr_der* leaf, const cmr_der* chain, int chain_count,
                    const cmr_der* authorities, int authority_count, char* reason, int size);

typedef struct cmr_vnc cmr_vnc;
/* vnc_shim.c, a port of app/VncWorker.cpp. `password` may be empty: the server's challenge
 * then reports CMR_PASSWORD_REQUIRED (or CMR_CREDENTIALS_REQUIRED) and waits. */
cmr_vnc* cmr_vnc_new(const char* host, int port, const char* username, const char* password, cmr_sink sink);
int cmr_vnc_run(cmr_vnc* session);
void cmr_vnc_stop(cmr_vnc* session);
/* RFB button mask (bit 0 left, 1 middle, 2 right, 3/4 wheel). 0 if the queue is full. */
int cmr_vnc_pointer(cmr_vnc* session, int x, int y, int buttons);
int cmr_vnc_key(cmr_vnc* session, int down, uint32_t keysym);
/* ISO 8859-1 text for the server's clipboard. */
int cmr_vnc_clipboard(cmr_vnc* session, const char* latin1, int length);
/* SetDesktopSize (ExtendedDesktopSize servers only). */
int cmr_vnc_resize(cmr_vnc* session, int width, int height);
/* Answers a prompt. `password` NULL uses the saved one; `username` is used for
 * CMR_CREDENTIALS_REQUIRED. Returns 1, 0 or a CMR_CREDENTIALS_* error. */
int cmr_vnc_credentials(cmr_vnc* session, const char* username, const char* password);
/* The prompt was cancelled: the attempt ends as disconnected. */
int cmr_vnc_cancel_credentials(cmr_vnc* session);
/* The open prompt (CMR_PASSWORD_REQUIRED, CMR_CREDENTIALS_REQUIRED or 0), its initial
 * username and whether a saved password exists. */
int cmr_vnc_prompt(cmr_vnc* session, char* username, int size, int* saved_password);
int cmr_vnc_resizable(cmr_vnc* session);
/* VncWorker::Options before cmr_vnc_run: imported authorities and the certificate the user
 * chose to always trust for this host and port (NULL for none); copied. */
int cmr_vnc_set_trust(cmr_vnc* session, const cmr_der* authorities, int count, const cmr_der* pinned);
/* The certificate under review (CMR_CERTIFICATE_REVIEW): copies of its DER, the pinned one it
 * replaces (if any) and why it could not be verified. 0 when no review is open. */
typedef struct cmr_vnc_review_info { uint8_t* leaf; int leaf_length; uint8_t* previous; int previous_length; char* reason; } cmr_vnc_review_info;
int cmr_vnc_review(cmr_vnc* session, cmr_vnc_review_info* out);
void cmr_vnc_review_free(cmr_vnc_review_info* review);
enum { CMR_TRUST_REJECT = 0, CMR_TRUST_ONCE = 1, CMR_TRUST_ALWAYS = 2 };
int cmr_vnc_trust_certificate(cmr_vnc* session, int trust);
/* How the server was verified once connected ("certificate verified", "trusted certificate",
 * "certificate trusted now", "certificate accepted for this session" or empty). */
int cmr_vnc_identity(cmr_vnc* session, char* out, int size);
void cmr_vnc_free(cmr_vnc* session);

#ifdef __cplusplus
}
#endif
#endif
