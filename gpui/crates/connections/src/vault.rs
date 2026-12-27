//! Saved passwords of a connection file: the read, unlock, review and password
//! lookup parts of `app/ConnectionXml.cpp`, with `app/ConnectionMetadata.cpp`'s
//! credential bindings and `app/RdpTarget`'s account rules.
//!
//! A saved password is used only by a connection whose account (protocol, host,
//! port, user, domain or SSH sign-in) the file's encrypted bindings record for
//! that password and its source. Native mRemoteNG files have no bindings until
//! the user reviews them ("Review imported passwords").

use crate::crypto::{self, Secret};
use crate::{attribute, boolean, field_value, has_attribute, is_profile, source, Node, FIELDS};
use sha2::{Digest, Sha256};

/// Qt: `ConnectionXml::MaxInner`.
const MAX_INNER: usize = 16 * 1024 * 1024;
/// Qt: `ConnectionMetadata::MaxPayload`.
const MAX_BINDINGS: usize = 8 * 1024 * 1024;
const MAX_RECORDS: u32 = 1024;
const SECRET_ATTRIBUTES: &[&str] = &["Password", "VNCProxyPassword", "RDGatewayPassword", "RDGatewayAccessToken"];
const NAMESPACE: &str = "http://mremoteng.org";
/// The default master every unprotected file is encrypted with.
pub const DEFAULT_MASTER: &[u8] = b"mR3m";

/// The account a saved password is bound to (Qt: the `SessionTarget` fields
/// `sameAccount` compares).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub domain: String,
    pub ssh_auth: String,
    pub ssh_key_path: String,
}

impl Account {
    pub fn new(protocol: &str, host: &str, port: u16, username: &str, domain: &str) -> Self {
        Self {
            protocol: protocol.into(),
            host: host.into(),
            port,
            username: username.into(),
            domain: domain.into(),
            ssh_auth: "password".into(),
            ssh_key_path: String::new(),
        }
    }

    /// `SessionTarget::sameAccount`.
    pub fn same_account(&self, other: &Account) -> bool {
        if self.protocol != other.protocol || self.host != other.host || self.port != other.port {
            return false;
        }
        // A VNC password belongs to the host and port; the username only matters to VeNCrypt Plain.
        if self.protocol == "vnc" {
            return true;
        }
        self.username == other.username
            && if self.protocol == "ssh" { self.ssh_auth == other.ssh_auth } else { self.domain == other.domain }
    }

    /// `normalizeSessionTarget`: the core's target validation, IP addresses in
    /// canonical form and host names lowercased.
    pub fn normalize(&self) -> Option<Account> {
        use remotemanager_core::model;
        match self.protocol.as_str() {
            "rdp" => model::validate_rdp_target(&self.host, self.port, &self.username, &self.domain).ok()?,
            "ssh" => {
                model::validate_ssh_target(&self.host, self.port, &self.username, &self.ssh_key_path).ok()?;
                model::SshAuth::parse(&self.ssh_auth).ok()?;
            }
            "vnc" => {
                model::validate_vnc_target(&self.host, self.port).ok()?;
                if self.username.chars().any(char::is_control) || self.username.len() > 4096 {
                    return None;
                }
            }
            _ => return None,
        }
        let mut result = self.clone();
        result.host = self.host.parse::<std::net::IpAddr>().map(|a| a.to_string()).unwrap_or_else(|_| self.host.to_ascii_lowercase());
        if self.protocol != "rdp" {
            result.domain.clear();
        }
        Some(result)
    }
}

/// One reviewed consumer (Qt: `ConnectionBinding`).
#[derive(Clone, Debug)]
struct Binding {
    consumer: String,
    owner: String,
    password_hash: [u8; 32],
    target: Account,
}

#[derive(Clone, Debug)]
struct Bindings {
    file_id: String,
    records: Vec<Binding>,
    version: u32,
}

/// `uuid()`: the RFC 4122 bytes of a non-null UUID written without braces (any case).
fn uuid(value: &str) -> Option<[u8; 16]> {
    let id = uuid::Uuid::parse_str(value).ok()?;
    (!id.is_nil() && id.hyphenated().to_string() == value.to_lowercase()).then(|| *id.as_bytes())
}

/// ConnectionMetadata's `text()`: bounded UTF-8 without control characters.
fn text(value: &str, max: usize) -> bool {
    value.len() <= max && !value.chars().any(char::is_control)
}

/// ConnectionMetadata's `target()`: a bound account is already normalized.
fn valid_target(value: &Account) -> bool {
    if !text(&value.host, 1024) || !text(&value.username, 1024) || !text(&value.domain, 256) || value.port == 0 {
        return false;
    }
    if value.protocol == "ssh" && (value.ssh_auth != "password" || !value.domain.is_empty()) {
        return false;
    }
    // VNC accounts are only host and port; no username or domain is ever bound.
    if value.protocol == "vnc" && (!value.username.is_empty() || !value.domain.is_empty()) {
        return false;
    }
    value.normalize().is_some_and(|n| n.same_account(value))
}

fn minimum_version(protocol: &str) -> u32 {
    match protocol {
        "ssh" => 2,
        "vnc" => 3,
        _ => 1,
    }
}

struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    fn raw(&mut self, size: usize) -> Option<&'a [u8]> {
        if size > self.data.len() {
            return None;
        }
        let (head, tail) = self.data.split_at(size);
        self.data = tail;
        Some(head)
    }
    fn u32(&mut self) -> Option<u32> {
        self.raw(4).map(|b| u32::from_be_bytes(b.try_into().unwrap()))
    }
    fn u16(&mut self) -> Option<u16> {
        self.raw(2).map(|b| u16::from_be_bytes(b.try_into().unwrap()))
    }
    fn byte(&mut self) -> Option<u8> {
        self.raw(1).map(|b| b[0])
    }
    fn id(&mut self) -> Option<String> {
        let id = uuid::Uuid::from_slice(self.raw(16)?).ok()?;
        (!id.is_nil()).then(|| id.hyphenated().to_string())
    }
    fn field(&mut self, max: u32) -> Option<String> {
        let size = self.u32()?;
        if size > max {
            return None;
        }
        std::str::from_utf8(self.raw(size as usize)?).ok().map(str::to_string)
    }
}

/// `ConnectionMetadata::decodeBindings`.
fn decode_bindings(payload: &[u8], file_id: &str) -> Option<Bindings> {
    let expected = uuid(file_id)?;
    if payload.len() > MAX_BINDINGS {
        return None;
    }
    let mut reader = Reader { data: payload };
    if reader.raw(8)? != b"RMBIND\0\0" {
        return None;
    }
    let version = reader.u32()?;
    if !(1..=3).contains(&version) {
        return None;
    }
    let file = reader.id()?;
    let count = reader.u32()?;
    if uuid(&file)? != expected || count > MAX_RECORDS {
        return None;
    }
    let mut records = Vec::with_capacity(count as usize);
    let mut previous = String::new();
    for _ in 0..count {
        let consumer = reader.id()?;
        if !previous.is_empty() && previous >= consumer {
            return None;
        }
        let owner = reader.id()?;
        let password_hash: [u8; 32] = reader.raw(32)?.try_into().ok()?;
        let protocol = reader.byte()?;
        if !(1..=3).contains(&protocol) || version < u32::from(protocol) {
            return None;
        }
        let host = reader.field(1024)?;
        let port = reader.u16()?;
        let username = reader.field(1024)?;
        let domain = reader.field(256)?;
        let protocol = match protocol {
            3 => "vnc",
            2 => "ssh",
            _ => "rdp",
        };
        let target = Account::new(protocol, &host, port, &username, &domain);
        if !valid_target(&target) {
            return None;
        }
        previous = consumer.clone();
        records.push(Binding { consumer, owner, password_hash, target });
    }
    (reader.data.is_empty()).then_some(Bindings { file_id: file, records, version })
}

/// SHA-256 of a password value's decoded envelope (what a binding records).
fn password_hash(encrypted: &str) -> Option<[u8; 32]> {
    let raw = crypto::envelope_bytes(encrypted, 4096)?;
    Some(Sha256::digest(&raw).into())
}

/// `ConnectionMetadata::matches`.
fn matches(bindings: &Bindings, file_id: &str, consumer: &str, owner: &str, encrypted: &str, target: &Account) -> bool {
    // A VNC password is bound to host and port; the connection's username (VeNCrypt Plain) is not part of it.
    let mut committed = target.clone();
    if committed.protocol == "vnc" {
        committed.username.clear();
        committed.domain.clear();
    }
    let (Some(file), Some(bound), Some(user), Some(source)) = (uuid(file_id), uuid(&bindings.file_id), uuid(consumer), uuid(owner)) else {
        return false;
    };
    if !(1..=3).contains(&bindings.version) || bindings.version < minimum_version(&committed.protocol) || file != bound
        || !valid_target(&committed) || encrypted.is_empty()
    {
        return false;
    }
    let Some(hash) = password_hash(encrypted) else { return false };
    let mut found = None;
    for record in &bindings.records {
        if uuid(&record.consumer) != Some(user) {
            continue;
        }
        if found.is_some() {
            return false;
        }
        found = Some(record);
    }
    let Some(found) = found else { return false };
    // Constant-time comparison of the hashes (Qt: CRYPTO_memcmp).
    let differs = found.password_hash.iter().zip(hash.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b));
    found.target.same_account(&committed) && uuid(&found.owner) == Some(source) && differs == 0
}

/// `header()`: version, KDF iterations and full-file encryption of a supported file.
fn header(root: Node) -> Option<(u32, bool)> {
    // 2.9: mRemoteNG 1.78 (adds TerminalBackend and Color, both passive here).
    if !["2.6", "2.7", "2.8", "2.9"].contains(&attribute(root, "ConfVersion")) {
        return None;
    }
    let number = attribute(root, "KdfIterations");
    if number.is_empty() || number.len() > 7 || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let iterations: u32 = number.parse().ok()?;
    let full = boolean(attribute(root, "FullFileEncryption"))?;
    let protected = attribute(root, "Protected");
    if !crypto::valid_iterations(iterations) || attribute(root, "EncryptionEngine") != "AES" || attribute(root, "BlockCipherMode") != "GCM"
        || protected.is_empty() || !crypto::valid_envelope(protected, 4096)
    {
        return None;
    }
    // Unknown private extensions may contain encrypted values: refuse the file.
    let mut private = false;
    for a in root.attributes() {
        if a.namespace().is_none_or(str::is_empty) && a.name().starts_with("Rm") {
            if !["RmFormatVersion", "RmFileId", "RmCredentialBindings"].contains(&a.name()) {
                return None;
            }
            private = true;
        }
    }
    if !private {
        return Some((iterations, full));
    }
    let file = attribute(root, "RmFileId");
    let bindings = attribute(root, "RmCredentialBindings");
    let ok = ["1", "2", "3"].contains(&attribute(root, "RmFormatVersion")) && uuid(file).is_some() && !bindings.is_empty()
        && crypto::valid_envelope(bindings, MAX_BINDINGS);
    ok.then_some((iterations, full))
}

/// `identities()`: every profile has a unique canonical Id (or none, which needs
/// a repair before passwords can be used) and connections have no children.
fn identities(parent: Node, ids: &mut std::collections::HashSet<String>, missing: &mut bool) -> bool {
    for node in parent.children().filter(|n| is_profile(*n)) {
        let stored = attribute(node, "Id");
        if stored.is_empty() {
            *missing = true;
        } else {
            if uuid(stored).is_none() || !ids.insert(stored.to_lowercase()) {
                return false;
            }
        }
        if attribute(node, "Type") == "Connection" && node.children().any(is_profile) {
            return false;
        }
        if !identities(node, ids, missing) {
            return false;
        }
    }
    true
}

/// `secrets()`: at most 1024 well-formed encrypted values, each decrypting under
/// `master` when one is given.
fn secrets(parent: Node, count: &mut u32, master: Option<&[u8]>, iterations: u32) -> bool {
    for node in parent.children().filter(|n| is_profile(*n)) {
        for name in SECRET_ATTRIBUTES {
            let value = attribute(node, name);
            if value.is_empty() {
                continue;
            }
            *count += 1;
            if *count > 1024 || !crypto::valid_envelope(value, 4096) {
                return false;
            }
            if let Some(master) = master {
                match crypto::decrypt(master, iterations, value, 4096) {
                    Some(plain) if crypto::valid_utf8(&plain) => {}
                    _ => return false,
                }
            }
        }
        if !secrets(node, count, master, iterations) {
            return false;
        }
    }
    true
}

/// `canary()`: the master decrypts the file's `Protected` marker.
fn canary(root: Node, master: &[u8], iterations: u32) -> bool {
    crypto::decrypt(master, iterations, attribute(root, "Protected"), 4096)
        .is_some_and(|plain| plain.as_slice() == b"ThisIsNotProtected" || plain.as_slice() == b"ThisIsProtected")
}

/// `path()`: the profiles from the top level down to `id`.
fn path<'a>(parent: Node<'a>, id: &str, result: &mut Vec<Node<'a>>) -> bool {
    for node in parent.children().filter(|n| is_profile(*n)) {
        result.push(node);
        if attribute(node, "Id").eq_ignore_ascii_case(id) || path(node, id, result) {
            return true;
        }
        result.pop();
    }
    false
}

/// `passwordOwner()`: the nearest node on the path that does not inherit its
/// password, if it has one.
fn password_owner<'a>(path: &[Node<'a>]) -> Option<Node<'a>> {
    for i in (1..=path.len()).rev() {
        let node = path[i - 1];
        let mut inherited = false;
        if i > 1 && has_attribute(node, "InheritPassword") {
            inherited = boolean(attribute(node, "InheritPassword").trim())?;
        }
        if !inherited || i == 1 {
            return (!attribute(node, "Password").is_empty()).then_some(node);
        }
    }
    None
}

/// `account()`: the committed account of a connection that can use a saved
/// password (SSH password sign-in, VNC, RDP) with no launch-disabling values.
fn account(path: &[Node]) -> Option<Account> {
    if attribute(*path.last()?, "Type") != "Connection" {
        return None;
    }
    let mut reasons = Vec::new();
    let mut value = |key: &str| {
        let field = FIELDS.iter().find(|f| f.key == key).unwrap();
        let owner = source(path, field, &mut reasons);
        field_value(owner, field, &mut reasons)
    };
    let protocol = value("protocol").as_str().unwrap_or_default().to_string();
    let host = value("host").as_str().unwrap_or_default().to_string();
    let port = value("port").as_u64().unwrap_or_default() as u16;
    let username = value("username").as_str().unwrap_or_default().to_string();
    let mut target = Account::new(&protocol, &host, port, &username, "");
    match protocol.as_str() {
        "ssh" => {
            target.ssh_auth = value("ssh_auth").as_str().unwrap_or_default().to_string();
            target.ssh_key_path = value("ssh_key_path").as_str().unwrap_or_default().to_string();
            if !reasons.is_empty() || target.ssh_auth != "password" {
                return None;
            }
        }
        // A saved VNC password is bound to host and port only; the username (VeNCrypt Plain) can change.
        "vnc" => {
            if !reasons.is_empty() {
                return None;
            }
            target.username.clear();
        }
        "rdp" => {
            target.domain = value("domain").as_str().unwrap_or_default().to_string();
            if !reasons.is_empty() {
                return None;
            }
        }
        _ => return None,
    }
    target.normalize()
}

/// `held()`: a binding stays while its connection uses SSH private-key sign-in
/// (that account never sends a password), so switching back can follow it.
fn held(root: Node, record: &Binding) -> bool {
    let mut nodes = Vec::new();
    if !path(root, &record.consumer, &mut nodes) || attribute(nodes[nodes.len() - 1], "Type") != "Connection" {
        return false;
    }
    let mut reasons = Vec::new();
    let mut value = |key: &str| {
        let field = FIELDS.iter().find(|f| f.key == key).unwrap();
        let owner = source(&nodes, field, &mut reasons);
        field_value(owner, field, &mut reasons)
    };
    let private_key = value("protocol") == "ssh" && value("ssh_auth") == "private_key";
    if !private_key || !reasons.is_empty() {
        return false;
    }
    password_owner(&nodes).is_some_and(|owner| {
        attribute(owner, "Id").eq_ignore_ascii_case(&record.owner) && password_hash(attribute(owner, "Password")) == Some(record.password_hash)
    })
}

/// Whether a profile has a saved password of its own or through inheritance
/// (Qt: `PasswordState`, without the authorization detail).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PasswordState {
    pub local: bool,
    pub inherited: bool,
    pub present: bool,
    pub authorized: bool,
}

/// A connection file's encrypted values (Qt: the crypto half of `ConnectionXml`).
pub struct Vault {
    /// The file's XML; for a fully encrypted file, the decrypted inner document
    /// once it is unlocked.
    xml: String,
    iterations: u32,
    full: bool,
    ready: bool,
    authenticated: bool,
    missing: bool,
    file_id: String,
    format_version: Option<String>,
    bindings: Option<Bindings>,
    password_protected: Option<bool>,
}

impl Vault {
    /// `ConnectionXml::read` without a master: validates the header, identities
    /// and every encrypted value's form. A fully encrypted file stays locked.
    pub fn read(xml: &str) -> Result<Vault, String> {
        let invalid = || "The connection file is not a supported mRemoteNG file.".to_string();
        let document = roxmltree::Document::parse(xml).map_err(|e| format!("Invalid connection file: {e}"))?;
        let root = document.root_element();
        if root.tag_name().name() != "Connections" || !root.tag_name().namespace().is_none_or(|ns| ns.is_empty() || ns == NAMESPACE) {
            return Err(invalid());
        }
        let (iterations, full) = header(root).ok_or_else(invalid)?;
        let mut vault = Vault {
            xml: xml.to_string(),
            iterations,
            full,
            ready: false,
            authenticated: false,
            missing: false,
            file_id: attribute(root, "RmFileId").to_lowercase(),
            format_version: has_attribute(root, "RmFormatVersion").then(|| attribute(root, "RmFormatVersion").to_string()),
            bindings: None,
            password_protected: None,
        };
        if full {
            // `encryptedText()`: only text (and comments) inside the root.
            let text: String = root.children().filter(|n| n.is_text()).filter_map(|n| n.text()).collect();
            if root.children().any(|n| n.is_element()) || text.is_empty() || !crypto::valid_envelope(&text, MAX_INNER) {
                return Err(invalid());
            }
        } else {
            let mut ids = Default::default();
            if !identities(root, &mut ids, &mut vault.missing) || !secrets(root, &mut 0, None, iterations) {
                return Err(invalid());
            }
            vault.ready = true;
        }
        Ok(vault)
    }

    /// `ConnectionXml::unlock`: checks the master against the canary, decrypts the
    /// bindings and, for a fully encrypted file, the connections themselves.
    pub fn unlock(&mut self, master: &[u8]) -> bool {
        let Ok(document) = roxmltree::Document::parse(&self.xml) else { return false };
        let root = document.root_element();
        if !canary(root, master, self.iterations) {
            return false;
        }
        let bindings = match &self.format_version {
            None => None,
            Some(version) => {
                let Some(payload) = crypto::decrypt(master, self.iterations, attribute(root, "RmCredentialBindings"), MAX_BINDINGS) else {
                    return false;
                };
                match decode_bindings(&payload, attribute(root, "RmFileId")) {
                    Some(b) if *version == b.version.to_string() => Some(b),
                    _ => return false,
                }
            }
        };
        if self.full && !self.ready {
            let encrypted: String = root.children().filter(|n| n.is_text()).filter_map(|n| n.text()).collect();
            let Some(inner) = crypto::decrypt(master, self.iterations, &encrypted, MAX_INNER) else { return false };
            let Ok(inner) = std::str::from_utf8(&inner) else { return false };
            // Recreate the root element around the decrypted connections.
            let children: Vec<_> = root.children().collect();
            let (start, end) = match (children.first(), children.last()) {
                (Some(first), Some(last)) => (first.range().start, last.range().end),
                _ => return false,
            };
            let wrapped = format!("{}{}{}", &self.xml[..start], inner, &self.xml[end..]);
            let Ok(candidate) = roxmltree::Document::parse(&wrapped) else { return false };
            let mut ids = Default::default();
            let mut missing = false;
            let croot = candidate.root_element();
            if !identities(croot, &mut ids, &mut missing) || !secrets(croot, &mut 0, None, self.iterations)
                || !secrets(croot, &mut 0, Some(master), self.iterations)
            {
                return false;
            }
            drop(candidate);
            self.xml = wrapped;
            self.missing = missing;
            self.ready = true;
        } else if !secrets(root, &mut 0, Some(master), self.iterations) {
            return false;
        }
        self.bindings = bindings;
        self.authenticated = true;
        self.password_protected = Some(master != DEFAULT_MASTER);
        true
    }

    /// `lock`: forgets the authentication; the projection (and a fully encrypted file's
    /// decrypted connections) stays visible, as opened metadata does in Qt.
    pub fn lock(&mut self) {
        self.authenticated = false;
        self.bindings = None;
    }

    /// The XML whose connections the tree shows (`None` while a fully encrypted file is locked).
    pub fn xml(&self) -> Option<&str> {
        self.ready.then_some(self.xml.as_str())
    }
    pub fn unlocked(&self) -> bool {
        self.authenticated
    }
    pub fn full_encryption(&self) -> bool {
        self.full
    }
    pub fn password_protected(&self) -> Option<bool> {
        self.password_protected
    }
    pub fn requires_id_repair(&self) -> bool {
        self.missing
    }
    /// `credentialReviewRequired`: a native file without CMRemote's bindings.
    pub fn review_required(&self) -> bool {
        self.ready && self.format_version.is_none()
    }

    fn with_root<T>(&self, f: impl FnOnce(Node) -> Option<T>) -> Option<T> {
        let document = roxmltree::Document::parse(&self.xml).ok()?;
        f(document.root_element())
    }

    /// `passwordStates`, keyed by lowercase profile id.
    pub fn password_states(&self) -> std::collections::HashMap<String, PasswordState> {
        let mut result = std::collections::HashMap::new();
        if !self.ready {
            return result;
        }
        self.with_root(|root| {
            fn visit<'a>(vault: &Vault, root: Node<'a>, parent: Node<'a>, nodes: &mut Vec<Node<'a>>, out: &mut std::collections::HashMap<String, PasswordState>) {
                for node in parent.children().filter(|n| is_profile(*n)) {
                    nodes.push(node);
                    let mut state = PasswordState {
                        local: !attribute(node, "Password").is_empty(),
                        inherited: nodes.len() > 1 && boolean(attribute(node, "InheritPassword").trim()) == Some(true),
                        ..Default::default()
                    };
                    for i in (1..=nodes.len()).rev() {
                        if i == 1 || boolean(attribute(nodes[i - 1], "InheritPassword").trim()) != Some(true) {
                            state.present = !attribute(nodes[i - 1], "Password").is_empty();
                            break;
                        }
                    }
                    if state.present && vault.authenticated {
                        if let (Some(bindings), Some(target), Some(owner)) = (&vault.bindings, account(nodes), password_owner(nodes)) {
                            state.authorized = matches(bindings, attribute(root, "RmFileId"), attribute(node, "Id"), attribute(owner, "Id"),
                                attribute(owner, "Password"), &target);
                        }
                    }
                    out.insert(attribute(node, "Id").to_lowercase(), state);
                    visit(vault, root, node, nodes, out);
                    nodes.pop();
                }
            }
            visit(self, root, root, &mut Vec::new(), &mut result);
            Some(())
        });
        result
    }

    /// `association()`: the consumer's committed account is `target` and the
    /// bindings record its password and source.
    fn association(&self, root: Node, consumer: &str, target: &Account) -> bool {
        let Some(bindings) = &self.bindings else { return false };
        let mut nodes = Vec::new();
        if !path(root, consumer, &mut nodes) {
            return false;
        }
        let (Some(committed), Some(owner)) = (account(&nodes), password_owner(&nodes)) else { return false };
        committed.same_account(target)
            && matches(bindings, attribute(root, "RmFileId"), consumer, attribute(owner, "Id"), attribute(owner, "Password"), target)
    }

    /// `ConnectionXml::password`: the saved password `consumer` may send to `target`.
    pub fn password(&self, master: &[u8], consumer: &str, target: &Account) -> Option<Secret> {
        if !self.ready || !self.authenticated || self.missing || self.bindings.is_none() {
            return None;
        }
        self.with_root(|root| {
            if !self.association(root, consumer, target) || !canary(root, master, self.iterations) {
                return None;
            }
            let mut nodes = Vec::new();
            path(root, consumer, &mut nodes).then_some(())?;
            let owner = password_owner(&nodes)?;
            crypto::decrypt(master, self.iterations, attribute(owner, "Password"), 4096).filter(|p| crypto::valid_utf8(p))
        })
    }

    /// `ConnectionXml::folderPassword`: a folder's own (or inherited) password for folder connect.
    pub fn folder_password(&self, master: &[u8], folder: &str) -> Option<Secret> {
        if !self.ready || !self.authenticated || self.missing {
            return None;
        }
        self.with_root(|root| {
            if !canary(root, master, self.iterations) {
                return None;
            }
            let mut nodes = Vec::new();
            if !path(root, folder, &mut nodes) || attribute(*nodes.last()?, "Type") != "Container" {
                return None;
            }
            let owner = password_owner(&nodes)?;
            crypto::decrypt(master, self.iterations, attribute(owner, "Password"), 4096).filter(|p| !p.is_empty() && crypto::valid_utf8(p))
        })
    }

    /// The committed accounts of the connections with a saved password, in
    /// document order: what "Review imported passwords" lists.
    pub fn reviewable(&self) -> Vec<(String, Account)> {
        let states = self.password_states();
        let mut result = Vec::new();
        self.with_root(|root| {
            fn visit<'a>(parent: Node<'a>, nodes: &mut Vec<Node<'a>>, states: &std::collections::HashMap<String, PasswordState>, out: &mut Vec<(String, Account)>) {
                for node in parent.children().filter(|n| is_profile(*n)) {
                    nodes.push(node);
                    let id = attribute(node, "Id").to_lowercase();
                    if attribute(node, "Type") == "Connection" && states.get(&id).is_some_and(|s| s.present) {
                        if let Some(target) = account(nodes) {
                            out.push((id, target));
                        }
                    }
                    visit(node, nodes, states, out);
                    nodes.pop();
                }
            }
            visit(root, &mut Vec::new(), &states, &mut result);
            Some(())
        });
        result
    }

    /// `reviewPasswords`, in memory: binds each reviewed consumer to its committed
    /// account, password and source. Saving the file persists them (not ported yet).
    pub fn review(&mut self, reviewed: &[(String, Account)]) -> bool {
        if !self.ready || !self.authenticated || self.missing || reviewed.len() > 1024 {
            return false;
        }
        let file_id = if self.file_id.is_empty() { uuid::Uuid::new_v4().hyphenated().to_string() } else { self.file_id.clone() };
        let previous = self.bindings.clone();
        let records = self.with_root(|root| {
            let mut records: Vec<Binding> = Vec::new();
            if let Some(previous) = &previous {
                for record in &previous.records {
                    if self.association(root, &record.consumer, &record.target) || held(root, record) {
                        records.push(record.clone());
                    }
                }
            }
            let mut consumers = std::collections::HashSet::new();
            for (consumer, target) in reviewed {
                if !consumers.insert(consumer.to_lowercase()) {
                    return None;
                }
                let mut nodes = Vec::new();
                if !path(root, consumer, &mut nodes) || attribute(*nodes.last()?, "Type") != "Connection" {
                    return None;
                }
                let (committed, owner) = (account(&nodes)?, password_owner(&nodes)?);
                if !committed.same_account(target) {
                    return None;
                }
                records.retain(|r| !r.consumer.eq_ignore_ascii_case(consumer));
                records.push(Binding {
                    consumer: consumer.to_lowercase(),
                    owner: attribute(owner, "Id").to_lowercase(),
                    password_hash: password_hash(attribute(owner, "Password"))?,
                    target: committed,
                });
            }
            Some(records)
        });
        let Some(mut records) = records else { return false };
        records.sort_by(|a, b| a.consumer.cmp(&b.consumer));
        let version = records.iter().map(|r| minimum_version(&r.target.protocol)).chain(previous.map(|p| p.version)).max().unwrap_or(1);
        // The bound file id is written into the document so `matches` sees it.
        if self.file_id.is_empty() {
            let Ok(document) = roxmltree::Document::parse(&self.xml) else { return false };
            let root = document.root_element();
            let Some(end) = self.xml[root.range()].find('>').map(|i| root.range().start + i) else { return false };
            let insert = if self.xml[..end].ends_with('/') { end - 1 } else { end };
            self.xml.insert_str(insert, &format!(" RmFileId=\"{file_id}\""));
        }
        self.file_id = file_id.clone();
        self.format_version = Some(version.to_string());
        self.bindings = Some(Bindings { file_id, records, version });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tools/parity/fixtures/confCons.xml with a synthetic password saved and reviewed
    /// by the Qt app (`qt_parity_driver --save-passwords`) for rdp-01, ssh-gateway,
    /// kiosk (VNC) and the Lab folder.
    const SAVED: &str = include_str!("../tests/data/saved.xml");
    const PASSWORD: &str = "synthétique-saved-password";
    const RDP: &str = "00000000-0000-4000-8000-000000000011";
    const SSH: &str = "00000000-0000-4000-8000-000000000012";
    const VNC: &str = "00000000-0000-4000-8000-000000000003";
    const LAB: &str = "00000000-0000-4000-8000-000000000002";
    const BUILD: &str = "00000000-0000-4000-8000-000000000021";

    fn saved() -> Vault {
        let mut vault = Vault::read(SAVED).unwrap();
        assert!(vault.unlock(DEFAULT_MASTER));
        vault
    }

    #[test]
    fn reads_passwords_saved_by_qt() {
        let vault = saved();
        assert!(!vault.review_required());
        assert_eq!(vault.password_protected(), Some(false));
        let rdp = Account::new("rdp", "rdp-01.example.test", 3389, "parity", "");
        assert_eq!(vault.password(DEFAULT_MASTER, RDP, &rdp).unwrap().as_slice(), PASSWORD.as_bytes());
        let ssh = Account::new("ssh", "ssh.example.test", 22, "parity", "");
        assert_eq!(vault.password(DEFAULT_MASTER, SSH, &ssh).unwrap().as_slice(), PASSWORD.as_bytes());
        // VNC: bound to host and port only.
        let vnc = Account::new("vnc", "192.0.2.10", 5901, "anyone", "");
        assert_eq!(vault.password(DEFAULT_MASTER, VNC, &vnc).unwrap().as_slice(), PASSWORD.as_bytes());
        assert_eq!(vault.folder_password(DEFAULT_MASTER, LAB).unwrap().as_slice(), PASSWORD.as_bytes());
        let states = vault.password_states();
        assert!(states[RDP].authorized && states[SSH].authorized && states[VNC].authorized);
        assert!(states[LAB].present && !states[BUILD].present);
    }

    #[test]
    fn other_accounts_and_masters_get_nothing() {
        let vault = saved();
        assert!(vault.password(DEFAULT_MASTER, RDP, &Account::new("rdp", "rdp-01.example.test", 3389, "other", "")).is_none());
        assert!(vault.password(DEFAULT_MASTER, RDP, &Account::new("rdp", "rdp-01.example.test", 3390, "parity", "")).is_none());
        assert!(vault.password(b"wrong", RDP, &Account::new("rdp", "rdp-01.example.test", 3389, "parity", "")).is_none());
        let mut locked = Vault::read(SAVED).unwrap();
        assert!(!locked.unlock(b"wrong"));
        assert!(!locked.unlocked());
    }

    #[test]
    fn edited_account_loses_its_binding() {
        // The XML changed outside the app: the binding no longer matches the host.
        let edited = SAVED.replace("rdp-01.example.test", "elsewhere.example.test");
        let mut vault = Vault::read(&edited).unwrap();
        assert!(vault.unlock(DEFAULT_MASTER));
        assert!(vault.password(DEFAULT_MASTER, RDP, &Account::new("rdp", "elsewhere.example.test", 3389, "parity", "")).is_none());
        assert!(!vault.password_states()[RDP].authorized);
    }

    #[test]
    fn native_files_need_a_review() {
        // Without CMRemote's private attributes the file is a native mRemoteNG file.
        let mut native = SAVED.to_string();
        for name in ["RmFileId", "RmFormatVersion", "RmCredentialBindings"] {
            let start = native.find(&format!(" {name}=\"")).unwrap();
            let end = native[start + name.len() + 3..].find('"').unwrap() + start + name.len() + 4;
            native.replace_range(start..end, "");
        }
        let mut vault = Vault::read(&native).unwrap();
        assert!(vault.unlock(DEFAULT_MASTER));
        assert!(vault.review_required());
        let rdp = Account::new("rdp", "rdp-01.example.test", 3389, "parity", "");
        assert!(vault.password(DEFAULT_MASTER, RDP, &rdp).is_none());
        let reviewable = vault.reviewable();
        assert_eq!(reviewable.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), [RDP, SSH, VNC]);
        assert!(vault.review(&reviewable));
        assert!(!vault.review_required());
        assert_eq!(vault.password(DEFAULT_MASTER, RDP, &rdp).unwrap().as_slice(), PASSWORD.as_bytes());
    }

    #[test]
    fn fully_encrypted_files_unlock_their_connections() {
        // Build one as Qt's serialize() does: the root's children as one encrypted value.
        let start = SAVED.find("<Node").unwrap();
        let end = SAVED.rfind("</Connections>").unwrap();
        let inner = crypto::encrypt(DEFAULT_MASTER, 10_000, SAVED[start..end].as_bytes(), MAX_INNER).unwrap();
        let full = format!("{}{}</Connections>", SAVED[..start].replace("FullFileEncryption=\"false\"", "FullFileEncryption=\"true\""), inner);
        let mut vault = Vault::read(&full).unwrap();
        assert!(vault.xml().is_none());
        assert!(vault.unlock(DEFAULT_MASTER));
        assert!(vault.xml().unwrap().contains("rdp-01"));
        let rdp = Account::new("rdp", "rdp-01.example.test", 3389, "parity", "");
        assert_eq!(vault.password(DEFAULT_MASTER, RDP, &rdp).unwrap().as_slice(), PASSWORD.as_bytes());
    }

    #[test]
    fn refuses_unknown_private_extensions() {
        assert!(Vault::read(&SAVED.replace("RmFormatVersion=", "RmOther=\"1\" RmFormatVersion=")).is_err());
        assert!(Vault::read(&SAVED.replace("KdfIterations=\"10000\"", "KdfIterations=\"999\"")).is_err());
    }
}
