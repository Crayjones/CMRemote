#include "ConnectionIcons.h"
#include "Appearance.h"
#include "ThemeIcons.h"

namespace ConnectionIcons {
const QStringList& names() {
    static const QStringList catalog{
        "Admin", "Anti Virus", "Apple", "Backup", "Build Server", "Console", "Database", "Domain Controller",
        "ESX", "Fax", "File Server", "Finance", "Firewall", "Infrastructure", "Linux", "Log", "Mail Server",
        "PowerShell", "Production", "PuTTY", "RaspberryPi", "Remote Desktop", "Router", "SSH", "SharePoint",
        "Staging", "Switch", "Tel", "Telnet", "Terminal Server", "Test Server", "Virtual Machine", "WSL",
        "Web Server", "WiFi", "Windows", "Workstation", "mRemote", "mRemoteNG"
    };
    return catalog;
}
QIcon resolve(const QString& name, bool folder) {
    // Never turn imported icon names into paths. Only exact catalog entries
    // can address a resource; unknown names remain metadata with a fallback.
    if (names().contains(name)) return QIcon(":/connection-icons/" + name + ".ico");
    if (lookIsModern()) return ModernTheme::icon(folder ? "folder" : "connection-rdp");
    return ThemeIcons::themed(QIcon(folder ? ":/original/FolderClosed_16x.png" : ":/original/Connection.ico"));
}
QIcon profile(const QJsonObject& profile) {
    const auto effective = profile.value("effective").toObject(); const auto name = effective.value("icon").toString();
    const bool folder = profile.value("kind") == "folder";
    // Modern tells protocols apart when no catalog icon was chosen.
    if (lookIsModern() && !folder && !names().contains(name)) {
        const auto protocol = effective.value("protocol").toString("rdp");
        return ModernTheme::icon("connection-" + (QStringList{"ssh", "vnc", "winrm", "telnet", "raw", "serial", "sftp", "ftp"}.contains(protocol) ? protocol : QString("rdp")));
    }
    return resolve(name, folder);
}
QIcon root() {
    return lookIsModern() ? ModernTheme::icon("database") : ThemeIcons::themed(QIcon(":/original/ASPWebSite_16x.png"));
}
QVariantList choices(const QString& current) {
    QVariantList options{QVariantMap{{"text", "Default"}, {"value", ""}, {"icon", resolve("")}}};
    if (!current.isEmpty() && !names().contains(current))
        options.append(QVariantMap{{"text", current + " (unavailable)"}, {"value", current}, {"icon", resolve(current)}});
    for (const auto& name : names()) options.append(QVariantMap{{"text", name}, {"value", name}, {"icon", resolve(name)}});
    return options;
}
}
