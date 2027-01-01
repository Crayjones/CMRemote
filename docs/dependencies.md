# Dependencies and licenses

CMRemote is licensed **GPL-2.0-or-later**; see [`LICENSE`](../LICENSE). Packages retain the third-party notices below. Published installers are built by the GitHub release workflow.

## Pinned stack

| Dependency | Version | Purpose / license |
|---|---|---|
| Qt | 6.12.0 | Widgets/Core/Gui/Test; LGPL-3.0 / GPL-3.0 / commercial alternatives, depending on module and license choice |
| FreeRDP / WinPR | 3.32.1 | Embedded RDP and channels; Apache-2.0, plus third-party notices in its source |
| OpenSSL | 3.5.9 | FreeRDP TLS + connection XML PBKDF2/AES-256-GCM; Apache-2.0 |
| zlib | 1.3.2 | Compression; zlib license |
| cxx / cxx-build | 1.0.202 | FFI bridge; MIT OR Apache-2.0 |
| LibVNCClient (LibVNCServer) | 0.9.15, built from source with small patches | Embedded VNC/RFB with VeNCrypt TLS; GPL-2.0-or-later |
| Qt Advanced Docking System | 5.1.1, vendored with local patches | Dockable, tabbed and pinnable Connections/Config/Notifications panes; LGPL-2.1-or-later |
| Qt Property Browser (qttools `src/shared/qtpropertybrowser`) | Qt 6.12.0, vendored unchanged | The Config pane's QtTreePropertyBrowser; LGPL-3.0-only / GPL-2.0-only / GPL-3.0-only / commercial, as Qt |
| Rust | 1.100.0 | Compiler/toolchain; MIT OR Apache-2.0, with toolchain third-party notices |
| serde | 1.0.230 | JSON model serialization; MIT OR Apache-2.0 |
| serde_json | 1.0.151 | Password-free metadata and SSH trust codec; MIT OR Apache-2.0 |
| uuid | 1.27.0 | Stable IDs; MIT OR Apache-2.0 |
| tempfile | 3.23.0 | Temporary Rust test fixtures; MIT OR Apache-2.0 |
| CMake | 4.4.4 | Build generation; BSD-3-Clause, with bundled notices |
| Ninja | 1.13.2 | Build execution; Apache-2.0 |
| py7zr | 1.0.0 | SDK archive extraction only; LGPL-2.1-or-later and separately licensed dependencies |
| ICU | 73.2 in the Linux Qt archive | Qt Unicode runtime; Unicode/ICU license and notices |

`Cargo.lock` pins the full Rust dependency graph and registry checksums; Cargo does not assign a registry checksum to local path crates. `dependencies.lock.json` records exact SDK/source URLs and SHA-256 values for both Linux architectures and macOS. `scripts/bootstrap-requirements.txt` pins the Python extractor dependency closure. Python wheels are version-pinned, not hash-locked; apt repositories are not snapshot-pinned. This is not a fully hermetic supply-chain build.

The bootstrap verifies downloaded and cached SDK/source bytes before extraction. Rustup is contained using supported `CARGO_HOME`/`RUSTUP_HOME` variables and `--no-modify-path`; it verifies toolchain downloads through Rust distribution metadata. Cargo verifies locked registry downloads. Existing Apple compiler/SDK versions are host prerequisites, not project-installed artifacts.

## Native library strategy

Use checksummed prebuilt Qt/CMake/Ninja, one SDK per native target. macOS Qt is the official universal qtbase archive; the application itself is built for the host architecture. Linux uses native qtbase + qtwayland + ICU archives. All targets add the qtshadertools archive for the build-time `qsb` shader compiler only; QSB deserialization at runtime lives in QtGui. No QML or unrelated Qt module pack is installed.

OpenSSL, zlib, OpenH264 and FreeRDP are source-built into `.dev/macos/prefix` or the corresponding Linux image prefix. The OpenH264-enabled SDK/application builds have executed on macOS and Linux ARM64. Both full suites pass encoder/decoder context creation and reset; live AVC acceptance remains pending. FreeRDP common/client libraries and CLIPRDR/DISP/RDPGFX channels are linked directly. External FreeRDP GUI clients and servers are disabled. USB, printer/serial/parallel/smart-card redirection, FFmpeg, CUPS, FUSE and Kerberos-related integrations are disabled. `rdpdr` with only its `drive` device serves the per-connection shared folder; `rdpsnd` is built beside it with CoreAudio on macOS and only its silent `fake` subsystem elsewhere. The runtime keeps device redirection off unless a shared folder is set. Linux WinPR uses its built-in Unicode implementation; Qt still uses its bundled ICU runtime.

Connection XML crypto explicitly links `OpenSSL::Crypto` in full and mock-only production builds. It uses the existing 3.5.9 PBKDF2-HMAC-SHA1 and AES-256-GCM APIs for native mRemoteNG compatibility. The former Argon2id vault and its production conversion routes have been removed; they are not current storage APIs. Native/Linux tests verify independent cipher vectors and XML parameter limits, not an original .NET runtime. The standalone preview links Qt only and does not load production credentials. See [connection password format and limits](password-vault.md).

The development image remains pinned to the Ubuntu 24.04 multiarch digest in `Dockerfile`. Apt installs compilers, graphics/runtime libraries and test tools inside the image only. `dpkg-query -W` records their resolved versions in `/opt/remotemanager/.dev/linux/native-packages.txt`.

The optional owned xrdp fixture uses a separate Ubuntu 26.04 image pinned to `sha256:f144425ff09be612d6d9ad965196e9cdc23dae1f42110a8a11a3e9a8198759f7`. Validation resolved xrdp `0.10.1-4.1` and xorgxrdp `1:0.10.2-1build1`; the runner saves its full `/fixture-packages.txt` inventory as `build/macos/rdp-fixture-packages.txt`. This test-only server update fixes resize output ordering in the older Ubuntu 24.04 xrdp 0.9.24 fixture. It does not change application SDK pins, Cargo.lock, the development base or host tools. Apt repositories are still not snapshot-pinned. xrdp uses Apache-2.0; Xorg/Tk and other fixture dependencies retain their own licenses.

## Isolated T36 SDK — 2026-10-09

`build/macos/test-data/t36-candidate` selects only Qt ShaderTools additions beyond `ce1b429`. Its copied base Qt tree was missing ShaderTools before candidate bootstrap installed and validated qsb 6.12.0. Original Qt SDK remains unchanged. Candidate FreeRDP was rebuilt with the committed bootstrap flags: OpenH264/FFmpeg/client/server disabled, full-image worker and GFX-disabled runtime retained. This differs from the later decoder-enabled working SDK below.

Runtime audit found pre-existing host Homebrew uriparser/jansson dependencies and OpenSSL install names resolving to the original project-contained prefix. No host packages were installed or changed. This candidate is not a relocated, self-contained distribution; no packaging or release claim follows from its test results.

## Test-only SDL comparator and decoder source audit — T37/T39

`dependencies.lock.json` separately pins SDL3 3.2.26, SDL3_ttf 3.2.2, FreeType 2.13.3 and OpenH264 2.6.0 source archives and SHA-256 values. The offline verifier checks their exact source APIs, dependency options and license files. OpenH264 2.6.0 is built and directly linked into the macOS and Linux ARM64 production FreeRDP SDKs. The full library includes encoder exports and installed codec headers. `USE_ASM=No` avoids an unpinned NASM prerequisite; its performance cost has not been measured. Runtime codec loading, FFmpeg/swscale, Media Foundation, MediaCodec and hardware-decoder paths are disabled. Successful encoder/decoder context creation and reset are unit evidence, not live AVC negotiation.

SDK reuse requires matching version/source/configuration contracts and installed file hashes in `.rm-openh264.json` and `.rm-freerdp.json`; a decoder-less header cannot authorize reuse. FreeRDP CMake cache values and installed feature macros are also checked. Packages stage the exact installed OpenH264 license and a source-build/patent-clearance notice inside the artifact. macOS staging removes mutable SDK/build `LC_RPATH` entries, audits dependency/search paths and signs again after relocation.

`python3 scripts/bootstrap-comparator.py --platform macos` builds SDL-FreeRDP 3.32.1 under `.dev/macos/comparator/prefix`, with source under `.dev/macos/comparator/src` and build files under `build/macos/comparator`. It never replaces `.dev/macos/prefix`. Linux uses `.dev/linux/comparator/{src,prefix}` and `build/linux/<arch>/comparator`, requires native Linux execution, and selects the caller's `RM_NATIVE_PREFIX`/`RM_QT_PREFIX`/`RM_BUILD_DIR` rather than assuming the bind-mounted application SDK. The Linux ARM64 build and version check pass. X11/Wayland development prerequisites are supplied by the development image; fresh source downloads use a contained cache. Child library search paths put the comparator prefix first. The ELF audit resolved FreeRDP/WinPR/SDL/FreeType to that prefix and QtCore/OpenSSL/zlib to the selected SDK, with no missing libraries. SDL enumerates both X11 and Wayland and has executed native final-pixel diagnostics on each. These checks do not establish hardware rendering, a repeatable accepted performance baseline or SDL parity. SDL is a separate test process, never embedded or reparented into the application.

The comparator is Release, with OpenH264/FFmpeg and the same omitted audio/device integrations disabled. Its owned-fixture hooks explicitly match those runtime disable settings before channel loading. The application frontend is Debug; its FreeRDP library is Release. Test-only probes link the already pinned QtCore solely to reuse the bounded numeric trace implementation. That build difference is recorded rather than presented as an identical executable configuration. The installed executable's `/version` is checked after installation; a successful compile alone does not verify runtime library resolution.

SDL3 and SDL_ttf use the zlib-style license. SDL_ttf requires SDL >=3.2.6 and FreeType; its vendored downloads, HarfBuzz, plutosvg and samples are disabled. FreeType's optional zlib, PNG, bzip2, HarfBuzz and Brotli dependencies are disabled. The comparator selects the FreeType License (FTL) and retains both its license and acknowledgment obligations. Notices are copied to `share/remotemanager-comparator-notices` in the separate prefix. Portions of this test software are copyright © 2024 The FreeType Project (www.freetype.org). All rights reserved.

The OpenH264 2.6.0 source license permits source/binary redistribution with the stated copyright, conditions and disclaimer. It does not establish H.264 patent coverage or eligibility for Cisco's separately supplied binary coverage. The full library is required for FreeRDP's adapter, including encoder exports and `codec_ver.h`, even when this app only intends software decoding.

**Packages contain no OpenH264 (2026-10-16).** The source build above only supplies FreeRDP's headers and the test stand-in. FreeRDP is built with `WITH_OPENH264_LOADING=ON`. `scripts/bootstrap.py` (`patch_freerdp`) replaces its fixed library-name search with `freerdp_openh264_set_library`, so FreeRDP loads only the path the app supplies; with none, H.264 is not negotiated. `app/OpenH264.cpp` follows Cisco's [binary license](../vendor/licenses/OpenH264-Cisco-BINARY_LICENSE.txt) conditions:
- **Separate download:** each device downloads Cisco's prebuilt 2.6.0 binary itself from `http://ciscobinary.openh264.org/`. The bzip2 file is decompressed by the pure-Rust `libbz2-rs-sys`, checked against a pinned SHA-256 and saved in the application-data `openh264/` folder.
- **Pinned checksums:** each pinned SHA-256 was taken from a binary whose MD5 matched Cisco's signed list.
- **User control:** **Options → Remote Desktop → Use H.264 video** turns it on (the default), off or back on. The text "OpenH264 Video Codec provided by Cisco Systems, Inc." appears beside that setting.
- **License text:** packages carry Cisco's full binary license.

`scripts/package.py` refuses any artifact containing an OpenH264 library. Cisco publishes macOS arm64/x64, Linux x86_64/arm64 and Windows x64 binaries; other platforms run without H.264. Cisco's patent notice covers personal, non-commercial use; other uses may need a separate license. A future hardened-runtime macOS signature needs the `com.apple.security.cs.disable-library-validation` entitlement to load Cisco's separately signed library.

Primary audit sources: [SDL3 license](https://github.com/libsdl-org/SDL/blob/release-3.2.26/LICENSE.txt), [SDL_ttf build](https://github.com/libsdl-org/SDL_ttf/blob/release-3.2.2/CMakeLists.txt), [FreeType 2.13.3 source](https://download.savannah.gnu.org/releases/freetype/freetype-2.13.3.tar.xz) (`docs/FTL.TXT`, `LICENSE.TXT`, `CMakeLists.txt`), [OpenH264 license](https://github.com/cisco/openh264/blob/v2.6.0/LICENSE) and [build](https://github.com/cisco/openh264/blob/v2.6.0/Makefile).

## Curated original UI assets — redistribution blocked

Production and the standalone preview compile `app/ui/test.ui` with `app/ui/preview-icons.qrc`. That catalog now reads only `vendor/mremoteng-assets/`: **86 aliases for 85 unique images** (46 `Resources/*.png` plus 39 `Icons/*.ico`). The actual namespaces are `:/original/` (47 aliases, including the compatibility `Connection.ico`) and `:/connection-icons/` (39 aliases). Both namespaces share `Icons/mRemoteNG.ico`, which is retained as a connection-profile icon. Only the old application logo `Resources/mRemoteNG_Icon.ico` and its alias were removed; application-owned branding is separate. Two exact standalone byte arrays from named `.resx` entries are retained as `reference/reconnect.png` and `reference/external-tools.png`, for **87 upstream images total**. The old `main.ico` extraction is no longer an input.

`manifest.json` pins <https://github.com/mRemoteNG/mRemoteNG.git> at commit `4ad1c794fe2389cc5ca0bb1d271f009f44f6e0e6`, original paths/extraction entries, destinations, SHA-256 values and resource aliases. `scripts/ui_assets.py` validates containment, absence of symlinks, exact file membership, hashes, bounded PNG/ICO structures and both catalog namespaces before staging. Production packages retain the same checked notices, manifest and provenance through `stage_assets(..., include_images=False)`; image bytes are already embedded by Qt. Preview stages the images as well and reads the two references at `RM_PREVIEW_ASSET_DIR`. Neither build needs a full upstream clone, .NET runtime, original source code or `.resx` parsing. `app/ui/old-form-ui/` is also unused. See [resource mappings and provenance](ui-preview.md#icons-provenance-and-licensing).

The subset retains byte-identical upstream [`COPYING.txt`](https://github.com/mRemoteNG/mRemoteNG/blob/4ad1c794fe2389cc5ca0bb1d271f009f44f6e0e6/COPYING.txt) (GPL v2) and [`CREDITS.md`](https://github.com/mRemoteNG/mRemoteNG/blob/4ad1c794fe2389cc5ca0bb1d271f009f44f6e0e6/CREDITS.md), plus a local `NOTICE.txt`. Aggregate credits include FAMFAMFAM Silk under CC BY 2.5 and PuTTY under MIT; they do not establish each image's rights. Icon-bearing packages redistribute these images under the upstream GPL v2 distribution with its notices; per-image provenance remains unresolved, and curating files and retaining attribution is not a per-image legal clearance.

T12–T17's statement that no icon-bearing package was produced or published is historical integration evidence. Earlier package smoke results apply only to that earlier application, not the current shell or this migration. Historical references elsewhere to full local source trees or older image counts describe those snapshots; current research citations refer to the [pinned upstream revision](https://github.com/mRemoteNG/mRemoteNG/tree/4ad1c794fe2389cc5ca0bb1d271f009f44f6e0e6), not build dependencies.

## Vendored UI libraries

`vendor/qtads/` holds Qt Advanced Docking System v5.1.1 (commit `023ce959…`) and `vendor/qtpropertybrowser/` holds the property browser from qttools v6.12.0 (commit `613a6fbf…`). Both are built as small static libraries by CMRemote's own `CMakeLists.txt` and are used by the application and the standalone preview. Each directory's `SOURCE-PROVENANCE` lists the exact upstream files retained, what was left out and why, and keeps the upstream license texts. The property browser carries one marked destructor patch: a destroyed browser first disconnects from its property managers, so a manager deleted after it (one owned by the grid's own child) never signals into freed data, and it removes its factory bindings from the library's global maps, so a later Config grid at the same address never calls into a destroyed factory. QtADS carries marked local patches. A dock area keeps inactive tabs as hidden children instead of detaching them, so switching session tabs never moves an RDP view out of its window. Dragged tabs reorder while moving and can rejoin a compatible tab bar before release. Source-aware docking permissions let panes dock together while keeping session drags out of pane-only areas; both previews and floating-window drops use the same policy. Floating-window releases clear the remembered target and overlays, and macOS title-bar releases, Escape and hiding an actively dragged window reset the drag state. Auto-hidden panes remember their split/tab neighbors and sizes so repinning restores the former sidebar stack in either order instead of adding full-height columns. `SOURCE-PROVENANCE` describes these patches.

The qt-solutions QtPropertyBrowser and its community forks do not build against Qt 6; qttools carries Qt's maintained Qt 6 port with the same API (`QtTreePropertyBrowser`, `QtVariantPropertyManager`, `QtAbstractEditorFactory`). QtADS is LGPL-2.1-or-later and linked statically. CMRemote publishes its complete source under GPL-2.0-or-later, which lets recipients rebuild it against a modified QtADS. On Linux, QtADS also links `libxcb`, which Qt's xcb platform plugin already requires.

## Qt obligations before distribution

This code dynamically links Qt. An LGPL distribution generally needs the appropriate license notices/texts, access to matching Qt source and any modifications, and the ability for recipients to replace/relink the LGPL library as required by the license. Signing, platform restrictions and installer design must not defeat those rights. Qt's third-party fonts, image libraries and other bundled components also need their notices. Commercial Qt licensing is a separate option, not assumed here.

`macdeployqt` and the Linux staging script copy runtime libraries/plugins; they do not settle all legal or distribution obligations. SDK SBOM files are under `.dev/macos/qt/sbom` or the Linux image SDK. Read the exact module and third-party licenses for a release, retain matching source/build information, and decide the application license before publishing a bundle.

## Embedded SSH2 dependencies — T48, 2026-10-11

| Dependency | Version | Purpose / license |
|---|---|---|
| russh | 0.65.4 | SSH2 transport; Apache-2.0 |
| Tokio | 1.51.8 | Worker runtime; MIT |
| ring | 0.17.14 | Selected russh crypto backend; Apache-2.0 AND ISC, with bundled third-party notices |
| libc | 0.2.190 | Direct Unix dependency for nonblocking/no-follow key-file opens; MIT OR Apache-2.0 |
| libghostty-vt | 1.1.0 | Embedded terminal emulation, static library; MIT, with bundled third-party notices |
| Zig | 0.17.1 | Builds libghostty-vt only; not shipped |

Cargo selects russh with default features disabled and only `ring`/`rsa` enabled. The locked closure includes ssh-key 0.7.0-rc.12, an explicit prerelease and not an assumed stable API. No AWS-LC or russh compression feature is enabled. ssh-key includes its upstream PPK decoder and Tokio's unified features include `rt-multi-thread` through russh; this does not promise PPK support or require the application worker to use a multithread runtime. Windows Pageant and other target-only packages remain in the lock, without agent integration or platform acceptance claims.

The all-target Cargo metadata audit resolved 197 registry packages plus the local Core; with WinRM it is 274 registry packages and the two vendored crates. Their archive checksums, declared license expressions and retained notice files are checked by `scripts/rust_notices.py`. Permissive alternatives are available for the OR-licensed packages; ring's AND expression and unicode-ident's Unicode notice are retained. r-efi keeps its embedded MIT permission/copyright in `AUTHORS`. delegate, Pageant and the three russh crates omit license files from their published archives: `dependencies.lock.json` pins additional notices to the source revisions recorded in `.cargo_vcs_info.json`. russh-util's published metadata marks its source tree dirty; the retained upstream Apache text does not claim an exact clean source-tree reproduction.

libc 0.2.190 was already in the audited locked closure. Its direct Unix edge adds no registry package or version change. The exact manifest and platform constants supply `O_NONBLOCK`, `O_NOFOLLOW` and `O_CLOEXEC` rather than application-defined flag values; the complete notice audit was rerun after the edge changed. Windows key-file loading remains untested.

Build-script/target inspection identified ring's native C/assembly compilation, compiler capability probes, and target-specific platform library paths. The published ring archive uses pregenerated assembly without a new Perl/NASM installation. Cargo's target closure, source checksums and notices are dependency evidence, not a vulnerability audit, verified SSH behavior or distribution clearance.

libghostty-vt replaced libvterm 0.3.3 on 2026-12-30. It builds from the checksummed official release archive and its checksummed offline package archive with a pinned Zig, so the build downloads nothing itself. It uses `ReleaseSafe`: the parser reads untrusted remote bytes, so a library bug stops the process instead of corrupting its memory. SDK reuse checks version, sources, Zig version, target, options and installed file hashes, then runs a static link/write/cell probe. Only the static library is installed. The probe passes on macOS ARM64 and Linux ARM64. The rebuilt Linux ARM64 image passed the Rust, Python and Qt suites, all twelve live OpenSSH cases on XCB and the relocated package checks. The macOS ARM64 package passed its relocated checks, and the same twelve cases passed there with the offscreen platform. The Windows x64 SDK, application and package were cross-built, but the result has not been run on Windows. Linux AMD64 has not been rebuilt since the change. Root CMake requires exact ghostty-vt 1.1.0 and QtNetwork from the existing qtbase, including builds without FreeRDP. Production and full/mock-only regression builds have passed on both platforms. The old RDP integration test has been migrated to the current XML/file-password flow rather than restoring its deleted vault dependency.

The Linux development image includes `openssh-client` only as test tooling for synthetic, owned OpenSSH key generation; the observed version is `1:9.6p1-3ubuntu13.19`, retained in the resolved native-package inventory. Image creation accepts the wrapper's numeric UID/GID and creates an account/group only when that ID is absent. This lets OpenSSH resolve the bind-mounted workspace's runtime user without a `HOME` override or host-account modification. Apt repositories remain unsnapshotted. A separate owned OpenSSH/vim/tmux fixture, based on the pinned Ubuntu development base, records its resolved packages and exposes only random loopback ports. T50 adds `tmux` only to this test fixture (`3.4-1ubuntu0.1` in both retained package inventories), not the production runtime or host. All eight production SSH acceptance cases passed with native macOS Cocoa and Linux ARM64 XCB. Tests use generated secrets/keys and fixture-side oracles, never user accounts, host sshd settings or `~/.ssh/known_hosts`. The trust codec uses existing serde/serde_json and ssh-key APIs; it adds no Rust package/version change.

Packaging stages the checked installed libghostty-vt MIT notice, the notices of the code bundled in it (simdutf, Highway, wuffs, uucode, Zig) and every locked Rust notice set under the artifact's third-party directory. The libghostty-vt SDK headers/static archive are not runtime package dependencies. Relocated macOS ARM64 and Linux ARM64 development artifacts passed static symbol/notice audits with the former libvterm and shipping startup checks; the relocated runtime checks were repeated with libghostty-vt. macOS also passed ad-hoc signature and contained dyld-resolution checks; Linux passed SDK-masked, network-disabled artifact-local runtime/crypto and XCB RHI checks. These probes do not test packaged SSH-to-server networking. Windows, AMD64 and Wayland SSH remain untested. Appearance preferences use existing Qt Widgets/JSON and AtomicFile APIs with no new dependency. alacritty_terminal is not used; the user's libghostty-vt choice supersedes that earlier proposal. See [validation receipts and limits](validation.md). Redistribution remains blocked by the undecided project license and unresolved original-icon rights.

Primary sources: [russh archive](https://static.crates.io/crates/russh/russh-0.65.4.crate), [Tokio archive](https://static.crates.io/crates/tokio/tokio-1.51.8.crate), [ring archive](https://static.crates.io/crates/ring/ring-0.17.14.crate), [official libghostty-vt archive](https://release.files.ghostty.org/libghostty-vt/1.1.0/libghostty-vt-1.1.0.tar.gz), the exact revision notice URLs in `dependencies.lock.json`, and each locked crate's manifest/build script.

## Embedded WinRM dependencies — T77, 2026-12-30

| Dependency | Version | Purpose / license |
|---|---|---|
| psrp-rs | 5.1.1, vendored with small patches | PowerShell Remoting (MS-PSRP); MIT OR Apache-2.0 |
| winrm-rs | 3.1.0, vendored with one patch | WS-Management, NTLM sign-in and message encryption; MIT OR Apache-2.0 |
| tokio-rustls / rustls | 0.26.4 / 0.23.49 | TLS for HTTPS, with ring; MIT OR Apache-2.0, and Apache-2.0 OR ISC OR MIT |

`vendor/psrp-rs/` and `vendor/winrm-rs/` hold the complete published crate archives with small fixes marked `CMRemote patch`. Each `SOURCE-PROVENANCE` lists the patched files and why. The root `Cargo.toml` selects these copies through `[patch.crates-io]`. `scripts/verify-dependencies.py` compares them with the checksummed archives and fails if any other file differs. The patches have not been sent upstream.

psrp-rs and winrm-rs need Rust 1.100. Their RSA dependency also conflicts with the prerelease that russh 0.64.1 pinned, which is why russh moved to 0.65.4. The crates add about 70 packages to the lock, mostly the reqwest HTTP client and its URL handling. Newly reviewed licenses are Unicode-3.0 (ICU data), CDLA-Permissive-2.0 (Mozilla root certificates) and Apache-2.0 OR ISC OR MIT. The jni and rustls-platform-verifier packages, used only on Android, are in the lock for completeness; their notices are pinned by revision like russh's.

On 2026-12-30 the OSV database listed no advisory for the added packages. It lists advisories for chrono 0.4.45, curve25519-dalek 5.0.0, p521 0.14.0, pageant 0.2.4, serde_json 1.0.151 and tokio 1.48.0; all six were in the lock before.

Evidence, 2026-12-30: the Rust, Python and Qt suites passed on macOS ARM64, and the Rust and Qt suites on Linux ARM64. The twelve live OpenSSH cases passed on macOS with russh 0.65.4 and the offscreen platform. A live Windows server passed the WinRM test over HTTP, from the core and through the application window. HTTPS was tested against local servers, and against the same Windows server through a local TLS relay with message sealing forced, because its listener is HTTP only. A native HTTPS listener has not been tested. The Windows x64 package was cross-built and passed its DLL audit, but has not been run. Linux AMD64 and macOS x64 have not been rebuilt.

## Embedded VNC dependency

VNC uses **LibVNCClient 0.9.15**, the client library of LibVNCServer, licensed **GPL-2.0-or-later**, which is compatible with CMRemote's own GPL-2.0-or-later license. It replaced vnc-rs 0.6.0 on 2026-11-10.

- Source: <https://github.com/LibVNC/libvncserver/archive/refs/tags/LibVNCServer-0.9.15.tar.gz>
- SHA-256: `62352c7795e231dfce044beb96156065a05a05c974e5de9e023d688d8ff675d7`

`scripts/bootstrap.py` builds only the static `vncclient` target, with OpenSSL for TLS and zlib, and with GnuTLS, SASL, JPEG and every server/example target off. DES and SHA-1 for VncAuth use LibVNCClient's built-in code, so OpenSSL 3's legacy provider is not needed. Small source patches are applied by exact string replacement and covered by `LIBVNCCLIENT_PATCH` in the bootstrap contract:

- built-in crypto is always selected;
- an ExtendedDesktopSize reply with screen id 0 is accepted, and SetDesktopSize sends the server's screen layout with zeroed padding;
- a hidden (0×0) cursor shape is reported instead of dropped;
- X509 verification matches an IP-literal host against the certificate's IP addresses;
- an application hook (`rfbClientTlsVerify`) becomes OpenSSL's verify callback for the X509 types, so CMRemote can apply the platform trust store, imported authorities, pinned certificates and the user's review;
- an application hook (`rfbClientArdAuth`) answers Apple Remote Desktop (type 30) authentication. The built-in crypto has no Diffie-Hellman, MD5 or AES, so `app/VncArdAuthentication.cpp` does the exchange with OpenSSL's default provider; LibVNCClient still reads the SecurityResult.

The bootstrap checks the generated `rfbconfig.h`, installs the headers, the static library, `COPYING` and a CMake package (`LibVNCClient::vncclient`), and records the installed files. `scripts/verify-dependencies.py` checks the pinned archive and the client API the app uses. Packages carry `LibVNCClient-COPYING.txt` and a source/version line in the third-party `README.txt`.

## Audit commands

```sh
python3 scripts/verify-dependencies.py --fetch --platform macos
python3 scripts/verify-dependencies.py --offline --platform macos
python3 scripts/project.py test
```

The first command fetches only audit material into `.dev/macos/downloads`, not an SDK installation. Linux audit/test commands must run in the Linux workflow. The one-time `resolve-dependencies.py` is a maintainer research helper that expects previously fetched GitHub release metadata; normal bootstrap uses the checked-in lock, not this helper or mutable “latest” resolution.

## Upstream evidence and license references

- [FreeRDP 3.32.1 source](https://github.com/FreeRDP/FreeRDP/tree/3.32.1), [release archives](https://pub.freerdp.com/releases/), [Apache license](https://github.com/FreeRDP/FreeRDP/blob/3.32.1/LICENSE).
- [Qt SDK metadata](https://download.qt.io/online/qtsdkrepository/mac_x64/desktop/qt6_6120/qt6_6120/Updates.xml), [Qt licensing](https://doc.qt.io/qt-6/licensing.html), [LGPL obligations](https://www.qt.io/licensing/open-source-lgpl-obligations).
- [cxx](https://github.com/dtolnay/cxx), [Rust distribution](https://static.rust-lang.org/dist/), [Rust licenses](https://www.rust-lang.org/policies/licenses).
- [OpenSSL source/license](https://github.com/openssl/openssl), [zlib](https://zlib.net/), [CMake](https://cmake.org/), [Ninja](https://github.com/ninja-build/ninja).
- [russh](https://github.com/warp-tech/russh), [libghostty-vt](https://lib.ghostty.org/vt/), [LibVNCServer/LibVNCClient license](https://github.com/LibVNC/libvncserver/blob/LibVNCServer-0.9.15/COPYING).

## Files and serial ports — T81/T82, 2026-12-31

| Dependency | Version | Purpose / license |
|---|---|---|
| russh-sftp | 4.0.0 | SFTP client on a russh channel; Apache-2.0 |
| suppaftp | 13.1.0 | FTP client commands, listings and TLS; MIT OR Apache-2.0 |
| serial2-tokio | 0.1.28 | Serial ports; BSD-2-Clause OR Apache-2.0 |

suppaftp is built with `tokio-rustls-ring`, so FTP uses the same TLS code as WinRM. Its `deprecated` feature provides implicit TLS. russh-sftp 2.3.0 was tried first; it reads one block at a time, which is slow over long distances.

These crates need tokio-util 0.7.20, which needs a newer Tokio: 1.48.0 became 1.51.8. That version also fixes RUSTSEC-2026-0386. serde moved to 1.0.230 because 1.0.229 was withdrawn. On 2026-12-31 the OSV database listed no open advisory for the three crates; suppaftp's RUSTSEC-2026-0271 was fixed in 10.0.2.

Evidence, 2026-12-31: SFTP passed against OpenSSH. FTP passed the same scenario against vsftpd, ProFTPD, Pure-FTPd and pyftpdlib on Linux, in nine setups: explicit and implicit TLS, TLS 1.3 only, required TLS session reuse, no encryption, one connection per user, and a server without EPSV and MLSD that announces a private address. IIS and FileZilla Server have not been tested.

serial2 on Windows turns DTR and RTS off, and uses an RS-485 mode for RTS/CTS (serial2-rs issues 70 and 74, both open). `core/src/serial.rs` therefore sets these signals through the crate's `windows` feature, with the values PuTTY and .NET use. Its `unix` feature lets all settings go in one write, which macOS needs for speeds outside its list.

Serial evidence, 2026-12-31: pseudo-terminals on macOS and Linux; the built-in debug port of a Mac at six speeds from 74880 to 921600; and a virtual COM port in Wine 10, where sending, DTR, RTS, break and all three flow control settings worked. Wine does not support the kind of read wait that the crate uses, so reading on Windows is untested. No physical device has been connected.
