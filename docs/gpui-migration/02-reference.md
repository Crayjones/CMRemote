# Phase 2 — Reference collection

Reference screenshots of the Qt application are in [`reference/qt/`](reference/qt/). Each has a JSON
sidecar recording platform, backing scale, window bounds (points), theme, requested size, the steps
that produced the state, masks and whether the app was frontmost.

## How captures are made

```
tools/parity/
  scenarios.json          the deterministic states (shared by both implementations)
  capture.py              launches an app in the background, drives it, captures its windows
  qt-driver/parity_driver.cpp   Qt reference driver (opt-in CMake target qt_parity_driver)
  wincap.swift            ScreenCaptureKit capture of exactly one window (no children, no shadow)
  windows.swift           window list (id, pid, bounds, layer)
  axctl.swift             background-safe AX: dump geometry, resize, move, select, press
  compare.py              pixel diff, metrics and heat maps (Phase 5)
  extract_ui.py           Designer inventory, palette and stylesheet extraction (Phase 1)
  fixtures/confCons.xml   sanitized connection file (*.example.test, 192.0.2.10)
  requirements.txt        numpy 2.0.2, Pillow 11.3.0, opencv-python-headless 4.10.0.84
```

```sh
# once
python3 scripts/env.py cmake -S . -B build/macos/app -DRM_PARITY_DRIVER=ON
python3 scripts/env.py cmake --build build/macos/app --target qt_parity_driver
/usr/bin/python3 -m venv .dev/parity-venv && .dev/parity-venv/bin/pip install -r tools/parity/requirements.txt

# every time
.dev/parity-venv/bin/python tools/parity/capture.py qt     # → build/parity/captures/qt/
```

The Qt driver links the production `rm_frontend` library and builds `MainWindow` exactly as
`app/main.cpp` does. It is a separate, opt-in executable; the shipped app is unchanged. It listens on a
local socket for scenario commands (`wait-ready`, `size`, `select`, `expand`, `action`, `menu`,
`close-popups`, `windows`, `quit`). The GPUI app implements the same protocol behind `--parity`.

### Determinism

| Source of variation | Control |
|---|---|
| User data, prior state | Fresh isolated data directory per scenario: `/Users/Shared/cmremote-parity/data` (neutral path, so screenshots contain no personal path), fixture copied in, `preferences.json` seeded with the theme |
| Network | No connections are made; `openh264: false` stops the first-launch codec download |
| Async document load | `wait-ready` waits for the populated tree, then 0.5 s settle |
| Caret blink | `QApplication::setCursorFlashTime(0)` in the driver; GPUI parity mode also draws a solid caret |
| Wall-clock text (Notifications) | Scenario `masks` exclude the date label, first row and the splitter its width moves |
| Window activation | Captured inactive (background launch). `active` is recorded; compare flags mismatches |
| Focus stealing / disruption | `open -g`, no synthetic input, capture via ScreenCaptureKit (works while covered) |

**Run-to-run result:** two full Qt runs compared with `compare.py` are bit-identical in **16/16**
scenarios (exact 100.00 %, SSIM 1.0000) once masks apply. Any difference against GPUI is therefore real.

## Captured states

| Scenario | State | Theme | Size (pt) |
|---|---|---|---|
| main-default | startup layout, file root selected | light, dark | 1129 × 603 |
| main-folder-expanded | Production expanded, rdp-01 selected (RDP Config) | light, dark | 1129 × 603 |
| main-folder-selected | folder Config | light | 1129 × 603 |
| main-ssh-selected | SSH Config | light | 1129 × 603 |
| main-vnc-selected | VNC Config | light | 1129 × 603 |
| main-notifications | Notifications pane open | light, dark | 1129 × 603 |
| main-small | minimum size | light | 640 × 480 |
| main-large | large window, rdp-01 selected | light | 1600 × 1000 |
| menu-tree-connection | connection context menu (composited at screen position) | light, dark | 1129 × 603 |
| menu-tree-root | file-root context menu | light | 1129 × 603 |
| dialog-options | Settings dialog, Appearance page | light, dark | 831 × 738 |
| dialog-options-panels / -rdp / -updates | Settings dialog, Tabs & Panels, Remote Desktop and Updates pages | light | 831 × 738 |

**Dialogs are captured with `grab`.** Qt opens Settings window-modal, and macOS shows it as a sheet.
On macOS 27, ScreenCaptureKit returns a sheet window scaled to about 73 % and composited with its
parent, so the first `dialog-options` references could not be compared pixel for pixel. Dialog
scenarios now use `"capture": "grab"`: the driver saves `QWidget::grab()` of the dialog (its own
pixels at 2×, without window chrome), and the GPUI app renders its dialog window offscreen the same
way. The `dialog-options-*` references were re-captured with this method in milestone 4b.

Platform for all: macOS 27.0, Apple silicon, built-in Retina display at 2× backing scale.

## Not yet captured

These need either foreground interaction (a brief disruption, batched with `--foreground`) or the
protocol fixtures (Docker/OrbStack):

* Native menu bar menus (File/View/Tools/Help install only while the app is frontmost). The text is
  covered by `ui-inventory.json`; the authoritative runtime text needs a foreground `peekaboo menu list`.
* Hover, pressed and keyboard-focus states (need a real pointer and key focus).
* Active RDP/VNC/SSH sessions, credential prompts, certificate prompts, connection errors,
  fullscreen session window and its floating bar (need the fixtures in `tests/*-fixture`).
* Remaining dialogs: credentials (RDP/SSH/VNC), file password, export/import, external tools, SSH transfer.
* Drag states (tab tear-out, dock drop previews, tree insertion line).
