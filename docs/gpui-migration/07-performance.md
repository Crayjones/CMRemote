# Phase 7 — Release-build performance

Qt and GPUI release builds measured on the same machine, the same data and the same loopback fixtures:

```
python3 scripts/env.py cmake -S . -B build/macos/app-release -G Ninja -DCMAKE_BUILD_TYPE=Release \
    -DRM_WITH_RDP=ON -DRM_PARITY_DRIVER=ON -DRM_BUILD_TESTS=OFF
python3 scripts/project.py build --release                     # Qt, -O3
gpui/cargo.sh build --release -p cmremote-gpui                 # → build/bench/gpui/cmremote-gpui-production
gpui/cargo.sh build --release -p cmremote-gpui --features parity   # → build/bench/gpui/cmremote-gpui-parity
python3 tools/parity/fixtures.py up
.dev/parity-venv/bin/python tools/parity/bench.py --runs 10
```

Raw results: `phase7/report.json`. Machine: Apple M5, 16 GB, macOS 27.0.

## Method

| Measurement | Build | How |
|---|---|---|
| Startup | Production (`RemoteManager.app`, `cmremote-gpui`) | `startwatch` launches the bundle through NSWorkspace without activating it (as `open -g`). It reports the time until the 1129 × 603 main window is on screen. 10 measured runs per app, alternating Qt and GPUI. The first launch after a build is reported separately. |
| Idle | Production | After 10 s, resident memory (`ps`) and physical footprint (`footprint`, Activity Monitor's "Memory"). CPU averaged over the next 30 s. Non-system code images mapped by the process (`lsof`). |
| Sessions | Driven builds (Qt production `MainWindow` plus the parity driver, and GPUI with `--features parity --show`) | One launch per app runs three workloads in turn: SSH, VNC and RDP. Credentials are entered through each app's own prompt path. Each run starts on a freshly created VNC fixture. |
| SSH flood | | `seq 1 200000; echo FLOOD-42` (about 1.3 MB). Time and client CPU until the marker is on screen. Median of 3. |
| VNC | | 10 s of a static desktop, then 10 s with an xterm on the remote desktop printing continuously. |
| RDP | | 10 s connected to the xrdp fixture's static desktop. |

Data is isolated under `/Users/Shared/cmremote-parity/bench`. Auto-update is off. No app was activated in any run (`activated: false` throughout).

## Results

### Startup and footprint (production builds)

| | Qt 6.12 | GPUI | GPUI vs Qt |
|---|---|---|---|
| Window on screen, median of 10 (min–max) | 332 ms (322–390) | **219 ms** (208–243) | −34% |
| First launch after a build | 680 ms | 671 ms | ≈ |
| Idle physical footprint | 126.6 MB | **54.7 MB** | −57% |
| Idle resident memory | 143.1 MB | 105.3 MB | −26% |
| Idle CPU (30 s average) | 0.47% | **0.03%** | |
| Non-system code loaded | 81.1 MB in 14 images (Qt frameworks and plugins, FreeRDP, OpenSSL) | **36.2 MB** in 6 images | −55% |
| Main executable | 22.4 MB | 27.2 MB | +21% (GPUI is linked statically into the executable) |

The Qt release bundle in the build tree loads its Qt frameworks from the development prefix. "Non-system code loaded" is therefore the fair measure of what a self-contained bundle must ship. A packaged Qt app also carries plugins and frameworks it doesn't load.

### Sessions (window behind the user's windows)

| | Qt | GPUI | GPUI vs Qt |
|---|---|---|---|
| SSH flood, 200,000 lines: wall time | 0.79 s | **0.54 s** | −32% |
| SSH flood: client CPU | 0.82 s | **0.55 s** | −33% |
| Memory after the SSH flood (footprint) | 244 MB | **122 MB** | −50% |
| VNC connected, static desktop: CPU | 0.7% | 0.3% | |
| RDP connected, static desktop: CPU | 4.6% | 3.9% | ≈ |
| Footprint with an RDP session | 252 MB | **111 MB** | −56% |

Caveats:
- **SSH.** The GPUI terminal keeps no scrollback, while Qt's `TerminalScreen` stores the 200,000 lines it scrolled past. Part of the time and memory gap comes from that missing work (see `06-functional.md`).
- **Desktop sizes differ.** Qt's VNC session resizes the remote desktop to its panel (896 × 546). Qt's RDP session opens at the panel size (897 × 530). GPUI renders the server's own size (VNC 1280 × 800, RDP 1024 × 768), because dynamic resize isn't ported. GPUI therefore processes 1.5–2× more pixels per update.

### Frame rate: not measured

Neither app draws a window that is fully covered by other windows:
- GPUI stops its display link when the window is occluded.
- Qt stops exposing an occluded window.

Behind the user's windows, the presented frame rate depends on how much of the window happens to be visible, so it isn't a comparison. The two runs show this:

| VNC under load | Qt | GPUI |
|---|---|---|
| Run 1 (before the VNC encoding fix) | 57 updates/s presented, 6.1% CPU (896 × 546) | 212 updates/s received, 48 presented, 20.7% CPU (1280 × 800) |
| Run 2 (`phase7/report.json`) | 58 updates/s presented, 7.0% CPU | 231 updates/s received, 0 presented (covered), 0.7% CPU |

What the runs do show:
- **Decoding is cheap in GPUI.** In run 2, 231 updates per second cost 0.7% CPU while the window was covered.
- **Drawing is where GPUI's cost goes.** In run 1, presenting 48 whole frames per second at 1280 × 800 cost about 20%. Qt uploads only damaged rectangles of a smaller desktop.
- **The update counters measure different things.** Qt counts frames handed to its view after coalescing. GPUI counts protocol updates.

These are signs, not measurements. A fair comparison needs both windows uncovered for about one minute per app. `bench.py --visible` does that by floating the window above all others; it never activates the app. It covers the screen, so it runs only when scheduled with the user. **Open item.**

For reference, the Phase 3 prototype (debug build, uncovered window) measured GPUI at 58 fps on a 1280 × 800 VNC desktop, at 0.40 ms of UI-thread time per frame for a whole-frame upload.

## Rendering architecture compared

| | Qt `DesktopView` (QRhiWidget) | GPUI `RemoteDesktopView` |
|---|---|---|
| GPU resource | One persistent `BGRA8` texture per session | A new `RenderImage` per presented frame, in GPUI's sprite atlas. The previous image is retired. |
| Upload per frame | Only damaged rectangles (`setDestinationTopLeft`). The whole frame only after a resize. | The whole frame, always |
| Pixel format | BGRA, exact | BGRA, exact |
| Platforms | Metal, Direct3D, Vulkan and OpenGL through QRhi | Metal (macOS), DirectX 11 (Windows) and wgpu (Linux) through GPUI |

GPUI's public API has no partially updatable texture. `surface()` is not an alternative, for two reasons:
- It accepts only 4:2:0 YUV video frames, which would blur remote text (03-architecture L1).
- It is implemented only on macOS. On Windows, `draw_surfaces` is an empty function; on Linux, surfaces are ignored.

Ways to bring upload cost to Qt's level:
1. **Dirty tiles.** One image per 256 px tile, re-uploading only damaged tiles. Public API, all platforms.
2. **A small GPUI patch adding an updatable texture.** It would need maintaining across `gpui-pre` updates unless accepted upstream.

Whole-frame upload is about 4 MB per frame at 1280 × 800 and about 33 MB at 4K. That makes large desktops the case to measure before deciding.

## Corrections to earlier phases

- **03-architecture L2** said Qt keeps painting a covered window. Phase 7 shows Qt also stops presenting when its window is covered. The real difference is GPUI's 30 fps cap in inactive windows (L3).
- **L3's mitigation** (`inactive_frame_interval: None`, `low_power_frame_interval: None`) had been applied only to the prototype window. It is now set on the main window, which hosts the sessions.
- **The VNC fixture** keeps the last client-requested desktop size, and restarting its container leaves stale X locks that stop Xvnc from starting. `bench.py` recreates the container before each app's run (`fixtures.recreate`).
