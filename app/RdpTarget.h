#pragma once
#include <QJsonObject>
#include <QSize>
#include <QStringList>
#include <QString>
#include <optional>
namespace rm { struct RdpOptions; struct RdpTarget; struct SshTarget; struct VncTarget; struct WinrmTarget; struct TelnetTarget; struct SerialTarget; struct FtpTarget; struct SessionInfo; }
// Telnet and raw TCP: unencrypted and without an account. The user signs in on the terminal.
inline bool telnetProtocol(const QString& protocol) { return protocol == "telnet" || protocol == "raw"; }
// Sessions without an account. The user signs in on the terminal, if at all.
inline bool passwordlessProtocol(const QString& protocol) { return telnetProtocol(protocol) || protocol == "serial"; }
// SFTP is a service of the SSH server: the same account, keys and saved password.
inline bool sshProtocol(const QString& protocol) { return protocol == "ssh" || protocol == "sftp"; }
// Sessions shown as a list of files and driven by SshWorker.
inline bool fileProtocol(const QString& protocol) { return protocol == "sftp" || protocol == "ftp"; }
// The protocols CMRemote can connect with, by their model names.
inline bool supportedProtocol(const QString& protocol) { return protocol == "rdp" || protocol == "ssh" || protocol == "vnc" || protocol == "winrm" || fileProtocol(protocol) || passwordlessProtocol(protocol); }
// Sessions shown in a terminal and driven by SshWorker.
inline bool terminalProtocol(const QString& protocol) { return protocol == "ssh" || protocol == "winrm" || passwordlessProtocol(protocol); }
inline QString protocolLabel(const QString& protocol) { return protocol == "winrm" ? QString("WinRM") : protocol == "telnet" ? QString("Telnet") : protocol == "serial" ? QString("Serial") : protocol.toUpper(); }
// A serial port has no TCP port. RAW's is saved with it, because mRemoteNG reads the connection as RAW.
inline int protocolDefaultPort(const QString& protocol, bool winrmHttps = false, bool ftpImplicit = false) {
    return sshProtocol(protocol) ? 22 : protocol == "ftp" ? (ftpImplicit ? 990 : 21) : protocol == "vnc" ? 5900 : protocol == "winrm" ? (winrmHttps ? 5986 : 5985) : passwordlessProtocol(protocol) ? 23 : 3389;
}
struct RdpOptions {
    QString resolution = "1024x768";
    bool automaticResize = true;
    quint8 colorDepth = 32;
    bool consoleSession = false, cacheBitmaps = false, wallpaper = true, themes = true, fontSmoothing = true;
    // Security/gateway values use the Rust model names (see I.rdpsecurity).
    QString securityProtocol = "auto", serverAuth = "warn";
    bool useCredSsp = true;
    quint16 idleMinutes = 0;
    QString loadBalanceInfo, gatewayUsage = "never", gatewayHost;
    quint16 gatewayPort = 443;
    QString gatewayUsername, gatewayDomain, gatewayCredentials = "same";
    QString sound = "local"; // local | remote | none
    bool clipboard = false; // share the clipboard with the remote computer from the start
    QString sharedFolder; // host folder redirected as a drive; empty shares nothing
    // Retina/HiDPI: request the screen's full pixel size instead of its size in points.
    bool fullResolution = false;
    quint16 scaleFactor = 0; // remote scale percent, 100–500; 0 = automatic
    bool gatewayEnabled() const { return gatewayUsage != "never"; }
    // mRemoteNG SmartSize scales a screen-sized desktop and never resizes the session.
    bool dynamicResize() const { return automaticResize && resolution != "smart_size"; }
    bool operator==(const RdpOptions& other) const;
    // Full resolution applies to the panel- and screen-sized resolutions, and to a fixed size
    // that automatic resize replaces with the panel's size. A fixed size kept as-is is exempt.
    bool fullResolutionApplies() const {
        return fullResolution && (resolution == "fit" || resolution == "smart_size" || resolution == "fullscreen" || dynamicResize());
    }
    // Remote desktop pixels per panel point on a screen with this device pixel ratio.
    qreal pixelDensity(qreal devicePixelRatio) const { return fullResolutionApplies() ? qMax<qreal>(1, devicePixelRatio) : 1; }
    // The scale the remote desktop draws at, percent: the chosen factor, or automatically
    // the pixel density (200% at full resolution on a Retina screen, otherwise 100%).
    quint32 desktopScale(qreal devicePixelRatio) const;
    // RDP's device scale for that desktop scale: 100, 140 or 180 (MS-RDPBCGR 2.2.1.3.2).
    static quint32 deviceScale(quint32 desktopScale) { return desktopScale >= 180 ? 180 : desktopScale >= 140 ? 140 : 100; }
    // screen: the display the session opens on (SmartSize and Fullscreen use its size).
    // devicePixelRatio: that display's pixels per point, for full resolution.
    QSize initialSize(QSize panel, QSize screen = {}, qreal devicePixelRatio = 1) const;
    QJsonObject json() const;
};
struct SessionTarget {
    QString host;
    quint16 port = 3389;
    QString username, domain;
    RdpOptions options;
    QString protocol = "rdp", sshAuth = "password", sshKeyPath;
    bool viewOnly = false;
    bool smartSize = true; // VNC: fill the panel (SmartSAspect); false keeps the server's size (SmartSNo)
    bool winrmHttps = false; // over HTTP, nothing proves the server's identity
    bool localEcho = true; // RAW: show and edit typed lines here, for servers that do not echo
    // Serial: the host is the port's name on this computer.
    int serialSpeed = 9600;
    QString serialFormat = "8N1", serialFlow = "none";
    QString ftpSecurity = "explicit"; // explicit, implicit (TLS from the first byte) or none
    bool sameAccount(const SessionTarget& other) const {
        if (host != other.host || (protocol != other.protocol && !(sshProtocol(protocol) && sshProtocol(other.protocol)))) return false;
        if (protocol == "serial") return true;
        if (port != other.port) return false;
        // A VNC password belongs to the host and port; the username only matters to VeNCrypt Plain.
        if (protocol == "vnc") return true;
        // A password approved for HTTPS is not sent over HTTP without asking again.
        if (protocol == "winrm" && winrmHttps != other.winrmHttps) return false;
        // The same for FTP, with and without encryption.
        if (protocol == "ftp") return username == other.username && (ftpSecurity == "none") == (other.ftpSecurity == "none");
        return username == other.username && (sshProtocol(protocol) ? sshAuth == other.sshAuth : domain == other.domain);
    }
    bool operator==(const SessionTarget& other) const {
        if (protocol != other.protocol || !sameAccount(other)) return false;
        if (protocol == "vnc") return viewOnly == other.viewOnly && smartSize == other.smartSize && username == other.username;
        if (protocol == "winrm" || protocol == "telnet") return true;
        if (protocol == "raw") return localEcho == other.localEcho;
        if (protocol == "serial") return serialSpeed == other.serialSpeed && serialFormat == other.serialFormat && serialFlow == other.serialFlow;
        if (protocol == "ftp") return ftpSecurity == other.ftpSecurity;
        return sshProtocol(protocol) ? sshKeyPath == other.sshKeyPath : options == other.options;
    }
    QString endpoint() const { return protocol == "serial" ? host : (host.contains(':') ? "[" + host + "]" : host) + ":" + QString::number(port); }
    QJsonObject overrides() const;
};
// Core serial names. The format is data bits, parity (None, Even, Odd) and stop bits.
inline const QStringList& serialFormats() {
    static const QStringList names{"8N1", "8E1", "8O1", "8N2", "8E2", "8O2", "7N1", "7E1", "7O1", "7N2", "7E2", "7O2"};
    return names;
}
inline const QStringList& serialFlows() { static const QStringList names{"none", "hardware", "software"}; return names; }
inline const QStringList& ftpSecurities() { static const QStringList names{"explicit", "implicit", "none"}; return names; }
constexpr int MaxSerialSpeed = 12000000;
// Core Resolution names: fit, smart_size, fullscreen, then the fixed sizes ("WxH").
// Defined here so Qt-only builds (the UI preview) can list them without the core.
inline const QStringList& rdpResolutions() {
    static const QStringList names{"fit", "smart_size", "fullscreen", "800x600", "1024x768", "1152x864", "1280x720", "1280x800", "1280x1024",
        "1366x768", "1440x900", "1600x900", "1600x1200", "1680x1050", "1920x1080", "1920x1200", "2048x1536", "2560x1440", "2560x1600", "2560x2048", "3840x2160"};
    return names;
}
rm::RdpOptions bridgeOptions(const RdpOptions& options);
rm::RdpTarget bridgeTarget(const SessionTarget& target);
rm::SshTarget bridgeSshTarget(const SessionTarget& target);
rm::VncTarget bridgeVncTarget(const SessionTarget& target);
rm::WinrmTarget bridgeWinrmTarget(const SessionTarget& target);
rm::TelnetTarget bridgeTelnetTarget(const SessionTarget& target);
rm::SerialTarget bridgeSerialTarget(const SessionTarget& target);
rm::FtpTarget bridgeFtpTarget(const SessionTarget& target);
SessionTarget sessionTarget(const rm::SessionInfo& info);
SessionTarget sessionTarget(const QJsonObject& effective);
std::optional<SessionTarget> normalizeRdpTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeSshTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeVncTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeWinrmTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeFtpTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeTelnetTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeSerialTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeSessionTarget(const SessionTarget& target);
std::optional<SessionTarget> parseRdpTarget(const QString& endpoint);
std::optional<SessionTarget> parseSshTarget(const QString& endpoint);
std::optional<SessionTarget> parseSftpTarget(const QString& endpoint);
// Also takes ftp://host for a server without encryption, and ftps://host for implicit encryption.
std::optional<SessionTarget> parseFtpTarget(const QString& endpoint);
std::optional<SessionTarget> parseVncTarget(const QString& endpoint);
// WinRM uses HTTP unless one of its HTTPS ports is typed: 5986, or 443.
std::optional<SessionTarget> parseWinrmTarget(const QString& endpoint);
std::optional<SessionTarget> parseTelnetTarget(const QString& endpoint);
std::optional<SessionTarget> parseRawTarget(const QString& endpoint);
// A port name, optionally with a speed: "COM3", "/dev/ttyUSB0 115200".
std::optional<SessionTarget> parseSerialTarget(const QString& endpoint);
