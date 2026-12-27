# Phase 5 — Automated visual regression

One command checks the GPUI port against the Qt references and fails on any drop:

```
.dev/parity-venv/bin/python tools/parity/regress.py
```

It builds the parity app, captures every scenario, compares each capture with
`docs/gpui-migration/reference/qt`, and gates the results against `tools/parity/baseline.json`.

- `--no-build --no-capture` re-gates existing captures.
- `--only NAME` limits the run to one scenario.
- `--update-baseline` accepts the current results as the new floors, after a reviewed improvement.

Exit status: 0 pass, 1 regression, 2 tooling failure.

## Pipeline

| Step | Tool | Notes |
|---|---|---|
| Drive | `capture.py` over the shared line protocol | The same `scenarios.json` drives the Qt reference driver and the GPUI app. Every scenario starts from a fresh launch with fresh data (`/Users/Shared/cmremote-parity/data`, never the user's). |
| Capture | GPUI `capture` / `grab` (offscreen Metal render); Qt `wincap` (ScreenCaptureKit) or `grab` (`QWidget::grab`) | Nothing is shown or focused. Each capture records whether the app was frontmost, and the gate fails if a run activated an app. |
| Compare | `compare.py` (OpenCV, NumPy) | Per scenario: bit-exact share, share within 8/255, MAE, SSIM, and the largest differing regions. Writes reference/candidate/heat-map triptychs and 50/50 overlays. Wall-clock text and missing native chrome are masked. |
| Gate | `regress.py` | Each metric must stay at or above its floor, within 0.02 percentage points of pixels (about 540 device pixels of a 1129 × 603 window) and 0.0005 SSIM. A missing capture, a size change or an activation fails the run. |

## Coverage

24 scenarios cover:
- the main window: default, folder expanded, folder, SSH and VNC configs, notifications, minimum
  and large sizes, in both themes;
- the connection and file-root context menus;
- four pages of the Settings dialog in both themes;
- the RDP and SSH credentials prompts (password in both themes, private key in light), opened by
  connecting a profile from `tools/parity/fixtures/sessions.xml`. These 5 were added after the
  final report.

See `02-reference.md` for the states.

## Results (macOS 27, Apple silicon, 2×)

| | Minimum | Mean |
|---|---|---|
| Bit-exact pixels | 98.65% (main-small-light) | 99.37% |
| Pixels within 8/255 | 99.49% (main-small-light) | 99.81% |
| SSIM | 0.9976 (main-folder-selected-light) | — |

Per-scenario results: `phase5/summary.md` and `phase5/report.json`.

All remaining differences fall into these categories:
- **Light text on the accent color** (selected rows, the focused dock title) and **gray text**.
  Qt rasterizes glyphs per color, and GPUI's glyph atlas is color-independent (framework
  limitation, `04-ui-port.md`).
- **1-level text antialiasing** on the window-gray background.
- **Window edges outside the masks.**

There are no geometry differences: no element is offset or sized differently.

## Validation of the gate

- **Determinism.** Two consecutive full runs (build, 19 captures, compare) pass with identical
  results, about 49 s each.
- **Sensitivity.** A 40 × 30 device-pixel defect painted into `main-default-light` fails the gate
  (`ssim 0.9989 < 0.9994`). Restoring the capture passes again.
- **No disruption.** Every capture in both runs recorded `active: false`.

## What the gate cannot see yet

- **Interaction states.** Hover, pressed, keyboard focus and drag states have no references:
  capturing them in Qt needs a real pointer and key focus, and `capture.py --foreground` would
  take focus briefly.
- **Surfaces that aren't ported** (sessions, the native menu bar, other dialogs, the Terminal
  settings page). Their scenarios are added when each is ported. A scenario without a baseline
  shows as `NEW` and doesn't fail the gate until its baseline is accepted.
