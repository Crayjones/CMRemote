# Development and usage guide

<img src="../app/assets/branding/cmremote-128.png" alt="CMRemote wireless monogram" width="128" height="128">

A native remote connection manager inspired by mRemoteNG. Qt 6 Widgets provides the C++ desktop UI; Rust owns profile metadata, inheritance and session records through cxx. C++ owns connection XML, encryption and file persistence. CMake/Ninja builds both halves. The executable and application-data identifiers remain `RemoteManager` so branding does not move existing profiles or settings.

The Designer shell has embedded **FreeRDP 3**, **SSH2 with russh and libghostty-vt**, **PowerShell over WinRM with psrp-rs**, and a **VNC client built on LibVNCClient** for saved connections and temporary Quick Connect targets. Config edits save on Enter or focus loss; connections and folders can move by drag-and-drop. It includes explicit inheritance, typed protocol settings, whole-document password protection, session/panel commands and native macOS menus. SSH supports passwords, bounded OpenSSH private keys, explicit host-key approval and a configurable terminal. It does not launch or reparent an external client. VNC supports VncAuth, Apple Remote Desktop (macOS Screen Sharing) and the VeNCrypt TLS/X509 types; VncAuth, Apple Remote Desktop and Plain sessions are unencrypted. Mock views are explicit test paths, not production Connect fallbacks.

## Native macOS

Requires an existing Apple compiler/macOS SDK, `/usr/bin/python3` with venv support, Perl, make, and network access. The bootstrap checks the Apple tools and stops if they are missing. It does not install Command Line Tools for you.

Required upstream UI images and their notices/provenance are retained in `vendor/mremoteng-assets/`. Builds no longer require an mRemoteNG checkout, .NET projects, or a separate clone.

The canonical macOS development workflow, from the project root, is:

```sh
./scripts/bootstrap-macos.sh --jobs 8
python3 scripts/project.py build
python3 scripts/project.py run
```

Bootstrap uses the current `dependencies.lock.json` pins and project-local SDK. `build`, `run`, `test`, and `package` all configure/build the selected current source tree before using it. A failed build prevents launch or packaging; `run` never launches an old `dist/` application. The normal target is `build/macos/app/RemoteManager.app`, not the standalone preview or `app-mock`.

Run regression tests with `python3 scripts/project.py test`. Add `--demo` to `run` only when you want example development profiles.

`run` keeps data in `.dev/macos/data/`. `--demo` seeds examples only when the development profile file is absent. On macOS, closing the window leaves CMRemote and its sessions running; click the Dock icon to bring it back, and choose Quit (⌘Q) to stop sessions and exit. On Linux and Windows, closing the window exits. For a brief native launch check:

```sh
python3 scripts/project.py run --smoke
# Native Cocoa widget tests, rather than the default offscreen test:
python3 scripts/env.py build/macos/app/qt_smoke
# Separate frontend build without FreeRDP linkage:
python3 scripts/project.py test --mock-only
```

Tools are downloaded or built under `.dev/macos/`; build output is under `build/macos/`. Nothing is installed in Homebrew, `/usr/local`, shell startup files, or global Rust directories. `HOME` is unchanged. Environment wrappers modify only their child commands. Downloads may be large; initial OpenSSL/FreeRDP compilation takes longer than incremental application builds.

## Linux with OrbStack / Docker

On macOS, install/start OrbStack yourself and confirm its Docker context exists. The wrapper selects `--context orbstack` for each command; it never changes the current context. On Linux, it uses the caller's current Docker context. Override command-locally with `RM_DOCKER_CONTEXT=...` if needed.

```sh
./scripts/linux.sh image
./scripts/linux.sh build
./scripts/linux.sh test
./scripts/linux.sh run --demo --smoke
./scripts/linux.sh shell
```

The image contains Linux Qt, Rust, CMake, Ninja and native libraries, separate from the macOS SDK. Container commands use your host UID/GID for the source bind mount. Linux outputs are under `build/linux/arm64/` or `build/linux/amd64/`; Cargo downloads/cache are in `.dev/linux/`. Container SDKs live in image layers at `/opt/remotemanager/.dev/linux`, not in the source bind mount. Container tests use Qt's offscreen platform and require neither XQuartz nor a host desktop environment.

ARM64 is the default on Apple Silicon. AMD64 has a separate image/builder/build directory:

```sh
./scripts/linux.sh image --arch amd64
./scripts/linux.sh test --arch amd64
./scripts/linux.sh package --arch amd64
```

AMD64 on an ARM64 host requires Docker's emulation support and is slower. The AMD64 build, full regression suite and relocated package's XCB/software-OpenGL and crypto checks passed on 2026-10-10; see [validation](validation.md). This does not establish compatibility with every Linux desktop or server. A Linux container build is **not** a native macOS build. `run` in the default container is headless, not a visible Linux desktop.

## Qt Designer shell and standalone preview

Production and the standalone preview share `app/ui/test.ui`, the curated upstream icon catalog, and the first-party `app/ui/branding.qrc` catalog. Both builds use the retained `vendor/mremoteng-assets/` subset; no full upstream checkout is needed. Edit the canonical form in Designer; production behavior is in `MainWindow.cpp`, `MainWindowMenus.cpp` and `ProfileEditor.cpp`.

The standalone preview remains non-networked and in-memory. It does not read production profiles, prompt for credentials or link Rust/FreeRDP:

```sh
python3 scripts/preview-ui.py run
python3 scripts/preview-ui.py test
python3 scripts/preview-ui.py capture
python3 scripts/preview-ui.py capture --menu tree
```

See [source mapping, Designer workflow and preview limits](ui-preview.md). Generated files stay under the platform's `build/.../ui-preview/` directory. The commands use the existing SDK and do not install Designer or .NET.

## Use the application

1. Create a folder or connection through the four-button Connections toolbar (**New connection**, **New folder**, **Expand all**, **Sort**) or the right-click menu. All profiles sit under the fixed **Connections** root.
2. Click/double-click a Config value or press Enter to edit. **Enter or leaving the cell saves it**; Escape cancels that cell. Typing alone does not write. Editing an inherited value creates a local override. Bold values are local; ordinary values inherit. The **Inheritance** view has per-field Yes/No controls; the property context menu can restore inheritance. An explicit empty string differs from inheritance. No Source labels or Apply & Save command are shown.
3. Normal selection/connect/close waits for the save. Invalid values or failed writes keep the unsaved value and the old file/model, with **Retry / Revert / Cancel** recovery. A canceled protected-save unlock blocks the pending command. Post-replacement durability warnings require acknowledgement; they do not undo the committed save.
4. Drag a connection/folder onto another folder or onto Connections to clear its parent. Drop on the upper or lower edge of a row to place it before or after that row, in the same or another folder; a line shows the insertion point and the order is saved in the file. Placing an item where it already is does nothing. A manual placement clears any A–Z/Z–A view sort. Folders have no Hostname. External/cross-window drops, cycles and connection destinations are rejected. The tree changes only after successful replacement; moving a folder preserves its subtree and UUIDs. Inherited settings recompute, while open sessions retain their captured target/options.
5. Set Protocol and Description. RDP uses separate **Username** and **Domain**, plus console/resolution/automatic-resize/color/cache/wallpaper/themes/font settings. A nonempty RDP Domain requires an unqualified Username; qualified names and UPNs remain accepted with empty Domain. SSH sends Username literally; its preserved Domain and RDP-only controls are inactive. SSH Config adds **SSH authentication** (Password/Private key) and **SSH key file** with a captured-owner chooser. Config shows common fields plus fields for the effective protocol, including inherited Protocol and folder defaults; hidden overrides remain intact if you switch back. Server negotiation can override RDP preferences; fixed-size desktops keep aspect ratio and correct pointer mapping.
6. Double-click a saved RDP/SSH2/VNC connection or choose **Connect**. Matching unlocked file passwords are reused in Password mode; otherwise the credentials prompt is session-only, with no remember control. VNC uses the reviewed saved **Password** (the VNC server password) when the server requires one, shows a minimal **Password** prompt only when the server asks and none is saved, and connects without any password when the server offers no authentication; it never sends Username/Domain. Config's masked **Password** row saves a password after association review; a custom file master is optional but recommended because the default key is public. SSH key passphrases are session-only and never taken from saved Passwords. RDP's default **Server Authentication → Ask if authentication fails** (`server_auth=warn`) shows new, unverified, mismatched or changed certificates for review before signing in. **Don't connect** rejects unless the certificate is CA-valid or previously trusted; **Always connect** bypasses verification without a banner. The same policy applies to RDP gateways; existing FreeRDP `known_hosts` entries remain honored, with no new trust writes. An SSH or SFTP server whose key is new or has changed is shown before signing in: **Always trust** keeps the key for that host and port in `ssh-host-keys.json`, **Connect once** uses it for this session only, and **Cancel** stops. Repeated Connect or double-click selects the same owning file/profile's tab across panels; if that tab was disconnected, by you or by the server, it also reconnects there. Double-clicking a folder only expands or collapses it. **Connect** from a folder's right-click menu opens every connection beneath it, one after another; a connection without a username uses the folder's, and one without a usable saved password uses the folder's saved password before prompting. **Disconnect** on a folder disconnects them all.
7. For **Quick Connect**, choose the protocol from the arrow beside the protocol button (RDP by default; VNC, SSH, SFTP, FTP, WinRM, Telnet, RAW or Serial), then enter a hostname/IPv4 with optional `:port`, bracketed IPv6 with optional port, or bare IPv6. The default port is 3389 for RDP, 5900 for VNC, 22 for SSH and SFTP, 21 for FTP, 5985 for WinRM and 23 for Telnet and RAW. For Serial, enter a port name or pick one from the menu's **Serial ports**, optionally followed by the speed: `COM3 115200`. Click the protocol button or press Return. The globe button next to it lists every open connection file with its folders and connections; choosing a connection connects it, like **Connect** in the tree. Used addresses join a bounded history. This creates a temporary session, not a profile. Temporary tabs match the captured protocol/endpoint/account and never alias saved tabs. **File → Save as connection…** saves a new complete profile without its authentication secret or retargeting the temporary session. For RDP and SSH, **Save to Connections** in the Quick Connect credentials prompt opens the same dialog after connecting and also stores the typed password (SSH: Password authentication only, never key passphrases), bound to the saved endpoint and account.
8. Right-click a tab for **Disconnect**, **Reconnect**, **Close tab**, **Rename tab** or **Move to panel**. Disconnect retains the page/registration; Close stops and removes it. SSH/VNC workers retire off the GUI, with reconnect/application closure waiting asynchronously for exit. RDP retains its existing join-on-close behavior. Reconnect creates a fresh worker using committed saved settings or the retained temporary target. Saved reconnect resolves its owning file's latest settings and can reuse matching unlocked Passwords; temporary reconnect prompts again (VNC asks only if the server requires a password).
9. **View → Add Connection Panel** creates another group. **Jump To** focuses existing docks, panels or sessions without connecting or saving. Closing a panel stops its sessions. General cannot close, even after rename. Close all associated tabs, including disconnected tabs in other panels, before deleting a profile subtree.

10. Tabs and panels work like browser tabs and windows. Drag a session tab sideways to reorder it. Drag it up onto another panel's tab to move it there, or onto another window's tab strip to move it into that window. Drag it out of the strip and release elsewhere to open a new window holding it in a new panel; dragging a window's only tab moves the whole window, and dropping it on another strip merges it back so the window disappears. Panels (except General) can be dragged out into their own window and back the same way. A panel emptied by dragging its last tab away disappears. Moving never reconnects. New connections open in the window whose tabs you used last. A dragged-out window's corner menu adds a panel or shows the Connections and Config panes in that window. Closing a dragged-out window ends its sessions after confirmation. **Fullscreen (right-click a tab)** moves the session into its own window that fills the screen to every edge, with black bars only where the remote desktop's shape differs from the screen. The window it came from keeps its panels, docks and other connections, and new connections still open there. A compact bar floats over the top middle with a **pin**, **Minimize** (minimizes only the fullscreen session; restoring it returns to fullscreen), **Exit fullscreen** (puts the session back in its original tab) and **Close connection**. Closing the fullscreen window also ends its session. Unpinned, the bar slides up out of sight once the pointer leaves it and slides back when the pointer touches the top edge; pinned, it stays put. The pin choice carries over to later fullscreen sessions until the app quits.
11. Open **Options** from File, or **CMRemote → Preferences** / **Cmd+,** on macOS. Appearance controls Config grouping/property help; Tabs & Panels controls Quick Connect visibility/toolbar locking. **OK** saves and applies; **Cancel** leaves settings unchanged. Nonsecret preferences live in `preferences.json` under the application data directory (`.dev/<platform>/data` for development), independently of opened connection files. Settings written by a newer version are ignored and kept.
12. The connection right-click menu matches mRemoteNG's: **Connect** (Ctrl/⌘+Shift+C), **Connect (with options)** (console session for RDP, fullscreen, without saved credentials, or into a chosen panel), **Disconnect** (ends the session and closes its tab), **External Tools**, **Transfer File (SSH)**, **Duplicate** (Ctrl/⌘+D; copies settings and the saved password), **Rename** (F2), **Delete…** (Del), **Import**, **Export to File…**, **New Connection**, **New folder**, **Sort** and **Move up/down** (Ctrl/⌘+↑/↓).
13. **Import from File** reads mRemoteNG XML (asking for the password of a protected file) and CSV, `.rdp` files, Remote Desktop Connection Manager `.rdg` files and PuTTY Connection Manager `.dat` files into the selected folder; **Import from PuTTY** reads saved PuTTY sessions. Imported passwords are bound to their imported accounts. RDCMan passwords use Windows DPAPI and are not imported. **Export to File** writes mRemoteNG XML (passwords re-encrypted with the public default key) or CSV (plain-text passwords, as in mRemoteNG) for everything, the selected folder or the selected connection, with Username/Password/Domain/Inheritance optional.
14. **Tools → External Tools** defines programs launched for the selected connection with `%NAME%`, `%HOSTNAME%`, `%PORT%`, `%USERNAME%`, `%DOMAIN%`, `%DESCRIPTION%` and `%PROTOCOL%`; saved passwords are never substituted. Tools marked **Show on toolbar** appear on **View → External Tools Toolbar**. **View → Multi SSH Toolbar** sends one typed line to every connected SSH session. **Transfer File (SSH)** uploads one file with SCP, using the same host-key trust as SSH sessions. **Tools → Reconnect all connections** reconnects every tab, one credential prompt at a time; the Config toolbar's **Check host status** tests whether the host accepts connections on its port.
15. A session that disconnects while fullscreen stays fullscreen under a dark overlay with the reason and a **Reconnect** button. Reconnecting, including any credentials prompt, happens in the same window. Exit fullscreen to return the session to its tab. On macOS you can close the main window while a session is fullscreen; it comes back when that session leaves fullscreen or when you click the Dock icon.

Config has four exclusive toolbar modes: **Properties**, **Inheritance**, **Default Properties**, and **Default Inheritance**. Properties is always available; Inheritance only for a connection or folder inside a folder; the two Default modes only while the connections file root is selected. Selecting something outside a mode's scope returns Config to Properties. Defaults are creation templates for new connections/folders, not changes to existing profiles or running sessions. Editing a Default Property makes it local; Default Inheritance **Yes** uses the new profile's parent or protocol baseline, while **No** stores the template value locally. **Inherit All** toggles only the available editable fields and keeps hidden protocol settings intact. No global password or key passphrase is stored; Default Password provides only a parent-inheritance policy, without granting saved-password reuse authorization.

Choose a connection icon in **Display → Icon** or the Config toolbar's icon menu. Both use the same bundled catalog and update the connection tree, saved-connections menu and owning session tabs without reconnecting. Native `Icon`/`InheritIcon` attributes round-trip; unavailable imported names remain saved and display a safe fallback, never a file loaded from that name.

File / View / Tools / Help is the menu bar; macOS uses native Preferences/About/Quit placement. Connections and Config open at startup; Notifications collects messages but starts hidden and Reset Layout hides it again. Opening a connection preserves your chosen panel visibility. View toggles/reset/toolbar lock/Full Screen (F11) and notification details/explicit Copy/Delete work. Screenshots and external/Multi SSH execution remain disabled with availability hints. No application popup intercepts RDP remote right-click input; SSH terminals have their own local Copy/Paste/appearance menu. Startup and smoke mode never connect automatically.

RDP keyboard support currently assumes a US layout, with Unicode/IME fallback. Primary/secondary/middle buttons and vertical wheel are supported. Server-supplied cursors show hand, text, resize, busy and custom shapes over the remote image; letterbox margins and disconnected views use the normal pointer. Dynamic resize depends on server DISP support; it starts after an initial desktop frame.

An RDP server or gateway whose certificate cannot be verified is shown for review before signing in: **Always trust** keeps it for that host and port, **Connect once** uses it for this session only, and **Cancel** stops. Most Windows computers use a self-signed certificate, so expect the question on the first connection. **Server Authentication** in Config changes this per connection or folder: **Don't connect if authentication fails** refuses without asking, and **Always connect, even if authentication fails** skips the check. Trusted certificates are listed under **Settings → Remote Desktop → Server certificates**.

For RDP host ↔ remote copy/paste, right-click the connected tab and check **Share clipboard for this session**, or opt in at the credentials prompt. This also works when saved passwords skip the prompt. Sharing starts off on each new connection/reconnect and is never saved. Focusing the authorized desktop sends existing host text; new host copies go only to the focused session. A pending remote copy can complete after focus returns to a host application, unless another session takes the route or newer host text invalidates it. Disabling does not erase the host clipboard or recall text already transferred. Unicode plain text is bounded to 1 MiB on the wire; images, HTML and the X11 selection clipboard are excluded. Worker joins can briefly pause the GUI during closure.

Files ride on the same permission. Files or folders copied in Finder, Explorer or a Linux file manager are offered to the focused session and paste on the remote computer as usual (folders are expanded, at most 10,000 items; symbolic links inside folders are skipped). The remote computer can read only the listed files, and only while sharing stays on; a server lock keeps a list readable after the clipboard moves on. Files copied on the remote computer are copied into a private temporary folder (`CMRemote-clipboard-XXXXXX`) and then put on this computer's clipboard, so they paste in Finder, Explorer or a file manager; a copy that takes longer than a second shows progress and Cancel. Only the focused session does this, and a host copy made while the files were transferring wins. Files on the clipboard are never offered back to the remote computer. The newest few folders stay until CMRemote quits, even after their tab closes; then they are removed, so paste them before quitting. Remote names that are absolute, contain `..`, drive letters or characters a host file system could reinterpret are refused. Each file is written beside its target and renamed when complete, so a failure, Cancel, a new remote copy or turning sharing off puts nothing on the clipboard. An unanswered block stops only the copy after 30 seconds, not the session.

**Shared folder** (Config → Redirect) redirects one host folder to the remote computer as a drive named after the folder (`name on <client>` in Windows Explorer). The remote computer can read and change everything in it. Empty shares nothing; mRemoteNG's drive-letter `RedirectDiskDrives` setting stays unsupported and is never reinterpreted. The value is stored as `RmSharedFolder`, inherits like other settings, and a missing folder fails the connection before any network activity. Right-click the row to choose a folder.

New production files use `confCons.xml`. Open multiple files beneath independent **Connections** roots; copied profile UUIDs do not share credentials or tabs. File format is detected from contents, not the extension. Supported native files are ConfVersion 2.6/2.7/2.8 with AES/GCM, in password-only or full-inner-XML mode; legacy CBC and unsupported crypto/version parameters are rejected. Unknown native fields are preserved, with unsupported launch options disabled. JSON remains an internal password-free metadata projection, never a password-storage channel.

Same-directory replacement is the save commit boundary. A later directory-sync failure reports **saved with a durability warning**; the owning context adopts the committed document and requires acknowledgement before continuation. Corrupt files are rejected without reset or overwrite. Opening and unlocking do not rewrite files. The **Connections** root has independent **Password protect** and **Encrypt entire file** controls. Password protect sets an optional custom master, confirmed twice; removing it confirms the public-default risk and retains saved passwords. Encrypt entire file encrypts the inner XML with the current key, without changing the master; root attributes remain public. Cancel leaves the file unchanged. XML plus its master is sufficient for backup and active-password portability; no sidecar is needed.

## File passwords and backups

Config's masked Password editor never preloads a saved secret. Enter/focus loss submits a replacement; Escape cancels; an untouched empty editor does nothing. **Clear password** and inheritance are explicit actions. Tools provides **Unlock passwords**, **Lock passwords**, and **Set or change file password** for the selected file. Saved passwords use the public `mR3m` key unless a custom master is set; this default provides obfuscation only. New custom masters accept 1–4096 single-byte/Latin-1 characters, with exact confirmation; empty, NUL-containing, whitespace-only, incompatible Unicode and reserved `mR3m` values reject. A long random password is recommended. Custom-protected files prompt automatically on open, with at most three submitted passwords and filename/path context. An unlocked file never relocks on its own; saved RDP/SSH Password Connect/Reconnect unlocks its owning file again when looking up credentials, without a master dialog for default-key files. VNC looks up its saved Password the same way, bound to its host and port. Cancel does not create a session or prompt for remote credentials. Quick Connect and **Connect with different credentials…** are session-only and never persist passwords.

Private encrypted bindings check the file, profile, password source, protocol and committed endpoint/account before reuse. Version 1 remains RDP-compatible; version 2 adds SSH Password bindings with an empty canonical Domain, which SFTP shares, and version 5 adds FTP, with and without encryption as different accounts. Files without FTP passwords keep their older version. A saved password is never used while its connection signs in with a private key or uses Telnet or RAW. Its approval waits for the switch back and follows host and port edits made in CMRemote. If another program changes the host, port, user name or saved password meanwhile, the approval ends and CMRemote asks again before using the password. Default-key bindings have no attacker-resistant authenticity because their key is public. Native password ciphertext alone does not authenticate its metadata associations: imported credentials require explicit review before reuse. Original mRemoteNG resaves can drop private bindings, app-only preferences and inactive archives. Lock clears reusable keys, but leaves opened metadata and active sessions visible; it is not a screen lock. Master changes re-encrypt known XML secrets, but do not revoke old copies. Compatible PBKDF2-HMAC-SHA1 gives weaker password-guessing resistance than the retired Argon2id vault; use a long random master. Interoperability evidence is source/vector based, not a tested Windows mRemoteNG runtime.

The current application opens connection XML, not retired JSON/RMCONS/vault pairs; their old reader/conversion UI is no longer present. Keep historical source/sidecar backups together and do not overwrite them while diagnosing migration. Current active-password backups need only XML plus its master. Malformed XML never falls back to an empty document or legacy reset. Forgotten masters cannot be recovered.

## VNC desktop

VNC uses **LibVNCClient 0.9.15** (from LibVNCServer, GPL-2.0-or-later), linked statically and driven by `app/VncWorker.cpp` on its own thread. It speaks RFB 3.3/3.7/3.8 over direct TCP. Supported security types: None, VncAuth, Apple Remote Desktop (type 30, which macOS Screen Sharing offers), and VeNCrypt Plain, TLSNone, TLSVnc, TLSPlain, X509None, X509Vnc and X509Plain. When the server offers several, LibVNCClient prefers the encrypted VeNCrypt types; like mRemoteNG, None is used whenever the server offers it, and no password is sent.

The saved Password, or a session-only prompt, answers VncAuth, Apple Remote Desktop and the Plain types. Apple Remote Desktop and the Plain types (Plain, TLSPlain, X509Plain) also send the connection's **Username** (Config → Connection); when it is empty the prompt asks for one, and a typed username is reused by Reconnect in that tab. A saved VNC password stays bound to the host and port, so changing the Username does not require reviewing it again. Passwords are 1–4096 UTF-8 bytes without control characters; VncAuth uses the first eight bytes, as every VNC client does. Apple Remote Desktop takes a username and a password of up to 63 UTF-8 bytes each; longer ones are refused, never truncated. For a Mac, the Username is the macOS account name. A rejected password, an unverifiable certificate and an unsupported security type each get their own message.

**VncAuth, None, Apple Remote Desktop and VeNCrypt Plain are unencrypted.** Apple Remote Desktop encrypts the username and password with an anonymous Diffie-Hellman key, which stops passive capture but not an active man in the middle, and the session itself is sent in the clear. The tab status says which security type was negotiated, whether it is encrypted and how the server was identified, and a warning appears if an unencrypted type is used with a public internet address. The anonymous TLS types encrypt traffic but cannot verify who the server is.

To diagnose a slow VNC session, run with `QT_LOGGING_RULES="rm.vnc.debug=true"`. Every two seconds the log gets one `stats` line: desktop size; updates, rectangles and megapixels per second; the encodings the server chose; bytes per second and TCP round-trip time (macOS; RTT only on Linux); per update, the time waiting for the server and the time receiving and decoding; and the transport thread's CPU use. It holds numbers only. `RM_VNC_ENCODINGS` (for example `"tight copyrect"`) replaces the requested encoding list, to compare encodings against one server; unknown names are ignored with a warning.

The X509 types verify the server like a browser does: the certificate must chain to a trusted certificate authority and name the host or IP address you connected to. Trusted authorities are the platform's (Keychain trust settings on macOS, the distribution bundle on Linux, the Windows root store) plus any imported under **Settings → Remote Desktop → Server certificates**. A certificate that does not verify is shown for review, with the reason, subject, issuer, validity and SHA-256 fingerprint: **Always trust** pins it for that host and port, **Connect once** uses it for this session only, and **Cancel** stops. A pinned certificate is accepted without asking; a different certificate on the same host and port is flagged as changed. Imported authorities and pinned certificates are stored in `vnc-certificates.json` beside the preferences, and Settings lists both with Remove buttons.

The desktop uses the same native QRhi view as RDP. **SmartSize Mode** (Config → Appearance, mRemoteNG `VNCSmartSizeMode`) is On by default: the server desktop is resized to fill the pane (ExtendedDesktopSize), as RDP automatic resize does, and servers that cannot resize, and view-only sessions, are scaled to fit with their aspect ratio. Off (`SmartSNo`) keeps the server's own resolution at actual size, scaled down only when it is larger than the pane. The tab menu's **SmartSize** toggles it for one session; turning it off asks the server for the size it started with. mRemoteNG's `SmartSFree` (stretch) is not supported and blocks Connect. Full screen, keyboard/pointer input, server cursors, and disconnect/reconnect use the shared shell routes. **View only** sends no input, clipboard or resize. Text clipboard sharing follows the Clipboard setting (Settings, folders or the connection), or the tab menu's **Share text clipboard for this session**. Text is sent as classic Latin-1 cut text; characters outside Latin-1 are replaced. What the server sends is the server's choice: on X11 servers that also send the selection (PRIMARY), merely highlighting remote text replaces this computer's clipboard. Turn that off on the server so only an explicit copy is shared — TigerVNC `SendPrimary=0`, x11vnc `-noprimary`.

Imported stock `VNCEncoding=EncHextile` is preserved for compatibility. Nondefault unsupported native authentication, proxy, color/compression or sizing options block Connect rather than silently using a different transport. There is no proxy, SSH tunnel, chat or file transfer, and no external VNC client is launched.

### TigerVNC fixture

`python3 scripts/vnc-fixture.py up|check|client|down` runs an owned TigerVNC 1.13 container on loopback, one port per security type, each display running its own XFCE desktop with a terminal that names the port. Windows dragged to a screen edge tile (top maximizes), the bottom dock stays visible, and Xvnc runs with `SendPrimary=0` so only an explicit copy reaches the client. `client` runs the opt-in `vnc_fixture_test` against every port: connect, a non-blank desktop (screenshots in `build/<platform>/test-data/vnc-fixture/`), frames, resize, input, clipboard, wrong passwords, prompts, certificate review and pinning, and host-name checks. The password and the X509 certificate authority are generated into `.dev/vnc-fixture/` (`password`, `ca.pem`); the user is `vncfixture`.

| Port | Security type |
|---|---|
| 15900 | VncAuth |
| 15901 | VeNCrypt Plain (unencrypted) |
| 15902 | VeNCrypt TLSPlain (anonymous TLS) |
| 15903 | VeNCrypt X509Plain |
| 15904 | VeNCrypt TLSVnc (anonymous TLS) |
| 15905 | VeNCrypt X509Vnc |
| 15906 | All of the above; the client picks X509Plain |

`python3 scripts/test-vnc.py` is a separate opt-in shell acceptance run against a small Python RFB server; it needs a built `vnc_integration` target. See [dependency notices](dependencies.md#embedded-vnc-dependency).

## SSH terminal and appearance

SSH2 opens an embedded UTF-8 terminal with keyboard/IME input, full-screen programs, alternate screen, bounded scrollback, selection and direct-user **Copy/Paste**. Disconnected text remains copyable; inactive paste/input is disabled. Remote programs can copy text to the local clipboard (OSC 52) only when **Settings → Terminal** allows it; that is off by default. There is no automatic clipboard sharing, remote clipboard reading, hyperlink launcher or remote local-command/file action.

Hold the left mouse button and drag upward or downward to select multiple lines. While holding, scroll with the wheel/trackpad or hold the pointer at the terminal's top/bottom edge to extend into retained history. Release to finish, then use **Copy** or Command+C on macOS / Ctrl+Shift+C on Linux. Scrolling after release does not change the selection; dragging never copies automatically. History selections stay anchored as output arrives, but eviction of selected text, live-grid content changes, resize, history clear or buffer switches clear unsafe selections. Full-screen alternate-buffer selection is limited to visible cells, not primary or remote tmux history.

Terminal appearance lives on the **Terminal** page of **Settings…** (the Preferences-role action); **Terminal Settings…** in SSH terminal/tab context menus opens that page directly. Choose a fixed-width font (6–48 pt), default/selection/cursor colors, all 16 ANSI colors, cursor shape/blink and bold-color behavior. The default **Classic (PuTTY-inspired)** palette reduces normal ANSI primaries from 224 to 187; **Tomorrow Night** reproduces the screenshot palette; **libvterm original** and custom edits are also available. Presets change colors only; indices 16–255 resolve through the standard xterm cube/grayscale and explicit RGB passes through unchanged. This is not PuTTY settings import or a pixel-identical appearance claim. Its preview redraws the sample whenever its grid size changes. **Settings → Appearance → Theme** picks Match System, Light (the default) or Dark; System follows later OS changes. **Style** picks Classic (the default) or Modern. Modern (`app/ModernTheme.cpp`) is one application-wide stylesheet built from light/dark color tokens, with rounded controls and line icons drawn in code (Qt SVG is not in the SDK); connections without a chosen catalog icon show an RDP, SSH or VNC glyph. Classic keeps the mRemoteNG layout and its Visual Studio-style icons; in Dark those are recolored at runtime (`app/ThemeIcons.cpp`: dark glyph grays → light, #f6f6f6 outlines → dark, dark accents brightened); full-color connection icons are left unchanged.

The preview uses synthetic text only. **Apply** saves and updates open SSH terminals; **OK** saves and closes; **Cancel** discards edits since the last successful Apply. **Reset Defaults** changes the draft until applied. Font changes resize the existing PTY without reconnecting. Preferences persist separately in `terminal-appearance.json`, outside connection XML, credential bindings and `ssh-host-keys.json`. RDP rendering is unchanged.

### Terminal keyboard shortcuts

With an SSH terminal focused, physical **Control** keys go to the remote shell/application on both platforms. **Ctrl+L** requests clear/redraw; **Ctrl+C** interrupts; **Tab** completes in the remote shell without moving focus. General Ctrl, Alt/Option word-editing, navigation and function keys are supported. In remote tmux, press **Ctrl+B**, release it, then **C** to create a tmux window; N/P change windows, % splits and D detaches. These commands depend on the remote application's bindings; they do not create application windows or erase local scrollback.

| Local action | Linux / non-macOS | macOS |
|---|---|---|
| Copy / paste | Ctrl+Shift+C / Ctrl+Shift+V | Command+C / Command+V |
| Clipboard aliases | Ctrl+Insert / Shift+Insert | Shift+Insert paste, where available |
| Select retained text | Ctrl+Shift+A | Command+A |
| Scrollback page up/down | Shift+PageUp / Shift+PageDown | Shift+PageUp / Shift+PageDown |
| Scrollback start/end | Ctrl+Shift+Home / Ctrl+Shift+End | Command+Home / Command+End |
| Font size +/− | Ctrl+Plus (or Equals) / Ctrl+Minus | Command+Plus (or Equals) / Command+Minus |
| Reset session font size | Ctrl+0 | Command+0 |

Scrollback keys navigate locally only in the primary buffer; in full-screen alternate-buffer programs they go to the remote application. Font shortcuts change only the focused SSH session in 1 pt steps, bounded to 6–48 pt. They do not save preferences. Global appearance changes preserve that session's size offset; disconnect or canceled reconnect keeps it, while successful reconnect or close/reopen resets to the current global size. RDP, other tabs, editors and the appearance preview do not zoom. The terminal context menu lists local actions and shortcuts; see the [full remote-key table](ssh-api.md#keyboard-routing).

Owned independent OpenSSH/vim/tmux acceptance:

```sh
python3 scripts/test-ssh.py --platform cocoa
python3 scripts/test-ssh.py --platform xcb
```

The runner generates synthetic credentials/keys, starts only project-owned fixtures on random loopback ports, waits for the SSH banner and fixture oracle, checks reports for its secrets and removes its own resources. No user targets, `~/.ssh/known_hosts`, real host clipboard or terminal/secret captures are used. All ten cases passed Cocoa and Linux ARM64 XCB on 2026-10-11, including shell editing/completion, tmux prefix commands, session zoom, drag selection through scrollback, and indexed/truecolor equivalence outside and inside tmux with independent server-side checks. See [SSH ownership, key limits and trust decisions](ssh-api.md) and [validation](validation.md).

## WinRM (PowerShell)

**WinRM** opens an interactive PowerShell prompt on a Windows computer, in the same terminal as SSH. It uses PowerShell Remoting, like `Enter-PSSession`; nothing needs to be installed on this computer. The server needs PowerShell Remoting turned on (`Enable-PSRemoting`), and the account must be in its Administrators or Remote Management Users group.

**HTTP is the default** (port 5985), which is what `Enable-PSRemoting` sets up. WinRM still encrypts the session, but nothing proves which server answered, so use HTTPS on networks you do not trust.

**HTTPS** (port 5986) is chosen per connection or folder with **Use HTTPS = Yes** in Config, or by typing port 5986 or 443 in Quick Connect. The server's certificate is checked before anything is sent: it must chain to an authority this computer trusts, or one imported under **Settings → Remote Desktop → Server certificates**, and name the host you connected to. Otherwise it is shown for review, as for VNC, with **Always trust**, **Connect once** and **Cancel**. The sign-in connection then accepts only that certificate. HTTPS needs a certificate and an HTTPS listener on the server; Windows does not create one by itself.

Sign-in uses NTLM with the connection's Username, Domain and Password. Kerberos, CredSSP, certificates and smart cards are not supported. As with `Enter-PSSession`, commands on the server cannot use your account to reach a third computer. A saved password reviewed for HTTPS is not used over HTTP if the file is changed outside CMRemote.

The protocol has no terminal of its own, so CMRemote provides the prompt. It follows PSReadLine, the prompt of Windows PowerShell: the same keys, colors and rules, checked against PSReadLine 2.0.0 on Windows PowerShell 5.1.

| Keys | Action |
| --- | --- |
| Enter | Runs the text. While something is still open, such as a quote or a brace, it starts a new `>>` line at the cursor instead |
| Shift+Enter / Ctrl+Enter / Ctrl+Shift+Enter | New line here / above / below |
| Up / Down | History, or the lines of a text that has several |
| Home / End | Ends of the line, then of the whole text |
| Ctrl+Home / Ctrl+End | Delete to the start / end of the text |
| Shift with arrows, Home or End; Ctrl+A | Select. Typing replaces the selection |
| Ctrl+C / Ctrl+X | Copy / cut a selection. This needs the setting that lets remote programs copy. Without a selection, Ctrl+C cancels the text |
| Ctrl+Z / Ctrl+Y / Escape | Undo / redo / undo everything |
| F8 / Shift+F8 | History entries that start like the text before the cursor |
| Ctrl+R / Ctrl+S | Search the history backward / forward |
| Alt+. | Last argument of the previous command |
| Tab / Shift+Tab | Completion from the server |

Pasted text stays at the prompt until you press Enter, and then runs as one command. A paste that would make the text longer than 262,144 characters is refused with a bell. Pasted at a question, each line answers one question.

The prompt differs from PSReadLine in a few places. It does not have the Ctrl+Space menu, repeat counts (Alt+digits), F3 or Ctrl+]. The history starts empty in every session and is not saved. Text taller than the window scrolls, where PSReadLine cannot reach its start. Ctrl+W, Ctrl+U, Ctrl+K and Ctrl+D work as in Linux shells. Colors are worked out on this computer, so half-typed commands are never sent to the server; rare or invalid syntax can be colored differently.

Ctrl+C stops a running command. `Read-Host`, `Get-Credential` and confirmation questions are answered in the terminal; passwords typed there are shown as `*` and stay out of the history. `exit` or Ctrl+D ends the session. Programs that draw on the console, such as `vim` or `edit`, do not work: PowerShell Remoting cannot carry them. **Transfer File** and the Multi SSH toolbar are for SSH only.

mRemoteNG's PowerShell connections open as WinRM and are saved as `Protocol="PowerShell"`. **Use HTTPS** is stored as `RmWinrmHttps`, which mRemoteNG ignores; a connection without it uses HTTP.

To test against a real Windows computer, run the ignored test in `core/tests/winrm_live.rs` with its environment variables. It only runs commands that change nothing on the server.

## SSH tunnels (jump hosts)

A connection of any protocol except Serial can go through an SSH connection of the same file: choose it as **SSH tunnel** in Config. CMRemote signs in to that server first, with its own saved password or key, and the server then opens the connection to the target. **Hostname/IP** is looked up there, so it can be a name or address that only the jump host knows. The SSH connection can use a tunnel of its own, up to eight in a row. Each session has its own tunnel, which closes with it. **Transfer File (SSH)** uses the tunnel too. Quick Connect has no tunnel.

The setting is mRemoteNG's `SSHTunnelConnectionName`, which holds the connection's name. As in mRemoteNG, the first SSH connection in the tree with that name counts. If there is none, CMRemote says so and does not connect; it never tries without the tunnel. The SSH option `-N` (no shell), which mRemoteNG suggests for some jump hosts, is accepted because a tunnel never opens a shell. A folder can give a tunnel to everything in it, including the jump host, which then connects directly. mRemoteNG ignores the tunnel setting of the SSH connection itself, so chains work only in CMRemote.

The tunnel is a SOCKS5 proxy on the loopback interface with a random password per tunnel, so other programs on this computer cannot use it. The jump host must allow TCP forwarding (`AllowTcpForwarding` and `PermitOpen` in OpenSSH). Each jump host's key is asked about like an SSH server's, so a tunnel through two new hosts asks twice, then once more if the connection itself is SSH.

`tests/ssh_tunnels.cpp` starts the system's `sshd` as the current user with temporary keys, and skips those cases where it is not installed.

## SFTP and FTP

**SFTP** and **FTP** open a file browser in the tab instead of a terminal. SFTP is part of the SSH server, on port 22, with the same user name, password or key; changing a connection between SSH and SFTP keeps its saved password. FTP needs a server of its own. Prefer SFTP where both exist.

The toolbar and the context menu upload files or a folder, download, rename (F2), delete, make folders and change permissions. Files and folders can also be dragged in from the system's file manager. Downloads go to a file or folder that you choose. CMRemote asks before it replaces anything on either side; folders are merged. Transfers run one after the other, on their own connection, while you go on browsing; the list below the files shows their progress and cancels them. A download has the ending `.part` until it is complete, so an interrupted one never looks finished. An interrupted upload leaves an incomplete file on the server, and CMRemote says so.

**Encryption** for FTP:

- **Explicit TLS** (the default, port 21) starts encryption before signing in. If the server does not offer it, CMRemote stops instead of sending the password in the clear.
- **Implicit TLS** (port 990) is for older servers that expect encryption from the first byte.
- **None** sends the password and the files unencrypted. The tab and Notifications say so.

The FTP server's certificate is checked like WinRM's, before the user name is sent: against the system's and your imported certificate authorities, or by asking you. In Quick Connect, `ftp://host` means no encryption and `ftps://host` means implicit TLS.

Only passive mode is supported: the server opens a port and CMRemote connects to it, so a firewall in front of the server must allow its passive ports. CMRemote always connects to the server's own address, whatever address the server announces, which also makes servers behind a router work.

Limits: links to folders are shown and can be opened, but folder downloads skip them, because they can lead in circles. FTP servers without the MLSD command may hide files whose names start with a dot and give dates without the year. FTP uploads get the time of the upload. File names in FTP must be UTF-8. Files cannot be edited in place or dragged out to the desktop.

mRemoteNG has neither protocol. CMRemote saves SFTP as `Protocol="SSH2"` and FTP as `Protocol="RAW"`, and marks them with `RmProtocol`, so mRemoteNG opens an SFTP connection as SSH. If another program changes `Protocol`, the marker no longer counts. The encryption is stored as `RmFtpSecurity`.

`core/tests/ftp_sessions.rs` and `core/tests/file_sessions.rs` run without a network: FTP against a small server in the test, SFTP against the system's `sftp-server`. To test a real FTP server, run the ignored test in `core/tests/files_live.rs` with its environment variables; it works in a new folder and deletes it afterwards.

## Serial

**Serial** opens a serial port of this computer in the same terminal as SSH, for the consoles of network devices and boards. **Serial port** is the port's name, such as `COM3`, `/dev/cu.usbserial-0001` or `/dev/ttyUSB0`; right-click the row in Config to choose from the ports that exist now. **Speed** and **Data format** must match the device: most network devices use 9600 and 8N1, many boards 115200. **Flow control** is off unless you choose hardware (RTS/CTS) or software (XON/XOFF).

The port is reserved while the tab is connected, so that two programs do not share it. A port that tio or picocom has locked is left alone. DTR and RTS are on while the port is open, because some devices answer only then. Unplugging the adapter ends the session. **Send break** in the tab's menu interrupts a device that is starting, for example to reach the boot loader of a switch. On Linux, the account needs access to the port, usually through the `dialout` group.

There is no account, no encryption and no SSH tunnel. mRemoteNG has no serial protocol; it reads these connections as RAW. The settings are stored as `RmSerialSpeed`, `RmSerialFormat` and `RmSerialFlow`.

The tests use pseudo-terminals, so they run on macOS and Linux only.

## Telnet and RAW

**Telnet** connects to switches, routers and other devices that offer a login over plain TCP. **RAW** opens a TCP connection without any protocol, for console servers, serial ports shared over the network and text services. Both use the same terminal as SSH, on port 23 unless you give another.

**Neither is encrypted.** Anyone on the network path can read and change the session, including passwords you type, and nothing proves which server answered. Use SSH where the device supports it. Each connection adds this warning to Notifications.

There is no saved sign-in: you answer the device's own prompt in the terminal. Username, Password and Domain are hidden for these connections, never sent, and kept in the file in case you change the protocol back.

A Telnet server says whether it echoes what you type. If it does not, CMRemote shows the text and sends it a line at a time; Backspace and Ctrl+U edit the line. RAW cannot ask, so **Local echo** decides: **Yes** (the default) works that way too, **No** sends every key at once and shows only what the server returns. Choose **No** for console servers and serial ports. CMRemote starts Telnet negotiation only on port 23; on other ports it waits for the server, so that a service without Telnet does not receive stray bytes.

mRemoteNG's Telnet and RAW connections keep their type when saved. **Local echo** is stored as `RmLocalEcho`, which mRemoteNG ignores. Rlogin and SSH1 connections are preserved but cannot be opened.

To test against a real Telnet server, run the ignored test in `core/tests/telnet_live.rs`, or `telnet_sessions_test liveSessionThroughShell` with `CMREMOTE_TELNET_ADDRESS`, `CMREMOTE_TELNET_USER` and `CMREMOTE_TELNET_PASSWORD` set. If the server runs in a container, run the test on the same container network: OrbStack's published ports stop passing data once the server sends TCP urgent data, which GNU telnetd does after Ctrl+C.

## Real RDP integration test

After macOS bootstrap and `./scripts/linux.sh image`:

```sh
python3 scripts/test-rdp.py
```

Each test function gets fresh owned xrdp/Xorg containers, **loopback-only** random ports and ephemeral credentials. Tests drive saved Connect and Quick Connect controls, actual credential dialogs, real desktops/input/resize/reconnect, panel closure and shell closure during in-flight updates. The low-level worker test exchanges text clipboard data without writing the host clipboard. Independent server checks verify keyboard/mouse and the low-level clipboard exchange.

`configPasswordXmlThroughShell` uses production XML storage: it enters and replaces Password through Config, accepts association review, optionally sets a custom master, then reconnects from an XML-only copy in a fresh window lifetime. Default/custom keys and password-only/full-inner-XML modes must authenticate without a transient password prompt or sidecar. Distinct A/B keypresses and mapped clicks prove each connection on the server.

`fullscreenThroughShell` exercises fixed and automatic-resize desktops through the shell-owned RDP connection bar, minimize/restore, the Exit button and captured-tab closure. It checks live frame dimensions, mapped remote input, no bar clicks forwarded remotely and byte-identical saved settings. Its app-owned captures exclude credential dialogs and active Config editors.

`multipleConnectionFilesThroughShell` opens files with copied portable UUIDs but different passwords, masters and endpoints. Two separate xrdp/PAM stores and event logs must receive disjoint input sets. Locking/editing the first file leaves both running targets unchanged; XML-only reopen restores each file independently; primary reconnect still resolves its owning file while the secondary root is selected.

Older vault/protected-shell case names now exercise the current XML/file-password flow, without restoring deleted legacy adapters. The protected case covers Config autosave, tree MIME/drop, inheritance, full metadata-hidden restart and fixed 800×600/16-bit input. This does not claim physical OS drag-and-drop, enterprise-domain login or a Windows mRemoteNG runtime test.

The runner checks output and diagnostics for every generated password/master before printing/saving, forwards secrets through scoped child environments rather than literal Docker arguments, and removes only successfully started fixtures in reverse order. Automated tests never contact user-supplied targets. See [validation results](validation.md) for exact platform results and named invariant checks.

Select individual functions when diagnosing a failure, for example:

```sh
python3 scripts/test-rdp.py savedConnectionThroughShell quickConnectThroughShell
python3 scripts/test-rdp.py --platform cocoa configPasswordXmlThroughShell multipleConnectionFilesThroughShell
python3 scripts/test-rdp.py --platform xcb configPasswordXmlThroughShell multipleConnectionFilesThroughShell
```

The cursor/clipboard shell checks use a separate target and an injected in-memory host clipboard:

```sh
python3 scripts/test-rdp.py --target rdp_session_integration --platform cocoa remoteCursorsThroughShell bidirectionalTextClipboardThroughShell
# Use --platform xcb or wayland for the owned Linux native client.
```

The remote fixture verifies cursor-region input and exact Unicode host→remote text independently. These tests never access the real host clipboard. See validation for actual passes and blockers; a runner option alone does not prove platform support.

`offscreen` is the default CPU/transport path. Cocoa uses the native macOS application launcher. Linux `xcb`/`wayland` clients run in an owned development container with an owned display, sharing only the fixture's network namespace; no XQuartz or host desktop is needed. A supported runner option is not a claim that every platform was tested.

Logs, package inventory and app-owned widget captures stay in `build/macos/`, including `rdp-integration.log`, `rdp-fixture-packages.txt` and `rdp-shell.png`. The test-server image uses a separately pinned Ubuntu 26.04 base with xrdp 0.10.1; the development image remains Ubuntu 24.04 and all SDK pins are unchanged. The older 24.04 xrdp server sent bitmap updates before resize reactivation completed. Updating only the owned fixture fixed that acceptance failure without relaxing FreeRDP validation. Tests retain a one-second settling delay between transports because xrdp's Xorg desktop survives disconnect. This does not establish immediate-reconnect compatibility with every server, Windows/NLA policy behavior or native clipboard interoperability.

## Branding assets

`app/assets/branding/source.png` is the byte-identical supplied logo. App icons (PNG sizes, `cmremote.icns` and `cmremote.ico`) place its logo on a near-black body that matches Apple's dark icons; the icon does not change with the macOS icon style. `favicon.ico` keeps the original square artwork. All are checked in so every platform builds without an image-processing dependency.

```sh
python3 scripts/branding.py verify
# Regenerate on macOS with the original source, sips, and iconutil:
python3 scripts/branding.py generate
```

The logo is used by the application, main/detached windows, About dialogs, preview, macOS bundle, and Linux desktop icons. Functional icons and saved connection-icon names are unchanged. There is no web frontend; `favicon.ico` and the 16/32-pixel PNGs are reusable browser assets, not a new web app.

## Package

CMRemote is licensed **GPL-2.0-or-later** ([LICENSE](../LICENSE)). Packages embed mRemoteNG icons, redistributed under that project's GPL v2 distribution with its notices; per-image provenance is recorded in `vendor/mremoteng-assets/`. Published installers are built by GitHub Actions; see [Releases and updates](#releases-and-updates).

Use the same current bootstrap/build/run workflow for the production application and its package, not a copied historical bundle. `package` also rebuilds before staging. These wrappers compile the application as **Debug** unless you add `--release`, which uses an optimized build in `build/<platform>/app-release` and skips test executables; published installers use `--release`. Neither is signed with a distribution certificate. Choose an unused artifact name: existing packages are never overwritten.

```sh
# macOS: the same .dev SDK and production application used during development.
./scripts/bootstrap-macos.sh --jobs 8
python3 scripts/project.py build
python3 scripts/project.py run
python3 scripts/project.py package --artifact-name CMRemote-branding

# Linux: image bootstraps its contained SDK; repeat for --arch amd64.
./scripts/linux.sh image --arch arm64
./scripts/linux.sh build --arch arm64
./scripts/linux.sh run --arch arm64 --smoke
./scripts/linux.sh package --arch arm64 --artifact-name CMRemote-branding
```

On macOS, Qt's own binaries are universal. Packaging keeps only the package's architecture and signs the result again, and the linker drops code that nothing calls. `scripts/test-macos-package.py <bundle.app>` fails if any binary in the bundle carries another architecture.

### Release installers

`scripts/release.py` wraps packaged trees into named installers under `dist/<platform>/release/`. The [release workflow](#releases-and-updates) runs these same steps on GitHub; use them locally only to test a change to packaging. None of these are signed or notarized.

```sh
# macOS arm64 (native) and x64 (cross-built; the native SDK is per-CPU in .dev/macos/amd64).
./scripts/bootstrap-macos.sh --jobs 8
python3 scripts/project.py package --release --artifact-name CMRemote-0.1.0-macos-arm64
python3 scripts/release.py macos --arch arm64 --bundle dist/macos/CMRemote-0.1.0-macos-arm64.app
./scripts/bootstrap-macos.sh --jobs 8 --arch amd64
RM_TARGET_ARCH=amd64 python3 scripts/project.py package --release --artifact-name CMRemote-0.1.0-macos-x64
python3 scripts/release.py macos --arch x64 --bundle dist/macos/CMRemote-0.1.0-macos-x64.app

# Linux x86_64 AppImage and Flatpak (org.kde.Platform runtime from Flathub).
./scripts/linux.sh image --arch amd64
./scripts/linux.sh package --arch amd64 --release --artifact-name CMRemote-0.1.0-linux-x86_64
python3 scripts/docker.py release-image --arch amd64
python3 scripts/docker.py release --arch amd64 --package dist/linux/amd64/CMRemote-0.1.0-linux-x86_64
# Launch both on X11 and Wayland in clean containers (the Release workflow does this before publishing).
python3 scripts/test-linux-release.py --appimage dist/linux/release/CMRemote-0.1.0-linux-x86_64.appimage --flatpak dist/linux/release/CMRemote-0.1.0-linux-x86_64.flatpak

# Windows x64 setup.exe, cross-compiled with llvm-mingw in a Linux container (SDK in .dev/windows).
python3 scripts/docker.py windows-image
python3 scripts/docker.py windows python3 scripts/bootstrap-windows.py --jobs 8
python3 scripts/docker.py windows python3 scripts/project.py package --release --artifact-name CMRemote-0.1.0-windows-x64
python3 scripts/docker.py windows python3 scripts/release.py windows --package dist/windows/CMRemote-0.1.0-windows-x64
```

| Installer | Checked here |
|---|---|
| `CMRemote-0.1.0-macos-arm64.dmg` | Mounts; strict signature check; packaged app `--smoke` |
| `CMRemote-0.1.0-macos-x64.dmg` | Mounts; every Mach-O has x86_64 code; not launched (no Rosetta on the build host) |
| `CMRemote-0.1.0-linux-x86_64.appimage` | `--smoke` on X11 and Wayland in clean Ubuntu 24.04 and 26.04 containers holding only stock desktop libraries. Needs glibc 2.39 or newer, so not Ubuntu 22.04 or Debian 12; use the Flatpak there |
| `CMRemote-0.1.0-linux-x86_64.flatpak` | Installs from the bundle with its Flathub runtime, and `flatpak run … --smoke` passes in the real sandbox on X11 and Wayland. The container uses the machine's own CPU type, because an emulated bubblewrap cannot load its seccomp filter |
| `CMRemote-0.1.0-windows-x64-setup.exe` | Installer payload matches the packaged tree file-for-file; every DLL is shipped or a Windows system DLL. **Not run on Windows**, and Wine under emulation was too slow to finish |

The Windows installer writes to `Program Files\CMRemote`, adds a Start menu shortcut and an Add/Remove Programs entry, and its uninstaller leaves user settings and connection files in place. The executable keeps its `RemoteManager` name and settings location on every platform.

The named macOS package is `dist/macos/CMRemote-branding.app` / `CMRemote-branding-macos.zip`; Linux uses `dist/linux/<arch>/CMRemote-branding/` / `CMRemote-branding-linux-<arch>.tar.gz`. Each contains the branding manifest, favicon, retained UI notices/provenance, and `build-info.json` recording its **source build executable** SHA-256, SDK pins, dependency-lock hash, and supplied-logo hash. macOS deployment/signing changes the packaged executable, so its final checksum is not the recorded pre-deployment source checksum.

Without `--artifact-name`, historical default filenames remain:

- macOS: `dist/macos/RemoteManager.app` and `RemoteManager-macos.zip`. Qt frameworks/plugins and native dylibs are deployed and paths checked. Ad-hoc signed for local development; **not notarized or distribution-signed**. Application binary is native ARM64 on this host, not universal.
- Linux: `dist/linux/arm64/RemoteManager/` and `RemoteManager-linux-arm64.tar.gz` (or `amd64`). Bundled Qt/FreeRDP/OpenSSL/zlib/ICU libraries, XCB GLX/EGL integration plugins and the matching OpenSSL `legacy.so` provider have relative rpaths. Run the **top-level `RemoteManager` launcher**, which selects bundled Qt plugins and OpenSSL modules. Do not use a system OpenSSL provider with the bundled libraries. The Kerberos, xcb helper, libxkbcommon and libOpenGL libraries that stock desktops or the Flatpak runtime may lack are bundled from Ubuntu, with their copyright files and versions in `share/third-party/linux-libraries/`. Packaging stops if anything links a library that is neither bundled nor in `LINUX_HOST` in `scripts/package.py`. Requires Ubuntu 24.04-compatible glibc and a desktop's OpenGL/EGL, X11 and Wayland client libraries; this is not an AppImage. An optional SVG-dependent Wayland decoration plugin is omitted because QtSvg is outside the minimal SDK.

Linux packages include `share/applications/org.remotemanager.RemoteManager.desktop` and hicolor app icons. The desktop file is a system-install template. For an optional per-user menu entry pointing to the portable launcher and bundled icon, run `python3 install-desktop.py` from the extracted package. Nothing is installed automatically; rerun the installer after relocating the package. Ordinary launches remain `./RemoteManager`.

A physical GPU is not required when Mesa supplies software OpenGL (llvmpipe). On Debian/Ubuntu, the runtime packages include `libgl1-mesa-dri` and `libglx-mesa0`. Launch from the VM's desktop terminal, not a plain SSH session without a display. The app still uses QRhiWidget; no QPainter fallback or global rendering override is needed. Wayland interaction for the repaired package remains unverified. RDP certificate policy is separate: **Ask if authentication fails** shows unverified or changed certificates for review before signing in. Choose **Server Authentication → Don't connect** to require a CA-valid or previously trusted certificate. This policy does not change TLS/NLA/CredSSP negotiation; do not disable NLA to address a certificate problem.

To preserve an older archive, choose an unused artifact name:

```sh
./scripts/linux.sh package --arch amd64 --artifact-name RemoteManager-runtime-fix
```

Copy `dist/linux/amd64/RemoteManager-runtime-fix-linux-amd64.tar.gz` to the VM, then extract it separately and launch:

```sh
tar -xzf RemoteManager-runtime-fix-linux-amd64.tar.gz
./RemoteManager-runtime-fix/RemoteManager
```

After building tests, check the relocated archive's crypto, production smoke launch and real XCB/RHI presentation with software OpenGL:

```sh
./scripts/linux.sh shell --arch amd64 -c \
  'python3 scripts/test-package.py dist/linux/amd64/RemoteManager-runtime-fix-linux-amd64.tar.gz --rhi-probe build/linux/amd64/app/qt_smoke --qt-test-library /opt/remotemanager/.dev/linux/qt/lib/libQt6Test.so.6'
```

The verifier uses disposable project-contained data, removes SDK/backend environment overrides, audits runtime paths, and requires all four pixel/presentation checks to pass without skips. Its QtTest executable/library are test-only and never enter the shipping archive. It contacts no remote server. The stronger SDK-hidden, network-disabled verification command is recorded in [validation](validation.md).

The executable without `--dev-root` keeps `confCons.xml` and its other data in `~/.config/CMRemote` on macOS and Linux (`$XDG_CONFIG_HOME/CMRemote` when set) and `%APPDATA%\CMRemote` on Windows. On first launch it copies existing data from the older `~/Library/Application Support/RemoteManager/RemoteManager` (or `~/.local/share/RemoteManager/RemoteManager`) location; the old copy is left in place. `python3 scripts/project.py run` passes `--dev-root`, so development runs use `.dev/<platform>/data` instead. To keep packaged-app validation inside the project:

```sh
dist/macos/RemoteManager.app/Contents/MacOS/RemoteManager --dev-root "$PWD" --smoke
# Within the Linux development container:
dist/linux/arm64/RemoteManager/RemoteManager --dev-root /workspace --smoke
```

Locally built packages are development artifacts; published releases come from GitHub Actions. See [dependencies and licenses](dependencies.md) for third-party notices and obligations.

## Releases and updates

Releases are built and published by GitHub Actions; nothing needs to be built locally.

1. On GitHub, open **Actions → Release → Run workflow**, enter the new version (for example `0.2.0`) and run it from `main`.
2. The workflow sets that version in `CMakeLists.txt` (the single source the app, installers and About dialog read), commits it, and tags `v0.2.0`.
3. It builds the macOS arm64 and x64 disk images, the Windows installer and portable zip, and the Linux AppImage and Flatpak from that tag as optimized Release builds, then publishes them with `SHA256SUMS.txt` on the [Releases page](https://github.com/Crayjones/CMRemote/releases). Release notes list the merged changes automatically. It then points the README download buttons at the files that release published.

**Build Windows packages** defaults to on. Turn it off when building Windows locally: the workflow still publishes the macOS/Linux assets and their checksums, but does not build or upload Windows packages. Build Windows from the same release tag with `--update-channel github`, then upload its setup/portable files and replace `SHA256SUMS.txt` with one covering all release files.

`scripts/set-version.py` prints the current version, or sets a new one (`python3 scripts/set-version.py 0.2.0`); it refuses malformed or older versions. The CI workflow runs the full test suite in the Linux container on every push to `main` and every pull request.

RDP H.264 video uses Cisco's OpenH264, which CMRemote never ships: on first launch the app downloads Cisco's prebuilt library onto that device, checks its SHA-256 and loads it. **Options → Remote Desktop** turns it off or on; without it, sessions use the other RDP graphics formats. See [dependencies](dependencies.md).

In the app, **About CMRemote** shows the version and the project link. **Check for Updates…** (in the CMRemote menu on macOS, the Help menu on Windows and Linux) asks GitHub for the latest release.

### Automatic updates

**Settings → Updates → Automatically check for and download new versions** (on by default) checks GitHub at startup and once a day; nothing is scheduled until the stored setting has loaded. **Check for Updates…** uses the same check and downloads even when the setting is off.

- **Who updates itself:** the macOS app in a writable folder (not run from the disk image or a translocated copy) and the Linux AppImage. A copy qualifies only when its `build-info.json` says `"update_channel": "github"` with the running version and architecture, which only the Release workflow writes (`project.py package --update-channel github`). Development builds, `--dev-root`, `--smoke` and test windows never update. Windows setup, portable zip, Flatpak and the Linux tarball get a link to the download instead; Windows self-installation stays off until it has been accepted on real Windows with UAC.
- **Download:** the matching asset (`CMRemote-<version>-macos-<arch>.dmg` or `-linux-x86_64.appimage`) goes to `<data>/updates` (private, one owning CMRemote instance). Every chunk is checked against the published size and written in full; the SHA-256 must match GitHub's asset digest, or the single `SHA256SUMS.txt` entry for older releases. The verified package is recorded in `pending.json` and survives restarts without another network check (it is rehashed first). The checksum proves the file is what the GitHub release published; the packages are still unsigned and not notarized.
- **Your choice:** nothing installs until you choose. When an update is ready, CMRemote asks once per run: **Restart & Update** installs now, **Install When I Quit** installs the next time you quit, **Not Now** (the default, also Escape or closing the dialog) asks again at the next start, and **Skip This Version** deletes it and waits for a newer release. **Check for Updates…** shows the question again, so you can change your mind, and offers a skipped version again. Nobody is ever required to update.
- **Install:** once you have chosen, quitting first runs the usual save and session shutdown checks, then rehashes the package and starts a small helper that acknowledges and waits. Only the final close tells the helper to proceed; a canceled quit or a crash leaves it inert. After CMRemote exits, the helper checks the package again, validates it (macOS: `CMRemote.app` with the same bundle identifier, the new version and this Mac's architecture; AppImage: the AppImage header), copies the new version beside the old one, swaps it in, restores the old version if anything fails, and relaunches only after **Restart & Update**. If preparation fails, **Restart & Update** leaves CMRemote open; a normal quit offers **Quit Without Updating**.
- **Results:** the next start reports the helper's outcome in Notifications. A version whose installation failed is not offered again automatically; **Check for Updates…** offers it again.

Merging code does not update anyone: an update exists only once the Release workflow publishes a newer version with its assets and `SHA256SUMS.txt`. Copies older than the first updater-enabled release must be updated by hand once.

Tests use local fixture releases and disposable targets only: `auto_update` (CTest) covers checks, checksums, corrupt/oversized/incomplete downloads, cancellation, recovery, duplicate instances, manual updates with the setting off, helper commit/cancel/failure, the prompt's choices (install now/at quit, Not Now, Skip This Version), a single Check for Updates answer and the window's quit handoff. `python3 scripts/test-auto-update.py` builds real disk images with `scripts/release.py` around synthetic bundles and exercises the macOS helper (install, relaunch, cancel, wrong identifier/version/architecture/checksum, read-only folder, concurrent install) plus the AppImage helper; add `--linux-image <image>` to run the AppImage helper under the container's `dash`. Not yet validated: Windows/UAC, a real x86_64 AppImage runtime, and an update between two published releases.

The installers are not signed with an Apple Developer ID or a Windows code-signing certificate. macOS asks you to allow the app under **System Settings → Privacy & Security → Open Anyway** the first time; Windows SmartScreen may ask you to choose **More info → Run anyway**.

## Cleanup

Cleanup is dry-run by default. Review the printed targets, then add `--yes`:

```sh
python3 scripts/cleanup.py --platform macos --scope build
python3 scripts/cleanup.py --platform linux --scope dist
python3 scripts/cleanup.py --platform both --scope tools
python3 scripts/cleanup.py --platform both --scope all
./scripts/linux.sh clean
```

`build` removes build/test output; `dist` removes packages; `tools` removes project SDKs, toolchains, downloads and caches. `all` combines those three and **preserves development profiles**. `--scope data` or `--include-data` explicitly removes development profiles. Normal OS application-data is never touched. Symlink escapes are rejected; source files are preserved.

`./scripts/linux.sh clean --yes` removes only this checkout's labeled containers/image tags, named Buildx builders/caches, and Compose networks. It includes the RDP fixture image. It does not run Docker system prune or remove shared base images, the OrbStack VM, unrelated resources, or bind-mounted source/data. No destructive tool/cache cleanup was performed as part of milestone validation.

## Validation and limits

See [validation](validation.md) for commands, evidence and limitations. Native SSH acceptance passed macOS ARM64 Cocoa and Linux ARM64 XCB; Windows, AMD64 and Wayland SSH remain untested. Earlier AMD64 RDP/package evidence does not establish SSH support. Relocated package probes test startup/linkage/notices, not archive-to-server SSH connections. Headless tests do not establish native clipboard interoperability, GPU performance, focus behavior on every desktop, or Wayland correctness. VNC networking is under implementation but has no native/live/platform acceptance yet. Windows source portability/builds, OS keychain integration and split/detached views remain future work; renderer/performance work is tracked separately. There is no Windows wrapper or native Windows evidence.

- [Architecture and ownership](architecture.md)
- [Pinned dependencies and licenses](dependencies.md)
- [Verified FreeRDP API contract](freerdp-api.md)
- [SSH transport, trust and terminal appearance](ssh-api.md)
- [Specification](../SPEC.md)

## Running the tests on Windows

The Windows build is made in a Linux container, which cannot run the tests. To run them on a Windows computer:

1. Configure a second build folder in the container with `-DRM_BUILD_TESTS=ON` and `cmake/windows-llvm-mingw.cmake` as the toolchain, then build it. Strip the programs with the toolchain's `llvm-strip`; unstripped they take 17 GB.
2. Copy the `*_test.exe` files and `qt_smoke.exe` beside the files of a Windows package, and add `Qt6Test.dll` from `.dev/windows/qt/bin`.
3. On Windows set `RM_BUILD_DIR` to an empty folder that contains `test-data`, `QT_QPA_PLATFORM=offscreen` and `QT_QPA_FONTDIR=C:\Windows\Fonts`, and run each program.

Tests that need OpenSSH's `sshd`, pseudo-terminals or an AppImage are skipped there.
