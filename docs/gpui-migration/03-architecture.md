# Phase 3 — Architecture and rendering prototype

## Decision summary

| Area | Decision |
|---|---|
| UI framework | GPUI via **GPUI Kit 0.11.0** (pins `gpui-pre =0.3.14`), Rust 1.99.0 (the project toolchain). Separate Cargo workspace `gpui/` so the Qt build (`Cargo.toml`, `scripts/project.py`) is untouched. |
| Profiles, inheritance, SSH | Link the existing Rust `core` crate directly (no cxx needed from Rust). |
| RDP | **Keep FreeRDP 3.32.1.** Called through a C ABI shim (`gpui/crates/remote-protocols/shim`). |
| VNC | **Keep LibVNCClient 0.9.15** through the same shim. |
| SSH terminal | Keep russh (`core`) and libvterm (C API, from Rust). |
| XML, crypto, persistence | Port the Qt-coupled C++ (`ConnectionXml`, `ConnectionCrypto`, `DocumentStore`, `AtomicFile`) to Qt-free C++ behind a C ABI, or to Rust. The file format and its test vectors stay identical. Not started. |
| Styling | All visual values come from one CMRemote token module that mirrors `design-tokens.json`. GPUI Kit's default theme is not used for appearance. |

No protocol library is replaced. The shim is the integration boundary the brief asks for:
protocol code stays in C/C++, and Rust owns only threading, framebuffer hand-off and the UI.

## Boundary

```
gpui/crates/
  app/               shell: windows, menus, parity driver, prototype entry point
  remote-protocols/  no UI. Session { start, pointer, key, framebuffer }, keys::lookup
     shim/remote_shim.{h,c}   C ABI over FreeRDP (freerdp_new → gdi_init BGRA32 → EndPaint)
                              and LibVNCClient (rfbGetClient → GotFrameBufferUpdate)
  remote-view/       GPUI view: framebuffer → RenderImage, contain-fit, pointer/keyboard
```

Threading matches `RdpWorker`. Each session runs its protocol loop on its own thread. Input is queued
and sent from that thread (RDP: a WinPR event wakes `WaitForMultipleObjects`; VNC: a 4 ms
`WaitForMessage` poll). Damage is copied into a shared framebuffer. The UI gets one coalesced wake-up per
batch and turns the newest pixels into a `RenderImage` at most once per painted frame. The previous image
is retired from the sprite atlas (`Window::drop_image`), so memory doesn't grow.

### How the remaining `RdpWorker` features move

The prototype covers connect, GDI framebuffer, pointer and keyboard. The rest of `RdpWorker.cpp`
(about 740 lines) and its helpers are Qt-coupled only through `QThread`/`QImage`/`QByteArray`/`QString`
and signals. Plan: move that code into the shim (C++ compiled by `cc`) with the Qt types replaced by `std`
equivalents, keeping the FreeRDP call sequences **verbatim**. That covers the certificate policy
(warn / don't connect / always), credentials prompts (`AuthenticateEx`), GFX/AVC420/444 with OpenH264,
DISP dynamic resize, server cursors, CLIPRDR text and files, drive redirection and gateway. The existing
Qt unit tests for those helpers (`rdp_security`, `rdp_resize`, `rdp_cursor`, `rdp_graphics`,
`rdp_input_queue`, `session_clipboard`) become the shim's tests.

## Prototype results (macOS 27, Apple silicon, Retina 2×, Debug build)

Prototype: `cmremote-gpui prototype rdp|vnc …` against the repository's own fixtures
(`Dockerfile` targets `rdp-fixture` = xrdp, `vnc-fixture` = TigerVNC), on loopback.

| | VNC (TigerVNC, VncAuth, 1280×800) | RDP (xrdp, 1280×800, 32 bpp, legacy GDI) |
|---|---|---|
| Connects, renders desktop, correct colors | yes | yes |
| Protocol updates received (10–14 s) | 5,873 | 1,078 |
| Presented frames | 359 | 313 |
| Presentation rate, last second | **58 fps** | 24 fps (rate of server updates; see below) |
| UI cost per presented frame (pixel copy + `RenderImage`) | 0.40 ms | 1.17 ms |
| Protocol-thread damage copy, total | 776 ms / 117 MB | 3,084 ms / 552 MB |

Screenshots: `docs/gpui-migration/prototype/vnc.png`, `rdp.png`.

Interpretation: GPUI keeps up at display rate for a 1280×800 desktop with whole-frame uploads, using
about 1 ms of main-thread time per frame. The xrdp fixture repaints its whole static screen many times
per second. Qt's numbers under the same workload are a Phase 7 comparison item. Whole-frame upload cost
grows with area: a 4K desktop is about 33 MB per frame. If Phase 7 shows a regression there, the planned
mitigation is **dirty tiles**: one `RenderImage` per 256 px tile, re-uploading only damaged tiles,
with a 1 px gutter so fitted scaling shows no seams.

Pointer mapping and letterboxing are unit-tested (`remote-view` tests: corners, center, letterbox clamp,
exact 1:1). End-to-end input (typing and clicking in the fixture) is a Phase 6 item.

## Framework limitations found

Each item is verified in the pinned sources (`gpui-pre 0.3.14`, `gpui-component 0.11.0`).

| # | Limitation | Effect on parity | Mitigation |
|---|---|---|---|
| L1 | **Surfaces accept only `420YpCbCr8BiPlanarFullRange`** (`metal_renderer.rs`). | The zero-copy `CVPixelBuffer` path would subsample chroma and blur remote text. | Use BGRA `RenderImage`s (exact pixels). Dirty tiles if large desktops need it. |
| L2 | **Rendering stops while a window is occluded** (display link stopped in `windowDidChangeOcclusionState`). Qt keeps painting. | Behavior differs: a covered window doesn't repaint until revealed. Remote sessions keep receiving and are current when uncovered. Not user-visible. | Parity captures render offscreen with the real Metal renderer (`Window::draw` + `render_to_image`, parity-only `test-support` feature). |
| L3 | **Inactive and Low Power Mode windows are capped at about 30 fps by default.** | A session in a background window would show half the frame rate of Qt. | Session windows set `inactive_frame_interval: None`, `low_power_frame_interval: None`. |
| L4 | **Key events have no physical key code or scancode**, only the layout-translated `key`/`key_char`. Modifiers arrive as `ModifiersChangedEvent` without left/right. Numpad keys aren't distinguished. | Qt maps native key codes to scancodes (physical position, ISO swap). Name-based mapping matches only on US/ANSI keyboards, and can't send right-side modifiers or keypad keys. | Platform key hook while a session has focus: a local `NSEvent` monitor on macOS (raw `keyCode`), raw input on Windows, evdev/XKB keycodes on Linux, reusing the Qt tables. macOS now reads `[NSApp currentEvent]` during dispatch instead of a monitor (`remote-view/src/input.rs`). |
| L5 | **No custom or hidden cursor**: `CursorStyle` is a fixed set of 15 system cursors. | RDP and VNC server-supplied bitmap cursors (`RdpCursor`) can't be shown. | Platform cursor hook (`NSCursor` from bitmap on macOS, `HCURSOR`, X11/Wayland cursors) while the pointer is over the desktop. |
| L6 | **Docking**: GPUI has none. gpui-component ships `dock` (DockArea, TabPanel, about 3.8k lines). | ADS features (tear-out to new OS windows, auto-hide side bars, focus-highlighted title bars, drop previews, VS-style tab strips) must match exactly. | Evaluate gpui-component `dock` customization first. Otherwise a custom dock module. The largest single UI work item. |
| L7 | **Property grid**: no equivalent to `QtTreePropertyBrowser`. | Config pane must be custom. | Custom grid component (categories, bold local values, inline editors). |
| L8 | **Context menus**: GPUI Kit's `PopupMenu` draws in-window. `native_menu` is OS-native. Qt's menus are Qt/Fusion-drawn popup windows. | Neither stock option looks like Qt's menus. | Custom menu drawn in a `WindowKind::AnchoredPopup` window (separate native window, like Qt). |
| L9 | **`image` crate isn't re-exported** although `RenderImage::new` takes `image::Frame`. | None. | Direct dependency pinned to GPUI's resolved version (`=0.25.10`). |
| L10 | **Accessibility**: GPUI's AX tree is minimal next to Qt's. | Screen-reader parity is limited. Also, the parity tooling can't read GPUI geometry through AX. | Pixel comparison for geometry. Track GPUI AX support upstream. |
| L11 | GPUI Kit's design rules forbid raw `px`/hex in application UI and assume rem-based zoom. | Qt is pixel-based with no zoom. Exact metrics need literal values. | All literals live in the CMRemote token module, the guide's sanctioned exception. Rem size pinned to 13 px (Qt UI font), so no zoom is introduced. |

## Data isolation

The protocol shim requires an explicit FreeRDP config directory (Qt: `<app data>/freerdp`). Without it,
FreeRDP falls back to `~/.config/freerdp`. The first prototype run read that directory; nothing was written
there. The fix makes the path mandatory. The prototype uses `/Users/Shared/cmremote-parity/prototype`, and
parity runs use `/Users/Shared/cmremote-parity/data`.

## Go / no-go

**Go**, with conditions. GPUI renders RDP and VNC desktops correctly and at display rate through the unchanged
protocol libraries. L1–L3 have working mitigations. L4 and L5 need small platform-specific hooks outside
GPUI; they're feasible but must exist before keyboard and cursor parity can be claimed. L6–L8 are
build-it-ourselves work, not blockers.
