# FreeRDP 3.32.1 integration contract

All declarations below were read from the [3.32.1 source](https://github.com/FreeRDP/FreeRDP/tree/3.32.1). `dependencies.lock.json` records the release archive's SHA-256; `scripts/verify-dependencies.py` checks it and the symbols. This is API verification, not evidence that a live server accepted every operation.

## Context, event loop and channels

[`include/freerdp/freerdp.h`](https://github.com/FreeRDP/FreeRDP/blob/3.32.1/include/freerdp/freerdp.h):

```c
freerdp* freerdp_new(void);
BOOL freerdp_context_new(freerdp* instance);
BOOL freerdp_connect(freerdp* instance);
DWORD freerdp_get_event_handles(rdpContext* context, HANDLE* events, DWORD count);
BOOL freerdp_check_event_handles(rdpContext* context);
BOOL freerdp_abort_connect_context(rdpContext* context);
BOOL freerdp_shall_disconnect_context(const rdpContext* context);
BOOL freerdp_disconnect(freerdp* instance);
BOOL freerdp_disconnect_before_reconnect_context(rdpContext* context);
BOOL freerdp_reconnect(freerdp* instance);
void freerdp_context_free(freerdp* instance);
void freerdp_free(freerdp* instance);
```

Set `ContextSize` before context allocation; an extended context starts with `rdpContext`. `PreConnect`, `PostConnect`, `PostDisconnect`, `LoadChannels`, `VerifyCertificateEx`, and `VerifyChangedCertificateEx` are callbacks. Use the typed `freerdp_settings_set_*` accessors from `settings.h`, not assumed struct offsets.

Register `freerdp_channels_load_static_addin_entry` through `freerdp_register_addin_provider`; set `LoadChannels = freerdp_client_load_channels` ([client/common/client.c](https://github.com/FreeRDP/FreeRDP/blob/3.32.1/client/common/client.c)). Subscribe to `ChannelConnected`/`ChannelDisconnected` on `pubSub`. The event's `pInterface` supplies channel context, whose lifetime ends on disconnect. Never retain that pointer in GUI code.

`WaitForMultipleObjects`/`freerdp_check_event_handles` drive decoding on the worker. An owned manual-reset command event reserves a wait slot and wakes input/resize/authorized clipboard/stop without polling. Queue swap and event reset share the enqueue mutex; bounded drains preserve network fairness. All protocol calls except the documented abort signal remain on that worker. Protect abort against concurrent context destruction and close the command event only after worker join.

## Input

[`include/freerdp/input.h`](https://github.com/FreeRDP/FreeRDP/blob/3.32.1/include/freerdp/input.h):

```c
BOOL freerdp_input_send_keyboard_event_ex(rdpInput* input, BOOL down, BOOL repeat, UINT32 rdp_scancode);
BOOL freerdp_input_send_unicode_keyboard_event(rdpInput* input, UINT16 flags, UINT16 code);
BOOL freerdp_input_send_mouse_event(rdpInput* input, UINT16 flags, UINT16 x, UINT16 y);
BOOL freerdp_input_send_extended_mouse_event(rdpInput* input, UINT16 flags, UINT16 x, UINT16 y);
```

Physical key presses need RDP scancodes and matching releases, including extended keys. Unicode events serve committed text, not shortcuts. Release held keys when focus leaves; modifier/layout/IME behavior needs native tests on each platform. RDP coordinates refer to remote desktop pixels, not device-pixel-ratio-scaled widget coordinates. Wheels encode signed rotation in pointer flags.

## Text clipboard

[`include/freerdp/client/cliprdr.h`](https://github.com/FreeRDP/FreeRDP/blob/3.32.1/include/freerdp/client/cliprdr.h) defines `CliprdrClientContext`; all message types are in [`channels/cliprdr.h`](https://github.com/FreeRDP/FreeRDP/blob/3.32.1/include/freerdp/channels/cliprdr.h).

The channel negotiates even when session sharing is off, so the tab action can enable it without reconnecting. `FreeRDP_ClipboardFeatureMask` enables text and both file directions. FreeRDP 3.32 delivers cliprdr callbacks on its own channel thread while the worker loop also pumps the clipboard, so `ChannelState::clipboardLock` guards every protocol, file-list and download access; it is never held while taking `ChannelState::mutex`.

- On `MonitorReady`, send capabilities with `CB_USE_LONG_FORMAT_NAMES` only. Advertise `CF_UNICODETEXT` only after an authorized local snapshot exists; no initial empty-text offer.
- Acknowledge `ServerFormatList`; request Unicode text only for the authorized focused route. Disabled sessions acknowledge without requesting data.
- Serialize requests: replies have no request ID. Retain the outstanding origin across disable/re-enable, discard obsolete replies, then request the newest pending offer. Failed/malformed responses release the request. An unanswered request has a 15-second monotonic deadline; expiration closes the session rather than misattributing a late reply to a replacement request. This deadline also applies to an outstanding request retained after sharing is disabled.
- File streams: capabilities add `CB_STREAM_FILECLIP_ENABLED | CB_FILECLIP_NO_FILE_PATHS | CB_CAN_LOCK_CLIPDATA | CB_HUGE_FILE_SUPPORT_ENABLED` (the channel keeps only flags the server also sent). Host files are advertised as the registered `FileGroupDescriptorW` (relative names only) beside `CF_UNICODETEXT`; `ServerFileContentsRequest` reads only listed files (`FILECONTENTS_SIZE` or a range of at most 8 MiB), from the current list or one kept by `ServerLockClipboardData`. A server `FileGroupDescriptorW` offer is fetched after any text, serialized with it, and parsed with path-safety checks. When the server sets `CB_CAN_LOCK_CLIPDATA`, the client sends `ClientLockClipboardData` with a fresh `clipDataId` just before the list request and `ClientUnlockClipboardData` when the next offer replaces it (a running download keeps its lock until it ends), and every `ClientFileContentsRequest` carries that `clipDataId`, as FreeRDP's own clients do (Windows servers are untested here). Each list is downloaded at once into a temporary folder whose top-level entries go on the host clipboard. Downloads issue one `ClientFileContentsRequest` at a time with unique stream ids and a 30-second per-block deadline. xrdp does not offer locking and sends `clipDataId` 0 in every FileContents request, so the id is honored only for servers that set `CB_CAN_LOCK_CLIPDATA`; otherwise reads use the current list, as FreeRDP's own client does. xrdp pastes only top-level files (it skips folders and their contents) and reads only the low 32 bits of each size. The fixture xrdp (Ubuntu, no FUSE) verifies remote → host copy only; host → remote paste and drive redirection need a Windows server or a FUSE-enabled xrdp.
- Validate `ServerFormatDataResponse` success, even size, final terminator, Unicode surrogates and the 1 MiB bound before delivering owned text. Reject embedded NUL. LF/CRLF/bare CR normalize to wire CRLF and host LF; the bound applies after expansion.
- Answer `ServerFormatDataRequest` only from a ready, authorized, focused worker snapshot; otherwise return `CB_RESPONSE_FAIL`. No worker calls Qt clipboard APIs.
- One latest owned delivery and one pending GUI notification carry permission/route/host revisions. GUI routing rejects stale permission, replacement routes and newer host text. Source/equality tracking suppresses immediate and delayed echo. Images/HTML and selection clipboard are excluded.

## Remote cursors

[`include/freerdp/graphics.h`](https://github.com/FreeRDP/FreeRDP/blob/3.32.1/include/freerdp/graphics.h) defines the `rdpPointer` prototype. Register client `New`, `Free`, `Set`, `SetNull`, `SetDefault` and `SetPosition` callbacks after GDI initialization, leaving FreeRDP's pointer-cache/update callbacks intact.

`Pointer_Alloc` uses zeroed C storage, so the extension holds an explicitly allocated `QImage*`, not an unconstructed embedded C++ object. The adapter deletes only that image; FreeRDP owns the base and masks. Owned published image values survive pointer replacement/free and context teardown. `freerdp_image_copy_from_pointer_data` converts validated 1/8/16/24/32-bit masks, including palette/alpha/padding/orientation. Raw dimensions are limited to 384×384; hotspots must lie inside the image. Upstream approximates legacy inverted pixels with a checkerboard, rather than exact background inversion.

A bounded latest-value mailbox hands images to the current GUI connection generation. Only the GUI constructs `QPixmap`/`QCursor`, scales size/hotspot using desktop presentation and DPR, and caps physical cursor dimensions at 1024. Hidden/default, letterbox/outside-view restoration and disconnect/reconnect reset are explicit. Server `SetPosition` is acknowledged without moving the global pointer.

## Resize

[`include/freerdp/client/disp.h`](https://github.com/FreeRDP/FreeRDP/blob/3.32.1/include/freerdp/client/disp.h):

```c
typedef UINT (*pcDispCaps)(DispClientContext*, UINT32 MaxNumMonitors,
                         UINT32 MaxMonitorAreaFactorA, UINT32 MaxMonitorAreaFactorB);
typedef UINT (*pcDispSendMonitorLayout)(DispClientContext*, UINT32 NumMonitors,
                                      DISPLAY_CONTROL_MONITOR_LAYOUT* Monitors);
```

Wait for `DisplayControlCaps` before `SendMonitorLayout`. Single-primary-monitor dimensions obey channel limits (width 200–8192, even width; height 200–8192) and server area limits. Debounce resize; if channel unavailable, keep current remote resolution and scale the view. Sizes are remote pixels: with **Full resolution** (`RmFullResolution`: Fit/SmartSize/Fullscreen, and a fixed size with automatic resize, which then connects at the panel's pixels) the panel is multiplied by the screen's device pixel ratio and the view shows the frame at that density (whole-number scales copy pixels, others are filtered). The desktop scale (`RmScaleFactor` 100–500%, or Automatic = density × 100) goes in the client core data (`DesktopScaleFactor`, with `DeviceScaleFactor` 100/140/180 per MS-RDPBCGR) and in every monitor layout; a DPR change re-sends both. The isolated T36 `DesktopResize` calls `resizeRdpLegacyDesktop` using negotiated settings, not requested dimensions. It validates context/GDI/codecs, positive dimensions at most 8192 per axis and at most 16 Mi pixels, then checks `freerdp_client_codecs_reset(codecs, FREERDP_CODEC_PLANAR, width, height)` before `gdi_resize`. Same-size resize is a no-op. Pinned `gdi_resize` flushes EndPaint against the old primary before replacement; reset/resize failure returns FALSE through ordinary worker teardown. Actual allocation failure need not retain a usable primary, so decoding must not continue.

## Frames, cancellation and reconnect

[`include/freerdp/gdi/gdi.h`](https://github.com/FreeRDP/FreeRDP/blob/3.32.1/include/freerdp/gdi/gdi.h) exposes `gdi_init`, `gdi_resize`, `gdi_free`, `primary_buffer`, `width`, `height`, `stride`. [`client/Sample/tf_freerdp.c`](https://github.com/FreeRDP/FreeRDP/blob/3.32.1/client/Sample/tf_freerdp.c) demonstrates `BeginPaint`, `EndPaint`, `DesktopResize` callbacks.

The software GDI applies *every* incremental update in order. Only then may presentation be coalesced. `DesktopUpdateAccumulator` copies dirty tiles into owned RGB32 patches inside the synchronized producer callback; no queued image or Rust slice aliases GDI memory. Replacing overlapping tiles never discards disjoint damage. Initialization, geometry changes and bounded-backlog recovery use a full snapshot. GFX mapped-surface damage is unioned across the completed flush before capture. The GUI applies batches to its retained desktop and uses owned QRhi partial uploads; resource recreation requires a full upload. Frame publication carries session identity and geometry/revision stamps; old-session updates never reach a reopened tab. `takeFrame()` is a compatibility adapter, not the production SessionPane path.

Shutdown: mark stopping → signal `freerdp_abort_connect_context` under a lifetime lock → worker exits its event loop → disconnect → clear channel pointers → free GDI/context/instance on worker → join worker before destroying its UI owner. Cancel does not free context from GUI thread. Pending immutable frames remain valid after teardown. Reconnect uses a new context and session ID, avoiding stale channels and frames; it does not claim transparent automatic recovery.

Certificate policy follows the profile's Server Authentication (I.rdpsecurity, V100). `IgnoreCertificate` is set only for "Always connect", which bypasses verification without a warning banner. Otherwise FreeRDP accepts CA-valid certificates and those already in its known_hosts store under the app's `freerdp` config directory, and calls `VerifyCertificateEx`/`VerifyChangedCertificateEx` for the rest. The callbacks receive the certificate and its chain as PEM (`CertificateCallbackPreferPEM`). A certificate is accepted when the user chose to always trust it for that host and port, or when it verifies against the platform's trust store or an imported authority (`verifyVncCertificate`). For any other certificate, "Ask if authentication fails" (`server_auth=warn`, default) emits `certificateReviewRequired` and waits for `answerCertificate` or `stop()`, before any credential is sent; "Don't connect" (`required`) returns 0 without asking. The callbacks only ever return 0 or 2, so FreeRDP writes nothing to its known_hosts store: **Always trust** is saved in CMRemote's `vnc-certificates.json`. Existing known_hosts entries remain honored, and one that no longer matches is shown as the previously trusted certificate. An approved certificate is not asked about again within the same connection, although FreeRDP may open several TLS connections to one gateway. Server and gateway certificates use the same callback policy.

Security Protocol maps to exclusive `RdpSecurity`/`TlsSecurity`/`NlaSecurity`/`ExtSecurity` flags; Automatic keeps FreeRDP's negotiation and Use CredSSP = No clears NLA/Extended NLA. There is no retry with a weaker mode. `AuthenticateEx` answers FreeRDP credential requests (missing server credentials, separate gateway credentials) with a session-only prompt. `SupportHeartbeatPdu` and `NetworkAutoDetect` are enabled after `freerdp_client_load_channels`: set earlier, the client loader would require the unbuilt `rdpdr` channel. KDE KRdp sends message-channel auto-detect PDUs during connection and continuously once active; without the channel capability exchange fails, and without `NetworkAutoDetect` FreeRDP fails the session on the first RTT request (B38). Failures report `freerdp_get_last_error_name` plus a hint. Passwords stay in transient memory, never profile JSON or diagnostics. FreeRDP trust/config directories must follow development-mode containment.

Audio: the profile's Sounds value sets `AudioPlayback` ("Bring to this computer") or `RemoteConsoleAudio` ("Leave at remote computer"). With `AudioPlayback`, `freerdp_client_load_channels` adds `rdpsnd` (static and dynamic) and registers `rdpdr`; the bundled macOS FreeRDP builds `rdpsnd` with the CoreAudio (`mac`) subsystem. Every platform builds `rdpdr` with only the `drive` device (no printer/serial/parallel/smartcard), plus `rdpsnd`, because FreeRDP loads `rdpsnd` whenever `rdpdr` is registered; outside macOS `rdpsnd` has only its silent `fake` subsystem and `rdpAudioPlaybackAvailable()` stays false.

Shared folder: `applyRdpSharedFolder` adds one `RDPDR_DTYP_FILESYSTEM` device (name = folder name, path = the absolute folder) and sets `DeviceRedirection`. It never sets `RedirectDrives` or `RedirectHomeDrive`, which would make the client loader add every mounted volume or the home folder. With no folder, `DeviceRedirection` stays off.
