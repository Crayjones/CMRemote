//! An open connection file as the shell sees it: the core's snapshot of the
//! projection (profiles in document order, with overrides and effective values).

use remotemanager_core::Core;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    Connection,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub parent: Option<String>,
    pub overrides: Value,
    pub effective: Value,
}

impl Profile {
    pub fn effective_str(&self, key: &str) -> &str {
        self.effective.get(key).and_then(Value::as_str).unwrap_or_default()
    }
}

pub struct Document {
    pub path: PathBuf,
    pub profiles: Vec<Profile>,
    /// DocumentContext::status().unlocked: the default key opens the fixture.
    pub unlocked: bool,
    pub password_protected: Option<bool>,
    pub full_encryption: bool,
}

impl Document {
    pub fn open(path: &Path) -> Result<Self, String> {
        let xml = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let projection = cmremote_connections::projection(&xml)?;
        let mut core = Core::detached();
        core.load_document(&projection)?;
        let snapshot: Value = serde_json::from_str(&core.snapshot()?).map_err(|e| e.to_string())?;
        let profiles = snapshot["profiles"].as_array().cloned().unwrap_or_default().into_iter().map(|p| Profile {
            id: p["id"].as_str().unwrap_or_default().to_string(),
            name: p["name"].as_str().unwrap_or_default().to_string(),
            kind: if p["kind"] == "folder" { Kind::Folder } else { Kind::Connection },
            parent: p["parent"].as_str().map(str::to_string),
            overrides: p["overrides"].clone(),
            effective: p["effective"].clone(),
        }).collect();
        Ok(Self { path: path.to_path_buf(), profiles, unlocked: true, password_protected: Some(false), full_encryption: false })
    }

    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn children<'a>(&'a self, parent: Option<&'a str>) -> impl Iterator<Item = &'a Profile> + 'a {
        self.profiles.iter().filter(move |p| p.parent.as_deref() == parent)
    }

    pub fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// MainWindow::documentHelp().
    pub fn help(&self) -> String {
        let mut path = self.path.display().to_string();
        if let Some(home) = std::env::var_os("HOME").map(|h| h.to_string_lossy().into_owned()) {
            if let Some(rest) = path.strip_prefix(&format!("{home}/")) {
                path = format!("~/{rest}");
            }
        }
        path + if self.unlocked { " — passwords unlocked" } else { " — passwords locked" }
    }
}
