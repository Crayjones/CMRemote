#pragma once
#include <QJsonObject>
#include <QSize>
#include <QStringList>
#include <QString>
#include <optional>
namespace rm { struct RdpOptions; struct RdpTarget; struct SshTarget; struct VncTarget; struct WinrmTarget; struct SessionInfo; }
// The protocols CMRemote can connect with, by their model names.
inline bool supportedProtocol(const QString& protocol) { return protocol == "rdp" || protocol == "ssh" || protocol == "vnc" || protocol == "winrm"; }
// Sessions shown in a terminal and driven by SshWorker.
inline bool terminalProtocol(const QString& protocol) { return protocol == "ssh" || protocol == "winrm"; }
inline QString protocolLabel(const QString& protocol) { return protocol == "winrm" ? QString("WinRM") : protocol.toUpper(); }
inline int protocolDefaultPort(const QString& protocol, bool winrmHttps = false) {
    return protocol == "ssh" ? 22 : protocol == "vnc" ? 5900 : protocol == "winrm" ? (winrmHttps ? 5986 : 5985) : 3389;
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
    bool sameAccount(const SessionTarget& other) const {
        if (protocol != other.protocol || host != other.host || port != other.port) return false;
        // A VNC password belongs to the host and port; the username only matters to VeNCrypt Plain.
        if (protocol == "vnc") return true;
        // A password approved for HTTPS is not sent over HTTP without asking again.
        if (protocol == "winrm" && winrmHttps != other.winrmHttps) return false;
        return username == other.username && (protocol == "ssh" ? sshAuth == other.sshAuth : domain == other.domain);
    }
    bool operator==(const SessionTarget& other) const {
        if (!sameAccount(other)) return false;
        if (protocol == "vnc") return viewOnly == other.viewOnly && smartSize == other.smartSize && username == other.username;
        if (protocol == "winrm") return true;
        return protocol == "ssh" ? sshKeyPath == other.sshKeyPath : options == other.options;
    }
    QString endpoint() const { return (host.contains(':') ? "[" + host + "]" : host) + ":" + QString::number(port); }
    QJsonObject overrides() const;
};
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
SessionTarget sessionTarget(const rm::SessionInfo& info);
SessionTarget sessionTarget(const QJsonObject& effective);
std::optional<SessionTarget> normalizeRdpTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeSshTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeVncTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeWinrmTarget(const SessionTarget& target);
std::optional<SessionTarget> normalizeSessionTarget(const SessionTarget& target);
std::optional<SessionTarget> parseRdpTarget(const QString& endpoint);
std::optional<SessionTarget> parseSshTarget(const QString& endpoint);
std::optional<SessionTarget> parseVncTarget(const QString& endpoint);
// WinRM uses HTTP unless one of its HTTPS ports is typed: 5986, or 443.
std::optional<SessionTarget> parseWinrmTarget(const QString& endpoint);
