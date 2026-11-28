//! Interim, read-only port of `app/ConnectionXml.cpp::projection()`.
//!
//! It produces the same `{schema_version: 2, profiles: [...]}` projection the Qt
//! document worker hands to `remotemanager-core`, using the same field table,
//! inheritance walk and value parsing. Not ported yet (Phase 4 follow-up, where
//! the Qt-free ConnectionXml moves behind the C ABI): decryption, writing,
//! `criticalOptions` and `sanitizeRdpSecurity` launch-disable reasons, and size limits.
//!
//! [`crypto`] and [`vault`] port the value codec and the saved-password half
//! (unlock, bindings, review, password lookup); writing the file is not ported yet.

pub mod crypto;
pub mod vault;

pub use vault::{Account, PasswordState, Vault, DEFAULT_MASTER};

use serde_json::{json, Map, Value};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    String, Boolean, Protocol, Port, Colors, Resolution, SshAuth, KeyPath,
    SecurityProtocol, ServerAuth, Minutes, GatewayUsage, GatewayPort, GatewayCredentials, Sound, SmartSize,
}

pub(crate) struct Field { pub(crate) key: &'static str, attribute: &'static str, inherit: &'static str, kind: Kind }

const fn f(key: &'static str, attribute: &'static str, inherit: &'static str, kind: Kind) -> Field {
    Field { key, attribute, inherit, kind }
}

/// `Fields[]`, verbatim order.
pub(crate) const FIELDS: &[Field] = &[
    f("protocol", "Protocol", "InheritProtocol", Kind::Protocol), f("host", "Hostname", "RmHostInherited", Kind::String),
    f("port", "Port", "InheritPort", Kind::Port), f("username", "Username", "InheritUsername", Kind::String),
    f("description", "Descr", "InheritDescription", Kind::String), f("icon", "Icon", "InheritIcon", Kind::String),
    f("domain", "Domain", "InheritDomain", Kind::String),
    f("console_session", "ConnectToConsole", "InheritUseConsoleSession", Kind::Boolean),
    f("resolution", "Resolution", "InheritResolution", Kind::Resolution), f("automatic_resize", "AutomaticResize", "InheritAutomaticResize", Kind::Boolean),
    f("color_depth", "Colors", "InheritColors", Kind::Colors), f("cache_bitmaps", "CacheBitmaps", "InheritCacheBitmaps", Kind::Boolean),
    f("wallpaper", "DisplayWallpaper", "InheritDisplayWallpaper", Kind::Boolean), f("themes", "DisplayThemes", "InheritDisplayThemes", Kind::Boolean),
    f("font_smoothing", "EnableFontSmoothing", "InheritEnableFontSmoothing", Kind::Boolean),
    f("ssh_auth", "RmSshAuth", "RmSshAuthInherited", Kind::SshAuth), f("ssh_key_path", "RmSshKeyPath", "RmSshKeyPathInherited", Kind::KeyPath),
    f("view_only", "VNCViewOnly", "InheritVNCViewOnly", Kind::Boolean),
    f("smart_size", "VNCSmartSizeMode", "InheritVNCSmartSizeMode", Kind::SmartSize),
    f("security_protocol", "RmRdpSecurity", "RmRdpSecurityInherited", Kind::SecurityProtocol),
    f("server_auth", "RDPAuthenticationLevel", "InheritRDPAuthenticationLevel", Kind::ServerAuth),
    f("use_credssp", "UseCredSsp", "InheritUseCredSsp", Kind::Boolean),
    f("idle_minutes", "RDPMinutesToIdleTimeout", "InheritRDPMinutesToIdleTimeout", Kind::Minutes),
    f("load_balance_info", "LoadBalanceInfo", "InheritLoadBalanceInfo", Kind::String),
    f("gateway_usage", "RDGatewayUsageMethod", "InheritRDGatewayUsageMethod", Kind::GatewayUsage),
    f("gateway_host", "RDGatewayHostname", "InheritRDGatewayHostname", Kind::String),
    f("gateway_port", "RmGatewayPort", "RmGatewayPortInherited", Kind::GatewayPort),
    f("gateway_username", "RDGatewayUsername", "InheritRDGatewayUsername", Kind::String),
    f("gateway_domain", "RDGatewayDomain", "InheritRDGatewayDomain", Kind::String),
    f("gateway_credentials", "RDGatewayUseConnectionCredentials", "InheritRDGatewayUseConnectionCredentials", Kind::GatewayCredentials),
    f("sound", "RedirectSound", "InheritRedirectSound", Kind::Sound),
    f("clipboard", "RedirectClipboard", "InheritRedirectClipboard", Kind::Boolean),
    f("shared_folder", "RmSharedFolder", "RmSharedFolderInherited", Kind::KeyPath),
];

/// `rdpResolutions()` from `app/RdpTarget.h`.
pub const RDP_RESOLUTIONS: &[&str] = &["fit", "smart_size", "fullscreen", "800x600", "1024x768", "1152x864", "1280x720", "1280x800",
    "1280x1024", "1366x768", "1440x900", "1600x900", "1600x1200", "1680x1050", "1920x1080", "1920x1200", "2048x1536", "2560x1440",
    "2560x1600", "2560x2048", "3840x2160"];

fn native_choices(kind: Kind) -> &'static [(&'static str, &'static [&'static str])] {
    match kind {
        Kind::SecurityProtocol => &[("auto", &["", "auto"]), ("nla", &["nla"]), ("ext", &["ext"]), ("tls", &["tls"]), ("rdp", &["rdp"])],
        Kind::ServerAuth => &[("warn", &["", "WarnOnFailedAuth", "2"]), ("always", &["NoAuth", "0"]), ("required", &["AuthRequired", "1"])],
        Kind::GatewayUsage => &[("never", &["", "Never", "0"]), ("always", &["Always", "1"]), ("detect", &["Detect", "2"])],
        Kind::GatewayCredentials => &[("same", &["", "Yes", "1"]), ("separate", &["No", "0"])],
        Kind::Sound => &[("local", &["", "BringToThisComputer", "0"]), ("remote", &["LeaveAtRemoteComputer", "1"]), ("none", &["DoNotPlay", "2"])],
        Kind::SmartSize => &[("aspect", &["", "SmartSAspect", "2"]), ("off", &["SmartSNo", "0"])],
        _ => &[],
    }
}

fn choice_reason(kind: Kind) -> &'static str {
    match kind {
        Kind::ServerAuth => "authentication",
        Kind::SecurityProtocol | Kind::SmartSize => "preferences",
        Kind::Sound => "redirection",
        _ => "gateway",
    }
}

pub(crate) type Node<'a> = roxmltree::Node<'a, 'a>;

pub(crate) fn attribute<'a>(node: Node<'a>, name: &str) -> &'a str {
    node.attributes().find(|a| a.name() == name && a.namespace().is_none_or(str::is_empty)).map(|a| a.value()).unwrap_or("")
}
pub(crate) fn has_attribute(node: Node, name: &str) -> bool { node.attributes().any(|a| a.name() == name && a.namespace().is_none_or(str::is_empty)) }
/// Qt's `Node::profile()`: an un-namespaced `Node` element (`xmlns=""` resets the default namespace).
pub(crate) fn is_profile(node: Node) -> bool {
    node.is_element() && node.tag_name().name() == "Node" && node.tag_name().namespace().is_none_or(str::is_empty)
}

/// Qt's `boolean()`: case-insensitive "true"/"false" only.
pub(crate) fn boolean(value: &str) -> Option<bool> {
    if value.eq_ignore_ascii_case("true") { Some(true) } else if value.eq_ignore_ascii_case("false") { Some(false) } else { None }
}
fn reason(reasons: &mut Vec<String>, code: &str) { if !reasons.iter().any(|r| r == code) { reasons.push(code.into()); } }

/// QString::toInt: optional sign, ASCII digits, no surrounding space (callers trim first).
fn to_int(value: &str) -> Option<i64> {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
    value.parse::<i32>().ok().map(i64::from)
}

fn inheritance_flag(node: Node, field: &Field) -> &'static str {
    if field.kind == Kind::Resolution && has_attribute(node, "RmResolutionInherited") { return "RmResolutionInherited"; }
    if field.attribute == "Descr" && !has_attribute(node, field.inherit) && has_attribute(node, "InheritDescr") { return "InheritDescr"; }
    if field.attribute == "ConnectToConsole" && !has_attribute(node, field.inherit) && has_attribute(node, "InheritConnectToConsole") {
        return "InheritConnectToConsole";
    }
    field.inherit
}

/// `source()`: the nearest node on the path that does not inherit the field.
pub(crate) fn source<'a>(path: &[Node<'a>], field: &Field, reasons: &mut Vec<String>) -> Node<'a> {
    for i in (1..=path.len()).rev() {
        let node = path[i - 1];
        let flag = inheritance_flag(node, field);
        let mut inherited = false;
        if i > 1 && has_attribute(node, flag) {
            match boolean(attribute(node, flag).trim()) { Some(v) => inherited = v, None => reason(reasons, "inheritance") }
        }
        if !inherited || i == 1 { return node; }
    }
    path[0]
}

pub(crate) fn field_value(node: Node, field: &Field, reasons: &mut Vec<String>) -> Value {
    let value = attribute(node, field.attribute);
    let trimmed = value.trim();
    match field.kind {
        Kind::String => json!(value),
        Kind::SshAuth => {
            if value.is_empty() || value == "password" { return json!("password"); }
            if value == "private_key" { return json!(value); }
            reason(reasons, "preferences"); json!("password")
        }
        Kind::KeyPath => {
            if value.len() > 4096 || value.chars().any(char::is_control) { reason(reasons, "preferences"); return json!(""); }
            json!(value)
        }
        Kind::Boolean => {
            if field.attribute == "VNCViewOnly" && has_attribute(node, field.attribute) {
                let view_only = boolean(trimmed);
                if view_only.is_none() { reason(reasons, "preferences"); }
                return json!(view_only.unwrap_or(false));
            }
            if field.attribute == "UseCredSsp" && trimmed.is_empty() { return json!(true); }
            json!(boolean(trimmed).unwrap_or(false))
        }
        Kind::Protocol => match trimmed {
            "" | "RDP" | "0" => json!("rdp"),
            "SSH2" | "3" => json!("ssh"),
            "VNC" | "1" => json!("vnc"),
            _ => { reason(reasons, "protocol"); json!("unsupported") }
        },
        Kind::Port => match to_int(trimmed) {
            Some(port) if port > 0 && port <= 65535 => json!(port),
            _ => { reason(reasons, "port"); json!(3389) }
        },
        Kind::Colors => match trimmed {
            "Colors16Bit" | "16" => json!(16),
            "Colors24Bit" | "24" => json!(24),
            "Colors32Bit" | "32" => json!(32),
            _ => { reason(reasons, "colors"); json!(32) }
        },
        Kind::SecurityProtocol | Kind::ServerAuth | Kind::GatewayUsage | Kind::GatewayCredentials | Kind::Sound | Kind::SmartSize => {
            let choices = native_choices(field.kind);
            if let Some((model, _)) = choices.iter().find(|(_, native)| native.contains(&trimmed)) { return json!(model); }
            reason(reasons, choice_reason(field.kind)); json!(choices[0].0)
        }
        Kind::Minutes => {
            if trimmed.is_empty() { return json!(0); }
            match to_int(trimmed) { Some(m) if (0..=240).contains(&m) => json!(m), _ => { reason(reasons, "idle_timeout"); json!(0) } }
        }
        Kind::GatewayPort => {
            if trimmed.is_empty() { return json!(443); }
            match to_int(trimmed) { Some(p) if p > 0 && p <= 65535 => json!(p), _ => { reason(reasons, "gateway"); json!(443) } }
        }
        Kind::Resolution => {
            if trimmed == "SmartSize" { return json!("smart_size"); }
            if trimmed == "Fullscreen" { return json!("fullscreen"); }
            if let Some(size) = trimmed.strip_prefix("Res") {
                if trimmed.contains('x') && RDP_RESOLUTIONS.contains(&size) { return json!(size); }
            }
            let fit = trimmed == "FitToWindow" || trimmed == "1";
            if has_attribute(node, "RmResolution") {
                let preferred = attribute(node, "RmResolution");
                if fit && RDP_RESOLUTIONS.contains(&preferred) { return json!(preferred); }
                reason(reasons, "preferences");
            }
            if fit { return json!("fit"); }
            reason(reasons, "resolution"); json!("fit")
        }
    }
}

/// `inactiveAttribute()`: attributes a protocol ignores do not disable launch.
fn inactive_attribute(protocol: &str, name: &str) -> bool {
    const SSH_INACTIVE: &[&str] = &["Domain", "ConnectToConsole", "UseConsoleSession", "Resolution", "RmResolution", "RmResolutionInherited",
        "Colors", "AutomaticResize", "CacheBitmaps", "DisplayWallpaper", "DisplayThemes", "EnableFontSmoothing", "RenderingEngine",
        "RDGatewayUsageMethod", "RDGatewayHostname", "RDGatewayUseConnectionCredentials", "RDGatewayExternalCredentialProvider",
        "RDGatewayUserViaAPI", "RDGatewayUsername", "RDGatewayPassword", "RDGatewayAccessToken", "RDGatewayDomain", "UseCredSsp",
        "RDPAuthenticationLevel", "UseRestrictedAdmin", "UseRCG", "UseRedirectionServerName", "UseVmId", "UseEnhancedMode",
        "LoadBalanceInfo", "RdpVersion", "RedirectPrinters", "RedirectPorts", "RedirectSmartCards", "RedirectAudioCapture", "RedirectKeys",
        "RedirectDiskDrives", "RedirectDiskDrivesCustom", "RedirectSound", "SoundQuality", "RedirectClipboard", "EnableDesktopComposition",
        "DisableFullWindowDrag", "DisableMenuAnimations", "DisableCursorShadow", "DisableCursorBlinking", "RDPMinutesToIdleTimeout",
        "RDPAlertIdleTimeout", "RmRdpSecurity", "RmRdpSecurityInherited", "RmGatewayPort", "RmGatewayPortInherited", "RmSharedFolder",
        "RmSharedFolderInherited"];
    if protocol == "vnc" && (name == "RedirectClipboard" || name == "InheritRedirectClipboard") { return false; }
    let bare = name.strip_prefix("Inherit").unwrap_or(name);
    if (protocol == "ssh" || protocol == "vnc") && SSH_INACTIVE.contains(&bare) { return true; }
    if protocol != "vnc" { return bare == "VNCViewOnly" || bare == "VNCSmartSizeMode"; }
    ["PuttySession", "RmSshAuth", "RmSshKeyPath", "RmSshAuthInherited", "RmSshKeyPathInherited"].contains(&bare)
}

fn project<'a>(parent: Node<'a>, path: &mut Vec<Node<'a>>, profiles: &mut Vec<Value>) {
    for node in parent.children().filter(|n| is_profile(*n)) {
        path.push(node);
        let mut overrides = Map::new();
        let mut unsupported = Vec::new();
        let kind = attribute(node, "Type");
        if kind != "Connection" && kind != "Container" { reason(&mut unsupported, "node_type"); }
        let owner = source(path, &FIELDS[0], &mut unsupported);
        let protocol = field_value(owner, &FIELDS[0], &mut unsupported).as_str().unwrap_or_default().to_owned();
        for field in FIELDS {
            let mut ignored = Vec::new();
            let reasons = if inactive_attribute(&protocol, field.attribute) { &mut ignored } else { &mut unsupported };
            let owner = source(path, field, reasons);
            let local = field_value(node, field, &mut Vec::new());
            field_value(owner, field, reasons);
            overrides.insert(field.key.into(), if owner == node { local } else { Value::Null });
            // A top-level item inheriting Clipboard leaves it unset so the Settings value applies.
            if path.len() == 1 && field.key == "clipboard" && boolean(attribute(node, inheritance_flag(node, field)).trim()) == Some(true) {
                overrides.remove(field.key);
            }
        }
        let parent_id = if path.len() > 1 { json!(attribute(path[path.len() - 2], "Id").to_lowercase()) } else { Value::Null };
        profiles.push(json!({
            "id": attribute(node, "Id").to_lowercase(), "name": attribute(node, "Name"),
            "kind": if kind == "Container" { "folder" } else { "connection" },
            "parent": parent_id, "overrides": overrides, "native": {"unsupported": unsupported},
        }));
        project(node, path, profiles);
        path.pop();
    }
}

/// Projection JSON for `remotemanager_core::Core::load_document`.
pub fn projection(xml: &str) -> Result<String, String> {
    let document = roxmltree::Document::parse(xml).map_err(|e| format!("Invalid connection file: {e}"))?;
    let root = document.root_element();
    if root.tag_name().name() != "Connections" { return Err("Not a connection file".into()); }
    if boolean(attribute(root, "FullFileEncryption").trim()) == Some(true) {
        return Err("Fully encrypted connection files are not supported by the interim reader".into());
    }
    let mut profiles = Vec::new();
    project(root, &mut Vec::new(), &mut profiles);
    Ok(json!({"schema_version": 2, "profiles": profiles}).to_string())
}

#[cfg(test)]
mod tests {
    use super::projection;
    use remotemanager_core::Core;
    use serde_json::Value;

    const FIXTURE: &str = include_str!("../../../../tools/parity/fixtures/confCons.xml");

    fn by_name<'a>(snapshot: &'a Value, name: &str) -> &'a Value {
        snapshot["profiles"].as_array().unwrap().iter().find(|p| p["name"] == name).unwrap()
    }

    #[test]
    fn fixture_projects_and_loads() {
        let json = projection(FIXTURE).unwrap();
        let mut core = Core::detached();
        core.load_document(&json).unwrap();
        let snapshot: Value = serde_json::from_str(&core.snapshot().unwrap()).unwrap();
        let names: Vec<_> = snapshot["profiles"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap().to_owned()).collect();
        assert_eq!(names, ["Production", "rdp-01", "ssh-gateway", "vnc-lab", "Lab", "build-host", "kiosk"]);
        let rdp = by_name(&snapshot, "rdp-01");
        assert_eq!(rdp["kind"], "connection");
        assert_eq!(rdp["effective"]["protocol"], "rdp");
        assert_eq!(rdp["effective"]["host"], "rdp-01.example.test");
        assert_eq!(rdp["effective"]["username"], "parity");
        assert_eq!(by_name(&snapshot, "ssh-gateway")["effective"]["protocol"], "ssh");
        assert_eq!(by_name(&snapshot, "kiosk")["effective"]["port"], 5901);
        assert!(by_name(&snapshot, "kiosk")["parent"].is_null());
    }

    #[test]
    fn inheritance_follows_flags() {
        let xml = r#"<Connections Name="Connections"><Node Id="A" Type="Container" Name="f" Username="u" Port="22" Protocol="SSH2">
            <Node Id="B" Type="Connection" Name="c" InheritUsername="true" Username="local" InheritPort="false" Port="2222" InheritProtocol="true"/>
            </Node></Connections>"#;
        let value: Value = serde_json::from_str(&projection(xml).unwrap()).unwrap();
        let child = &value["profiles"][1];
        assert_eq!(child["parent"], "a");
        assert!(child["overrides"]["username"].is_null());
        assert!(child["overrides"]["protocol"].is_null());
        assert_eq!(child["overrides"]["port"], 2222);
    }
}
