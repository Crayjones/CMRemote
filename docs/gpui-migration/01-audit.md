# Phase 1 — Application audit (Qt reference v0.2.3)

Reference: commit `9aa9340` ("Release v0.2.3"), macOS 27.0 on Apple silicon, built with the
project SDK (`python3 scripts/project.py build`, Debug). The Qt tree is unchanged by this
migration and stays the source of truth.

Machine-readable companions (regenerate with `python3 tools/parity/extract_ui.py`,
verify with `--check`):

| File | Contents | Source |
|---|---|---|
| [`design-tokens.json`](design-tokens.json) | Colors (both themes), typography, metrics, radii, animation | Appearance.cpp, theme.qss, Shell.cpp, MainWindow.cpp, **measured AX geometry**, font probe |
| [`qt-palette.json`](qt-palette.json) | Raw `QPalette` roles, light and dark | `app/Appearance.cpp` (generated) |
| [`qt-stylesheet.json`](qt-stylesheet.json) | All 71 rules of `theme.qss` | `app/ui/theme.qss` (generated) |
| [`ui-inventory.json`](ui-inventory.json) | Every Designer form: widget tree, 105 actions with text/icon/shortcut/checkable/enabled/tooltip | `app/ui/*.ui` (generated) |

Code size: ~21.8k lines of C++/Obj-C++ in `app/`, ~2.9k lines of Rust in `core/`, plus vendored
Qt Advanced Docking System (`vendor/qtads`) and QtPropertyBrowser (`vendor/qtpropertybrowser`).

## 1. Process and layer boundaries

```
Qt Widgets main thread (C++)
  MainWindow ── DocumentContext ── rust::Box<rm::Core>   (cxx, password-free metadata, inheritance, sessions)
  ConnectionTree / QtTreePropertyBrowser (Config) / ADS docks / SessionPane
  DesktopView (QRhiWidget: Metal/D3D/GL)  ·  TerminalView (QWidget + libvterm)
        ▲ frames/events                         ▼ bounded commands
  RdpWorker (C++, FreeRDP 3.32.1, QThread)   VncWorker (C++, LibVNCClient, QThread)
  SshWorker facade → Rust russh/Tokio (core/src/ssh*.rs, cxx)
  DocumentService (serialized XML I/O, AES-GCM, PBKDF2) · SSH host-key / VNC cert / terminal appearance services
```

The frontend/backend seam that matters for the port:

* **Already Rust:** profile model, inheritance, projection, SSH transport and trust (`core/`).
  The GPUI app can link `core` directly; the cxx bridge stays for Qt.
* **C++ but Qt-coupled:** RDP (`RdpWorker`, `RdpGraphics`, `RdpInputQueue`, `RdpResize`, `RdpCursor`,
  `ClipboardFiles`/`ClipboardTransfer`), VNC (`VncWorker`, `VncGraphics`, `VncSocket`, `VncCertificates`),
  XML/crypto (`ConnectionXml`, `ConnectionCrypto`, `DocumentStore`, `AtomicFile`). These use
  `QThread`, `QImage`, `QByteArray`, `QString`, signals/slots. See [Phase 3](03-architecture.md).
* **Protocol libraries:** FreeRDP 3 (C API), LibVNCClient (C API), libvterm (C API), OpenSSL,
  OpenH264 (downloaded at runtime). All have C ABIs, so they are callable from Rust without
  replacement.

## 2. Windows, views and dialogs

### Top-level windows

| Window | Class | Notes |
|---|---|---|
| Main window | `MainWindow : QMainWindow` | 1129 × 571 client (+32 px title row on macOS), min 640 × 480. Title "CMRemote". macOS: content under a transparent title bar, Quick Connect toolbar in the title row (`placeQuickConnectInTitleBar`), centered bold title drawn by `TitleBarDecoration`, hidden when controls reach it. |
| Floating dock windows | ADS `CFloatingDockContainer` | Any pane or session panel dragged out. Has widget title + icon. Corner menu adds a panel / shows Connections and Config in that window. Closing ends its sessions after confirmation. |
| Fullscreen session | `FullscreenWindow : QMainWindow` | Session fills the screen; black letterbox bars only. Floating bar (pin, Minimize, Exit fullscreen, Close connection) slides with a 160 ms `OutCubic`/`InCubic` `pos` animation; unpinned it retracts when the pointer leaves (12 px side / 24 px bottom reach), returns when the pointer touches the top edge. Pin state persists until quit. |

### Docked panes (Qt Advanced Docking System)

| Pane | Object | Contents |
|---|---|---|
| Connections | `connectionsDock` | Toolbar (New connection, New folder, Expand all, Sort▾), `ConnectionTree` (single selection, drag/drop with insertion line, 16 px indentation, 19 px rows), Search field with leading `Search_16x` icon and clear button. Root per open file: "Connections — confCons.xml". |
| Config | `configDock` | Toolbar (Categorized, Alphabetical │ Properties, Inheritance, Default properties, Default inheritance │ Connection icon▾, Check host status), `QtTreePropertyBrowser` grid (categories, bold = local value, inline editors, masked password), splitter, help box (bold title + wrapped text). |
| Notifications | `notificationsDock` | Hidden at start. Splitter: details (icon, italic date, read-only text) │ message list (multi-select). |
| General panel | `documentsDock` | Tabless placeholder holding "Double-click a connection to open it here." when empty; session tabs otherwise. |
| Session panels | dynamic | VS-style documents strip: 2 px bottom border (mid, accent when focused), active tab mid / accent when focused, 16 px close button with 10 px glyph. |

### Session views

| View | Class | Protocol |
|---|---|---|
| Desktop | `DesktopView : QRhiWidget` (+ `app/shaders`) | RDP and VNC. GPU-composited frame, letterboxing, fit/SmartSize, server cursors, pointer capture hint (`#1f4e8c` banner), dynamic resize. |
| Terminal | `TerminalView : QWidget` + libvterm | SSH. Local context menu (Copy, Paste, Terminal Settings…), configurable font/colors/cursor. |
| Session message | `QLabel#sessionMessage` on `#191919` | Connecting / disconnected / error text, `#dddddd`. |

### Dialogs

| Dialog | Source | Kind |
|---|---|---|
| Settings (Options) | `OptionsDialog.ui` | 720 × 560 min, category list (Appearance, Terminal, Tabs & Panels, Remote Desktop, Updates) + stacked pages, OK/Cancel. macOS: CMRemote → Preferences… ⌘, |
| Terminal appearance page | `TerminalAppearancePage.ui` | Embedded in Settings; font, size (6–48 pt), colors (color dialog "Terminal color"), cursor. |
| RDP credentials | `CredentialsDialog.ui` | Username, Domain, Password, "Allow text clipboard sharing…", "Save to Connections". |
| SSH credentials | `SshCredentialsDialog.ui` | Username, Authentication (Password / Private key), Key file + chooser, Password/Passphrase, Save to Connections. |
| VNC credentials | `VncCredentialsDialog.ui` | "Username and password" / Password-only variants. |
| File password | `FilePasswordDialog.ui` | Unlock ("Unlock connection file — name") and Set/Change ("Set or change file password") with confirm field. |
| Export | `ExportDialog` | Scope + field toggles, then save dialog "Export to File". |
| Import from File | `MainWindowImport.cpp` | Open dialog, then format/password handling. |
| External Tools | `ExternalToolsDialog` | Tool list + editor; "Choose program". |
| SSH File Transfer | `SshTransferDialog` | SCP upload with progress. |
| Save as connection | `MainWindowFiles.cpp` | Chooses file/folder for a Quick Connect session. |
| Choose panel / Rename tab | `MainWindowTree.cpp` / `MainWindowMenus.cpp` | Non-blocking small dialogs. |
| Copy Remote Files | `SessionPane.cpp` | Progress + Cancel when a remote file copy exceeds 1 s. |
| SSH host key warning | `SshHostKeyDialog : QMessageBox` | |
| VNC certificate | `VncCertificateDialog : QMessageBox` | Trust once / always / reject. |
| Message boxes | various | Delete folder/connection (Yes→"Delete"), save recovery (Retry / Discard→"Revert" / Cancel), durability warning, Check for Updates (Ok→"Hide" while downloading), About, startup errors. Question icon is a custom 32/64/128 px `#0078d7` circle with a white bold "?" (`AppStyle`). |
| Native file dialogs | `QFileDialog` | New / Open (multi) / Save as connection file, import, export, CA import, key file, shared folder, program. Native on macOS. |

## 3. Menus, actions and shortcuts

Menu bar (native on macOS; in-window elsewhere): **File / View / Tools / Help** plus the macOS app
menu (About CMRemote, Preferences… ⌘,, Check for Updates…, Services, Hide, Hide Others, Quit ⌘Q).
Order from `test.ui`:

* **File:** New connection, New folder │ New connection file…, Open connection file… │ Save as connection… │ Settings… │ Exit
* **View:** New Panel, Connection Panels ▸ │ Connections ✓, Config ✓, Notifications ✓, Screenshots (disabled) │ Jump To ▸ (Next session, Previous session, live docks/panels/sessions), Reset layout, Lock toolbar positions ✓ │ Quick Connect Toolbar ✓, External Tools Toolbar ✓, Multi SSH Toolbar ✓ │ Full Screen ✓ **F11**
* **Tools:** Unlock passwords…, Lock passwords, Set or change file password… │ Connect with different credentials…, Reconnect all connections │ External tools…
* **Help:** Help contents │ Website, Support forum, Chat, Community, Report issue │ Check for updates │ Donate │ About CMRemote

Production C++ renames and enables several actions at runtime (`MainWindow.cpp`, `MainWindowFiles.cpp`).
The runtime menu capture in Phase 2 (`reference/qt/menus.json`) is authoritative for text and enabled state.

Shortcuts: F11 Full Screen; ⌘, / Ctrl+, Settings; **Ctrl/⌘+Shift+C** Connect, **Ctrl/⌘+D** Duplicate,
**F2** Rename, **Del** Delete, **Ctrl/⌘+↑/↓** Move up/down (all tree-scoped, `WidgetWithChildrenShortcut`);
Return in Quick Connect connects; Enter/focus-out commits a Config cell, Escape cancels; middle-click
closes a session tab; terminal Copy/Paste shortcuts in `TerminalView.cpp`; pointer capture release chord
shown in the session menu ("Capture mouse (%1 to release)"). `command_as_control` preference maps ⌘ to
Ctrl for RDP/VNC.

### Context menus

| Surface | Items (order) |
|---|---|
| Connection tree (`treeMenu`) | Connect ⇧⌘C · Connect (with options) ▸ [Connect to console session (RDP), Connect in fullscreen mode, Connect without credentials, Choose panel before connecting] · Disconnect │ External Tools ▸ [tools…, Configure External Tools…] · Transfer File (SSH) │ Duplicate ⌘D · Rename F2 · Delete… Del │ Import ▸ [Import from file…, Import from PuTTY…] · Export to File… │ New connection · New folder │ Sort ▸ [Ascending (A–Z), Descending (Z–A)] · Move up · Move down │ *(file root only)* Acknowledge durability warning…, Unlock passwords…, Lock passwords, Set or change file password…, Repair IDs, Save connection file, Close connection file |
| Session tab | Terminal Settings… (SSH) · Reconnect · Connect with different credentials… · Disconnect · Save as connection… · Share clipboard for this session ✓ (RDP; text-only variant for VNC) · SmartSize ✓ · Capture mouse ✓ · Close tab · Rename tab · Move to panel ▸ [panels…, New panel to the right, New panel below, New window] │ Fullscreen · Minimize │ Transfer File (SSH) · External Tools ▸ │ Configure External Tools… |
| Config grid | Edit password… · Clear password · Choose SSH key file… · Choose shared folder… · Use inherited value · Show Help Text ✓ |
| Notifications | Copy · Delete (selected) or Copy All · Delete All |
| Panel (group) tab / dock title | ADS title-bar menu: tabs list, Rename, Close (General cannot close), detach |
| Terminal | Copy · Paste · Terminal Settings… |
| Remote desktop surface | **none** — right-click goes to the remote computer |

## 4. Application states

* **Document:** none / loading / open / protected-locked / unlocked / busy (save in flight) / durability warning / corrupt-rejected. Multiple files each with its own root.
* **Selection:** nothing, file root, folder, connection; Config mode scope (Properties always; Inheritance only inside a folder; Default modes only at file root).
* **Config cell:** idle, editing, invalid (Retry/Revert/Cancel), inherited (normal weight) vs local (bold).
* **Session:** connecting, credential prompt, certificate/host-key prompt, connected, pointer captured, clipboard sharing on/off, disconnected-by-user, disconnected-by-server, error, reconnecting, fullscreen, minimized fullscreen, SmartSize/fit.
* **Layout:** default, reset, docks floated/auto-hidden (pinned to edge), panels split, toolbars locked, Quick Connect hidden, fullscreen main window (F11).
* **Theme:** light (default), dark, system (follows OS and its changes).
* **Empty states:** no connections file, empty tree, no sessions ("Double-click a connection to open it here."), empty notification list (commands disabled).
* **Errors:** startup data migration failure, profile load failure, save failure, connection failure messages in the session surface, notifications pane entries.

## 5. Theme and styling system

One stylesheet (`theme.qss`, 71 rules) on top of the **Fusion** style and a custom `QPalette`; widgets never
style themselves. All colors resolve through palette roles, so the same rules serve both themes. Full values in
`design-tokens.json`. Highlights:

* Light theme is "classic Windows": window `#f0f0f0`, base `#ffffff`, button `#e5e5e5`, mid `#ababab`, highlight/accent `#0078d7`.
* Dark theme is Visual Studio Dark: window `#252526`, base `#1e1e1e`, button `#2d2d30`, mid `#3f3f46`, accent `#007acc`, highlight `#0078d7`.
* Fixed colors: session surface `#191919`, session message `#dddddd`, capture hint `#1f4e8c`.
* Dock title bars are 21 px; button-colored when inactive and accent when the pane has focus. Pane borders are 1 px button; splitter handles are 4 px window-colored.
* Scroll bars are 14 px, flat, with a 4 px-radius handle in placeholder color, window-text on hover, and no arrows. This is the **only rounded corner** in the app.
* No application shadows. Native window and menu shadows only.
* Dark-theme icon recoloring (`ThemeIcons::dark`) inverts neutral grays of Visual Studio-style PNGs and swaps three accent colors.
* Dock button glyphs (close, pin, menu, undock, minimize) are vector-drawn at 10 px with a 1.2 px stroke in button-text color, at 35 % alpha when disabled.

### Typography (measured)

`test.ui` requests Arial 9 pt, but on macOS the rendered UI uses Qt's default **.AppleSystemUIFont (SF Pro) 13 px**.
The font probe gives 13 px ascent / 3 px descent / 16 px line, and "Production" advances 65 px, which matches
the screenshot. Bold is used for the title-bar title, the Config help title and local property values.
Tooltips are 11 px. Native menus use system metrics. Terminal default: Menlo 12 pt.

### Measured geometry (macOS, 1×; AX tree of the running app)

```
Title row 0–32: traffic lights x=8/31/54 y=8 16×16; "Connect:" 85,3 55×25; combo 144,3 180×24;
                RDP split button 328,3 56×25; globe 388,3 25×25; separator at y=31
Left column 0–226, splitter 226–230, General 230–1129
Connections: title bar 32–53 (text x=14, pin 175 / close 200, 25×21); toolbar 55, buttons 25×25 at x=2/28/54/80;
             tree 81–266 (rows 19, root x=17, children x=33); search 266–290 (h 24)
Splitter 291–295
Config: title 296–317; toolbar 318 (2,28 │ 61,87,113,139 │ 172,198); grid 344–528 (rows 23; category indent 15;
        name col 29–141; value col 141–227); splitter 528–532; help title 537, text 555
```

## 6. Icons and graphical assets

* `vendor/mremoteng-assets/`: 86 aliases for 85 upstream images (46 `Resources/*.png` + `Connection.ico` under `:/original/`, the 39 `Icons/*.ico` under `:/connection-icons/`), plus 2 extracted reference PNGs. Hashes and provenance are in `manifest.json`. **Per-image redistribution rights are unresolved** (see `docs/dependencies.md`). The GPUI build reuses the same files and inherits that status.
* `app/assets/branding/`: CMRemote monogram at 16–1024 px, `.icns`/`.ico`.
* Code-drawn: dock glyphs, question-mark message icon, title-bar separator, tree branch indicators (Fusion), checkmarks/arrows (Fusion), menu-button arrows.
* `app/shaders/`: RHI vertex/fragment shaders for the desktop view.

## 7. Window-management behavior

ADS docking with opaque drags; pane drags may split or tab with panes; session drags are confined to
session panels (`ShellDockManager::allowedDockAreas`). Tabs reorder by dragging, move between panels and
windows, and tear out into new windows; dropping a window's only tab onto another strip merges it back.
Session panels take the free space (stretch 1), while side panes keep their size. A collapsed panel takes
half of its neighbour. Closing General hands its space to session panels. Auto-hide side bars use VS-style
edge tabs. Reset layout restores the left stack (226 px, 21:25 split), hides Notifications, and focuses
Connections. Full Screen (F11) is the native macOS fullscreen. Per-session fullscreen uses its own window.
New connections open in the window whose tabs were used last.

## 8. Protocols and features

| Area | Implementation |
|---|---|
| RDP | FreeRDP 3.32.1 in a C++ worker thread: NLA/TLS/RDP security policies (warn/don't connect/always), gateway, H.264/AVC (OpenH264, downloaded on first launch, Options → Remote Desktop), GFX, dynamic resize (DISP), fit/fixed resolution, color depth, cache/wallpaper/themes/font smoothing, console session, server cursors, US-layout scancodes + Unicode fallback, mouse buttons + vertical wheel, clipboard text + files (CLIPRDR file contents, 10,000-item cap, temp folder `CMRemote-clipboard-XXXXXX`), shared folder drive redirection, sound redirection settings. |
| VNC | LibVNCClient: VncAuth, VeNCrypt Plain/TLS/X509 (system trust + imported CAs + always-trusted servers), clipboard text, resize-to-fit/SmartSize, view-only. |
| SSH | Rust russh + Tokio: password and OpenSSH private key (bounded), host keys accepted silently by default with a key store, SCP upload, libvterm terminal, Multi SSH toolbar broadcast. |
| Files | mRemoteNG confCons.xml 2.6–2.8 (AES-GCM, PBKDF2-HMAC-SHA1, full-file encryption), atomic same-directory replace, multiple open files, import (mRemoteNG XML/CSV, .rdp, RDCMan .rdg, PuTTY CM .dat, PuTTY registry), export XML/CSV. |
| Other | External tools with `%HOSTNAME%`-style substitution, Check host status (TCP probe), auto-update (GitHub, verified, deferred install), preferences.json, terminal-appearance.json, ssh-host-keys.json. |

## 9. Platform-specific behavior

* **macOS:** native menu bar and app menu, Preferences ⌘,, Quick Connect in the title bar with drag/double-click-zoom on empty title space, native fullscreen workarounds (`NativeWindowMac.mm`: keep hidden after fullscreen exit, deferred miniaturize), ISO keyboard key-code swap, pointer capture (`PointerCaptureMac.mm`), ⌘-as-Ctrl preference, `.dmg` packaging, self-updating app bundle.
* **Windows:** in-window menu bar, Segoe UI, PuTTY registry import, installer/portable packages, setup program runs after the window closes.
* **Linux:** in-window menu bar, X11/Wayland via Qt, AppImage (self-updating) and Flatpak, X11 selection clipboard excluded.

## 10. Audit findings that shape the port

1. **The font is not what the form says.** Parity targets SF Pro 13 px on macOS, not Arial 9 pt.
2. **Docking is the largest single UI subsystem** (ADS: tear-out, auto-hide, focus highlight, drag previews, persistence). GPUI and GPUI Kit have resizable panels but no docking framework, so it must be custom-built.
3. **The property grid** (`QtTreePropertyBrowser` + `ProfileEditor`: categories, inheritance bolding, inline editors, enum/bool/path/password editors, help box, four modes) has no GPUI Kit equivalent that reproduces it. It must be custom-built too.
4. **Native-feeling details** (Fusion branch arrows, tool-button press/checked bevels, combo arrows, menu-button arrows) are Fusion-drawn. They must be redrawn to match, not substituted.
5. **The desktop view is GPU-composited** (QRhi). GPUI also renders on Metal, so frame upload throughput is the key question for the prototype.
6. **Accessibility:** Qt exposes a full AX tree, which the parity tooling uses for geometry. GPUI's AX support is a known gap; see Phase 3 limitations.
