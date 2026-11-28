# Phase 4 — Exact UI port: main window (milestone 4a)

This milestone ports the main window's static appearance and selection behavior. It
does not cover menus, dialogs or sessions; those are listed at the end.

## What is ported

| Area | Qt source | GPUI module |
|---|---|---|
| Transparent title row: "Connect:", Quick Connect combo, RDP split button, globe button, centered bold title that hides when it would hit the toolbar | `MainWindow.cpp` (`TitleBarDecoration`, `placeQuickConnectInTitleBar`) | `shell.rs` `title_row` |
| ADS dock areas: title bar, label geometry, pin/close glyphs, focus colors, 1 px frame that clips 226 px contents | `vendor/qtads` (`DockWidgetTab`, `ElidingLabel`), `Appearance.cpp` (`DockGlyph`), `theme.qss` | `shell.rs` `dock_area` |
| Connections: toolbar, tree (branch arrows, icons, selection tint), search box | `ConnectionsPane.ui`, `ConnectionTree.cpp`, `ConnectionIcons.cpp` | `shell.rs` |
| Config: toolbar with action enablement, property grid (categories, collapse, bold local values, elision, scrollbar, column fitting), help pane | `ConfigPane.ui`, `ProfileEditor.cpp`, `ConfigDescriptions.h`, QtTreePropertyBrowser | `config.rs` (tables generated from the C++ at build time), `shell.rs` |
| General panel placeholder | `Shell.cpp` | `shell.rs` |
| Notifications pane: details (icon, italic date label, message), list, splitter sizing | `NotificationsPane.ui`, `MainWindowMenus.cpp` | `notifications.rs` |
| Document loading, read-only projection, inheritance | `ConnectionXml::projection`, Rust `core` | `crates/connections`, `document.rs` |

## Qt rules ported to get exact pixels

Each rule was found by measuring the Qt reference and then confirmed in the Qt 6.12.0 source
(`qtbase`, `qtads`) or with a Qt probe (`QFontMetricsF`, `QTextLayout`, `QFontMetrics::elidedText`).

### Text (`qtext.rs`)

- **Shaping.** HarfBuzz rules (harfrust) on the system font file. Glyph advances come from
  CoreText and are truncated to 1/64 px (`QFixed::fromReal`). Kerning uses the font's default
  instance. AAT `trak` tracking is applied per cluster. Widths match `QFontMetricsF` exactly
  (unit test).
- **Italic.** Uses the italic face (`kCTFontItalicTrait`) and matches Qt exactly.
- **Elision.** Follows `QTextEngine::elidedText`: a character is kept only while the running width
  stays strictly below `width − ellipsis`. The ellipsis is the raw glyph advance (`stringToCMap`,
  no tracking). Checked against Qt at several widths.
- **Glyph placement.** `QFontEngine::subPixelPositionFor` adds 1/64 and floors the device x onto
  the glyph cache's position grid (two positions per device pixel at 2×). GPUI rounds to the
  nearest quarter, so positions are snapped Qt's way before `paint_glyph`. With this rule,
  unselected tree rows are pixel-identical.
- **Vertical centering and wrapping.** Follow `QPainter::drawText` and `QTextLayout`.

### Fusion and stylesheet behavior (`fusion.rs`)

- **Colors.** Button gradient, sunken fill, outline and inner contrast line use `QColor`
  `lighter`/`darker` math in 16-bit HSV (`cmremote-theme::qcolor`).
- **Arrows.** `qt_fusion_draw_arrow` computes the height in integer arithmetic
  (`8 × size / 14` = 4), which gives crisp edges.
- **Splitter grips.** Both orientations, plus toolbar separators.
- **Styled combo drop-down.** `QStyleSheetStyle` hands it to `QWindowsStyle` `qDrawWinButton`,
  which draws device-pixel bevel lines. The shades come from `QRenderRule::configurePalette`:
  light = `lighter(115)`, dark = `darker(150)`, shadow = `darker(300)` of the QSS background.
- **Placeholder color.** A widget whose QSS sets `color:` gets PlaceholderText = foreground at
  alpha 128. This applies to the Quick Connect and Search placeholders.

### Icons (`icons.rs`)

- **ICO frames.** Chosen as `QIcon` chooses them: the smallest frame that covers the device size,
  then the highest bit depth.
- **Recoloring.** `ThemeIcons::dark` recoloring, the disabled ramp
  (`QCommonStyle::generatedIconPixmap`) and the selected tint.
- **Scaling depends on the code path.** `QIcon::pixmap(size, dpr)` (toolbars, the property grid)
  smooth-scales 16 px PNGs. `QIcon::paint` (item views: the tree and the notification list) draws
  the 16 px pixmap with nearest-neighbor scaling. Smooth scaling is done in premultiplied space,
  so GPUI's straight-alpha filtering cannot leave halos.
- **Item-view decoration rect.** Centered with integer division: (19 − 16) / 2 = 1.

### Layout

- **Geometry source.** All geometry comes from the Qt widget tree. The new parity-driver command
  `widgets` dumps every visible widget's class, name and window rect, and the GPUI layout was
  checked against it.
- **Notifications dock.** 1 + 21 + 95 + 1 = 118 px: the pane's 95 px minimum wins over the 95 px
  that `Shell.cpp` asks the root splitter for. The details column is the larger of 226 and its
  minimum size hint (margins + icon + spacing + `ceil(date width)`).
- **Property grid.** The column separator is at `opt.rect.right()` (label width − 1). Categories
  keep their expansion by name and start expanded. Selecting a profile expands the category of
  the current row.

## Parity runs never take focus

GPUI parity runs (`--parity`) open their window unfocused and **never shown** (`show: false`).
Captures render offscreen through Metal (`capture PATH`). Every capture records `active=false`,
so parity runs do not interrupt whatever is in front.

## Results (macOS 27, 2× Retina, against `reference/qt`)

Captures and metrics are in `phase4/gpui/` and `phase4/report.json`. Example heat maps are in
`phase4/diff/`.

Column meanings:
- **exact:** RGB-identical pixels.
- **near:** pixels within 8/255.
- **SSIM:** structural similarity.

| Scenario | exact | near | SSIM | MAE |
|---|---|---|---|---|
| main-default-light | 99.25% | 99.77% | 0.9994 | 0.09 |
| main-default-dark | 99.27% | 99.90% | 0.9994 | 0.04 |
| main-folder-expanded-light | 99.22% | 99.75% | 0.9987 | 0.13 |
| main-folder-expanded-dark | 99.14% | 99.85% | 0.9988 | 0.08 |
| main-folder-selected-light | 99.15% | 99.67% | 0.9976 | 0.22 |
| main-ssh-selected-light | 99.22% | 99.74% | 0.9990 | 0.12 |
| main-vnc-selected-light | 99.20% | 99.74% | 0.9984 | 0.15 |
| main-large-light | 99.64% | 99.87% | 0.9991 | 0.08 |
| main-small-light | 98.35% | 99.49% | 0.9991 | 0.18 |
| main-notifications-light | 99.17% | 99.74% | 0.9996 | 0.09 |
| main-notifications-dark | 99.20% | 99.89% | 0.9996 | 0.04 |

At the start of this milestone, before these fixes, scores were 97.2–98.7% exact, and 87.4–87.7%
for the notifications scenarios.

## Known discrepancies

1. **Light text on accent backgrounds, light theme only.** Affected: the selected tree row, the
   selected grid row and the focused dock title. Each glyph edge is about one coverage step heavier
   in GPUI. Positions are identical. Qt renders smoothed glyph masks per text color (an A32 cache
   keyed by color, with CoreGraphics font smoothing). GPUI's glyph atlas is color-independent.
   - Dark-on-light text matches exactly, and so does all dark-theme text.
   - Gray placeholder text on white is slightly affected too.
   - Total impact: about 0.3% of pixels.
   - Fixing it means rasterizing those glyphs per color outside GPUI's atlas. This is recorded as
     a framework limitation.
2. **Gradients.** Button gradients differ by 1–2 levels per channel (invisible), from gradient
   interpolation precision.
3. **Notification timestamps.** Digits are proportional, so the details column width depends on
   the timestamp. That is the same in Qt. The reference masks the timestamp text, but the column
   edge can still move by a pixel between runs.
4. **Error and warning notice icons.** Qt uses the Cocoa platform theme's standard alert icons,
   which are not ported yet. These notices show no icon. Load failures also skip `fail()`'s warning
   message box.

## Not yet ported (remaining Phase 4 work)

- Context menus (tree, grid, notifications), the native menu bar, and the Options dialog and other
  dialogs. Their reference scenarios exist (`menu-*`, `dialog-*`) and have no GPUI capture yet.
- Hover, pressed and keyboard-focus states; keyboard navigation; editing in the property grid;
  drag and drop in the tree.
- Sessions (RDP/VNC views from the Phase 3 prototype, the SSH terminal) and docking operations.
- Writing documents: the `ConnectionXml` save path, crypto, and `DocumentStore`.
