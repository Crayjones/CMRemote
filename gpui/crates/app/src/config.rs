//! The Config grid's rows: ProfileEditor::rows()/render() for the Properties
//! view (labels, categories, visibility, display text and bold "local" values).
//! The field table itself is generated from app/ProfileEditor.cpp.

use crate::document::{Document, Kind, Profile};
use serde_json::Value;

pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    pub kind: &'static str,
    pub help: &'static str,
    pub inherited: bool,
    pub protocol: Option<&'static str>,
}

include!(concat!(env!("OUT_DIR"), "/config_fields.rs"));

/// The field definition for `key` (the document root has its own table).
pub fn field(key: &str, document_root: bool) -> Option<&'static Field> {
    let fields: &'static [Field] = if document_root { DOCUMENT_FIELDS } else { FIELDS };
    fields.iter().find(|f| f.key == key)
}

/// configDescription(key): mRemoteNG's one-line description, if it has one.
pub fn description(key: &str) -> Option<&'static str> {
    DESCRIPTIONS.iter().find(|(k, _)| *k == key).map(|(_, text)| *text)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Category(&'static str),
    Property(Property),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Property {
    pub key: &'static str,
    pub label: &'static str,
    pub value: String,
    /// Resource path of the value's icon (the Icon row).
    pub icon: Option<String>,
    /// QtProperty::setModified: a local value, drawn bold.
    pub local: bool,
    /// QtProperty::setEnabled.
    pub enabled: bool,
}

/// What the grid shows: the open file's own settings or one profile.
pub enum Subject<'a> {
    Document(&'a Document),
    Profile(&'a Document, &'a Profile),
}

fn choice_text(key: &str, value: &Value) -> Option<String> {
    let s = value.as_str().unwrap_or_default();
    let text = match key {
        "protocol" => match s { "rdp" => "RDP", "ssh" => "SSH", "vnc" => "VNC", _ => return None },
        "ssh_auth" => match s { "password" => "Password", "private_key" => "Private key", _ => return None },
        "resolution" => match s {
            "fit" => "Fit to Panel",
            "smart_size" => "Smart Size",
            "fullscreen" => "Fullscreen",
            other if cmremote_connections::RDP_RESOLUTIONS.contains(&other) => return Some(other.replace('x', " × ")),
            _ => return None,
        },
        "color_depth" => match value.as_i64() { Some(16) => "16-bit", Some(24) => "24-bit", Some(32) => "32-bit", _ => return None },
        "security_protocol" => match s {
            "auto" => "Automatic", "nla" => "NLA / CredSSP", "ext" => "Extended NLA", "tls" => "TLS", "rdp" => "Legacy RDP Security",
            _ => return None,
        },
        "server_auth" => match s {
            "always" => "Always connect, even if authentication fails",
            "required" => "Don't connect if authentication fails",
            "warn" => "Accept unverified certificates for this session",
            _ => return None,
        },
        "smart_size" => match s { "aspect" => "On (fill the panel)", "off" => "Off (actual size)", _ => return None },
        "sound" => match s { "local" => "Bring to this computer", "remote" => "Leave at remote computer", "none" => "Do not play", _ => return None },
        "gateway_usage" => match s { "never" => "Never", "always" => "Always", "detect" => "Detect", _ => return None },
        "gateway_credentials" => match s {
            "same" => "Use the same username and password", "separate" => "Use a different username and password", _ => return None,
        },
        _ => return None,
    };
    Some(text.to_string())
}

/// ConnectionIcons::names().
pub const ICON_NAMES: &[&str] = &[
    "Admin", "Anti Virus", "Apple", "Backup", "Build Server", "Console", "Database", "Domain Controller",
    "ESX", "Fax", "File Server", "Finance", "Firewall", "Infrastructure", "Linux", "Log", "Mail Server",
    "PowerShell", "Production", "PuTTY", "RaspberryPi", "Remote Desktop", "Router", "SSH", "SharePoint",
    "Staging", "Switch", "Tel", "Telnet", "Terminal Server", "Test Server", "Virtual Machine", "WSL",
    "Web Server", "WiFi", "Windows", "Workstation", "mRemote", "mRemoteNG",
];

/// ConnectionIcons::resolve: a catalog icon, else the folder/connection default (themed).
pub fn icon_path(name: &str, folder: bool) -> (String, bool) {
    if ICON_NAMES.contains(&name) {
        (format!("connection-icons/{name}.ico"), false)
    } else if folder {
        ("original/FolderClosed_16x.png".into(), true)
    } else {
        ("original/Connection.ico".into(), true)
    }
}

/// Rows in display order (categorized: grouped by category in first-seen order).
pub fn entries(subject: &Subject, categorized: bool) -> Vec<Entry> {
    let (fields, document_root): (&[Field], bool) = match subject {
        Subject::Document(_) => (DOCUMENT_FIELDS, true),
        Subject::Profile(..) => (FIELDS, false),
    };
    let mut properties: Vec<(&Field, Option<Property>)> = Vec::new();
    for field in fields {
        properties.push((field, property(subject, field, document_root)));
    }
    if !categorized {
        properties.sort_by_key(|(f, _)| f.label.to_lowercase());
        return properties.into_iter().filter_map(|(_, p)| p.map(Entry::Property)).collect();
    }
    let mut categories: Vec<&'static str> = Vec::new();
    for (field, _) in &properties {
        if !categories.contains(&field.category) {
            categories.push(field.category);
        }
    }
    let mut out = Vec::new();
    for category in categories {
        let visible: Vec<_> = properties.iter().filter(|(f, p)| f.category == category && p.is_some()).collect();
        // A category shows while any of its settings does.
        if visible.is_empty() {
            continue;
        }
        out.push(Entry::Category(category));
        out.extend(visible.into_iter().map(|(_, p)| Entry::Property(p.clone().unwrap())));
    }
    out
}

/// One row, or None when it is hidden (ProfileEditor::render's `row.hidden`).
fn property(subject: &Subject, field: &Field, document_root: bool) -> Option<Property> {
    let key = field.key;
    if document_root {
        let Subject::Document(doc) = subject else { return None };
        let value = match key {
            "name" => "Connections".to_string(),
            "protection" => match doc.password_protected {
                Some(true) => "Yes".into(),
                Some(false) => "No".into(),
                None => "Unknown — unlock file".into(),
            },
            "full_encryption" => if doc.full_encryption { "Yes" } else { "No" }.into(),
            _ => return None,
        };
        return Some(Property { key, label: field.label, value, icon: None, local: true, enabled: true });
    }
    let Subject::Profile(doc, profile) = subject else { return None };
    let overrides = &profile.overrides;
    let local = !field.inherited || overrides.get(key).is_some_and(|v| !v.is_null());
    let protocol = profile.effective_str("protocol");
    let available = field.protocol.is_none_or(|p| p.split(',').any(|p| p == protocol))
        && !(key == "host" && profile.kind == Kind::Folder);
    if !available || key == "inherit_all" {
        return None;
    }
    let raw = if !field.inherited {
        match key {
            "name" => Value::String(profile.name.clone()),
            "parent" => Value::String(profile.parent.clone().unwrap_or_default()),
            _ => Value::Null,
        }
    } else if local {
        overrides[key].clone()
    } else {
        profile.effective[key].clone()
    };
    let mut icon = None;
    let value = match (key, field.kind) {
        // Saved passwords are never shown; the fixture has none.
        ("password", _) => String::new(),
        ("parent", _) => raw.as_str().and_then(|id| doc.get(id)).map(|p| p.name.clone()).unwrap_or_else(|| "Connections".into()),
        ("icon", _) => {
            let name = raw.as_str().unwrap_or_default();
            icon = Some(icon_path(name, false).0);
            if name.is_empty() {
                "Default".into()
            } else if ICON_NAMES.contains(&name) {
                name.to_string()
            } else {
                format!("{name} (unavailable)")
            }
        }
        (_, "bool") => if raw.as_bool().unwrap_or(false) { "Yes" } else { "No" }.into(),
        (_, "choice") => choice_text(key, &raw).unwrap_or_else(|| raw.as_str().map(str::to_string).unwrap_or_else(|| raw.to_string())),
        _ => match &raw {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Null => String::new(),
            other => other.to_string(),
        },
    };
    Some(Property { key, label: field.label, value, icon, local, enabled: true })
}

/// ProfileEditor::showHelp for the current row (Properties view).
pub fn help(subject: &Subject, key: &str) -> (String, String) {
    match subject {
        Subject::Document(doc) => {
            let field = DOCUMENT_FIELDS.iter().find(|f| f.key == key);
            let label = field.map(|f| f.label).unwrap_or("Name").to_string();
            let text = if key == "name" { doc.help() } else { field.map(|f| f.help.to_string()).unwrap_or_default() };
            (label, text)
        }
        Subject::Profile(..) => match FIELDS.iter().find(|f| f.key == key) {
            Some(field) => (field.label.to_string(), description(key).unwrap_or(field.help).to_string()),
            None => (String::new(), String::new()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_come_from_qt() {
        assert_eq!(DOCUMENT_FIELDS.iter().map(|f| f.label).collect::<Vec<_>>(), ["Name", "Password protect", "Encrypt entire file"]);
        assert_eq!(FIELDS.len(), 39);
        for (key, kind) in [("full_resolution", "bool"), ("scale_factor", "choice")] {
            let field = FIELDS.iter().find(|f| f.key == key).unwrap();
            assert_eq!((field.kind, field.protocol), (kind, Some("rdp")));
        }
        let domain = FIELDS.iter().find(|f| f.key == "domain").unwrap();
        assert_eq!((domain.category, domain.inherited, domain.protocol), ("Connection", true, Some("rdp")));
        assert_eq!(description("name"), Some("This is the name that will be displayed in the connections tree."));
    }
}
