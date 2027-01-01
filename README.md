<p align="center">
  <img src="app/assets/branding/cmremote-128.png" alt="CMRemote wireless monogram" width="128" height="128">
</p>

<h1 align="center">CMRemote</h1>
<p align="center">Cross-platform Multi Remote</p>

CMRemote is an open-source, tabbed remote connection manager for macOS, Windows and Linux, inspired by [mRemoteNG](https://github.com/mRemoteNG/mRemoteNG). Keep your remote desktops and terminals together in one application.

<p align="center">
  <img src="docs/images/demo.gif" alt="Opening an RDP desktop, an SSH terminal and a VNC desktop in tabs, then placing two side by side" width="900">
</p>

## Features

- **RDP** — remote desktops with H.264/AVC support, shared folders, and text and file copy/paste.
- **SSH** — embedded terminal with password and private-key authentication, mouse support and rewrapping scrollback.
- **WinRM** — an interactive PowerShell prompt on Windows computers, over HTTP or HTTPS.
- **SFTP and FTP** — browse, upload, download, rename and delete files on a server. FTP uses TLS unless you turn it off.
- **Telnet and RAW** — switches, routers, console servers and other plain TCP services. Unencrypted.
- **Serial** — consoles of devices connected to a serial port of this computer.
- **VNC** — VNC/RFB connections, including VeNCrypt TLS and X509, clipboard text and resize-to-fit.
- Reach any of them except Serial through an SSH tunnel (jump host), or a chain of them.
- Organize connections in folders with inherited settings.
- Open mRemoteNG connection XML files, with optional file-password protection.
- Arrange sessions in tabs, panels and separate windows.

## Screenshots

| Remote Desktop (RDP) | SSH terminal |
|:---:|:---:|
| ![A remote desktop open in a tab](docs/images/rdp.png) | ![htop and a web server log in an SSH tab](docs/images/ssh.png) |
| **VNC** | **Side by side** |
| ![A VNC desktop open in a tab](docs/images/vnc.png) | ![RDP and SSH sessions next to each other](docs/images/split-view.png) |

<details>
<summary>Light theme</summary>

![The same window in the light theme](docs/images/light.png)

</details>

CMRemote starts in the light theme. Choose **Dark** or **Match System** under **Theme** in Settings.

## Download

[![Download for macOS (Apple silicon)](https://img.shields.io/badge/Download-macOS_(Apple_silicon)-0078D4?style=for-the-badge&logo=apple&logoColor=white)](https://github.com/Crayjones/CMRemote/releases/download/v0.3.0/CMRemote-0.3.0-macos-arm64.dmg)
[![Download for Windows](https://img.shields.io/badge/Download-Windows-0078D4?style=for-the-badge)](https://github.com/Crayjones/CMRemote/releases/download/v0.3.0/CMRemote-0.3.0-windows-x64-setup.exe)
[![Download for Linux](https://img.shields.io/badge/Download-Linux-0078D4?style=for-the-badge&logo=linux&logoColor=white)](https://github.com/Crayjones/CMRemote/releases/download/v0.3.0/CMRemote-0.3.0-linux-x86_64.flatpak)

See [GitHub Releases](https://github.com/Crayjones/CMRemote/releases) for all versions and checksums.

| Platform | Package | Download |
|---|---|---|
| macOS 14.4+, Apple silicon or Intel | `.dmg` | [![Download Apple silicon](https://img.shields.io/badge/Download-Apple_silicon-0078D4)](https://github.com/Crayjones/CMRemote/releases/download/v0.3.0/CMRemote-0.3.0-macos-arm64.dmg) [![Download Intel](https://img.shields.io/badge/Download-Intel-0078D4)](https://github.com/Crayjones/CMRemote/releases/download/v0.3.0/CMRemote-0.3.0-macos-x64.dmg) |
| Windows x64 | Installer or portable `.zip` | [![Download Installer](https://img.shields.io/badge/Download-Installer-0078D4)](https://github.com/Crayjones/CMRemote/releases/download/v0.3.0/CMRemote-0.3.0-windows-x64-setup.exe) [![Download Portable](https://img.shields.io/badge/Download-Portable-0078D4)](https://github.com/Crayjones/CMRemote/releases/download/v0.3.0/CMRemote-0.3.0-windows-x64-portable.zip) |
| Linux x86_64 | Flatpak, or AppImage (glibc 2.39+, such as Ubuntu 24.04) | [![Download Flatpak](https://img.shields.io/badge/Download-Flatpak-0078D4)](https://github.com/Crayjones/CMRemote/releases/download/v0.3.0/CMRemote-0.3.0-linux-x86_64.flatpak) [![Download AppImage](https://img.shields.io/badge/Download-AppImage-0078D4)](https://github.com/Crayjones/CMRemote/releases/download/v0.3.0/CMRemote-0.3.0-linux-x86_64.appimage) |

Builds are not yet signed with Apple or Microsoft certificates. See the release notes for installation instructions.

## Getting started

1. Create a connection file or open an existing mRemoteNG XML file from **File**.
2. Add a connection, choose its protocol, and enter its host and account details.
3. Connect to open a session tab, or use **Quick Connect** for a temporary session.

H.264 uses Cisco OpenH264, downloaded separately on first launch. Control it under **Options → Remote Desktop**. VNC to a Mac (Screen Sharing or Remote Management) signs in with the macOS account name and password through Apple Remote Desktop authentication. VncAuth, Apple Remote Desktop and VeNCrypt Plain sessions are unencrypted; prefer the VeNCrypt TLS/X509 types or use a trusted network or secure tunnel.

## Build from source

CMRemote uses Qt 6 Widgets, C++ and Rust. No .NET runtime or mRemoteNG checkout is needed.

On macOS, install Apple's Command Line Tools, then run:

```sh
./scripts/bootstrap-macos.sh --jobs 8
python3 scripts/project.py build
python3 scripts/project.py run
```

For Linux, Windows cross-builds, tests and packaging, see the [development guide](docs/development.md).

## Documentation and contributing

- [Development and usage](docs/development.md)
- [Architecture](docs/architecture.md)
- [Dependencies and third-party notices](docs/dependencies.md)
- [Report a bug or request a feature](https://github.com/Crayjones/CMRemote/issues)

Bug reports, fixes and improvements are welcome. Include your operating system, CMRemote version and steps to reproduce; do not include passwords or private connection files.

## License

[GPL-2.0-or-later](LICENSE). Third-party components and retained mRemoteNG assets have their own [licenses and notices](docs/dependencies.md).
