/* See remote_shim.h. Prototype scope: connect, GDI framebuffer delivery,
 * pointer and keyboard input. Certificate policy, credentials prompts,
 * clipboard, drive redirection, GFX/H.264 and dynamic resize stay in the Qt
 * RdpWorker for now; 03-architecture.md lists how they move. */
#include "remote_shim.h"

#include <pthread.h>
#include <stdlib.h>
#include <string.h>

#include <freerdp/freerdp.h>
#include <freerdp/gdi/gdi.h>
#include <freerdp/input.h>
#include <winpr/synch.h>

#include <rfb/rfbclient.h>

/* ---- input queue shared by both protocols ------------------------------ */

typedef struct { int kind; int a, b, c; } cmr_input;
enum { INPUT_MOUSE, INPUT_KEY };
#define QUEUE_CAPACITY 512

typedef struct {
    pthread_mutex_t lock;
    cmr_input items[QUEUE_CAPACITY];
    int head, count;
} cmr_queue;

static void queue_init(cmr_queue* q) { pthread_mutex_init(&q->lock, NULL); q->head = q->count = 0; }

static int queue_push(cmr_queue* q, cmr_input item) {
    pthread_mutex_lock(&q->lock);
    int ok = q->count < QUEUE_CAPACITY;
    if (ok) { q->items[(q->head + q->count) % QUEUE_CAPACITY] = item; q->count++; }
    pthread_mutex_unlock(&q->lock);
    return ok;
}

static int queue_take(cmr_queue* q, cmr_input* out, int max) {
    pthread_mutex_lock(&q->lock);
    int n = q->count < max ? q->count : max;
    for (int i = 0; i < n; i++) out[i] = q->items[(q->head + i) % QUEUE_CAPACITY];
    q->head = (q->head + n) % QUEUE_CAPACITY; q->count -= n;
    pthread_mutex_unlock(&q->lock);
    return n;
}

/* ---- RDP ---------------------------------------------------------------- */

struct cmr_rdp {
    freerdp* instance;
    cmr_sink sink;
    cmr_queue input;
    HANDLE wake;
    volatile int stopping;
};

typedef struct { rdpContext base; cmr_rdp* session; } cmr_rdp_context;

static cmr_rdp* rdp_of(rdpContext* c) { return ((cmr_rdp_context*)c)->session; }

static BOOL rdp_begin_paint(rdpContext* c) {
    if (!c->gdi || !c->gdi->primary) return FALSE;
    c->gdi->primary->hdc->hwnd->invalid->null = TRUE;
    c->gdi->primary->hdc->hwnd->ninvalid = 0;
    return TRUE;
}

static BOOL rdp_end_paint(rdpContext* c) {
    rdpGdi* gdi = c->gdi;
    cmr_rdp* s = rdp_of(c);
    if (!gdi || s->stopping) return TRUE;
    HGDI_RGN invalid = gdi->primary->hdc->hwnd->invalid;
    if (invalid->null) return TRUE;
    if (s->sink.frame)
        s->sink.frame(s->sink.user, gdi->primary_buffer, (int)gdi->width, (int)gdi->height, (int)gdi->stride,
                      invalid->x, invalid->y, invalid->w, invalid->h);
    return TRUE;
}

static BOOL rdp_desktop_resize(rdpContext* c) {
    rdpSettings* settings = c->settings;
    if (!gdi_resize(c->gdi, freerdp_settings_get_uint32(settings, FreeRDP_DesktopWidth),
                    freerdp_settings_get_uint32(settings, FreeRDP_DesktopHeight))) return FALSE;
    cmr_rdp* s = rdp_of(c);
    if (s->sink.frame)
        s->sink.frame(s->sink.user, c->gdi->primary_buffer, (int)c->gdi->width, (int)c->gdi->height,
                      (int)c->gdi->stride, 0, 0, (int)c->gdi->width, (int)c->gdi->height);
    return TRUE;
}

static BOOL rdp_pre_connect(freerdp* instance) { (void)instance; return TRUE; }

static BOOL rdp_post_connect(freerdp* instance) {
    if (!gdi_init(instance, PIXEL_FORMAT_BGRA32)) return FALSE;
    rdpUpdate* update = instance->context->update;
    update->BeginPaint = rdp_begin_paint;
    update->EndPaint = rdp_end_paint;
    update->DesktopResize = rdp_desktop_resize;
    cmr_rdp* s = rdp_of(instance->context);
    if (s->sink.state) s->sink.state(s->sink.user, CMR_CONNECTED, "Embedded RDP connected");
    return TRUE;
}

static void rdp_post_disconnect(freerdp* instance) { gdi_free(instance); }

/* Prototype only: the fixture uses a self-signed certificate. Production keeps
 * RdpWorker's Server Authentication policy (warn / don't connect / always). */
static DWORD rdp_verify(freerdp* instance, const char* host, UINT16 port, const char* common_name,
                        const char* subject, const char* issuer, const char* fingerprint, DWORD flags) {
    (void)instance; (void)host; (void)port; (void)common_name; (void)subject; (void)issuer; (void)fingerprint; (void)flags;
    return 2; /* accept for this session only */
}

static DWORD rdp_verify_changed(freerdp* instance, const char* host, UINT16 port, const char* common_name,
                                const char* subject, const char* issuer, const char* fingerprint,
                                const char* old_subject, const char* old_issuer, const char* old_fingerprint, DWORD flags) {
    (void)old_subject; (void)old_issuer; (void)old_fingerprint;
    return rdp_verify(instance, host, port, common_name, subject, issuer, fingerprint, flags);
}

cmr_rdp* cmr_rdp_new(const char* host, int port, const char* username, const char* domain, const char* password,
                     int width, int height, const char* config_dir, cmr_sink sink) {
    if (!config_dir || !*config_dir) return NULL;
    cmr_rdp* s = calloc(1, sizeof *s);
    if (!s) return NULL;
    s->sink = sink;
    queue_init(&s->input);
    s->wake = CreateEvent(NULL, TRUE, FALSE, NULL);
    freerdp* instance = freerdp_new();
    if (!instance || !s->wake) { if (instance) freerdp_free(instance); free(s); return NULL; }
    instance->ContextSize = sizeof(cmr_rdp_context);
    instance->PreConnect = rdp_pre_connect;
    instance->PostConnect = rdp_post_connect;
    instance->PostDisconnect = rdp_post_disconnect;
    instance->VerifyCertificateEx = rdp_verify;
    instance->VerifyChangedCertificateEx = rdp_verify_changed;
    if (!freerdp_context_new(instance)) { freerdp_free(instance); CloseHandle(s->wake); free(s); return NULL; }
    ((cmr_rdp_context*)instance->context)->session = s;
    s->instance = instance;
    rdpSettings* settings = instance->context->settings;
    /* Same baseline as RdpWorker::run for the legacy (non-GFX) path. */
    if (!freerdp_settings_set_string(settings, FreeRDP_ConfigPath, config_dir) ||
        !freerdp_settings_set_string(settings, FreeRDP_ServerHostname, host) ||
        !freerdp_settings_set_uint32(settings, FreeRDP_ServerPort, (UINT32)port) ||
        !freerdp_settings_set_string(settings, FreeRDP_Username, username) ||
        !freerdp_settings_set_string(settings, FreeRDP_Domain, domain && *domain ? domain : NULL) ||
        !freerdp_settings_set_string(settings, FreeRDP_Password, password) ||
        !freerdp_settings_set_uint32(settings, FreeRDP_DesktopWidth, (UINT32)width) ||
        !freerdp_settings_set_uint32(settings, FreeRDP_DesktopHeight, (UINT32)height) ||
        !freerdp_settings_set_uint32(settings, FreeRDP_ColorDepth, 32) ||
        !freerdp_settings_set_uint32(settings, FreeRDP_KeyboardLayout, 0x0409) ||
        !freerdp_settings_set_uint32(settings, FreeRDP_TcpConnectTimeout, 5000) ||
        !freerdp_settings_set_bool(settings, FreeRDP_SoftwareGdi, TRUE) ||
        !freerdp_settings_set_bool(settings, FreeRDP_NetworkAutoDetect, FALSE) ||
        !freerdp_settings_set_bool(settings, FreeRDP_SupportHeartbeatPdu, FALSE) ||
        !freerdp_settings_set_bool(settings, FreeRDP_SupportMultitransport, FALSE) ||
        !freerdp_settings_set_bool(settings, FreeRDP_SupportGraphicsPipeline, FALSE) ||
        !freerdp_settings_set_bool(settings, FreeRDP_DeviceRedirection, FALSE)) {
        cmr_rdp_free(s);
        return NULL;
    }
    return s;
}

int cmr_rdp_run(cmr_rdp* s) {
    freerdp* instance = s->instance;
    if (s->sink.state) s->sink.state(s->sink.user, CMR_CONNECTING, "Connecting");
    if (!freerdp_connect(instance)) {
        if (s->sink.state) s->sink.state(s->sink.user, CMR_FAILED, freerdp_get_last_error_name(freerdp_get_last_error(instance->context)));
        return 0;
    }
    cmr_input batch[64];
    while (!s->stopping && !freerdp_shall_disconnect_context(instance->context)) {
        int n;
        while ((n = queue_take(&s->input, batch, 64)) > 0) {
            for (int i = 0; i < n; i++) {
                if (batch[i].kind == INPUT_MOUSE)
                    freerdp_input_send_mouse_event(instance->context->input, (UINT16)batch[i].a, (UINT16)batch[i].b, (UINT16)batch[i].c);
                else
                    freerdp_input_send_keyboard_event_ex(instance->context->input, batch[i].a, FALSE, (UINT32)batch[i].b);
            }
        }
        ResetEvent(s->wake);
        HANDLE events[64];
        DWORD count = freerdp_get_event_handles(instance->context, events, 63);
        if (!count) break;
        events[count] = s->wake;
        DWORD status = WaitForMultipleObjects(count + 1, events, FALSE, 100);
        if (status == WAIT_FAILED) break;
        if (!freerdp_check_event_handles(instance->context)) break;
    }
    freerdp_disconnect(instance);
    if (s->sink.state) s->sink.state(s->sink.user, CMR_DISCONNECTED, "Disconnected");
    return 1;
}

void cmr_rdp_stop(cmr_rdp* s) {
    s->stopping = 1;
    if (s->instance && s->instance->context) freerdp_abort_connect_context(s->instance->context);
    SetEvent(s->wake);
}

void cmr_rdp_mouse(cmr_rdp* s, uint16_t flags, uint16_t x, uint16_t y) {
    if (queue_push(&s->input, (cmr_input){INPUT_MOUSE, flags, x, y})) SetEvent(s->wake);
}

void cmr_rdp_key(cmr_rdp* s, int down, uint16_t scancode) {
    if (queue_push(&s->input, (cmr_input){INPUT_KEY, down, scancode, 0})) SetEvent(s->wake);
}

void cmr_rdp_free(cmr_rdp* s) {
    if (!s) return;
    if (s->instance) { freerdp_context_free(s->instance); freerdp_free(s->instance); }
    if (s->wake) CloseHandle(s->wake);
    free(s);
}

/* ---- VNC ---------------------------------------------------------------- */

struct cmr_vnc {
    rfbClient* client;
    cmr_sink sink;
    cmr_queue input;
    char* password;
    volatile int stopping;
};

static int vnc_tag;

static cmr_vnc* vnc_of(rfbClient* client) { return (cmr_vnc*)rfbClientGetClientData(client, &vnc_tag); }

static char* vnc_password(rfbClient* client) {
    cmr_vnc* s = vnc_of(client);
    return strdup(s->password ? s->password : ""); /* LibVNCClient frees it */
}

static void vnc_update(rfbClient* client, int x, int y, int w, int h) {
    cmr_vnc* s = vnc_of(client);
    if (s->stopping || !s->sink.frame || !client->frameBuffer) return;
    s->sink.frame(s->sink.user, client->frameBuffer, client->width, client->height, client->width * 4, x, y, w, h);
}

cmr_vnc* cmr_vnc_new(const char* host, int port, const char* password, cmr_sink sink) {
    cmr_vnc* s = calloc(1, sizeof *s);
    if (!s) return NULL;
    s->sink = sink;
    queue_init(&s->input);
    s->password = password ? strdup(password) : NULL;
    /* 8 bits per sample, 3 samples, 4 bytes per pixel. */
    rfbClient* client = rfbGetClient(8, 3, 4);
    if (!client) { free(s->password); free(s); return NULL; }
    /* BGRA in memory, which is what GPUI's RenderImage expects. */
    client->format.redShift = 16; client->format.greenShift = 8; client->format.blueShift = 0;
    /* VncWorker's session settings: lossless encodings only (no JPEG), the same
       preference order and compression level, a shared desktop, and the cursor sent
       as a shape instead of being drawn into the framebuffer. */
    client->appData.shareDesktop = TRUE; client->appData.useRemoteCursor = TRUE; client->appData.enableJPEG = FALSE;
    client->appData.encodingsString = "zrle tight trle copyrect hextile zlib raw";
    client->appData.compressLevel = 6;
    client->GetPassword = vnc_password;
    client->GotFrameBufferUpdate = vnc_update;
    client->serverHost = strdup(host);
    client->serverPort = port;
    rfbClientSetClientData(client, &vnc_tag, s);
    s->client = client;
    return s;
}

int cmr_vnc_run(cmr_vnc* s) {
    rfbClient* client = s->client;
    if (s->sink.state) s->sink.state(s->sink.user, CMR_CONNECTING, "Connecting");
    int argc = 0;
    if (!rfbInitClient(client, &argc, NULL)) {
        s->client = NULL; /* rfbInitClient frees the client on failure */
        if (s->sink.state) s->sink.state(s->sink.user, CMR_FAILED, "VNC connection failed");
        return 0;
    }
    if (s->sink.state) s->sink.state(s->sink.user, CMR_CONNECTED, "VNC connected");
    cmr_input batch[64];
    while (!s->stopping) {
        int n;
        while ((n = queue_take(&s->input, batch, 64)) > 0) {
            for (int i = 0; i < n; i++) {
                if (batch[i].kind == INPUT_MOUSE) SendPointerEvent(client, batch[i].a, batch[i].b, batch[i].c);
                else SendKeyEvent(client, (uint32_t)batch[i].b, batch[i].a ? TRUE : FALSE);
            }
        }
        int ready = WaitForMessage(client, 4000); /* microseconds: keeps input latency low */
        if (ready < 0) break;
        if (ready > 0 && !HandleRFBServerMessage(client)) break;
    }
    if (s->sink.state) s->sink.state(s->sink.user, CMR_DISCONNECTED, "Disconnected");
    return 1;
}

void cmr_vnc_stop(cmr_vnc* s) { s->stopping = 1; }

void cmr_vnc_pointer(cmr_vnc* s, int x, int y, int buttons) { queue_push(&s->input, (cmr_input){INPUT_MOUSE, x, y, buttons}); }

void cmr_vnc_key(cmr_vnc* s, int down, uint32_t keysym) { queue_push(&s->input, (cmr_input){INPUT_KEY, down, (int)keysym, 0}); }

void cmr_vnc_free(cmr_vnc* s) {
    if (!s) return;
    if (s->client) rfbClientCleanup(s->client);
    if (s->password) { memset(s->password, 0, strlen(s->password)); free(s->password); }
    free(s);
}
