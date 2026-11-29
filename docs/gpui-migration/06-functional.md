# Phase 6 — Functional parity (RDP, VNC, SSH)

The GPUI app now opens real sessions from the connection tree. RDP and VNC use the Phase 3
desktop view. SSH uses a new terminal that runs the same core transport and the same
libvterm screen model as Qt. One command checks the result against owned loopback fixtures:

```
python3 tools/parity/fixtures.py up            # build and start the Dockerfile fixture targets
.dev/parity-venv/bin/python tools/parity/functional.py
python3 tools/parity/fixtures.py down
```

## What was built

| Piece | Where | Qt counterpart |
|---|---|---|
| Terminal screen | `gpui/crates/terminal/shim/terminal_shim.c` | `TerminalScreen.cpp`, ported to C without Qt: libvterm 0.3.3 (the same library and version), damage, scroll, the 256-color ramp, key and text encoding, and a 32 KiB output cap. |
| SSH session | `gpui/crates/terminal/src/lib.rs` (`SshSession`) | `SshWorker` and `ssh_bridge`. Both sides call the same `remotemanager_core::ssh::transport`. Names resolve off the UI thread. Server host keys are accepted without prompting or saving, as `SessionPane` does. |
| Terminal view | `gpui/crates/app/src/sessions.rs` (`TerminalView`) | `TerminalView`: Menlo 12 pt, Classic colors (fg 187,187,187 on black), block cursor, keys and text, grid fit on layout. The pty size goes to the server only while connected (`SessionPane`: `if (active_) emit resized`). |
| Session tabs | `sessions.rs` (`SessionTab`), `shell.rs` (`connect_profile`, `session_panel`) | `SessionPane` plus the General panel strip. Double-clicking a connection connects, an open profile focuses its tab, and closing a tab disconnects. |
| Data | data dir `freerdp/` | Same directory as Qt. Sessions write no `ssh-host-keys.json`, and neither does Qt. |

## Harness

`tools/parity/functional.py` launches the release-identical debug bundle with `--parity`.
It runs against a separate data directory (`/Users/Shared/cmremote-parity/functional`) and a
generated `confCons.xml`. It drives the app over the parity socket the same way a user would:
- it connects from the tree;
- it enters RDP and SSH credentials in the credentials prompt and presses OK (`dialog-password`
  reads the secret from a file inside the app; `dialog-accept` keeps the prompt's fields). VNC
  passwords still come from the `credentials` command, because Qt's in-handshake VNC prompt is not
  ported;
- it types and clicks through the session's own input path.

Each check observes the remote side, not the client's own state:
- **SSH:** the shell's echoed output and `stty size`.
- **RDP:** the fixture's Tk app logs every key and button it receives (`/tmp/rm-input` in the container).
- **VNC:** frame hashes change when the remote desktop reacts.

The app is never shown or focused, so the user's work is not interrupted. Secrets are read from
`build/parity/fixture-secret` and `build/parity/ssh/id_ed25519`. They are never printed or put on a
command line.

## Results (macOS 27, Apple silicon)

30 of 30 pass. RDP and SSH logins go through the credentials prompt, or a saved password the Qt app wrote. The suite also passed after `fixtures.py down && up` rebuilt the fixtures from
scratch. The full report is in `phase6/report.json`.

| Test | Result |
|---|---|
| `ssh_password` | Password login with no host-key prompt and no key saved, as Qt. `echo parity-$((6*7))` comes back as `parity-42`. |
| `ssh_key` | ed25519 key login. |
| `ssh_resize` | A window resize changes the grid from 124×39 to 189×67, and the remote `stty size` reports `67 189`. |
| `ssh_wrong_password` | The session ends as failed. |
| `ssh_unreachable` | A closed port fails cleanly. |
| `vnc` | The server's VncAuth challenge opens the password prompt; login at 1280×800 (SmartSize then resizes it to the panel, see `vnc_smart_size`). A right-click opens the remote desktop menu, and Escape closes it. |
| `vnc_wrong_password` | The session fails with `VncWorker`'s text: "The VNC server rejected the password. (Authentication failure)". |
| `vnc_cancel` | Cancel in the prompt ends the attempt; the tab stays for Reconnect. |
| `notifications` | Opening, state and Disconnecting notifications for a VNC login match the Qt app's. |
| `rdp` | NLA login at 1024×768. Typing `parity` and a click at (200,150) arrive in the remote app. |
| `rdp_wrong_password` | xrdp shows its own login screen, and the user session receives nothing. |
| `tabs` | Connecting an open profile focuses its tab. Disconnect closes the tabs. |
| `tree_menu` | Disconnect is disabled with no session. Context menu → Connect opens the session, after which Disconnect is enabled, and Disconnect closes the tab. |
| `folder_connect` | Connect on a folder of two SSH connections opens one prompt, then the second only after the first session opens, as `continueFolderConnect` does. Both sessions reach the shell. |
| `ssh_saved`, `vnc_saved`, `rdp_saved` | A password the Qt app saved and reviewed (`qt_parity_driver --save-passwords`, the same `ConnectionXml` code) signs in with no prompt. VNC sends it only for the server's VncAuth challenge. |
| `review_passwords` | The same file without CMRemote's bindings (a native mRemoteNG file) opens "Review imported passwords" on Connect. Cancel connects nothing; Yes binds the passwords in memory and signs in with them. |
| `rdp_keyboard` | GPUI key events dispatched through the window to the focused desktop view: `k`, Shift+`K`, `@` (no key code: Unicode) and Return reach the remote Tk app. |
| `session_menu` | The session tab menu on a connected VNC session: items and enablement, Share clipboard turns sharing off, Disconnect keeps the tab (Disconnect then disabled), Reconnect signs in again in the same tab, Close tab closes it. |
| `session_fullscreen` | Fullscreen on the session tab moves the session into its own window (kept off screen in parity runs) and out of the panel; the desktop keeps presenting frames there. Unpinned, the connection bar retracts 1.5 s after entering with the pointer away, returns when the pointer touches the top 3 px, stays while the pointer is within its reach and while pinned. Exit fullscreen returns the tab to its panel; the window's close button closes the session. Connect (with options) › Fullscreen opens a session straight into its window, and Close connection ends it. The driver sets the pointer position (`fullscreen-pointer`), since the parity window is never under the real pointer. |
| `vnc_smart_size` | SmartSize (the profile default) resizes the TigerVNC desktop to the panel; the tab menu's SmartSize off restores the size the server started with (1280×800), on again follows the panel. The Qt app measured the same with its driver (896×546 / 1280×800 in a 1129×603 window). |
| `rdp_capture` | Capture mouse from the tab menu; 120,80 points of raw motion move the remote pointer to 120,80 (xrdp takes no relative input, so the virtual absolute pointer is used) and a click lands there in the remote app; Control+Option releases and captures again; disconnecting releases. |
| `rdp_idle` | A Minutes to Idle connection (the driver's 3 s interval) stays connected while keys are typed, then disconnects with Qt's status text and notification; the tab stays. |
| `vnc_certificate` | VeNCrypt X509Vnc with the fixture's private-CA certificate: the review dialog opens (status "VNC — review the server certificate"); Cancel fails with "The VNC server certificate was not trusted, so the connection was canceled." and keeps the tab; Connect once reaches the password prompt and saves nothing; Always trust pins the certificate in `vnc-certificates.json` (mode 0600), and the next connection goes straight to the password prompt. |
| `rdp_gateway` | An RD Gateway with separate credentials and no saved gateway password (a local `openssl s_server` stands in for the gateway): after the gateway's TLS handshake FreeRDP asks, and the credentials prompt opens without the clipboard option ("RDP gateway 127.0.0.1:34443", 200 × 212). Cancel fails with "The connection was canceled. (ERRCONNECT_CONNECT_CANCELLED)", then "disconnected — RDP disconnected" follows as in Qt; an answer lets FreeRDP continue. |
| `file_unlock` | A connection file with its own master (set by the Qt app's `ConnectionXml::changeMaster`): opening it asks for the password and notes "(locked; …)"; Cancel leaves it locked; connecting a saved-password connection asks again; a wrong password asks for the next attempt; the right one posts "Unlocked …" and the saved password signs in; Lock passwords locks it again. |
| `rdp_clipboard`, `vnc_clipboard` | Session clipboard sharing in both directions against the app's private clipboard (parity runs never touch the user's). `clipboard-focus on` stands in for a focused desktop in an active window, since the parity app is never focused. The RDP fixture runs its clipboard mode (`tests/rdp-fixture/session_features.py`) in a fresh container; the VNC fixture image now includes `xclip`. |
| `server_cursors` | Over the presented desktop the view shows the server's cursor (TigerVNC's XFCE pointer, the RDP session's 32×32 pointer at 64×64 device pixels on a 2× display); outside it, the local arrow. |

Screenshots (offscreen captures of the real window): `phase6/ssh-session.png`,
`phase6/rdp-session.png`, `phase6/vnc-session.png`.

## Parity matrix

Status values:
- **Verified:** an automated check against a fixture.
- **Ported:** implemented the same way as Qt, but not covered by a test.
- **Partial:** implemented with a known difference.
- **Missing:** not ported yet.

### Sessions (common)

| Feature | Status | Notes |
|---|---|---|
| Connect from the tree (double-click, context menu Connect, folder Connect) | Verified | `tree_menu` picks Connect from the real popup. Double-click takes the same `connect_profile` path. `folder_connect`: a folder connects its members one prompt at a time and skips open ones, as Qt does. |
| Tree Disconnect (enabled only with a session in scope; closes the tabs) | Verified | `tree_menu` |
| Other tree menu commands (Duplicate, Rename, Delete, Import, Export, Sort, Move, file commands) | Missing | The popup is pixel-matched (Phase 4b), but picking these items only closes it. |
| Focus an existing session for the same profile | Verified | `tabs` |
| Close tab disconnects | Verified | `tabs` |
| Session pane: dock tab (icon, "VNC · name", close button), status label, desktop placeholder | Verified | `session-vnc-password-light` (99.38% exact). The status texts are `SessionPane`'s and the workers' (for example "VNC — password required"); before the first frame the desktop shows Qt's "VNC desktop / Waiting for decoded frames." on the base color, and black letterbox bars after. |
| Credentials prompt, RDP and SSH (`PromptCredentialProvider`, `SshCredentialsDialog`) | Verified | RDP and SSH connections without a usable saved password ask first, as Qt does. Pixel-matched (5 references, see below). The other RDP and SSH tests log in through it. |
| Saved passwords (`ConnectionCrypto`, `ConnectionXml::password`, `ConnectionMetadata` bindings) | Verified | `ssh_saved`, `vnc_saved`, `rdp_saved`. `cmremote-connections` ports the value codec (PBKDF2-HMAC-SHA1, AES-256-GCM with a 16-byte nonce and the salt as AAD), the canary, the encrypted credential bindings and the account rules: a password is used only by the connection, account and source it is bound to. Folder connect falls back to the folder's password. Unit tests decrypt values and bindings written by the Qt app (`gpui/crates/connections/tests/data/saved.xml`), fully encrypted files included. |
| Review imported passwords (`MainWindow::reviewFilePasswords`) | Verified | `review_passwords`; references `dialog-review-passwords-light/dark` (97.6% / 96.6% exact, 99.98% near; the rest is ±1 glyph antialiasing). QMessageBox port (`message_box.rs`): the Cocoa theme's 'caut' alert icon from AppKit, drawn as QIcon draws it (the 128 px representation smooth-scaled to 96), the plain-text label, and the "&Yes" mnemonic shaped and underlined as QPainter does. Qt lists the accounts in QHash order, which varies between runs; the port lists them in document order. |
| File master password (unlock a protected file) | Verified | `file_unlock`; 3 references (`dialog-file-unlock` light and dark, and `-retry` with the error; 97.7–98.5% exact, the rest is the text caret Qt blinks). `FilePasswordDialog` in Unlock mode with `processFileUnlocks`' title, hint and attempts (three, then the error is posted); the hint MainWindow sets after the dialog was sized is clipped as Qt's is (`qt_format_text` lays out lines until the label is full, then centers them). Unlock and Lock passwords from the file's menu; a connection of a locked file asks first and continues once unlocked. `MainWindow::fail`'s warning box after the third attempt is not ported (the error is posted). |
| Save connection file | Missing | Reviewed bindings stay in memory until saving is ported. |
| VNC password prompt during the handshake (`VncCredentialsDialog`) | Verified | `vnc`, `vnc_wrong_password`, `vnc_cancel`; 3 references (98.5–99.3% exact). The session thread waits for the answer as `VncWorker` does; Cancel ends the attempt and keeps the tab. The username variant (VeNCrypt Plain) is ported but untested: the fixture uses VncAuth. |
| Save to Connections from the prompt | Partial | Qt shows it only for Quick Connect sessions and hides it for saved profiles, as the port does. Quick Connect sessions are not ported, so the GPUI prompt never shows it. |
| Reconnect, Connect with different credentials | Missing | |
| Session tab context menu | Partial | `menu::session_menu` (MainWindow::sessionMenu): items, icons, check states and enablement as Qt (reference `menu-session-vnc-light`, 98.9% exact). Working: Reconnect and Connect with different credentials (same tab), Disconnect (the tab stays), Share clipboard, Close tab, Disconnect other tabs / tabs to the right, Minimize tab, and Rename tab (`rename.rs`: the window-modal QInputDialog with the title selected, references `dialog-rename-tab-light/dark` 97.3% / 98.9% exact, the rest is selected-text antialiasing; a trimmed, non-empty name becomes the title). The tab also activates on click and closes from its close button. Not ported yet: Terminal Settings, Save as connection, Move to panel, Transfer File and External Tools. Fullscreen: see below. |
| Multiple session panels, drag tabs, tear out to a window | Missing | Needs the custom docking layer (audit finding 2). |
| Per-session fullscreen window with the floating bar | Verified | `fullscreen.rs` (FullscreenWindow, SessionFullscreenController): the session leaves its panel for its own window, which goes fullscreen; the connection bar (pin, title, Minimize, Exit fullscreen, Close connection) retracts and reveals with Qt's timings and 160 ms cubic slide, and the pin is shared by every window. Exit returns the tab to its panel as the current tab; the session ending, Close connection and the window's close button behave as in Qt; RDP connections whose resolution is Fullscreen and Connect in fullscreen open there. The bar's style icons are Qt's own pixmaps (`gpui/crates/assets/qt-style/`, saved by the Qt driver's `icon-of`). References `fullscreen-session-vnc-light/dark` (99.8% exact): the Qt driver keeps Qt's fullscreen window off screen (`WA_DontShowOnScreen`) and grabs it, so neither app takes over the display. Minimize leaves native fullscreen first (AppKit cannot miniaturize a fullscreen window) and returns to it from the Dock; that path is not covered by a test. The bar's tool tips wait for the tool tip port. `session_fullscreen`. |
| Middle-click to close a tab | Missing | |
| Panel focus highlight (accent strip when focused) | Missing | Focus is not tracked, so the strip always draws unfocused. |
| Notifications for sessions (Opening, each state, Disconnecting) | Verified | `notifications` compares a VNC login with the Qt app's list (recorded with the Qt driver's `notices`). Levels follow MainWindow: Error when failed, Warning when disconnected and for session notices. The Warning and Error icons are the Cocoa theme's alert images ('caut', 'stop') from AppKit; the 16 px pixmaps match the Qt driver's `icon-pixmap` output to within 1 level. |

### RDP

| Feature | Status | Notes |
|---|---|---|
| NLA login (FreeRDP 3, same C API and settings path) | Verified | `rdp` |
| Wrong password does not reach the session | Verified | `rdp_wrong_password` |
| Keyboard | Verified | `rdp`, `rdp_keyboard`. `remote-view/src/input.rs` ports `DesktopView::key`: Qt key codes first (`scanCode`), else the physical key from the native event (`physicalScanCode`, with the ISO section/grave swap from `KBGetLayoutType`), else the text as Unicode; Command sends the Windows key and Control sends Ctrl unless Settings makes Command send Control; held keys are released on focus loss. |
| Mouse buttons and position mapping through letterboxing | Verified | `rdp` (the click lands at the exact desktop pixel) |
| Vertical wheel | Ported | `DesktopView::wheelEvent`: one wheel PDU of the clamped angle delta, never a zero one, with Qt's Cocoa angle conversion (2 per pixel, ±120 per line event). |
| Modifier tracking, ⌘ as Ctrl preference | Ported | Modifier presses and releases from the native flags-changed event (left/right by device mask); Settings' Command-as-Control applies (`input::set_command_as_control`). |
| Fit to window, letterboxing | Verified | Screenshot. Bars are black, as DesktopView draws them after the first frame. |
| Initial desktop size (`RdpOptions::initialSize`) | Verified | `rdp`: a "fit" profile opens at the session panel's desktop area, 897×530 in a 1129×603 window, as the Qt app does (measured with both drivers). Fixed resolutions use their size; SmartSize and Fullscreen the screen's. |
| Dynamic resize (DISP, RdpDesktopFit) | Ported | `rdp_shim.c` sends DISP monitor layouts; `RemoteDesktopView` debounces panel size changes (200 ms, then up to six 1 s retries until a frame confirms). The xrdp fixture ignores DISP in both apps, so the size after a window resize stays 897×530 in each. |
| Profile settings (color depth, console session, bitmap cache, wallpaper, themes, font smoothing) | Ported | `applyProfileSettings`, mapped from the profile's effective values with `sessionTarget`'s defaults. |
| Security protocol, server authentication, CredSSP, load balancing, gateway | Ported | `applyRdpSecurity` and `rdpSecurityConflict` (conflicts fail before connecting with Qt's texts). Certificates FreeRDP can't verify are accepted for the session unless Server Authentication is "required", as `rdpCertificateDecision` does. FreeRDP's credential requests (`AuthenticateEx`: the gateway's, or the server's when a username or password is missing) wait for the in-session prompt as `RdpWorker::credentials` does (`rdp_gateway`; references `dialog-credentials-rdp-gateway-light/dark`, 97.8–98.3% exact). The answer is for the session only. After a failed connection the worker reports "disconnected" too, and RDP states are no longer collapsed when queued together (Qt queues each `stateChanged`; only VNC's are polled). |
| Failure texts | Ported | `rdpFailureText` with the FreeRDP error name and hint; the disconnect texts are RdpWorker's. |
| H.264 / GFX | Ported | RdpGraphicsPolicy::Gfx (Qt's default): the GFX pipeline with RemoteFX, H.264 when FreeRDP can load OpenH264, publishing once per frame as `RdpGfxPipeline` does. The OpenH264 download preference (OpenH264Codec) is not ported. |
| Server cursors | Ported | `remote-view/src/cursor.rs`: `scaleRemoteCursor`'s size and hotspot, set as an `NSCursor` while the pointer is over the presented desktop (or buttons are held); the arrow elsewhere. A hidden server cursor is blank. `server_cursors` checks VNC and RDP. |
| Clipboard text | Verified | `rdp_clipboard`. `rdp_shim.c` ports `ClipboardProtocol`'s text path (Qt's capability flags, format lists, one outstanding request, the 15 s response timeout); `app/src/clipboard.rs` ports `SessionClipboard` and the endpoint (permission, route and host-revision stamps, echo suppression, focus). Sharing starts on connect from the connection's Clipboard or the prompt's check box. A remote copy with a newline and an emoji reaches the host clipboard; host text pastes remotely; a blurred session fetches nothing. |
| Minutes to Idle | Verified | `rdp_idle`: `IdleTimeout` armed while connected, restarted by local keyboard, text, pointer and wheel input (not relative capture motion, as in Qt); on expiry the session ends as "disconnected" (the notification carries the hidden status text, "Embedded RDP connected", as Qt's does) and the status reads "Disconnected after N minute(s) without input (Minutes to Idle). Use Reconnect or close this tab." The driver shortens the interval (`idle-interval`). |
| Clipboard files | Missing | `ClipboardFiles.cpp` (file lists, contents streaming, locks) is not ported; file formats the server offers are ignored. |
| Shared folder, sound redirection | Ported | `applyRdpSharedFolder` (one folder as a drive) and `applyRdpAudio`. |
| Unicode key fallback, ISO key swap | Verified | `rdp_keyboard` (`@` as Unicode); the ISO swap follows `KBGetLayoutType` (see Keyboard). |
| Pointer capture | Verified (simulated) | `rdp_capture`: the tab menu's Capture mouse (enabled for a connected RDP session) captures; raw motion converts local points to remote pixels at the presentation scale and moves the remote pointer (relative input through `freerdp_input_send_rel_mouse_event` when the server reports `HasRelativeMouseEvent`, else a virtual absolute pointer that follows the server's SetPosition); clicks land at the remote pointer; Control+Option (pressed and released alone) toggles it; focus loss, window deactivation and the session ending release it. The capture hint row ("Mouse captured — press Control+Option to release", #1f4e8c) sits above the desktop while captured. On macOS the pointer is warped to the desktop's centre, detached (`CGAssociateMouseAndMouseCursorPosition`) and hidden, and deltas are read from the mouse event being dispatched. Parity runs simulate capture so the user's pointer is never detached; the native path and the hint row's pixels are not covered (Qt captures only in an active window, which a non-disruptive run cannot have). |

### VNC

| Feature | Status | Notes |
|---|---|---|
| VncAuth login (LibVNCClient) | Verified | `vnc` |
| Wrong password | Verified | `vnc_wrong_password` |
| Keyboard and mouse | Verified | `vnc` (right-click menu, Escape). `VncDesktopView::key`: named keysyms (keypad, left/right modifiers, Command as Super), text keysyms (Latin-1 or Unicode), per-key held symbols released with the last key holding them; pointer clicks start inside the desktop and drags clamp; wheel pulses per 120 angle or 40 pixels with the 256-pulse limit; input released on focus loss and window deactivation. IME composition is not ported. |
| Fit to window | Verified | Screenshot |
| SmartSize (SmartSAspect / SmartSNo) | Verified | `vnc_smart_size`: on, `RdpDesktopFit` resizes the server desktop to the panel (ExtendedDesktopSize) and a desktop that cannot follow is scaled to fit; off, the desktop shows at one point per pixel, centered, scaled down only when larger than the panel (`actual_size`, unit-tested), and the server returns to the size of the connection's first frame. Reconnect takes the profile's value again, as `startVnc` does. Before this, GPUI never resized VNC desktops, unlike Qt. |
| Lossless encodings and settings as `VncWorker` (no JPEG, same order, compression 6) | Ported | Fixed in Phase 7. |
| VeNCrypt X509 certificate review (`VncCertificateDialog`, `VncTrustStore`) | Verified | `vnc_certificate`; 4 references (`dialog-vnc-certificate`, `-changed`, light and dark; 97.4–98.5% exact, SSIM 0.9997–0.9998). The handshake's certificate is verified as `verifyVncCertificate` does (OpenSSL with the imported authorities, then the Keychain, whose reason text is kept), then against the certificate pinned for the host and port, and otherwise waits for the review: Question icon for an unverified certificate, Warning and "Replace and always trust" when it differs from the pinned one. Always trust pins it in `vnc-certificates.json` next to the preferences (Qt's format, atomic replace); a save error posts Qt's "trusted for this session only" warning. The references use a fixed certificate (`tools/parity/fixtures/vnc-review-*.der`, the drivers' `certificate-review`), since the fixture makes a new one at each start. Importing authorities (Settings → Remote Desktop) is not ported. |
| Username + password variant | Ported | VeNCrypt Plain's username field in `VncCredentialsDialog`; not covered by a test. |
| Clipboard text | Verified | `vnc_clipboard`: host text reaches Xvnc as ISO 8859-1 cut text (other characters become `?`, as `latin1CutText`), and a server copy reaches the host clipboard. |
| View-only | Ported | The profile's `view_only`: no keyboard, pointer or wheel input reaches the server, and the desktop is never resized. Not covered by a test. |

### SSH

| Feature | Status | Notes |
|---|---|---|
| Password login | Verified | `ssh_password` |
| Private key login (OpenSSH ed25519) | Verified | `ssh_key` |
| Key passphrase | Ported | The prompt's Passphrase field goes to the transport. Not tested: the fixture key has no passphrase. |
| Server host key accepted without prompting or saving (`SessionPane`) | Verified | `ssh_password`: no prompt, and no `ssh-host-keys.json` afterwards. Qt behaves the same, as checked by the Qt driver during Phase 7. |
| Host-key dialog (`SshHostKeyDialog`) | Not applicable to sessions | Qt uses it only for SCP transfer, which is not ported. |
| Failure states (auth, unreachable) | Verified | `ssh_wrong_password`, `ssh_unreachable` |
| Terminal emulation (libvterm 0.3.3, same screen model) | Verified | Prompt and command output are read back from the grid. |
| Window resize to pty size | Verified | `ssh_resize` |
| Keys: text, Enter, Tab, Backspace, Escape, arrows, Home/End, PgUp/PgDn, Insert/Delete, Ctrl/Alt | Ported | `Key` covers TerminalScreen's key map. |
| Function keys F1–F12 | Missing | |
| Terminal appearance (font, size, colors, cursor, `terminal-appearance.json`) | Partial | Classic defaults only. The settings page is not ported. |
| Scrollback | Missing | |
| Selection, Copy, Paste, terminal context menu | Missing | |
| Bold, underline, reverse attributes | Partial | Colors and reverse are applied. Bold and underline styling are not yet drawn. |
| SCP file transfer | Missing | |
| Multi SSH broadcast toolbar | Missing | |

### Shared infrastructure

| Feature | Status | Notes |
|---|---|---|
| Separate application data | Verified | Every run uses `/Users/Shared/cmremote-parity/*`. |
| Saved (encrypted) `confCons.xml` passwords | Missing | The file loads through the same `remotemanager-core` reader as Qt, but saved passwords are not decrypted yet. Qt prompts when none is saved. |
| External tools, Check host status, import and export | Missing | |
| Auto-update | Missing | |

The Phase 5 visual gate still passes 19/19 with the session code in place (24/24 after the
credentials prompts were added).

## Credentials prompts (added after the final report)

The RDP prompt (a plain `QDialog` from `PromptCredentialProvider`) and `SshCredentialsDialog`
(password and private-key variants) are ported in `credentials.rs`, on a new line edit
(`lineedit.rs`).

| Qt behavior | Port |
|---|---|
| `dialog->open()`, window-modal, frameless, centered by `QDialog::adjustPosition` | A borderless window at the measured Qt offset. The main window ignores input while it is open. |
| Fields prefilled from the profile; focus on the first empty field, otherwise the secret | Same |
| Saved profiles (`methodEditable` false): method combo disabled, key path read-only, key picker hidden | Same. The key picker (`QFileDialog`) is therefore not ported. |
| SSH checks on OK (username, key path, secret length) with the error label | Same messages |
| Empty username after OK: "SSH requires a username." | Same notice |
| Folder Connect waits for each prompt (`continueFolderConnect`) | Same queue; cancel continues with the next member |
| Clipboard-sharing checkbox (RDP) | Ported: the session shares the clipboard when it or the connection's Clipboard is set |

The line edit follows `QLineEdit::paintEvent` with the QSS padding:
- text in a line rectangle 2 px inside the padding, vertically centered in integer arithmetic;
- clipping to the contents rectangle;
- Qt's horizontal-scroll rules;
- U+25CF password echo;
- the placeholder at 50% text alpha, elided, half a pixel lower (QPainter's AlignVCenter);
- a 1 px caret that inverts the base color, as Qt's `RasterOp_NotDestination` caret does over the
  background.

Editing supports typing, IME, selection by mouse and keyboard, Home/End, copy, cut and paste
(paste stops at a line break; copy and cut are disabled in password fields), Tab order, Enter
for OK and Escape for Cancel.

| Scenario | exact | near | SSIM |
|---|---|---|---|
| dialog-credentials-rdp-light | 98.60% | 99.94% | 0.9998 |
| dialog-credentials-rdp-dark | 98.26% | 99.93% | 0.9998 |
| dialog-credentials-ssh-light | 98.98% | 99.99% | 1.0000 |
| dialog-credentials-ssh-dark | 98.33% | 99.98% | 0.9999 |
| dialog-credentials-ssh-key-light | 99.04% | 99.99% | 1.0000 |

The remaining differences are text antialiasing (discrepancy 1). The combo text fix also moved the
Settings theme combo's text by 1 px to Qt's position (dialog-options-light 99.83% → 99.86%).

## VNC transport, prompt and session pane (after the final report)

- **`vnc_shim.c`** replaces the prototype VNC loop with a C port of `VncWorker`'s transport
  thread (and `VncSocket`): name resolution (up to 16 addresses), a 5 s cancellable connect per
  address, the 30 s stage deadline that pauses while a prompt is open, the same LibVNCClient
  settings and security types, `handshakeFailure`'s texts from LibVNCClient's log lines, the
  framebuffer limits, and the "crosses the internet unencrypted" notice. Server cursor shapes,
  clipboard text and desktop resizing are used as Qt uses them (rows below).
- **The VNC prompt** opens when the server's challenge arrives, in its own titled window
  ("Password"), at Qt's measured position.
- **The session pane** had been drawn after the preview window's `#sessionMessage` overlay. The
  real `SessionPane` is a dock tab over a status label and the view; the port now follows it.
- **Notifications.** Both apps read a worker's phase when the UI thread gets to it, so quick
  phases are skipped. The test therefore checks the order, levels and texts, not which
  intermediate "connecting" phases appear.
- **Fixtures.** TigerVNC blacklists the address after repeated failed or cancelled logins
  ("Too many security failures"). VNC tests and captures start on a fresh container
  (`fixtures.py recreate`, `fixtures.fresh`).
- **Focus.** `QWidget::raise()` activates a Qt app on macOS unless `QT_MAC_SET_RAISE_PROCESS=0`;
  the VNC prompt raises itself, so parity launches set it.

## Discrepancies found and fixed during this phase

- **VNC encodings (found in Phase 7).** The GPUI shim used LibVNCClient's defaults, which allow
  lossy JPEG in Tight encoding and a different encoding order. Qt's `VncWorker` disables JPEG and
  sets `zrle tight trle copyrect hextile zlib raw` with compression 6, a shared desktop and the
  cursor sent as a shape. The shim now uses the same settings, so remote pixels arrive losslessly,
  as they do in Qt.
- **SSH host keys.** The first port prompted for unknown keys and saved trusted keys to
  `ssh-host-keys.json`, following the store and dialog code. Driving the Qt release build in
  Phase 7 showed that `SessionPane` answers every host-key request with "accept" and saves
  nothing (`app/SessionPane.cpp`: "Server keys are accepted without prompting or saving
  trust"). The dialog and store are used only by SCP transfer. The GPUI session now does the
  same, and the tests assert it.
- **Pty resize before the session was active** closed the stream ("The SSH session no longer
  accepts input or output"). Qt only forwards a resize while `active_`. The GPUI view now holds
  the size and sends it when the session connects.
- **RDP fixture profile** needed `Resolution` and `Colors` attributes. Qt rejects the profile in
  the same way without them, so this is a fixture issue, not a port difference.
- **Hidden parity windows don't render in GPUI.** The driver draws the window before every
  session query. This affects the test harness only.

## Test oracle notes

- Tk writes `event.type` as a number (`2` is KeyPress, `4` is ButtonPress).
- xrdp without NLA enforcement accepts a wrong password at the protocol level and shows its own
  login dialog. The check is therefore that no input reaches the user session.
- The VNC panel clock changes between frames, so "the menu closed" is checked as a change from
  the menu-open frame.
