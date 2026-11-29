//! An open connection file as the shell sees it: the core's snapshot of the
//! projection (profiles in document order, with overrides and effective values).

use cmremote_connections::crypto::Secret;
use cmremote_connections::{Account, Vault, DEFAULT_MASTER};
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
    /// DocumentContext::status().unlocked: the master decrypted the file's values.
    pub unlocked: bool,
    pub password_protected: Option<bool>,
    pub full_encryption: bool,
    /// The file's encrypted values and credential bindings (ConnectionXml).
    pub vault: Vault,
    /// The master that unlocked the file (DocumentStore keeps it while unlocked).
    master: Option<Secret>,
    /// The core holding the projection (effective values follow its clipboard default).
    core: Core,
}

fn snapshot(core: &Core) -> Result<Vec<Profile>, String> {
    let snapshot: Value = serde_json::from_str(&core.snapshot()?).map_err(|e| e.to_string())?;
    Ok(snapshot["profiles"].as_array().cloned().unwrap_or_default().into_iter().map(|p| Profile {
        id: p["id"].as_str().unwrap_or_default().to_string(),
        name: p["name"].as_str().unwrap_or_default().to_string(),
        kind: if p["kind"] == "folder" { Kind::Folder } else { Kind::Connection },
        parent: p["parent"].as_str().map(str::to_string),
        overrides: p["overrides"].clone(),
        effective: p["effective"].clone(),
    }).collect())
}

impl Document {
    /// DocumentStore::open: reads the file and unlocks it with the default master
    /// when that is its master (a file with its own master stays locked).
    /// `clipboard_default`: Settings' Clipboard, inherited by connections that never set it.
    pub fn open(path: &Path, clipboard_default: bool) -> Result<Self, String> {
        let xml = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut vault = Vault::read(&xml)?;
        let master = vault.unlock(DEFAULT_MASTER).then(|| Secret::new(DEFAULT_MASTER.to_vec()));
        // A fully encrypted file shows no connections until it is unlocked.
        let projection = match vault.xml() {
            Some(xml) => cmremote_connections::projection(xml)?,
            None => r#"{"schema_version":2,"profiles":[]}"#.to_string(),
        };
        let mut core = Core::detached();
        core.set_clipboard_default(clipboard_default);
        core.load_document(&projection)?;
        let profiles = snapshot(&core)?;
        Ok(Self {
            core,
            path: path.to_path_buf(),
            profiles,
            unlocked: vault.unlocked(),
            password_protected: vault.password_protected(),
            full_encryption: vault.full_encryption(),
            vault,
            master,
        })
    }

    /// DocumentStore::unlock: the master as typed (UTF-8 for single-byte characters). A fully
    /// encrypted file shows its connections once unlocked.
    pub fn unlock(&mut self, master: &str) -> Result<(), String> {
        const INVALID: &str = "Invalid file master or canceled unlock.";
        let master = cmremote_connections::crypto::encode_master(master.as_bytes()).ok_or(INVALID)?;
        let had_projection = self.vault.xml().is_some();
        if !self.vault.unlock(&master) {
            return Err(INVALID.into());
        }
        if !had_projection {
            let projection = cmremote_connections::projection(self.vault.xml().ok_or(INVALID)?)?;
            self.core.load_document(&projection)?;
            self.profiles = snapshot(&self.core)?;
        }
        self.master = Some(master);
        self.unlocked = true;
        self.password_protected = self.vault.password_protected();
        Ok(())
    }

    /// DocumentService::lock: saved passwords become unavailable until unlocked again.
    pub fn lock(&mut self) {
        self.vault.lock();
        self.master = None;
        self.unlocked = false;
    }

    /// DocumentContext::setClipboardDefault: effective values follow Settings' Clipboard.
    pub fn set_clipboard_default(&mut self, value: bool) -> Result<(), String> {
        self.core.set_clipboard_default(value);
        self.profiles = snapshot(&self.core)?;
        Ok(())
    }

    /// DocumentService::lookup: the saved password `profile` may send to `account`.
    pub fn password(&self, profile: &str, account: &Account) -> Option<Secret> {
        self.vault.password(self.master.as_ref()?.as_slice(), profile, account)
    }

    /// DocumentService::lookupFolder: the folder's password for its connections.
    pub fn folder_password(&self, folder: &str) -> Option<Secret> {
        self.vault.folder_password(self.master.as_ref()?.as_slice(), folder)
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
