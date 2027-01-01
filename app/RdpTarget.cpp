#include "RdpTarget.h"
#include "rust/cxx.h"
#include "remotemanager-core/src/bridge.rs.h"
#include <QRegularExpression>
static QString qstr(const rust::String& s) { return QString::fromUtf8(s.data(), qsizetype(s.size())); }
bool RdpOptions::operator==(const RdpOptions& other) const { return json() == other.json(); }
quint32 RdpOptions::desktopScale(qreal devicePixelRatio) const {
    const auto automatic = quint32(qRound(pixelDensity(devicePixelRatio) * 100));
    return qBound(100u, scaleFactor ? quint32(scaleFactor) : automatic, 500u);
}
QSize RdpOptions::initialSize(QSize panel, QSize screen, qreal devicePixelRatio) const {
    const auto density = pixelDensity(devicePixelRatio);
    const auto pixels = [density](QSize size, int limit) {
        return QSize(qBound(200, qRound(size.width() * density), limit), qBound(200, qRound(size.height() * density), limit));
    };
    if (resolution == "fit") return pixels(panel, density > 1 ? 8192 : 4096);
    // Like mRemoteNG: SmartSize and Fullscreen connect at the screen's resolution.
    if (resolution == "smart_size" || resolution == "fullscreen") return pixels(screen.isValid() ? screen : panel, 8192);
    // At full resolution, automatic resize would replace a fixed size with the panel's anyway.
    // Connecting at the panel's pixels and scale up front means Windows never switches DPI
    // or resolution mid-logon, which stalls open windows while they redraw.
    if (fullResolutionApplies()) return pixels(panel, 8192);
    const auto parts = resolution.split('x');
    if (parts.size() == 2 && rdpResolutions().contains(resolution)) return {parts[0].toInt(), parts[1].toInt()};
    return {1024, 768};
}
QJsonObject RdpOptions::json() const {
    return {{"resolution", resolution}, {"automatic_resize", automaticResize}, {"color_depth", int(colorDepth)},
        {"console_session", consoleSession}, {"cache_bitmaps", cacheBitmaps}, {"wallpaper", wallpaper}, {"themes", themes}, {"font_smoothing", fontSmoothing},
        {"security_protocol", securityProtocol}, {"server_auth", serverAuth}, {"use_credssp", useCredSsp}, {"idle_minutes", int(idleMinutes)},
        {"load_balance_info", loadBalanceInfo}, {"gateway_usage", gatewayUsage}, {"gateway_host", gatewayHost}, {"gateway_port", int(gatewayPort)},
        {"gateway_username", gatewayUsername}, {"gateway_domain", gatewayDomain}, {"gateway_credentials", gatewayCredentials}, {"sound", sound}, {"clipboard", clipboard},
        {"shared_folder", sharedFolder}, {"full_resolution", fullResolution}, {"scale_factor", int(scaleFactor)}};
}
QJsonObject SessionTarget::overrides() const {
    auto result = protocol == "vnc" ? QJsonObject{{"view_only", viewOnly}, {"smart_size", smartSize ? "aspect" : "off"}} :
        sshProtocol(protocol) ? QJsonObject{{"ssh_auth", sshAuth}, {"ssh_key_path", sshKeyPath}} :
        protocol == "winrm" ? QJsonObject{{"winrm_https", winrmHttps}} : protocol == "ftp" ? QJsonObject{{"ftp_security", ftpSecurity}} :
        protocol == "raw" ? QJsonObject{{"local_echo", localEcho}} : protocol == "telnet" ? QJsonObject() :
        protocol == "serial" ? QJsonObject{{"serial_speed", serialSpeed}, {"serial_format", serialFormat}, {"serial_flow", serialFlow}} : options.json();
    result.insert("protocol", protocol); result.insert("host", host); result.insert("port", protocol == "serial" ? protocolDefaultPort(protocol) : int(port));
    result.insert("username", username);
    if (protocol != "vnc") result.insert("domain", sshProtocol(protocol) || protocol == "ftp" ? QString() : domain);
    return result;
}
rm::RdpOptions bridgeOptions(const RdpOptions& o) {
    const auto utf8 = [](const QString& text) { return text.toUtf8().toStdString(); };
    return {o.resolution.toStdString(), o.automaticResize, o.colorDepth, o.consoleSession, o.cacheBitmaps, o.wallpaper, o.themes, o.fontSmoothing,
        o.fullResolution, o.scaleFactor, utf8(o.securityProtocol), utf8(o.serverAuth), o.useCredSsp, o.idleMinutes, utf8(o.loadBalanceInfo), utf8(o.gatewayUsage),
        utf8(o.gatewayHost), o.gatewayPort, utf8(o.gatewayUsername), utf8(o.gatewayDomain), utf8(o.gatewayCredentials), utf8(o.sound), o.clipboard,
        utf8(o.sharedFolder)};
}
rm::RdpTarget bridgeTarget(const SessionTarget& target) {
    return {target.host.toUtf8().toStdString(), target.port, target.username.toUtf8().toStdString(), target.domain.toUtf8().toStdString(), bridgeOptions(target.options)};
}
rm::SshTarget bridgeSshTarget(const SessionTarget& target) {
    return {target.host.toUtf8().toStdString(), target.port, target.username.toUtf8().toStdString(), target.sshAuth.toStdString(), target.sshKeyPath.toUtf8().toStdString(), target.protocol == "sftp"};
}
rm::VncTarget bridgeVncTarget(const SessionTarget& target) {
    return {target.host.toUtf8().toStdString(), target.port, target.viewOnly};
}
rm::WinrmTarget bridgeWinrmTarget(const SessionTarget& target) {
    return {target.host.toUtf8().toStdString(), target.port, target.username.toUtf8().toStdString(), target.domain.toUtf8().toStdString(), target.winrmHttps};
}
rm::TelnetTarget bridgeTelnetTarget(const SessionTarget& target) {
    return {target.host.toUtf8().toStdString(), target.port, target.protocol == "raw", target.localEcho};
}
rm::SerialTarget bridgeSerialTarget(const SessionTarget& target) {
    return {target.host.toUtf8().toStdString(), quint32(qMax(0, target.serialSpeed)), target.serialFormat.toUtf8().toStdString(), target.serialFlow.toUtf8().toStdString()};
}
rm::FtpTarget bridgeFtpTarget(const SessionTarget& target) {
    return {target.host.toUtf8().toStdString(), target.port, target.username.toUtf8().toStdString(), target.ftpSecurity.toUtf8().toStdString()};
}
SessionTarget sessionTarget(const rm::SessionInfo& info) {
    const auto& o = info.options;
    return {qstr(info.host), info.port, qstr(info.username), qstr(info.domain),
        {qstr(o.resolution), o.automatic_resize, o.color_depth, o.console_session, o.cache_bitmaps, o.wallpaper, o.themes, o.font_smoothing,
         qstr(o.security_protocol), qstr(o.server_auth), o.use_credssp, o.idle_minutes, qstr(o.load_balance_info), qstr(o.gateway_usage),
         qstr(o.gateway_host), o.gateway_port, qstr(o.gateway_username), qstr(o.gateway_domain), qstr(o.gateway_credentials), qstr(o.sound), o.clipboard,
         qstr(o.shared_folder), o.full_resolution, o.scale_factor},
        qstr(info.protocol), qstr(info.ssh_auth), qstr(info.ssh_key_path), info.view_only, true, info.winrm_https, info.local_echo,
        int(info.serial_speed), qstr(info.serial_format), qstr(info.serial_flow), qstr(info.ftp_security)};
}
SessionTarget sessionTarget(const QJsonObject& e) {
    return {e.value("host").toString(), quint16(e.value("port").toInt()), e.value("username").toString(), e.value("domain").toString(),
        {e.value("resolution").toString("1024x768"), e.value("automatic_resize").toBool(true), quint8(e.value("color_depth").toInt(32)),
         e.value("console_session").toBool(), e.value("cache_bitmaps").toBool(), e.value("wallpaper").toBool(true), e.value("themes").toBool(true), e.value("font_smoothing").toBool(true),
         e.value("security_protocol").toString("auto"), e.value("server_auth").toString("warn"), e.value("use_credssp").toBool(true),
         quint16(qBound(0, e.value("idle_minutes").toInt(0), 240)), e.value("load_balance_info").toString(), e.value("gateway_usage").toString("never"),
         e.value("gateway_host").toString(), quint16(e.value("gateway_port").toInt(443)), e.value("gateway_username").toString(),
         e.value("gateway_domain").toString(), e.value("gateway_credentials").toString("same"), e.value("sound").toString("local"), e.value("clipboard").toBool(),
         e.value("shared_folder").toString(), e.value("full_resolution").toBool(), quint16(qBound(0, e.value("scale_factor").toInt(0), 500))},
         e.value("protocol").toString("rdp"), e.value("ssh_auth").toString("password"), e.value("ssh_key_path").toString(), e.value("view_only").toBool(),
         e.value("smart_size").toString("aspect") != "off", e.value("winrm_https").toBool(), e.value("local_echo").toBool(true),
         e.value("serial_speed").toInt(9600), e.value("serial_format").toString("8N1"), e.value("serial_flow").toString("none"),
         e.value("ftp_security").toString("explicit")};
}
std::optional<SessionTarget> normalizeSshTarget(const SessionTarget& target) {
    if (!sshProtocol(target.protocol)) return std::nullopt;
    try {
        const auto result = rm::normalize_ssh_target(bridgeSshTarget(target));
        auto normalized = target; normalized.host = qstr(result.host); normalized.domain.clear(); return normalized;
    } catch (const rust::Error&) { return std::nullopt; }
}
std::optional<SessionTarget> normalizeRdpTarget(const SessionTarget& target) {
    if (target.protocol != "rdp") return std::nullopt;
    try {
        const auto result = rm::normalize_rdp_target(bridgeTarget(target));
        auto normalized = target; normalized.host = qstr(result.host); return normalized;
    } catch (const rust::Error&) { return std::nullopt; }
}
std::optional<SessionTarget> normalizeVncTarget(const SessionTarget& target) {
    if (target.protocol != "vnc") return std::nullopt;
    try {
        const auto result = rm::normalize_vnc_target(bridgeVncTarget(target));
        // VeNCrypt Plain sends the username literally; there is no VNC domain.
        for (const auto ch : target.username) if (ch.category() == QChar::Other_Control) return std::nullopt;
        if (target.username.toUtf8().size() > 4096) return std::nullopt;
        auto normalized = target; normalized.host = qstr(result.host); normalized.domain.clear();
        return normalized;
    } catch (const rust::Error&) { return std::nullopt; }
}
std::optional<SessionTarget> normalizeWinrmTarget(const SessionTarget& target) {
    if (target.protocol != "winrm") return std::nullopt;
    try {
        const auto result = rm::normalize_winrm_target(bridgeWinrmTarget(target));
        auto normalized = target; normalized.host = qstr(result.host); return normalized;
    } catch (const rust::Error&) { return std::nullopt; }
}
std::optional<SessionTarget> normalizeFtpTarget(const SessionTarget& target) {
    if (target.protocol != "ftp") return std::nullopt;
    try {
        const auto result = rm::normalize_ftp_target(bridgeFtpTarget(target));
        auto normalized = target; normalized.host = qstr(result.host); normalized.domain.clear(); return normalized;
    } catch (const rust::Error&) { return std::nullopt; }
}
std::optional<SessionTarget> normalizeTelnetTarget(const SessionTarget& target) {
    if (!telnetProtocol(target.protocol)) return std::nullopt;
    try {
        const auto result = rm::normalize_telnet_target(bridgeTelnetTarget(target));
        // An account inherited from a folder is never sent.
        auto normalized = target; normalized.host = qstr(result.host); normalized.username.clear(); normalized.domain.clear(); return normalized;
    } catch (const rust::Error&) { return std::nullopt; }
}
std::optional<SessionTarget> normalizeSerialTarget(const SessionTarget& target) {
    if (target.protocol != "serial") return std::nullopt;
    try {
        const auto result = rm::normalize_serial_target(bridgeSerialTarget(target));
        auto normalized = target; normalized.host = qstr(result.port); normalized.port = 0; normalized.username.clear(); normalized.domain.clear(); return normalized;
    } catch (const rust::Error&) { return std::nullopt; }
}
std::optional<SessionTarget> normalizeSessionTarget(const SessionTarget& target) {
    if (target.protocol == "serial") return normalizeSerialTarget(target);
    if (telnetProtocol(target.protocol)) return normalizeTelnetTarget(target);
    if (target.protocol == "winrm") return normalizeWinrmTarget(target);
    if (target.protocol == "ftp") return normalizeFtpTarget(target);
    if (target.protocol == "vnc") return normalizeVncTarget(target);
    return sshProtocol(target.protocol) ? normalizeSshTarget(target) : normalizeRdpTarget(target);
}
static std::optional<SessionTarget> parseTarget(const QString& endpoint, const QString& protocol) {
    for (const auto ch : endpoint) if (ch.category() == QChar::Other_Control) return std::nullopt;
    const auto text = endpoint.trimmed(); QString host, portText; bool explicitPort = false;
    if (text.startsWith('[')) {
        const auto end = text.indexOf(']'); if (end < 0) return std::nullopt;
        host = text.mid(1, end - 1); if (!host.contains(':')) return std::nullopt;
        const auto suffix = text.mid(end + 1);
        if (!suffix.isEmpty()) { if (!suffix.startsWith(':')) return std::nullopt; explicitPort = true; portText = suffix.mid(1); }
    } else if (text.count(':') == 1) {
        host = text.section(':', 0, 0); portText = text.section(':', 1); explicitPort = true;
    } else { host = text; }
    uint port = uint(protocolDefaultPort(protocol));
    if (explicitPort) {
        if (portText.isEmpty()) return std::nullopt;
        for (const auto ch : portText) if (ch < '0' || ch > '9') return std::nullopt;
        bool ok = false; port = portText.toUInt(&ok); if (!ok || port == 0 || port > 65535) return std::nullopt;
    }
    SessionTarget target{host, quint16(port), {}}; target.protocol = protocol; target.winrmHttps = protocol == "winrm" && (port == 5986 || port == 443);
    if (port == 990) target.ftpSecurity = "implicit";
    return normalizeSessionTarget(target);
}
std::optional<SessionTarget> parseRdpTarget(const QString& endpoint) { return parseTarget(endpoint, "rdp"); }
std::optional<SessionTarget> parseSshTarget(const QString& endpoint) { return parseTarget(endpoint, "ssh"); }
std::optional<SessionTarget> parseSftpTarget(const QString& endpoint) { return parseTarget(endpoint, "sftp"); }
std::optional<SessionTarget> parseFtpTarget(const QString& endpoint) {
    static const QRegularExpression address(R"(^\s*(ftps?)://([^/]+)/?\s*$)", QRegularExpression::CaseInsensitiveOption);
    const auto match = address.match(endpoint); if (!match.hasMatch()) return parseTarget(endpoint, "ftp");
    auto target = parseTarget(match.captured(2), "ftp"); if (!target) return target;
    const bool encrypted = match.captured(1).size() == 4; target->ftpSecurity = encrypted ? "implicit" : "none";
    static const QRegularExpression port(R"(\]?:\d+$)"); if (encrypted && !port.match(match.captured(2)).hasMatch()) target->port = 990;
    return target;
}
std::optional<SessionTarget> parseVncTarget(const QString& endpoint) { return parseTarget(endpoint, "vnc"); }
std::optional<SessionTarget> parseWinrmTarget(const QString& endpoint) { return parseTarget(endpoint, "winrm"); }
std::optional<SessionTarget> parseTelnetTarget(const QString& endpoint) { return parseTarget(endpoint, "telnet"); }
std::optional<SessionTarget> parseRawTarget(const QString& endpoint) { return parseTarget(endpoint, "raw"); }
std::optional<SessionTarget> parseSerialTarget(const QString& endpoint) {
    SessionTarget target; target.protocol = "serial"; target.host = endpoint.trimmed();
    static const QRegularExpression speed(R"(^(.*\S)\s+(\d{1,8})$)");
    if (const auto match = speed.match(target.host); match.hasMatch()) { target.host = match.captured(1); target.serialSpeed = match.captured(2).toInt(); }
    return normalizeSerialTarget(target);
}
