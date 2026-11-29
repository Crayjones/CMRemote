/* See remote_shim.h. A port of app/RdpWorker.cpp without Qt, with the helpers it
 * uses: RdpSecurity.cpp (security/gateway/audio/shared folder settings, certificate
 * policy, failure texts), RdpGraphics.cpp (graphics policy, the GFX pipeline that
 * publishes once per frame, desktop resize), RdpCursor.cpp (server cursors) and the
 * DISP channel for dynamic resize, and the clipboard channel's text transfer
 * (ClipboardTransfer.cpp's ClipboardProtocol). Damage is delivered as one bounding
 * rectangle per publish. Not ported yet: clipboard file transfer (ClipboardFiles.cpp). */
#include "remote_shim.h"

#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include <freerdp/addin.h>
#include <freerdp/channels/channels.h>
#include <freerdp/channels/cliprdr.h>
#include <freerdp/channels/disp.h>
#include <freerdp/client.h>
#include <freerdp/client/channels.h>
#include <freerdp/client/cliprdr.h>
#include <freerdp/client/disp.h>
#include <freerdp/client/rdpgfx.h>
#include <freerdp/codec/color.h>
#include <freerdp/codec/h264.h>
#include <freerdp/codecs.h>
#include <freerdp/config.h>
#include <freerdp/error.h>
#include <freerdp/freerdp.h>
#include <freerdp/gdi/gdi.h>
#include <freerdp/gdi/gfx.h>
#include <freerdp/graphics.h>
#include <freerdp/input.h>
#include <freerdp/settings.h>
#include <winpr/synch.h>
#include <winpr/sysinfo.h>
#include <winpr/user.h>
#include <winpr/wlog.h>

/* ---- settings (RdpSecurity.cpp, RdpGraphics.cpp) --------------------------------- */

static int eq(const char* a, const char* b) { return a && b && strcmp(a, b) == 0; }
static const char* or_empty(const char* s) { return s ? s : ""; }
static int gateway_enabled(const cmr_rdp_config* o) { return !eq(o->gateway_usage, "never"); }
static int blank(const char* s) {
    for (; s && *s; ++s) if (*s != ' ' && *s != '\t' && *s != '\r' && *s != '\n') return 0;
    return 1;
}

/* rdpSecurityConflict: empty (NULL) when usable, otherwise the message (V101). */
static const char* security_conflict(const cmr_rdp_config* o, char* buffer, size_t size) {
    const char* mode = or_empty(o->security_protocol);
    if (!eq(mode, "auto") && !eq(mode, "nla") && !eq(mode, "ext") && !eq(mode, "tls") && !eq(mode, "rdp"))
        return "Security Protocol has an unsupported value.";
    if (!eq(o->server_auth, "always") && !eq(o->server_auth, "required") && !eq(o->server_auth, "warn"))
        return "Server Authentication has an unsupported value.";
    if ((eq(mode, "nla") || eq(mode, "ext")) && !o->use_credssp) {
        snprintf(buffer, size, "Security Protocol %s requires Use CredSSP = Yes. Set Use CredSSP to Yes or choose TLS.",
                 eq(mode, "nla") ? "NLA / CredSSP" : "Extended NLA");
        return buffer;
    }
    if (eq(mode, "rdp") && eq(o->server_auth, "required"))
        return "Legacy RDP Security cannot verify the server's identity, so it cannot be combined with Server Authentication "
               "\"Don't connect if authentication fails\". Choose TLS or NLA, or a different Server Authentication.";
    if (gateway_enabled(o) && blank(o->gateway_host)) return "Use RDP Gateway is enabled but Gateway Hostname is empty.";
    if (o->idle_minutes > 240) return "Minutes to Idle must be 0–240.";
    return NULL;
}

static char* trimmed(const char* s) {
    s = or_empty(s);
    while (*s == ' ' || *s == '\t' || *s == '\r' || *s == '\n') ++s;
    size_t n = strlen(s);
    while (n && (s[n - 1] == ' ' || s[n - 1] == '\t' || s[n - 1] == '\r' || s[n - 1] == '\n')) --n;
    char* out = malloc(n + 1);
    if (out) { memcpy(out, s, n); out[n] = 0; }
    return out;
}

static BOOL security_flags(rdpSettings* s, BOOL rdp, BOOL tls, BOOL nla, BOOL ext) {
    return freerdp_settings_set_bool(s, FreeRDP_RdpSecurity, rdp) && freerdp_settings_set_bool(s, FreeRDP_TlsSecurity, tls) &&
           freerdp_settings_set_bool(s, FreeRDP_NlaSecurity, nla) && freerdp_settings_set_bool(s, FreeRDP_ExtSecurity, ext);
}

/* applyRdpSecurity */
static BOOL apply_security(rdpSettings* s, const cmr_rdp_config* o) {
    char buffer[256];
    if (!s || security_conflict(o, buffer, sizeof buffer)) return FALSE;
    const char* mode = o->security_protocol;
    BOOL ok = freerdp_settings_set_bool(s, FreeRDP_NegotiateSecurityLayer, TRUE);
    /* Explicit modes offer exactly one protocol; Automatic keeps FreeRDP's own
     * negotiation and only drops NLA when CredSSP is disabled (V101). */
    if (eq(mode, "nla")) ok = ok && security_flags(s, FALSE, FALSE, TRUE, FALSE);
    else if (eq(mode, "ext")) ok = ok && security_flags(s, FALSE, FALSE, FALSE, TRUE);
    else if (eq(mode, "tls")) ok = ok && security_flags(s, FALSE, TRUE, FALSE, FALSE);
    else if (eq(mode, "rdp")) ok = ok && security_flags(s, TRUE, FALSE, FALSE, FALSE);
    else if (!o->use_credssp)
        ok = ok && freerdp_settings_set_bool(s, FreeRDP_NlaSecurity, FALSE) && freerdp_settings_set_bool(s, FreeRDP_ExtSecurity, FALSE);
    /* Certificates: only "always" bypasses verification. Otherwise FreeRDP checks the
     * CA chain and its known_hosts store before asking the callbacks (V100). */
    ok = ok && freerdp_settings_set_bool(s, FreeRDP_IgnoreCertificate, eq(o->server_auth, "always")) &&
         freerdp_settings_set_bool(s, FreeRDP_AutoAcceptCertificate, FALSE) &&
         freerdp_settings_set_bool(s, FreeRDP_AutoDenyCertificate, FALSE);
    if (o->load_balance_info && *o->load_balance_info)
        /* Routing token bytes are passed verbatim; FreeRDP adds CRLF if absent. */
        ok = ok && freerdp_settings_set_pointer_len(s, FreeRDP_LoadBalanceInfo, o->load_balance_info, strlen(o->load_balance_info));
    if (!gateway_enabled(o)) return ok;
    char* host = trimmed(o->gateway_host);
    ok = ok && host &&
         freerdp_set_gateway_usage_method(s, eq(o->gateway_usage, "detect") ? TSC_PROXY_MODE_DETECT : TSC_PROXY_MODE_DIRECT) &&
         freerdp_settings_set_string(s, FreeRDP_GatewayHostname, host) &&
         freerdp_settings_set_uint32(s, FreeRDP_GatewayPort, (UINT32)o->gateway_port) &&
         freerdp_settings_set_bool(s, FreeRDP_GatewayUseSameCredentials, eq(o->gateway_credentials, "same"));
    free(host);
    if (eq(o->gateway_credentials, "separate"))
        ok = ok && freerdp_settings_set_string(s, FreeRDP_GatewayUsername, or_empty(o->gateway_username)) &&
             freerdp_settings_set_string(s, FreeRDP_GatewayDomain, or_empty(o->gateway_domain));
    return ok;
}

/* Join the MCS message channel and answer auto-detect/heartbeat PDUs; set after the
 * client loader ran so it doesn't register rdpdr for every session (V102, B38). */
static BOOL request_message_channel(rdpSettings* s) {
    return s && freerdp_settings_set_bool(s, FreeRDP_SupportHeartbeatPdu, TRUE) && freerdp_settings_set_bool(s, FreeRDP_NetworkAutoDetect, TRUE);
}

static int audio_playback_available(void) {
#if defined(CHANNEL_RDPSND_CLIENT) && defined(CHANNEL_RDPDR_CLIENT) && defined(WITH_MACAUDIO)
    return 1;
#else
    return 0;
#endif
}

/* applyRdpAudio: local → rdpsnd here, remote → the server's own device, none → silence. */
static BOOL apply_audio(rdpSettings* s, const char* sound) {
    if (!s || (!eq(sound, "local") && !eq(sound, "remote") && !eq(sound, "none"))) return FALSE;
    return freerdp_settings_set_bool(s, FreeRDP_AudioPlayback, eq(sound, "local") && audio_playback_available()) &&
           freerdp_settings_set_bool(s, FreeRDP_RemoteConsoleAudio, eq(sound, "remote"));
}

/* rdpSharedFolderProblem; NULL when the folder can be shared. */
static const char* shared_folder_problem(const char* folder, char* buffer, size_t size) {
    if (!folder || !*folder) return NULL;
#if defined(CHANNEL_DRIVE_CLIENT) && defined(CHANNEL_RDPDR_CLIENT)
    struct stat info;
    if (folder[0] != '/') { snprintf(buffer, size, "Shared folder must be a full path: %s", folder); return buffer; }
    if (stat(folder, &info) != 0 || !S_ISDIR(info.st_mode)) {
        snprintf(buffer, size, "Shared folder does not exist or is not a folder: %s", folder); return buffer;
    }
    if (access(folder, R_OK) != 0) { snprintf(buffer, size, "Shared folder cannot be read: %s", folder); return buffer; }
    return NULL;
#else
    (void)buffer; (void)size;
    return "This build of CMRemote cannot share folders.";
#endif
}

/* rdpSharedFolderName: the folder's own name, at most 64 characters, path characters replaced. */
static void shared_folder_name(const char* folder, char* out, size_t size) {
    char clean[4096];
    snprintf(clean, sizeof clean, "%s", folder);
    size_t n = strlen(clean);
    while (n > 1 && clean[n - 1] == '/') clean[--n] = 0;
    const char* name = strrchr(clean, '/');
    name = name ? name + 1 : clean;
    if (!*name) { snprintf(out, size, "CMRemote"); return; }
    size_t i = 0;
    /* QString::left(64) counts UTF-16 units; folder names here are short. */
    for (int count = 0; name[i] && i + 1 < size && count < 64; ++i) {
        unsigned char c = (unsigned char)name[i];
        out[i] = (c == '/' || c == '\\' || c == ':' || c < 0x20) ? '_' : (char)c;
        if ((c & 0xc0) != 0x80) ++count;
    }
    out[i] = 0;
}

/* applyRdpSharedFolder: one host folder as a drive; never every mounted volume. */
static BOOL apply_shared_folder(rdpSettings* s, const char* folder) {
    char buffer[4200];
    if (!s) return FALSE;
    if (!folder || !*folder) return freerdp_settings_set_bool(s, FreeRDP_DeviceRedirection, FALSE);
    if (shared_folder_problem(folder, buffer, sizeof buffer)) return FALSE;
    char name[256];
    shared_folder_name(folder, name, sizeof name);
    const char* args[] = {name, folder};
    RDPDR_DEVICE* device = freerdp_device_new(RDPDR_DTYP_FILESYSTEM, 2, args);
    if (!device) return FALSE;
    if (!freerdp_device_collection_add(s, device)) { freerdp_device_free(device); return FALSE; }
    return freerdp_settings_set_bool(s, FreeRDP_DeviceRedirection, TRUE);
}

static int desktop_size_valid(UINT32 width, UINT32 height) {
    return width > 0 && height > 0 && width <= 8192 && height <= 8192 && (UINT64)width * height <= 16 * 1024 * 1024;
}

/* rdpSoftwareAvcAvailable: with runtime loading, only once the verified Cisco binary is present. */
static int software_avc_available(void) {
#if defined(WITH_OPENH264) && defined(WITH_GFX_H264)
    H264_CONTEXT* decoder = h264_context_new(FALSE);
    if (!decoder) return 0;
    h264_context_free(decoder);
    return 1;
#else
    return 0;
#endif
}

/* applyRdpGraphicsPolicy */
static BOOL apply_graphics(rdpSettings* s, int gfx_policy, int avc_available) {
    const BOOL gfx = gfx_policy && freerdp_settings_get_uint32(s, FreeRDP_ColorDepth) == 32;
    const BOOL avc = gfx && avc_available;
    return freerdp_settings_set_bool(s, FreeRDP_SupportGraphicsPipeline, gfx) && freerdp_settings_set_bool(s, FreeRDP_RemoteFxCodec, gfx) &&
           freerdp_settings_set_bool(s, FreeRDP_GfxH264, avc) && freerdp_settings_set_bool(s, FreeRDP_GfxAVC444, avc) &&
           freerdp_settings_set_bool(s, FreeRDP_GfxAVC444v2, avc) && freerdp_settings_set_bool(s, FreeRDP_GfxProgressive, FALSE) &&
           freerdp_settings_set_bool(s, FreeRDP_GfxProgressiveV2, FALSE) && freerdp_settings_set_bool(s, FreeRDP_GfxCodecAV1, FALSE) &&
           freerdp_settings_set_bool(s, FreeRDP_GfxThinClient, FALSE) && freerdp_settings_set_bool(s, FreeRDP_GfxSmallCache, FALSE) &&
           freerdp_settings_set_bool(s, FreeRDP_DeactivateClientDecoding, FALSE) && freerdp_settings_set_bool(s, FreeRDP_AsyncChannels, FALSE) &&
           freerdp_settings_set_bool(s, FreeRDP_SynchronousDynamicChannels, TRUE);
}

/* rdpFailureText (V103). */
static void failure_text(UINT32 error, const cmr_rdp_config* o, int certificate_rejected, char* out, size_t size) {
    if (certificate_rejected) {
        snprintf(out, size, "%s", eq(o->server_auth, "required")
            ? "RDP server certificate is not CA-valid or previously trusted, and Server Authentication is \"Don't connect if authentication fails\"."
            : "RDP connection canceled: the server certificate was not trusted.");
        return;
    }
    const char* name = freerdp_get_last_error_name(error);
    char mode[16];
    if (eq(o->security_protocol, "auto")) snprintf(mode, sizeof mode, "Automatic");
    else { snprintf(mode, sizeof mode, "%s", or_empty(o->security_protocol)); for (char* c = mode; *c; ++c) if (*c >= 'a' && *c <= 'z') *c -= 32; }
    const char* where = gateway_enabled(o) ? "server or RDP gateway" : "server";
    char hint[512];
    switch (error) {
    case FREERDP_ERROR_CONNECT_HYBRID_REQUIRED_BY_SERVER:
        snprintf(hint, sizeof hint, "The server requires NLA. Set Security Protocol to NLA / CredSSP (or Automatic) with Use CredSSP = Yes."); break;
    case FREERDP_ERROR_SECURITY_NEGO_CONNECT_FAILED:
        if (eq(o->security_protocol, "auto"))
            snprintf(hint, sizeof hint, "The server accepted none of the offered security protocols. Choose TLS or NLA explicitly in Security Protocol.");
        else snprintf(hint, sizeof hint, "The server does not accept Security Protocol %s. Choose a different Security Protocol.", mode);
        break;
    case FREERDP_ERROR_TLS_CONNECT_FAILED:
        snprintf(hint, sizeof hint, "The TLS handshake failed. Check the %s's TLS configuration or choose a different Security Protocol.", where); break;
    case FREERDP_ERROR_AUTHENTICATION_FAILED: case FREERDP_ERROR_CONNECT_LOGON_FAILURE: case FREERDP_ERROR_CONNECT_WRONG_PASSWORD:
        snprintf(hint, sizeof hint, "Sign-in was rejected. Check the username, domain and password."); break;
    case FREERDP_ERROR_CONNECT_NO_OR_MISSING_CREDENTIALS:
        snprintf(hint, sizeof hint, "The %s asked for credentials that were not supplied.", where); break;
    case FREERDP_ERROR_CONNECT_PASSWORD_EXPIRED: case FREERDP_ERROR_CONNECT_PASSWORD_MUST_CHANGE: case FREERDP_ERROR_CONNECT_PASSWORD_CERTAINLY_EXPIRED:
        snprintf(hint, sizeof hint, "The account password must be changed on the server."); break;
    case FREERDP_ERROR_CONNECT_ACCOUNT_DISABLED: case FREERDP_ERROR_CONNECT_ACCOUNT_LOCKED_OUT: case FREERDP_ERROR_CONNECT_ACCOUNT_EXPIRED:
    case FREERDP_ERROR_CONNECT_ACCOUNT_RESTRICTION: case FREERDP_ERROR_CONNECT_CLIENT_REVOKED:
        snprintf(hint, sizeof hint, "The server rejected this account."); break;
    case FREERDP_ERROR_SERVER_DENIED_CONNECTION: case FREERDP_ERROR_CONNECT_ACCESS_DENIED: case FREERDP_ERROR_INSUFFICIENT_PRIVILEGES:
        snprintf(hint, sizeof hint, "The server denied remote access for this account."); break;
    case FREERDP_ERROR_DNS_NAME_NOT_FOUND: snprintf(hint, sizeof hint, "The %s host name was not found.", where); break;
    case FREERDP_ERROR_CONNECT_FAILED: snprintf(hint, sizeof hint, "Could not reach the %s. Check the host name, port and network.", where); break;
    case FREERDP_ERROR_CONNECT_TRANSPORT_FAILED:
        snprintf(hint, sizeof hint, "The connection closed during setup. The server may have rejected the credentials, the security settings or the session."); break;
    case FREERDP_ERROR_CONNECT_KDC_UNREACHABLE: snprintf(hint, sizeof hint, "The Kerberos KDC is unreachable."); break;
    case FREERDP_ERROR_CONNECT_TARGET_BOOTING: snprintf(hint, sizeof hint, "The server is still starting. Try again shortly."); break;
    case FREERDP_ERROR_CONNECT_CANCELLED: snprintf(hint, sizeof hint, "The connection was canceled."); break;
    default: snprintf(hint, sizeof hint, "Check the network, credentials and Security Protocol."); break;
    }
    snprintf(out, size, "RDP connection failed: %s (%s)", hint, or_empty(name));
}

/* ---- session -------------------------------------------------------------------- */

typedef struct { int kind; int a, b, c; } rdp_command;
enum { COMMAND_MOUSE, COMMAND_KEY, COMMAND_UNICODE, COMMAND_RESIZE, COMMAND_REL_MOUSE };
#define QUEUE_CAPACITY 1024

typedef struct gfx_pipeline gfx_pipeline;

/* ClipboardProtocol (ClipboardTransfer.cpp), text formats only. Worker/channel-thread
 * state under cmr_rdp.clipboard_lock. CLIPRDR format data has no response IDs: never
 * replace an outstanding request. */
typedef struct {
    int enabled, focused; cmr_clipboard_stamp stamp;
    int ready, advertise, advertised, offered;
    uint64_t offer, requested;
    int outstanding; uint64_t out_offer; cmr_clipboard_stamp out_stamp; uint64_t out_deadline;
    uint8_t* local; int local_len; /* local == NULL: no text */
} clip_protocol;

static int same_stamp(cmr_clipboard_stamp a, cmr_clipboard_stamp b) { return a.permission == b.permission && a.route == b.route && a.host == b.host; }

static void clip_set_local(clip_protocol* p, uint8_t* bytes, int length) { free(p->local); p->local = bytes; p->local_len = bytes ? length : 0; }

static void clip_control(clip_protocol* p, int enabled, int focused, cmr_clipboard_stamp stamp) {
    if (!enabled || !same_stamp(stamp, p->stamp)) { clip_set_local(p, NULL, 0); if (p->advertised) p->advertise = 1; }
    if (!enabled || stamp.permission != p->stamp.permission || stamp.route != p->stamp.route) { p->offered = 0; ++p->offer; }
    p->enabled = enabled; p->focused = focused; p->stamp = stamp;
}
static void clip_ready(clip_protocol* p) { p->ready = 1; if (p->enabled && p->local) p->advertise = 1; }
static void clip_reset(clip_protocol* p) { clip_set_local(p, NULL, 0); memset(p, 0, sizeof *p); }
static int clip_accepts_local(const clip_protocol* p, cmr_clipboard_stamp stamp) { return p->enabled && p->focused && same_stamp(stamp, p->stamp); }
/* Takes ownership of `bytes` (NULL: text that cannot be carried). */
static void clip_local(clip_protocol* p, uint8_t* bytes, int length, cmr_clipboard_stamp stamp) {
    if (!clip_accepts_local(p, stamp)) { free(bytes); return; }
    if ((!bytes && !p->local) || (bytes && p->local && length == p->local_len && !memcmp(bytes, p->local, (size_t)length))) { free(bytes); return; }
    clip_set_local(p, bytes, length); p->advertise = p->local != NULL || p->advertised;
}
static void clip_offer(clip_protocol* p, int unicode_text) {
    /* The server now owns the clipboard. Withdrawing our old formats would replace its copy. */
    clip_set_local(p, NULL, 0); p->advertised = 0; p->advertise = 0;
    ++p->offer; p->offered = p->enabled && unicode_text;
}
/* 1 with *text set when a format list is due. */
static int clip_advertisement(clip_protocol* p, int* text) {
    if (!p->ready || !p->advertise) return 0;
    p->advertise = 0; *text = p->enabled && p->local != NULL; p->advertised = *text; return 1;
}
static int clip_request(clip_protocol* p) {
    if (!p->ready || !p->enabled || !p->focused || p->outstanding) return 0;
    if (!p->offered || p->requested == p->offer) return 0;
    p->requested = p->offer;
    p->outstanding = 1; p->out_offer = p->offer; p->out_stamp = p->stamp; p->out_deadline = GetTickCount64() + 15000;
    return 1;
}
/* Milliseconds until the outstanding request times out, or -1. */
static int64_t clip_response_wait(const clip_protocol* p) {
    if (!p->outstanding) return -1;
    const uint64_t now = GetTickCount64();
    return now >= p->out_deadline ? 0 : (int64_t)(p->out_deadline - now);
}
/* 1 when the response is a delivery for the current control (stamp in *stamp). */
static int clip_response(clip_protocol* p, int success, cmr_clipboard_stamp* stamp) {
    const int had = p->outstanding; const uint64_t offer = p->out_offer; *stamp = p->out_stamp; p->outstanding = 0;
    if (!had || !success || !p->enabled || offer != p->offer) return 0;
    return same_stamp(*stamp, p->stamp);
}
static const uint8_t* clip_local_reply(const clip_protocol* p, int* length) {
    if (!p->ready || !p->enabled || !p->focused || !p->local) return NULL;
    *length = p->local_len; return p->local;
}

struct cmr_rdp {
    freerdp* instance;
    cmr_sink sink;
    cmr_rdp_config config;
    /* Owned copies of the config strings. */
    char* strings[16];
    char* password;
    pthread_mutex_t lock;
    rdp_command queue[QUEUE_CAPACITY];
    int head, count;
    HANDLE wake;
    volatile int stopping;
    int certificate_rejected;
    int graphics_failed;
    /* DISP (channels.mutex in Qt). */
    pthread_mutex_t channels;
    DispClientContext* display;
    int display_ready;
    UINT64 max_area;
    int resize_width, resize_height;
    gfx_pipeline* gfx;
    /* RdpInputQueue's clipboard part (under lock): the latest control and text. */
    int clip_control_pending; int clip_enabled, clip_focused; cmr_clipboard_stamp clip_control_stamp;
    int clip_text_dirty; uint8_t* clip_text; int clip_text_len; cmr_clipboard_stamp clip_text_stamp;
    /* Channels.clipboardLock: cliprdr callbacks run on FreeRDP's channel thread. */
    pthread_mutex_t clipboard_lock;
    CliprdrClientContext* clipboard;
    clip_protocol clip;
    /* RdpWorker::credentials (under lock): the protocol thread waits for the answer. */
    pthread_cond_t auth_changed;
    int auth_waiting, auth_answered;
    char *auth_username, *auth_domain, *auth_password;
};

typedef struct { rdpContext base; gfx_pipeline* pipeline; cmr_rdp* session; } rdp_context;
static cmr_rdp* session_of(rdpContext* c) { return ((rdp_context*)c)->session; }

static void report(cmr_rdp* s, int state, const char* text) {
    if (s->sink.state) s->sink.state(s->sink.user, state, text);
}

/* The bounding rectangle of GDI's invalid regions (rdpDesktopDamage, as one rectangle). */
static int desktop_damage(const rdpGdi* gdi, int* x, int* y, int* w, int* h) {
    if (!gdi || !gdi->primary || !gdi->primary->hdc || !gdi->primary->hdc->hwnd || !desktop_size_valid(gdi->width, gdi->height)) return 0;
    const HGDI_WND window = gdi->primary->hdc->hwnd;
    if (!window->invalid || window->invalid->null) return 0;
    int x0 = window->invalid->x, y0 = window->invalid->y, x1 = x0 + window->invalid->w, y1 = y0 + window->invalid->h;
    if (x0 < 0) x0 = 0;
    if (y0 < 0) y0 = 0;
    if (x1 > (int)gdi->width) x1 = (int)gdi->width;
    if (y1 > (int)gdi->height) y1 = (int)gdi->height;
    if (x1 <= x0 || y1 <= y0) return 0;
    *x = x0; *y = y0; *w = x1 - x0; *h = y1 - y0;
    return 1;
}

static int publish(cmr_rdp* s, int x, int y, int w, int h) {
    rdpGdi* gdi = s->instance->context->gdi;
    if (s->stopping) return 1;
    if (!gdi) return 0;
    if (s->sink.frame) s->sink.frame(s->sink.user, gdi->primary_buffer, (int)gdi->width, (int)gdi->height, (int)gdi->stride, x, y, w, h);
    return 1;
}

/* ---- GFX pipeline (RdpGfxPipeline) ---------------------------------------------- */

#define MAX_SURFACES 64
struct gfx_pipeline {
    rdp_context* context;
    RdpgfxClientContext* gfx;
    RdpgfxClientContext previous, installed;
    int collecting, pending, in_frame, ending;
    UINT32 frame_id;
    int damage, dx0, dy0, dx1, dy1;
    struct { UINT16 id; UINT64 pixels; } surfaces[MAX_SURFACES];
    int surface_count;
};

static void gfx_restore(gfx_pipeline* p) {
#define RESTORE(name) p->gfx->name = p->previous.name
    RESTORE(custom); RESTORE(ResetGraphics); RESTORE(StartFrame); RESTORE(EndFrame);
    RESTORE(SurfaceCommand); RESTORE(DeleteEncodingContext); RESTORE(CreateSurface); RESTORE(DeleteSurface);
    RESTORE(SolidFill); RESTORE(SurfaceToSurface); RESTORE(SurfaceToCache); RESTORE(CacheToSurface);
    RESTORE(CacheImportReply); RESTORE(ImportCacheEntry); RESTORE(ExportCacheEntry); RESTORE(EvictCacheEntry);
    RESTORE(MapSurfaceToOutput); RESTORE(MapSurfaceToWindow); RESTORE(MapSurfaceToScaledOutput);
    RESTORE(MapSurfaceToScaledWindow); RESTORE(UpdateSurfaces); RESTORE(MapWindowForSurface);
    RESTORE(UnmapWindowForSurface); RESTORE(UpdateSurfaceArea);
#undef RESTORE
}

static UINT gfx_start_frame(RdpgfxClientContext*, const RDPGFX_START_FRAME_PDU*);
static UINT gfx_end_frame(RdpgfxClientContext*, const RDPGFX_END_FRAME_PDU*);

static gfx_pipeline* gfx_from(RdpgfxClientContext* gfx) {
    /* Once restored, custom belongs to the channel's previous owner, not GDI. */
    if (!gfx || gfx->StartFrame != gfx_start_frame || gfx->EndFrame != gfx_end_frame || !gfx->custom) return NULL;
    rdpGdi* gdi = (rdpGdi*)gfx->custom;
    rdp_context* context = (rdp_context*)gdi->context;
    if (!context || !context->pipeline || context->pipeline->gfx != gfx) return NULL;
    return context->pipeline;
}

static void gfx_clear(gfx_pipeline* p) { p->pending = 0; p->damage = 0; }

static int gfx_collect(gfx_pipeline* p) {
    if (!p->gfx || !p->collecting) return 0;
    int x, y, w, h;
    if (desktop_damage(p->context->base.gdi, &x, &y, &w, &h)) {
        if (!p->damage) { p->dx0 = x; p->dy0 = y; p->dx1 = x + w; p->dy1 = y + h; p->damage = 1; }
        else {
            if (x < p->dx0) p->dx0 = x;
            if (y < p->dy0) p->dy0 = y;
            if (x + w > p->dx1) p->dx1 = x + w;
            if (y + h > p->dy1) p->dy1 = y + h;
        }
    }
    p->pending = 1;
    return 1;
}

static int gfx_publish(gfx_pipeline* p) {
    if (!p->pending) return 1;
    p->pending = 0;
    int ok = 1;
    if (p->damage) ok = publish(p->context->session, p->dx0, p->dy0, p->dx1 - p->dx0, p->dy1 - p->dy0);
    p->damage = 0;
    return ok;
}

static UINT gfx_start_frame(RdpgfxClientContext* gfx, const RDPGFX_START_FRAME_PDU* pdu) {
    gfx_pipeline* p = gfx_from(gfx);
    if (!p || !pdu || p->in_frame) return ERROR_INVALID_DATA;
    UINT status = p->installed.StartFrame(gfx, pdu);
    if (status == CHANNEL_RC_OK) { p->in_frame = 1; p->frame_id = pdu->frameId; }
    return status;
}

static UINT gfx_end_frame(RdpgfxClientContext* gfx, const RDPGFX_END_FRAME_PDU* pdu) {
    gfx_pipeline* p = gfx_from(gfx);
    if (!p || !pdu || !p->in_frame || p->frame_id != pdu->frameId) return ERROR_INVALID_DATA;
    p->ending = 1;
    UINT status = p->installed.EndFrame(gfx, pdu);
    p->ending = 0; p->in_frame = 0;
    if (status != CHANNEL_RC_OK) { gfx_clear(p); return status; }
    return gfx_publish(p) ? CHANNEL_RC_OK : ERROR_INTERNAL_ERROR;
}

static UINT gfx_update_surfaces(RdpgfxClientContext* gfx) {
    gfx_pipeline* p = gfx_from(gfx);
    if (!p || p->collecting) return ERROR_INVALID_DATA;
    p->collecting = 1;
    UINT status = p->installed.UpdateSurfaces(gfx);
    p->collecting = 0;
    if (status != CHANNEL_RC_OK) { gfx_clear(p); return status; }
    if (!p->in_frame && !p->ending && !gfx_publish(p)) return ERROR_INTERNAL_ERROR;
    return CHANNEL_RC_OK;
}

static UINT gfx_surface_command(RdpgfxClientContext* gfx, const RDPGFX_SURFACE_COMMAND* command) {
    gfx_pipeline* p = gfx_from(gfx);
    if (!p || !command) return ERROR_INVALID_DATA;
    return p->installed.SurfaceCommand(gfx, command);
}

static UINT gfx_create_surface(RdpgfxClientContext* gfx, const RDPGFX_CREATE_SURFACE_PDU* pdu) {
    gfx_pipeline* p = gfx_from(gfx);
    if (!p || !pdu || !desktop_size_valid(pdu->width, pdu->height) || p->surface_count >= MAX_SURFACES) return ERROR_INVALID_DATA;
    UINT64 pixels = (UINT64)pdu->width * pdu->height;
    for (int i = 0; i < p->surface_count; ++i) {
        if (p->surfaces[i].id == pdu->surfaceId) return ERROR_INVALID_DATA;
        pixels += p->surfaces[i].pixels;
    }
    if (pixels > 16 * 1024 * 1024) return ERROR_NOT_ENOUGH_MEMORY;
    UINT status = p->installed.CreateSurface(gfx, pdu);
    if (status == CHANNEL_RC_OK) {
        p->surfaces[p->surface_count].id = pdu->surfaceId;
        p->surfaces[p->surface_count].pixels = (UINT64)pdu->width * pdu->height;
        p->surface_count++;
    }
    return status;
}

static UINT gfx_delete_surface(RdpgfxClientContext* gfx, const RDPGFX_DELETE_SURFACE_PDU* pdu) {
    gfx_pipeline* p = gfx_from(gfx);
    if (!p || !pdu) return ERROR_INVALID_DATA;
    UINT status = p->installed.DeleteSurface(gfx, pdu);
    /* Pinned GDI frees the surface even when window unmapping reports an error. */
    for (int i = 0; i < p->surface_count; ++i)
        if (p->surfaces[i].id == pdu->surfaceId) { p->surfaces[i] = p->surfaces[--p->surface_count]; break; }
    return status;
}

static UINT gfx_reset_graphics(RdpgfxClientContext* gfx, const RDPGFX_RESET_GRAPHICS_PDU* pdu) {
    gfx_pipeline* p = gfx_from(gfx);
    if (!p || !pdu || p->in_frame || !desktop_size_valid(pdu->width, pdu->height)) return ERROR_INVALID_DATA;
    gfx_clear(p);
    return p->installed.ResetGraphics(gfx, pdu);
}

static int gfx_initialize(gfx_pipeline* p, rdp_context* context, RdpgfxClientContext* gfx) {
    if (p->gfx || !context || context->pipeline || !gfx || gfx->codecs || !context->base.gdi || context->base.gdi->gfx ||
        !context->base.settings || freerdp_settings_get_bool(context->base.settings, FreeRDP_DeactivateClientDecoding) ||
        !desktop_size_valid(context->base.gdi->width, context->base.gdi->height)) return 0;
    p->context = context; p->gfx = gfx; p->previous = *gfx; context->pipeline = p;
    if (!gdi_graphics_pipeline_init(context->base.gdi, gfx)) {
        /* Pinned 3.32.1 can fail after callback/codec assignment, before mux initialization;
         * its uninit is unsafe on that path. Free only the codecs and restore callbacks. */
        freerdp_client_codecs_free(gfx->codecs); gfx->codecs = NULL;
        gfx_restore(p); context->pipeline = NULL; context->base.gdi->gfx = NULL;
        p->context = NULL; p->gfx = NULL;
        return 0;
    }
    p->installed = *gfx;
    gfx->StartFrame = gfx_start_frame; gfx->EndFrame = gfx_end_frame; gfx->UpdateSurfaces = gfx_update_surfaces;
    gfx->SurfaceCommand = gfx_surface_command; gfx->CreateSurface = gfx_create_surface;
    gfx->DeleteSurface = gfx_delete_surface; gfx->ResetGraphics = gfx_reset_graphics;
    return 1;
}

static UINT gfx_close(gfx_pipeline* p) {
    if (!p->gfx) return CHANNEL_RC_OK;
    UINT status = CHANNEL_RC_OK;
    for (int i = 0; i < p->surface_count; ++i) {
        const RDPGFX_DELETE_SURFACE_PDU pdu = {p->surfaces[i].id};
        UINT result = p->installed.DeleteSurface(p->gfx, &pdu);
        if (status == CHANNEL_RC_OK && result != CHANNEL_RC_OK) status = result;
    }
    p->surface_count = 0;
    gdi_graphics_pipeline_uninit(p->context->base.gdi, p->gfx);
    gfx_restore(p); p->context->pipeline = NULL;
    p->context->base.gdi->inGfxFrame = FALSE;
    p->context = NULL; p->gfx = NULL;
    p->pending = p->collecting = p->in_frame = p->ending = 0; p->frame_id = 0; p->damage = 0;
    return status;
}

/* ---- paint, resize, cursors ------------------------------------------------------ */

static BOOL begin_paint(rdpContext* c) {
    if (!c->gdi || !c->gdi->primary) return FALSE;
    c->gdi->primary->hdc->hwnd->invalid->null = TRUE;
    c->gdi->primary->hdc->hwnd->ninvalid = 0;
    return TRUE;
}

static BOOL end_paint(rdpContext* c) {
    cmr_rdp* s = session_of(c);
    rdpGdi* g = c->gdi;
    if (!g) return FALSE;
    if (s->stopping || g->primary->hdc->hwnd->invalid->null) return TRUE;
    rdp_context* context = (rdp_context*)c;
    if (context->pipeline && gfx_collect(context->pipeline)) return TRUE;
    int x, y, w, h;
    if (!desktop_damage(g, &x, &y, &w, &h)) return TRUE;
    return publish(s, x, y, w, h) ? TRUE : FALSE;
}

/* resizeRdpDesktop */
static BOOL desktop_resize(rdpContext* c) {
    if (c && c->settings && c->update && c->gdi && c->gdi->primary && c->codecs) {
        UINT32 width = freerdp_settings_get_uint32(c->settings, FreeRDP_DesktopWidth);
        UINT32 height = freerdp_settings_get_uint32(c->settings, FreeRDP_DesktopHeight);
        if (desktop_size_valid(width, height)) {
            if (c->gdi->width == (INT32)width && c->gdi->height == (INT32)height) return TRUE;
            /* gdi_resize flushes the old primary through EndPaint before replacing it. */
            if (freerdp_client_codecs_reset(c->codecs, FREERDP_CODEC_PLANAR, width, height) && gdi_resize(c->gdi, width, height)) {
                publish(session_of(c), 0, 0, (int)width, (int)height);
                return TRUE;
            }
        }
    }
    report(session_of(c), CMR_FAILED, "RDP desktop resize rejected; closing session");
    return FALSE;
}

/* RdpCursor.cpp: pointers decoded to straight BGRA once, when the server creates them. */
typedef struct { rdpPointer base; uint8_t* bgra; } cached_cursor;

static BOOL cursor_new(rdpContext* context, rdpPointer* pointer) {
    if (!context || !pointer || pointer->size != sizeof(cached_cursor) || !pointer->width || !pointer->height ||
        pointer->width > 384 || pointer->height > 384 || pointer->xPos >= pointer->width || pointer->yPos >= pointer->height) return FALSE;
    const UINT32 depth = pointer->xorBpp;
    if (depth != 1 && depth != 8 && depth != 16 && depth != 24 && depth != 32) return FALSE;
    const UINT64 row = depth == 1 ? (pointer->width + 7) / 8 : (UINT64)pointer->width * (depth / 8);
    const UINT64 xor_bytes = (row + row % 2) * pointer->height;
    const UINT64 mask_row = (pointer->width + 7) / 8;
    const UINT64 and_bytes = (mask_row + mask_row % 2) * pointer->height;
    if (!pointer->xorMaskData || pointer->lengthXorMask < xor_bytes || pointer->lengthXorMask > 384 * 384 * 4 ||
        pointer->lengthAndMask > 384 * 48 || (pointer->andMaskData && pointer->lengthAndMask < and_bytes) ||
        (!pointer->andMaskData && pointer->lengthAndMask) || (depth == 1 && !pointer->andMaskData)) return FALSE;
    const gdiPalette* palette = context->gdi ? &context->gdi->palette : NULL;
    if (depth == 8 && !palette) return FALSE;
    uint8_t* bgra = malloc((size_t)pointer->width * pointer->height * 4);
    if (!bgra) return FALSE;
    if (!freerdp_image_copy_from_pointer_data(bgra, PIXEL_FORMAT_BGRA32, pointer->width * 4, 0, 0, pointer->width, pointer->height,
            pointer->xorMaskData, pointer->lengthXorMask, pointer->andMaskData, pointer->lengthAndMask, depth, palette)) {
        free(bgra); return FALSE;
    }
    cached_cursor* cached = (cached_cursor*)pointer;
    free(cached->bgra); cached->bgra = bgra;
    return TRUE;
}

static void cursor_free(rdpContext* context, rdpPointer* pointer) {
    (void)context;
    cached_cursor* cached = (cached_cursor*)pointer;
    free(cached->bgra); cached->bgra = NULL;
}

static BOOL cursor_set(rdpContext* c, rdpPointer* pointer) {
    cmr_rdp* s = session_of(c);
    const cached_cursor* cached = (const cached_cursor*)pointer;
    if (!pointer || pointer->size != sizeof(cached_cursor) || !cached->bgra) return FALSE;
    if (!s->stopping && s->sink.cursor)
        s->sink.cursor(s->sink.user, (int)pointer->xPos, (int)pointer->yPos, (int)pointer->width, (int)pointer->height, cached->bgra);
    return TRUE;
}

static BOOL cursor_hide(rdpContext* c) {
    cmr_rdp* s = session_of(c);
    if (!s->stopping && s->sink.cursor) s->sink.cursor(s->sink.user, 0, 0, 0, 0, NULL);
    return TRUE;
}

static BOOL cursor_default(rdpContext* c) {
    cmr_rdp* s = session_of(c);
    if (!s->stopping && s->sink.cursor) s->sink.cursor(s->sink.user, 0, 0, -1, -1, NULL);
    return TRUE;
}

/* RdpWorker's cursorPosition: the server re-centres the pointer (captured mouse). */
static BOOL cursor_position(rdpContext* c, UINT32 x, UINT32 y) {
    cmr_rdp* s = session_of(c);
    if (!s->stopping && x <= 0x7fff && y <= 0x7fff && s->sink.pointer_position) s->sink.pointer_position(s->sink.user, (int)x, (int)y);
    return TRUE;
}

/* ---- channels -------------------------------------------------------------------- */

static UINT display_caps(DispClientContext* d, UINT32 monitors, UINT32 a, UINT32 b) {
    cmr_rdp* s = (cmr_rdp*)d->custom;
    pthread_mutex_lock(&s->channels);
    s->display_ready = monitors > 0;
    s->max_area = (UINT64)a * b;
    pthread_mutex_unlock(&s->channels);
    if (s->sink.resizable) s->sink.resizable(s->sink.user, monitors > 0 && s->config.dynamic_resize);
    return CHANNEL_RC_OK;
}

/* RdpWorker's clipboardBatch: the queued control and text, applied to the protocol. */
static void clip_refresh(cmr_rdp* s) {
    pthread_mutex_lock(&s->lock);
    const int control = s->clip_control_pending, enabled = s->clip_enabled, focused = s->clip_focused;
    const cmr_clipboard_stamp control_stamp = s->clip_control_stamp, text_stamp = s->clip_text_stamp;
    const int dirty = s->clip_text_dirty, length = s->clip_text_len;
    uint8_t* text = s->clip_text;
    s->clip_control_pending = 0; s->clip_text_dirty = 0; s->clip_text = NULL;
    pthread_mutex_unlock(&s->lock);
    if (control) clip_control(&s->clip, enabled, focused, control_stamp);
    if (dirty) clip_local(&s->clip, text, length, text_stamp); else free(text);
}

static UINT clip_pump(cmr_rdp* s) {
    clip_refresh(s);
    CliprdrClientContext* c = s->clipboard;
    if (!c || s->stopping) return CHANNEL_RC_OK;
    int text = 0;
    if (clip_advertisement(&s->clip, &text)) {
        CLIPRDR_FORMAT format = {0};
        format.formatId = CF_UNICODETEXT;
        CLIPRDR_FORMAT_LIST list = {0};
        list.common.msgType = CB_FORMAT_LIST;
        list.numFormats = text ? 1 : 0; list.formats = text ? &format : NULL;
        const UINT status = c->ClientFormatList(c, &list);
        if (status != CHANNEL_RC_OK) return status;
    }
    if (clip_request(&s->clip)) {
        CLIPRDR_FORMAT_DATA_REQUEST message = {0};
        message.common.msgType = CB_FORMAT_DATA_REQUEST; message.requestedFormatId = CF_UNICODETEXT;
        const UINT status = c->ClientFormatDataRequest(c, &message);
        if (status != CHANNEL_RC_OK) return status;
    }
    return CHANNEL_RC_OK;
}

static cmr_rdp* clip_session(CliprdrClientContext* c) { return (cmr_rdp*)c->custom; }

static UINT clip_monitor_ready(CliprdrClientContext* c, const CLIPRDR_MONITOR_READY* ready) {
    (void)ready;
    cmr_rdp* s = clip_session(c);
    pthread_mutex_lock(&s->clipboard_lock);
    CLIPRDR_GENERAL_CAPABILITY_SET general = {0};
    general.capabilitySetType = CB_CAPSTYPE_GENERAL; general.capabilitySetLength = CB_CAPSTYPE_GENERAL_LEN;
    /* Qt's flags; the channel drops any flag the server did not also advertise. */
    general.version = CB_CAPS_VERSION_2;
    general.generalFlags = CB_USE_LONG_FORMAT_NAMES | CB_STREAM_FILECLIP_ENABLED | CB_FILECLIP_NO_FILE_PATHS | CB_CAN_LOCK_CLIPDATA | CB_HUGE_FILE_SUPPORT_ENABLED;
    CLIPRDR_CAPABILITIES caps = {0};
    caps.common.msgType = CB_CLIP_CAPS; caps.cCapabilitiesSets = 1;
    caps.capabilitySets = (CLIPRDR_CAPABILITY_SET*)&general;
    UINT status = c->ClientCapabilities(c, &caps);
    if (status == CHANNEL_RC_OK) { clip_refresh(s); clip_ready(&s->clip); status = clip_pump(s); }
    pthread_mutex_unlock(&s->clipboard_lock);
    return status;
}

static UINT clip_server_capabilities(CliprdrClientContext* c, const CLIPRDR_CAPABILITIES* caps) {
    (void)c; (void)caps; /* CB_CAN_LOCK_CLIPDATA matters only to file lists. */
    return CHANNEL_RC_OK;
}

static UINT clip_format_list_response(CliprdrClientContext* c, const CLIPRDR_FORMAT_LIST_RESPONSE* response) {
    (void)c; (void)response;
    return CHANNEL_RC_OK;
}

static UINT clip_formats(CliprdrClientContext* c, const CLIPRDR_FORMAT_LIST* list) {
    cmr_rdp* s = clip_session(c);
    pthread_mutex_lock(&s->clipboard_lock);
    CLIPRDR_FORMAT_LIST_RESPONSE response = {0};
    response.common.msgType = CB_FORMAT_LIST_RESPONSE; response.common.msgFlags = CB_RESPONSE_OK;
    UINT status = c->ClientFormatListResponse(c, &response);
    if (status == CHANNEL_RC_OK) {
        clip_refresh(s);
        int unicode = 0;
        if (list->formats) for (UINT32 i = 0; i < list->numFormats; ++i) unicode |= list->formats[i].formatId == CF_UNICODETEXT;
        clip_offer(&s->clip, unicode);
        status = clip_pump(s);
    }
    pthread_mutex_unlock(&s->clipboard_lock);
    return status;
}

static UINT clip_data_response(CliprdrClientContext* c, const CLIPRDR_FORMAT_DATA_RESPONSE* response) {
    cmr_rdp* s = clip_session(c);
    pthread_mutex_lock(&s->clipboard_lock);
    clip_refresh(s);
    cmr_clipboard_stamp stamp;
    /* decodeClipboardText runs on the receiving side; it drops what it cannot decode. */
    if (clip_response(&s->clip, (response->common.msgFlags & CB_RESPONSE_OK) != 0, &stamp) && !s->stopping && s->sink.rdp_clipboard)
        s->sink.rdp_clipboard(s->sink.user, response->requestedFormatData, (int)response->common.dataLen, stamp);
    const UINT status = clip_pump(s);
    pthread_mutex_unlock(&s->clipboard_lock);
    return status;
}

static UINT clip_data_request(CliprdrClientContext* c, const CLIPRDR_FORMAT_DATA_REQUEST* request) {
    cmr_rdp* s = clip_session(c);
    pthread_mutex_lock(&s->clipboard_lock);
    clip_refresh(s);
    CLIPRDR_FORMAT_DATA_RESPONSE response = {0};
    response.common.msgType = CB_FORMAT_DATA_RESPONSE; response.common.msgFlags = CB_RESPONSE_FAIL;
    int length = 0;
    const uint8_t* bytes = request->requestedFormatId == CF_UNICODETEXT ? clip_local_reply(&s->clip, &length) : NULL;
    if (!s->stopping && bytes) {
        response.common.msgFlags = CB_RESPONSE_OK; response.common.dataLen = (UINT32)length;
        response.requestedFormatData = bytes;
    }
    const UINT status = c->ClientFormatDataResponse(c, &response);
    pthread_mutex_unlock(&s->clipboard_lock);
    return status;
}

static void channel_connected(void* c, const ChannelConnectedEventArgs* event) {
    rdp_context* context = (rdp_context*)c;
    cmr_rdp* s = context->session;
    if (!strcmp(event->name, RDPGFX_DVC_CHANNEL_NAME)) {
        if (!gfx_initialize(s->gfx, context, (RdpgfxClientContext*)event->pInterface)) {
            s->graphics_failed = 1;
            report(s, CMR_FAILED, "RDP graphics channel initialization failed; closing session");
            setChannelError(&context->base, ERROR_INTERNAL_ERROR, "RDP graphics channel initialization failed");
        }
        return;
    }
    if (!strcmp(event->name, CLIPRDR_SVC_CHANNEL_NAME)) {
        pthread_mutex_lock(&s->clipboard_lock);
        CliprdrClientContext* clip = (CliprdrClientContext*)event->pInterface;
        clip->custom = s;
        clip->MonitorReady = clip_monitor_ready; clip->ServerCapabilities = clip_server_capabilities;
        clip->ServerFormatList = clip_formats; clip->ServerFormatListResponse = clip_format_list_response;
        clip->ServerFormatDataRequest = clip_data_request; clip->ServerFormatDataResponse = clip_data_response;
        s->clipboard = clip;
        pthread_mutex_unlock(&s->clipboard_lock);
        return;
    }
    if (!strcmp(event->name, DISP_DVC_CHANNEL_NAME)) {
        pthread_mutex_lock(&s->channels);
        s->display = (DispClientContext*)event->pInterface;
        s->display->custom = s;
        s->display->DisplayControlCaps = display_caps;
        pthread_mutex_unlock(&s->channels);
    }
}

static void channel_disconnected(void* c, const ChannelDisconnectedEventArgs* event) {
    rdp_context* context = (rdp_context*)c;
    cmr_rdp* s = context->session;
    if (!strcmp(event->name, RDPGFX_DVC_CHANNEL_NAME)) {
        if (gfx_close(s->gfx) != CHANNEL_RC_OK) {
            s->graphics_failed = 1;
            report(s, CMR_FAILED, "RDP graphics channel cleanup failed");
            setChannelError(&context->base, ERROR_INTERNAL_ERROR, "RDP graphics channel cleanup failed");
        }
        return;
    }
    if (!strcmp(event->name, CLIPRDR_SVC_CHANNEL_NAME)) {
        pthread_mutex_lock(&s->clipboard_lock);
        s->clipboard = NULL; clip_reset(&s->clip);
        pthread_mutex_unlock(&s->clipboard_lock);
        return;
    }
    if (!strcmp(event->name, DISP_DVC_CHANNEL_NAME)) {
        pthread_mutex_lock(&s->channels);
        s->display = NULL; s->display_ready = 0;
        pthread_mutex_unlock(&s->channels);
        if (s->sink.resizable) s->sink.resizable(s->sink.user, 0);
    }
}

static BOOL pre_connect(freerdp* i) {
    return PubSub_SubscribeChannelConnected(i->context->pubSub, channel_connected) >= 0 &&
           PubSub_SubscribeChannelDisconnected(i->context->pubSub, channel_disconnected) >= 0;
}

static BOOL post_connect(freerdp* i) {
    rdpSettings* settings = i->context->settings;
    if (!desktop_size_valid(freerdp_settings_get_uint32(settings, FreeRDP_DesktopWidth), freerdp_settings_get_uint32(settings, FreeRDP_DesktopHeight)))
        return FALSE;
    if (!gdi_init(i, PIXEL_FORMAT_BGRA32)) return FALSE;
    rdpPointer pointer = {0};
    pointer.size = sizeof(cached_cursor);
    pointer.New = cursor_new; pointer.Free = cursor_free; pointer.Set = cursor_set;
    pointer.SetNull = cursor_hide; pointer.SetDefault = cursor_default; pointer.SetPosition = cursor_position;
    graphics_register_pointer(i->context->graphics, &pointer);
    i->context->update->BeginPaint = begin_paint;
    i->context->update->EndPaint = end_paint;
    i->context->update->DesktopResize = desktop_resize;
    cmr_rdp* s = session_of(i->context);
    if (s->sink.relative_pointer) s->sink.relative_pointer(s->sink.user, freerdp_settings_get_bool(settings, FreeRDP_HasRelativeMouseEvent) ? 1 : 0);
    report(s, CMR_CONNECTED, "Embedded RDP connected");
    return TRUE;
}

static BOOL load_channels(freerdp* i) {
    return freerdp_client_load_channels(i) && request_message_channel(i->context->settings);
}

/* Reached only for certificates FreeRDP could not verify by CA chain or its known_hosts
 * store; accepted for this session without a prompt unless Server Authentication is
 * "required" (rdpCertificateDecision, V100). */
static DWORD decide(freerdp* i) {
    cmr_rdp* s = session_of(i->context);
    if (eq(s->config.server_auth, "required")) { s->certificate_rejected = 1; return 0; }
    return 2;
}

static DWORD verify(freerdp* i, const char* host, UINT16 port, const char* common_name, const char* subject, const char* issuer,
                    const char* fingerprint, DWORD flags) {
    (void)host; (void)port; (void)common_name; (void)subject; (void)issuer; (void)fingerprint; (void)flags;
    return decide(i);
}

static DWORD verify_changed(freerdp* i, const char* host, UINT16 port, const char* common_name, const char* subject, const char* issuer,
                            const char* fingerprint, const char* old_subject, const char* old_issuer, const char* old_fingerprint, DWORD flags) {
    (void)old_subject; (void)old_issuer; (void)old_fingerprint;
    return verify(i, host, port, common_name, subject, issuer, fingerprint, flags);
}

static void wipe_text(char* text) {
    if (!text) return;
    volatile char* p = text;
    while (*p) *p++ = 0;
    free(text);
}

static int replace_field(char** field, const char* value) {
    free(*field); *field = NULL;
    if (!value || !*value) return 1;
    *field = _strdup(value);
    return *field != NULL;
}

/* FreeRDP asks only when a username or password is missing (gateway with separate
 * credentials, or an empty password); the answer is session-only and never saved. */
static BOOL authenticate(freerdp* i, char** username, char** password, char** domain, rdp_auth_reason reason) {
    cmr_rdp* s = session_of(i->context);
    const int gateway = reason == GW_AUTH_HTTP || reason == GW_AUTH_RDG || reason == GW_AUTH_RPC;
    if (!gateway && reason != AUTH_NLA && reason != AUTH_TLS && reason != AUTH_RDP) return FALSE;
    const char* host = gateway ? s->config.gateway_host : s->config.host;
    const unsigned port = gateway ? s->config.gateway_port : s->config.port;
    const int ipv6 = host && strchr(host, ':');
    char message[2048];
    snprintf(message, sizeof message, "%d\x1f%s%s%s:%u\x1f%s\x1f%s", gateway, ipv6 ? "[" : "", host ? host : "", ipv6 ? "]" : "", port,
             *username ? *username : "", *domain ? *domain : "");
    pthread_mutex_lock(&s->lock);
    s->auth_waiting = 1; s->auth_answered = 0;
    pthread_mutex_unlock(&s->lock);
    report(s, CMR_RDP_CREDENTIALS, message);
    pthread_mutex_lock(&s->lock);
    while (!s->auth_answered && !s->stopping) pthread_cond_wait(&s->auth_changed, &s->lock);
    s->auth_waiting = 0;
    char *user = s->auth_username, *dom = s->auth_domain, *secret = s->auth_password;
    const int answered = s->auth_answered && !s->stopping && secret;
    s->auth_username = s->auth_domain = s->auth_password = NULL;
    pthread_mutex_unlock(&s->lock);
    BOOL ok = FALSE;
    if (answered) ok = replace_field(username, user) && replace_field(domain, dom) && replace_field(password, secret);
    free(user); free(dom); wipe_text(secret);
    return ok;
}

/* ---- API ----------------------------------------------------------------------------- */

static char* own(cmr_rdp* s, int index, const char* value) {
    s->strings[index] = strdup(value ? value : "");
    return s->strings[index];
}

cmr_rdp* cmr_rdp_new(const cmr_rdp_config* config, cmr_sink sink) {
    if (!config || !config->config_dir || !*config->config_dir) return NULL;
    cmr_rdp* s = calloc(1, sizeof *s);
    if (!s) return NULL;
    s->sink = sink;
    s->config = *config;
    s->config.host = own(s, 0, config->host);
    s->config.username = own(s, 1, config->username);
    s->config.domain = own(s, 2, config->domain);
    s->config.config_dir = own(s, 3, config->config_dir);
    s->config.security_protocol = own(s, 4, config->security_protocol);
    s->config.server_auth = own(s, 5, config->server_auth);
    s->config.load_balance_info = own(s, 6, config->load_balance_info);
    s->config.gateway_usage = own(s, 7, config->gateway_usage);
    s->config.gateway_host = own(s, 8, config->gateway_host);
    s->config.gateway_username = own(s, 9, config->gateway_username);
    s->config.gateway_domain = own(s, 10, config->gateway_domain);
    s->config.gateway_credentials = own(s, 11, config->gateway_credentials);
    s->config.sound = own(s, 12, config->sound);
    s->config.shared_folder = own(s, 13, config->shared_folder);
    s->password = strdup(config->password ? config->password : "");
    s->config.password = NULL;
    s->gfx = calloc(1, sizeof *s->gfx);
    pthread_mutex_init(&s->lock, NULL);
    pthread_cond_init(&s->auth_changed, NULL);
    pthread_mutex_init(&s->channels, NULL);
    pthread_mutexattr_t recursive;
    pthread_mutexattr_init(&recursive);
    pthread_mutexattr_settype(&recursive, PTHREAD_MUTEX_RECURSIVE);
    pthread_mutex_init(&s->clipboard_lock, &recursive);
    pthread_mutexattr_destroy(&recursive);
    s->wake = CreateEvent(NULL, TRUE, FALSE, NULL);
    for (int i = 0; i < 14; ++i) if (!s->strings[i]) { cmr_rdp_free(s); return NULL; }
    if (!s->password || !s->gfx || !s->wake) { cmr_rdp_free(s); return NULL; }
    return s;
}

static void init_once(void) {
    freerdp_register_addin_provider(freerdp_channels_load_static_addin_entry, 0);
    WLog_SetLogLevel(WLog_GetRoot(), WLOG_ERROR);
}

static void wipe_password(cmr_rdp* s) {
    if (s->password) { volatile char* p = s->password; while (*p) *p++ = 0; free(s->password); s->password = NULL; }
}

static int pop(cmr_rdp* s, rdp_command* out) {
    pthread_mutex_lock(&s->lock);
    int ok = s->count > 0;
    if (ok) { *out = s->queue[s->head]; s->head = (s->head + 1) % QUEUE_CAPACITY; s->count--; }
    if (!s->count) ResetEvent(s->wake);
    pthread_mutex_unlock(&s->lock);
    return ok;
}

static int push(cmr_rdp* s, rdp_command command) {
    if (s->stopping) return 0;
    pthread_mutex_lock(&s->lock);
    int ok = s->count < QUEUE_CAPACITY;
    if (ok) { s->queue[(s->head + s->count) % QUEUE_CAPACITY] = command; s->count++; SetEvent(s->wake); }
    pthread_mutex_unlock(&s->lock);
    return ok;
}

int cmr_rdp_run(cmr_rdp* s) {
    const cmr_rdp_config* o = &s->config;
    char text[1024], problem[4200];
    /* Incompatible security settings fail before any network activity (V101). */
    const char* conflict = security_conflict(o, text, sizeof text);
    if (conflict) {
        char message[1100];
        snprintf(message, sizeof message, "RDP settings conflict: %s", conflict);
        wipe_password(s); report(s, CMR_FAILED, message); return 0;
    }
    const char* folder = shared_folder_problem(o->shared_folder, problem, sizeof problem);
    if (folder) {
        char message[4300];
        snprintf(message, sizeof message, "%s. Choose another folder or clear Shared folder.", folder);
        wipe_password(s); report(s, CMR_FAILED, message); return 0;
    }
    static pthread_once_t once = PTHREAD_ONCE_INIT;
    pthread_once(&once, init_once);
    freerdp* instance = freerdp_new();
    if (!instance) { wipe_password(s); report(s, CMR_FAILED, "Cannot allocate RDP instance"); return 0; }
    instance->ContextSize = sizeof(rdp_context);
    instance->PreConnect = pre_connect; instance->PostConnect = post_connect; instance->LoadChannels = load_channels;
    instance->VerifyCertificateEx = verify; instance->VerifyChangedCertificateEx = verify_changed;
    instance->AuthenticateEx = authenticate;
    if (!freerdp_context_new(instance)) { freerdp_free(instance); wipe_password(s); report(s, CMR_FAILED, "Cannot allocate RDP context"); return 0; }
    ((rdp_context*)instance->context)->session = s;
    pthread_mutex_lock(&s->lock);
    s->instance = instance;
    pthread_mutex_unlock(&s->lock);
    rdpSettings* settings = instance->context->settings;
    char host[1100];
    snprintf(host, sizeof host, "%s", o->host);
    mkdir(o->config_dir, 0700);
    struct stat info;
    BOOL configured = stat(o->config_dir, &info) == 0 && S_ISDIR(info.st_mode) &&
        freerdp_settings_set_string(settings, FreeRDP_ActionScript, NULL) &&
        /* applyProfileSettings */
        freerdp_settings_set_string(settings, FreeRDP_ServerHostname, host) &&
        freerdp_settings_set_uint32(settings, FreeRDP_ServerPort, (UINT32)o->port) &&
        freerdp_settings_set_string(settings, FreeRDP_Username, o->username) &&
        freerdp_settings_set_string(settings, FreeRDP_Domain, o->domain) &&
        freerdp_settings_set_uint32(settings, FreeRDP_DesktopWidth, (UINT32)o->width) &&
        freerdp_settings_set_uint32(settings, FreeRDP_DesktopHeight, (UINT32)o->height) &&
        freerdp_settings_set_uint32(settings, FreeRDP_ColorDepth, (UINT32)o->color_depth) &&
        apply_security(settings, o) && apply_audio(settings, o->sound) &&
        freerdp_settings_set_bool(settings, FreeRDP_ConsoleSession, o->console_session) &&
        freerdp_settings_set_bool(settings, FreeRDP_BitmapCacheEnabled, o->cache_bitmaps) &&
        freerdp_settings_set_bool(settings, FreeRDP_DisableWallpaper, !o->wallpaper) &&
        freerdp_settings_set_bool(settings, FreeRDP_DisableThemes, !o->themes) &&
        freerdp_settings_set_bool(settings, FreeRDP_AllowFontSmoothing, o->font_smoothing) &&
        freerdp_settings_set_bool(settings, FreeRDP_SupportDisplayControl, o->dynamic_resize) &&
        freerdp_settings_set_bool(settings, FreeRDP_DynamicResolutionUpdate, o->dynamic_resize) &&
        /* RdpWorker::run */
        freerdp_settings_set_string(settings, FreeRDP_Password, s->password) &&
        freerdp_settings_set_string(settings, FreeRDP_ConfigPath, o->config_dir) &&
        freerdp_settings_set_uint32(settings, FreeRDP_KeyboardLayout, 0x0409) &&
        freerdp_settings_set_uint32(settings, FreeRDP_TcpConnectTimeout, 5000) &&
        freerdp_settings_set_bool(settings, FreeRDP_DeviceRedirection, FALSE) &&
        apply_shared_folder(settings, o->shared_folder) &&
        freerdp_settings_set_bool(settings, FreeRDP_NetworkAutoDetect, FALSE) &&
        freerdp_settings_set_bool(settings, FreeRDP_SupportHeartbeatPdu, FALSE) &&
        freerdp_settings_set_bool(settings, FreeRDP_SupportMultitransport, FALSE) &&
        freerdp_settings_set_bool(settings, FreeRDP_SoftwareGdi, TRUE) &&
        apply_graphics(settings, o->gfx, o->gfx && software_avc_available()) &&
        freerdp_settings_set_bool(settings, FreeRDP_SupportDynamicChannels, TRUE) &&
        freerdp_settings_set_bool(settings, FreeRDP_RedirectClipboard, TRUE) &&
        freerdp_settings_set_uint32(settings, FreeRDP_ClipboardFeatureMask, CLIPRDR_FLAG_LOCAL_TO_REMOTE | CLIPRDR_FLAG_REMOTE_TO_LOCAL |
            CLIPRDR_FLAG_LOCAL_TO_REMOTE_FILES | CLIPRDR_FLAG_REMOTE_TO_LOCAL_FILES);
    wipe_password(s);
    const BOOL connected = configured && !s->stopping && freerdp_connect(instance);
    if (!connected && !s->stopping) {
        if (configured) failure_text(freerdp_get_last_error(instance->context), o, s->certificate_rejected, text, sizeof text);
        else snprintf(text, sizeof text, "RDP settings could not be applied; check Security Protocol, Load Balance Info and Gateway settings.");
        report(s, CMR_FAILED, text);
    }
    int protocol_failure = 0, failed = 0;
    while (connected && !s->stopping && !s->graphics_failed && !freerdp_shall_disconnect_context(instance->context)) {
        rdp_command command;
        int resize_w = 0, resize_h = 0;
        while (!s->stopping && pop(s, &command)) {
            switch (command.kind) {
            case COMMAND_KEY: freerdp_input_send_keyboard_event_ex(instance->context->input, command.a, command.c, (UINT32)command.b); break;
            case COMMAND_UNICODE:
                freerdp_input_send_unicode_keyboard_event(instance->context->input, 0, (UINT16)command.a);
                freerdp_input_send_unicode_keyboard_event(instance->context->input, KBD_FLAGS_RELEASE, (UINT16)command.a);
                break;
            case COMMAND_RESIZE: resize_w = command.a; resize_h = command.b; break;
            case COMMAND_REL_MOUSE:
                if (freerdp_settings_get_bool(instance->context->settings, FreeRDP_HasRelativeMouseEvent))
                    freerdp_input_send_rel_mouse_event(instance->context->input, (UINT16)command.a, (INT16)command.b, (INT16)command.c);
                break;
            default: freerdp_input_send_mouse_event(instance->context->input, (UINT16)command.a, (UINT16)command.b, (UINT16)command.c); break;
            }
        }
        if (s->stopping) break;
        pthread_mutex_lock(&s->clipboard_lock);
        const UINT clipboard_status = clip_pump(s);
        pthread_mutex_unlock(&s->clipboard_lock);
        if (clipboard_status != CHANNEL_RC_OK) { report(s, CMR_FAILED, "RDP clipboard send failed; closing session"); failed = 1; break; }
        if (resize_w > 0 && resize_h > 0 && o->dynamic_resize) {
            pthread_mutex_lock(&s->channels);
            if (s->display && s->display_ready) {
                DISPLAY_CONTROL_MONITOR_LAYOUT monitor = {0};
                monitor.Flags = DISPLAY_CONTROL_MONITOR_PRIMARY;
                monitor.Width = (UINT32)(resize_w < 200 ? 200 : resize_w > 8192 ? 8192 : resize_w) & ~1u;
                monitor.Height = (UINT32)(resize_h < 200 ? 200 : resize_h > 8192 ? 8192 : resize_h);
                monitor.PhysicalWidth = 300; monitor.PhysicalHeight = 200; monitor.DesktopScaleFactor = 100; monitor.DeviceScaleFactor = 100;
                const UINT64 area = (UINT64)monitor.Width * monitor.Height;
                if (area <= s->max_area && area <= 16 * 1024 * 1024) s->display->SendMonitorLayout(s->display, 1, &monitor);
            }
            pthread_mutex_unlock(&s->channels);
        }
        HANDLE events[64] = {0};
        const DWORD count = freerdp_get_event_handles(instance->context, events, 63);
        if (!count || count > 63) { report(s, CMR_FAILED, "RDP event handle count rejected"); failed = 1; break; }
        events[count] = s->wake;
        pthread_mutex_lock(&s->clipboard_lock);
        const int64_t clipboard_wait = clip_response_wait(&s->clip);
        pthread_mutex_unlock(&s->clipboard_lock);
        if (clipboard_wait == 0) { report(s, CMR_FAILED, "RDP clipboard response timed out; reconnect the session"); failed = 1; break; }
        const DWORD status = WaitForMultipleObjects(count + 1, events, FALSE, clipboard_wait < 0 ? INFINITE : (DWORD)clipboard_wait);
        if (status == WAIT_TIMEOUT) continue;
        if (status == WAIT_FAILED || status >= WAIT_OBJECT_0 + count + 1) { report(s, CMR_FAILED, "RDP event wait failed"); failed = 1; break; }
        if (!s->stopping && !freerdp_check_event_handles(instance->context)) { protocol_failure = 1; break; }
    }
    const UINT32 ended = connected && !s->stopping ? freerdp_get_last_error(instance->context) : 0;
    pthread_mutex_lock(&s->lock);
    s->instance = NULL;
    pthread_mutex_unlock(&s->lock);
    freerdp_disconnect(instance);
    pthread_mutex_lock(&s->channels);
    s->display = NULL;
    pthread_mutex_unlock(&s->channels);
    pthread_mutex_lock(&s->clipboard_lock);
    s->clipboard = NULL; clip_reset(&s->clip);
    pthread_mutex_unlock(&s->clipboard_lock);
    /* Channel callbacks and codecs must be gone before GDI/context storage. */
    if (gfx_close(s->gfx) != CHANNEL_RC_OK) report(s, CMR_FAILED, "RDP graphics channel cleanup failed");
    if (instance->context->gdi) gdi_free(instance);
    freerdp_context_free(instance);
    freerdp_free(instance);
    (void)failed;
    if (s->stopping) snprintf(text, sizeof text, "RDP stopped");
    else if (ended) snprintf(text, sizeof text, "RDP session ended by the server (%s)", or_empty(freerdp_get_last_error_name(ended)));
    else if (protocol_failure) snprintf(text, sizeof text, "RDP session closed: the client could not process data from the server (protocol error)");
    else snprintf(text, sizeof text, "RDP disconnected");
    report(s, CMR_DISCONNECTED, text);
    return 1;
}

void cmr_rdp_stop(cmr_rdp* s) {
    s->stopping = 1;
    pthread_mutex_lock(&s->lock);
    if (s->instance && s->instance->context) freerdp_abort_connect_context(s->instance->context);
    pthread_cond_broadcast(&s->auth_changed);
    pthread_mutex_unlock(&s->lock);
    SetEvent(s->wake);
}

int cmr_rdp_credentials(cmr_rdp* s, const char* username, const char* domain, const char* password) {
    pthread_mutex_lock(&s->lock);
    const int waiting = s->auth_waiting && !s->auth_answered;
    if (waiting) {
        free(s->auth_username); free(s->auth_domain); wipe_text(s->auth_password);
        s->auth_username = strdup(username ? username : "");
        s->auth_domain = strdup(domain ? domain : "");
        s->auth_password = password ? strdup(password) : NULL;
        s->auth_answered = 1;
        pthread_cond_broadcast(&s->auth_changed);
    }
    pthread_mutex_unlock(&s->lock);
    return waiting;
}

int cmr_rdp_mouse(cmr_rdp* s, uint16_t flags, uint16_t x, uint16_t y) {
    return push(s, (rdp_command){COMMAND_MOUSE, flags, x, y});
}

int cmr_rdp_rel_mouse(cmr_rdp* s, uint16_t flags, int16_t dx, int16_t dy) {
    return push(s, (rdp_command){COMMAND_REL_MOUSE, flags, dx, dy});
}

int cmr_rdp_key(cmr_rdp* s, int down, uint16_t scancode, int repeat) {
    return push(s, (rdp_command){COMMAND_KEY, down ? 1 : 0, scancode, repeat ? 1 : 0});
}

int cmr_rdp_unicode(cmr_rdp* s, uint16_t code_unit) {
    return push(s, (rdp_command){COMMAND_UNICODE, code_unit, 0, 0});
}

int cmr_rdp_resize(cmr_rdp* s, int width, int height) {
    return push(s, (rdp_command){COMMAND_RESIZE, width, height, 0});
}

int cmr_rdp_clipboard_control(cmr_rdp* s, int enabled, int focused, cmr_clipboard_stamp stamp) {
    if (s->stopping) return 0;
    pthread_mutex_lock(&s->lock);
    s->clip_control_pending = 1; s->clip_enabled = enabled != 0; s->clip_focused = focused != 0; s->clip_control_stamp = stamp;
    if (!enabled) { free(s->clip_text); s->clip_text = NULL; s->clip_text_dirty = 0; }
    SetEvent(s->wake);
    pthread_mutex_unlock(&s->lock);
    return 1;
}

int cmr_rdp_clipboard_text(cmr_rdp* s, const uint8_t* utf16, int length, cmr_clipboard_stamp stamp) {
    if (s->stopping) return 0;
    uint8_t* copy = NULL;
    if (utf16 && length > 0) {
        copy = malloc((size_t)length);
        if (!copy) return 0;
        memcpy(copy, utf16, (size_t)length);
    }
    pthread_mutex_lock(&s->lock);
    free(s->clip_text);
    s->clip_text = copy; s->clip_text_len = copy ? length : -1; s->clip_text_stamp = stamp; s->clip_text_dirty = 1;
    SetEvent(s->wake);
    pthread_mutex_unlock(&s->lock);
    return 1;
}

void cmr_rdp_free(cmr_rdp* s) {
    if (!s) return;
    wipe_password(s);
    free(s->clip_text);
    clip_reset(&s->clip);
    pthread_mutex_destroy(&s->clipboard_lock);
    for (int i = 0; i < 16; ++i) free(s->strings[i]);
    free(s->gfx);
    if (s->wake) CloseHandle(s->wake);
    free(s->auth_username); free(s->auth_domain); wipe_text(s->auth_password);
    pthread_cond_destroy(&s->auth_changed);
    pthread_mutex_destroy(&s->lock);
    pthread_mutex_destroy(&s->channels);
    free(s);
}
