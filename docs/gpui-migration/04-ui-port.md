# Phase 4 — Exact UI port

* **Milestone 4a** ported the main window's static appearance and selection behavior.
* **Milestone 4b** (below 4a) ported the tree context menus and the Settings dialog, and fixed
  QColor precision and Fusion gradients across both.

Sessions, the native menu bar and the remaining dialogs are listed at the end.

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

## Results after milestone 4a (macOS 27, 2× Retina, against `reference/qt`)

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
2. **Gradients.** Button gradients differed by 1–2 levels per channel (invisible). Fixed in 4b
   (see below).
3. **Notification timestamps.** Digits are proportional, so the details column width depends on
   the timestamp. That is the same in Qt. The reference masks the timestamp text, but the column
   edge can still move by a pixel between runs.
4. **Error and warning notice icons.** Qt uses the Cocoa platform theme's standard alert icons,
   which are not ported yet. These notices show no icon. Load failures also skip `fail()`'s warning
   message box.

# Milestone 4b — context menus and the Settings dialog

| Area | Qt source | GPUI module |
|---|---|---|
| Tree context menu (connection and file root): items, order, shortcuts, icons, enablement, submenu arrows, separators, hover highlight, click-outside dismissal, right-click to open | `MainWindowTree.cpp` `treeMenu`, `MainWindowMenus.cpp` `menuAction`/`popup` | `menu.rs` |
| Settings dialog: category list, Appearance, Tabs & Panels, Remote Desktop and Updates pages, theme preview, Apply/Cancel/OK, preference saving, window modality | `OptionsDialog.cpp`, `OptionsDialog.ui`, `ApplicationPreferences.cpp` | `options.rs`, `main.rs` `Preferences` |

## Qt rules ported in 4b

- **Menu sizing** follows `QMenuPrivate::updateActionRects` and Fusion's `CT_MenuItem`:
  - width = ⌈text⌉ + reserved shortcut width (or 12 for a submenu) + check column (20) + 2 + 25 + 12,
    at least 120, plus the widest shortcut;
  - an action's reserved shortcut width is the running maximum *before* it;
  - items are 24 px and separators 2 px.
  Widths match Qt's `menu-dump` exactly (242 and 270 px; unit test).
- **Menu painting** follows Fusion:
  - the panel is `base.lighter(108)` inside a `window.darker(160)` frame;
  - separators are black at alpha 60, from 4.5 px to `width − 6` px;
  - the icon is centered in the 21 px check column with integer `QRect::center()`;
  - text sits at x 28 in a `windowsItemVMargin` (8) text rect;
  - the shortcut starts at `textRect.right()`;
  - the submenu arrow is 10 px at `right − 13`;
  - disabled items use the disabled group (text, generated icon pixmap, arrow at alpha 160).
- **Menu position** is where the driver pops it: `visualItemRect(item).center()`. The item rect
  starts after the indentation and spans the 226 px column.
- **Enablement** follows `connectableProfiles`, `siblingMove` and the document status. The reference
  driver is built without `RM_WITH_RDP`, so parity runs treat RDP connections as not connectable,
  and Connect is disabled for `rdp-01` in both apps.
- **Item views without a stylesheet rule** (the Settings category list) use QListView's 12 pt
  platform font, with 15 px rows (Qt probe). Their text is centered with integer
  `QStyle::alignedRect` (`viewItemDrawText`).
- **Checkbox label** starts at `indicator.right() + 6` = 19 (`SE_CheckBoxContents`).
- **Checkbox indicator** (`PE_IndicatorCheckBox`): a 14 px box whose antialiased frame leaves the
  outer corner pixels half covered, a `darker(115)` → base gradient over the top 15 %, and Fusion's
  checkmark path (pen 1.69 px, `translate(−0.8, 0.5)`).
- **Push buttons**: the default button (OK) mixes `buttonColor` with
  `highlightedOutline.lighter(130)` (`mergedColors` 90) and is outlined in `highlightedOutline`.
  `highlightedOutline` is QColor HSL math (`setHsl` with the HSV hue and saturation, lightness 160).
- **Fusion gradients are sampled as Qt's raster engine samples them:** one color per device row,
  at the row center, in the painter's `translate(0.5, −0.5)` space, over `QRect` top → bottom
  (height − 1). GPUI's own gradient differed by 1–2 levels.
  - Painted as per-device-row strips.
  - Removes the gradient discrepancy listed in 4a for every button in the app.
- **QColor precision.** `lighter`/`darker` chains keep QColor's 16-bit components instead of
  rounding to 8 bits between calls. Example: `outline.lighter(110)` is 189, not 188.
- **Word-wrapped QLabels** draw their lines one device pixel lower than a QTextDocument paragraph.
  This was measured on every wrapped label of the dialog and is ported as
  `qtext::label_paragraph`.
- **Dialog geometry** comes from the driver's `widgets OptionsDialog` (layout margins 11, page
  margins 9). The 831 × 738 size is Qt's size hint, set by the Remote Desktop page.

## Framework differences in 4b

- **No child popup windows or sheets in GPUI.**
  - Menus are drawn inside the main window at Qt's popup position. A menu that would cross the
    window edge is moved inside it; Qt keeps it on the screen instead.
  - Settings is its own borderless window at the sheet position (centered, top-aligned on the main
    window). The main window ignores input while it is open.
  - The sheet's slide-in animation and its attachment to the parent window are not reproduced.
- **Capturing dialogs.** ScreenCaptureKit returns sheets scaled and composited on macOS 27, so
  dialogs are compared with `grab`: `QWidget::grab()` against GPUI's offscreen render. See
  `02-reference.md`. The `dialog-options-*` references were re-captured this way.

## Results after milestone 4b (all scenarios, against `reference/qt`)

| Scenario | exact | near | SSIM |
|---|---|---|---|
| main-default-light | 99.38% | 99.77% | 0.9994 |
| main-default-dark | 99.42% | 99.90% | 0.9995 |
| main-folder-expanded-light | 99.36% | 99.75% | 0.9987 |
| main-folder-expanded-dark | 99.28% | 99.85% | 0.9988 |
| main-folder-selected-light | 99.28% | 99.67% | 0.9976 |
| main-ssh-selected-light | 99.35% | 99.74% | 0.9990 |
| main-vnc-selected-light | 99.34% | 99.74% | 0.9984 |
| main-large-light | 99.70% | 99.87% | 0.9991 |
| main-small-light | 98.65% | 99.49% | 0.9992 |
| main-notifications-light | 99.32% | 99.74% | 0.9996 |
| main-notifications-dark | 99.36% | 99.89% | 0.9997 |
| menu-tree-connection-light | 99.17% | 99.75% | 0.9996 |
| menu-tree-connection-dark | 98.99% | 99.85% | 0.9996 |
| menu-tree-root-light | 99.05% | 99.69% | 0.9994 |
| dialog-options-light | 99.83% | 99.94% | 0.9994 |
| dialog-options-dark | 99.81% | 99.97% | 0.9995 |
| dialog-options-panels-light | 99.87% | 99.96% | 0.9999 |
| dialog-options-rdp-light | 99.11% | 99.94% | 0.9999 |
| dialog-options-updates-light | 99.68% | 99.97% | 1.0000 |

Remaining differences:
- **Menus.** Disabled gray text is a few levels lighter in Qt at glyph edges. This is discrepancy 1:
  Qt rasterizes glyphs per color.
- **Dialogs.** Mostly 1-level text antialiasing on the window-gray background, which is invisible.

## Not yet ported (remaining Phase 4 work)

- Grid and notification context menus; submenus (Connect with options, External Tools, Import,
  Sort) open nothing yet; menu commands are not wired (picking an item closes the menu).
- The Settings dialog's Terminal page (`TerminalAppearancePage`: tabs, font combo, spin box,
  terminal preview); the theme combo's popup is approximated (no reference capture).
- The native menu bar, and the other dialogs.
- Hover, pressed and keyboard-focus states; keyboard navigation; editing in the property grid;
  drag and drop in the tree.
- Sessions (RDP/VNC views from the Phase 3 prototype, the SSH terminal) and docking operations.
- Writing documents: the `ConnectionXml` save path, crypto, and `DocumentStore`.
