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

enum { CMR_CONNECTING = 0, CMR_CONNECTED = 1, CMR_DISCONNECTED = 2, CMR_FAILED = 3 };

typedef struct cmr_sink {
    void* user;
    /* Called on the session thread after each paint batch. `data` is the whole
     * BGRA framebuffer (`stride` bytes per row), valid only during the call;
     * (x, y, w, h) is the damaged rectangle. */
    void (*frame)(void* user, const uint8_t* data, int width, int height, int stride, int x, int y, int w, int h);
    void (*state)(void* user, int state, const char* message);
} cmr_sink;

typedef struct cmr_rdp cmr_rdp;
/* config_dir: FreeRDP's own state (certificate store); like Qt, <app data>/freerdp.
 * Required, so FreeRDP never falls back to the user's ~/.config/freerdp. */
cmr_rdp* cmr_rdp_new(const char* host, int port, const char* username, const char* domain, const char* password,
                     int width, int height, const char* config_dir, cmr_sink sink);
int cmr_rdp_run(cmr_rdp* session);
void cmr_rdp_stop(cmr_rdp* session);
/* FreeRDP PTR_FLAGS_* and desktop coordinates. */
void cmr_rdp_mouse(cmr_rdp* session, uint16_t flags, uint16_t x, uint16_t y);
/* Scancode with KBDEXT (0x100) for extended keys. */
void cmr_rdp_key(cmr_rdp* session, int down, uint16_t scancode);
void cmr_rdp_free(cmr_rdp* session);

typedef struct cmr_vnc cmr_vnc;
cmr_vnc* cmr_vnc_new(const char* host, int port, const char* password, cmr_sink sink);
int cmr_vnc_run(cmr_vnc* session);
void cmr_vnc_stop(cmr_vnc* session);
/* RFB button mask (bit 0 left, 1 middle, 2 right, 3/4 wheel). */
void cmr_vnc_pointer(cmr_vnc* session, int x, int y, int buttons);
void cmr_vnc_key(cmr_vnc* session, int down, uint32_t keysym);
void cmr_vnc_free(cmr_vnc* session);

#ifdef __cplusplus
}
#endif
#endif
