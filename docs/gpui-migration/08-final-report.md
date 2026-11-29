# CMRemote: exact Qt-to-GPUI migration, final report

Branch `t3/audit-qt-gpui-migration`, which is not merged. The Qt implementation is unchanged except
for the opt-in parity driver (`RM_PARITY_DRIVER`, off by default). It remains the reference.

> **Update after this report.** The RDP and SSH credentials prompts are now ported and
> pixel-matched (5 new references; the gate passes 24/24). All RDP and SSH tests log in through
> them, and a 12th test covers folder Connect. Details: `06-functional.md`, "Credentials prompts".
> The figures below are as of the report.

## Summary

GPUI can reproduce the Qt app's look to within a few antialiasing levels. It also runs the same
protocol libraries with a smaller memory footprint and a faster start. The port is **not ready to
replace Qt**: most features in the parity matrix are still missing, and the largest of them
(docking) has no GPUI foundation.

**Recommendation: keep Qt as the shipping application.** Continue the GPUI port only if a lighter,
Rust-only stack is a strategic goal, and decide again at the gates listed at the end.

## What was done

| Phase | Result | Document |
|---|---|---|
| 1. Audit | Windows, docks, dialogs, menus, states, theme tokens, assets, protocols and platform behavior inventoried from the Qt source and the running app | `01-audit.md` |
| 2. Reference captures | 19 deterministic Qt scenarios (light and dark, sizes, menus, Settings pages), captured without taking focus | `02-reference.md`, `reference/qt` |
| 3. Architecture and prototype | Crate layout, protocol shims over the unchanged C libraries, an RDP/VNC rendering prototype, framework limitations L1–L11 | `03-architecture.md` |
| 4. UI port | Main window, tree, property grid, notifications, Quick Connect, context menus and the Settings dialog, drawn to Qt/Fusion/QSS rules | `04-ui-port.md` |
| 5. Visual regression | `regress.py`: build, capture, compare (OpenCV/NumPy, SSIM) and gate against baselines | `05-regression.md` |
| 6. Functional parity | RDP, VNC and SSH sessions, a libvterm terminal and 11 end-to-end tests against loopback fixtures; parity matrix | `06-functional.md` |
| 7. Performance | Release-build startup, memory, CPU and session workloads, Qt against GPUI | `07-performance.md` |

Milestones are committed one per phase. Dependencies are pinned with `=` versions and a
committed `Cargo.lock`. All runs use separate data under `/Users/Shared/cmremote-parity` and
synthetic fixture credentials kept in `build/parity`. No capture or test activated an app.

## Visual parity

All 19 scenarios pass the regression gate:

| | Minimum | Mean |
|---|---|---|
| Pixels bit-identical to Qt | 98.65% | 99.37% |
| Pixels within 8/255 | 99.49% | 99.81% |
| SSIM | 0.9976 | — |

No element is offset or sized differently. The remaining differences are text antialiasing:
- GPUI's glyph atlas is color-independent.
- Qt rasterizes smoothed glyphs per color, which shows on light-on-accent and gray text.

Comparison artifacts are in `phase4/` and `phase5/`: reference, candidate and heat-map
triptychs, 50/50 overlays and per-scenario metrics.

## Functional parity

11 of 11 end-to-end tests pass against the repository's own xrdp, TigerVNC and OpenSSH
fixtures. They cover password and key SSH logins, pty resize, wrong passwords, unreachable hosts,
NLA RDP input, VNC input, tab handling and the tree menu's Connect and Disconnect.

Parity matrix (`06-functional.md`), 60 features:

| | Verified | Ported | Partial | Missing |
|---|---|---|---|---|
| Sessions (common) | 4 | – | 1 | 10 |
| RDP | 5 | 1 | 2 | 8 |
| VNC | 4 | 2 | – | 3 |
| SSH | 6 | 1 | 3 | 5 |
| Shared | 1 | – | – | 3 |

**Verified** means an automated check against a fixture. **Ported** means implemented as in Qt
but not covered by a test. One SSH row (the host-key dialog) is not applicable to sessions.

Missing work that matters most:
- credential prompts (RDP and SSH since ported; VNC's handshake prompt remains) and saved-password
  decryption;
- clipboard (text since ported; files remain);
- RDP dynamic resize, server cursors, H.264 and the security, gateway and redirection settings (since ported, with the in-session gateway prompt);
- VeNCrypt (since ported: certificate review and pinning; importing authorities remains);
- terminal scrollback, selection and appearance;
- fullscreen (since ported);
- session tab menus;
- docking.

## Performance (release builds, Apple M5, macOS 27)

| | Qt 6.12 | GPUI |
|---|---|---|
| Window on screen (median of 10) | 332 ms | **219 ms** |
| Idle memory (physical footprint) | 126.6 MB | **54.7 MB** |
| Idle CPU | 0.47% | **0.03%** |
| Non-system code loaded | 81.1 MB | **36.2 MB** |
| SSH flood, 200,000 lines | 0.79 s | **0.54 s** |
| Memory with an RDP session | 252 MB | **111 MB** |

Caveats:
- The GPUI terminal keeps no scrollback, which accounts for part of the SSH gap.
- GPUI renders remote desktops at the server's size (VNC 1280 × 800, RDP 1024 × 768). Qt renders
  them at its panel size (896 × 546 and 897 × 530).
- **Frame rate on a visible window was not compared.** Both apps stop drawing a covered window,
  and measuring an uncovered one means floating it over the user's screen, which needs the user's
  agreement. `bench.py --visible` is ready for a scheduled run. The Phase 3 prototype reached
  58 fps on a 1280 × 800 VNC desktop.
- Background runs suggest GPUI's drawing cost is the whole-frame upload: decoding 231 VNC
  updates per second cost 0.7% CPU with the window covered, while presenting about 48 frames
  per second cost about 20%.

## Discrepancies found by the parity work

Fixed in the port:
- **SSH host keys.** Qt sessions accept server keys without prompting or saving, and the port now
  matches.
- **VNC.** The shim used LibVNCClient's lossy JPEG defaults; it now uses Qt's lossless settings.
- **Pty resize.** It is now sent only after the session is active, as in Qt.
- **30 fps cap.** GPUI capped inactive windows at 30 fps; the main window now renders at the
  display rate.
- **Context menu sizing and Fusion rendering details**, including 16-bit QColor math, per-row
  gradients and label baselines.

Remaining, by design or by framework:
- **Text antialiasing** (above).
- **Menus and dialogs are drawn inside the main window.** GPUI has no child popup windows or
  sheets, so the Settings sheet is its own window, without the slide-in animation.
- **Remote-desktop upload cost.** GPUI uploads the whole frame every time; Qt's QRhiWidget keeps
  one texture and uploads only damaged rectangles.

## Framework limitations

From `03-architecture.md`, with Phase 7 corrections:

| | Limitation | Status |
|---|---|---|
| L1 | `surface()` accepts only 4:2:0 YUV and is drawn only on macOS (an empty function on Windows; ignored on Linux) | Desktops use exact BGRA images. A partially updatable texture needs dirty tiles or a GPUI patch. |
| L2 | No drawing while a window is fully covered | Qt behaves the same; not a parity issue. |
| L3 | 30 fps cap in inactive and Low Power Mode windows | Disabled on the main window |
| L4 | Key events have no physical key codes | macOS ported: the view reads the dispatched `NSEvent` (`[NSApp currentEvent]`) for the virtual key code, keypad flag and left/right modifier state; Windows and Linux still need theirs |
| L5 | Only system cursors | macOS hook ported (`NSCursor` from the server bitmap over the desktop); Windows and Linux still need theirs |
| L6 | No docking | The largest build-it-ourselves item |
| L7 | No property grid | Built for the Config pane (display), editing still to do |
| L8 | Menus can't be Qt-drawn popup windows | Drawn in-window, pixel-matched |
| L10 | Minimal accessibility tree | Upstream gap; screen-reader parity is limited |
| — | `gpui-pre` is a pre-release snapshot of Zed's code, macOS-first | Windows (DirectX 11) and Linux (wgpu) renderers exist but haven't been exercised by this project |

## Remaining work

Estimates are rough and assume one engineer familiar with the codebase.

1. **Docking:** drag, split, tabs, tear-out windows, auto-hide, focus highlight, layout
   persistence and reset. *Largest; weeks to months.*
2. **Session features:** credential and certificate prompts, saved passwords (file crypto),
   clipboard, RDP dynamic resize and settings mapping, H.264, server cursors (L5), physical key
   codes (L4), VeNCrypt, fullscreen window, and Qt's per-session menus.
3. **Terminal:** scrollback, selection, copy and paste, attributes, the Terminal settings page,
   SCP transfer and Multi SSH.
4. **Documents:** saving `confCons.xml` (crypto, atomic replace), property-grid editing,
   import/export, external tools.
5. **Remaining UI:** the native menu bar and the other dialogs, plus hover, pressed and focus
   states with their references.
6. **Remote-desktop uploads:** dirty tiles, measured on a visible window at 4K.
7. **Windows and Linux:** build, renderer validation, packaging and the visual gate per platform.
8. **Accessibility** to an agreed level.

## Recommendation

**Do not replace Qt now.** The evidence supports three conclusions:

- **GPUI can look like Qt.** Pixel parity reaches 98.7–99.9%, with no geometry differences.
- **GPUI is lighter.** It uses about half the memory, starts about a third faster and is close
  to zero CPU when idle, with the same protocol libraries.
- **Parity is far from complete, and the riskiest parts are still ahead.** Docking, Windows and
  Linux maturity, and accessibility are open, and they depend partly on a pre-release framework
  whose API follows Zed's needs.

If the lighter, single-language stack is worth pursuing, keep this branch going and decide again
at these gates:
1. Docking reaches Qt behavior and passes visual references for its states.
2. Session parity: no Missing rows for credentials, clipboard, resize, cursors and keyboard.
3. Windows and Linux builds pass the visual and functional gates.
4. Remote desktops match Qt's frame rate on a visible window at 4K.
5. Accessibility meets an agreed bar.

Until all five pass, Qt remains the better product for users. Merging into `main` requires
explicit approval.
