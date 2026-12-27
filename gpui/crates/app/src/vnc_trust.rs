//! VncTrustStore (app/VncCertificates.cpp): imported certificate authorities and
//! always-trusted VNC server certificates, kept in `vnc-certificates.json` next to the
//! preferences, in Qt's format ({"version": 1, "authorities": [base64 DER],
//! "servers": [{"host", "port", "certificate"}]}). The file is small and replaced atomically.

use base64::Engine;
use cmremote_remote_protocols::Certificate;
use std::path::PathBuf;

const MAX_BYTES: u64 = 1 << 20;
const MAX_ENTRIES: usize = 256;

/// VncCertificateDialog's text for a review of the certificate `host:port` presented.
pub fn review_text(host: &str, port: u16, review: &cmremote_remote_protocols::CertificateReview) -> String {
    // QDateTime(…, UTC).toString("yyyy-MM-dd"), "unknown" when unreadable.
    let date = |value: Option<i64>| {
        value.and_then(|t| chrono::DateTime::from_timestamp(t, 0)).map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_else(|| "unknown".into())
    };
    let certificate = &review.certificate;
    let endpoint = format!("{}:{port}", if host.contains(':') { format!("[{host}]") } else { host.to_string() });
    let mut message = match &review.previous {
        Some(_) => format!(
            "The certificate of {endpoint} is not the one you chose to trust. The server may have been replaced or the connection may be intercepted.\n\n"
        ),
        None => format!(
            "The identity of {endpoint} could not be verified{}\n\n",
            if review.reason.is_empty() { ".".to_string() } else { format!(": {}", review.reason) }
        ),
    };
    message += &format!(
        "Issued to: {}\nIssued by: {}\nValid: {} to {}\nSHA-256: {}",
        certificate.subject,
        certificate.issuer,
        date(certificate.not_before),
        date(certificate.not_after),
        certificate.fingerprint()
    );
    if let Some(previous) = &review.previous {
        message += &format!("\n\nPreviously trusted SHA-256: {}", previous.fingerprint());
    }
    message += "\n\nCompare the fingerprint with the server's before trusting it. To trust every server of a private \
                certificate authority, import the authority under Settings → Remote Desktop.";
    message
}

pub struct PinnedServer {
    pub host: String,
    pub port: u16,
    pub certificate: Certificate,
}

pub struct VncTrustStore {
    path: Option<PathBuf>,
    authorities: Vec<Certificate>,
    servers: Vec<PinnedServer>,
}

fn endpoint_key(host: &str, port: u16) -> String {
    format!("{}\n{port}", host.to_lowercase())
}

fn decode(value: &serde_json::Value) -> Option<Certificate> {
    let text = value.as_str()?;
    let der = base64::engine::general_purpose::STANDARD.decode(text).ok()?;
    Certificate::describe(&der)
}

impl VncTrustStore {
    /// An empty path keeps everything in memory.
    pub fn new(path: Option<PathBuf>) -> Self {
        Self { path, authorities: Vec::new(), servers: Vec::new() }
    }

    /// VncTrustStore::load: a read error keeps the last good lists.
    pub fn load(&mut self) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        let bytes = match std::fs::metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.authorities.clear();
                self.servers.clear();
                return Ok(());
            }
            Ok(meta) if meta.is_file() && meta.len() <= MAX_BYTES => std::fs::read(path).map_err(|_| "Cannot read the VNC certificate file: unsafe path or oversized file.".to_string())?,
            _ => return Err("Cannot read the VNC certificate file: unsafe path or oversized file.".into()),
        };
        let invalid = || format!("The VNC certificate file {} is not valid. It was not changed.", path.display());
        let document: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if document.get("version").and_then(|v| v.as_i64()) != Some(1) {
            return Err(invalid());
        }
        let (Some(authority_values), Some(server_values)) = (document.get("authorities").and_then(|v| v.as_array()), document.get("servers").and_then(|v| v.as_array())) else {
            return Err(invalid());
        };
        let mut authorities = Vec::new();
        for value in authority_values {
            authorities.push(decode(value).ok_or_else(invalid)?);
        }
        let mut servers = Vec::new();
        for value in server_values {
            let host = value.get("host").and_then(|v| v.as_str()).filter(|h| !h.is_empty()).ok_or_else(invalid)?;
            let port = value.get("port").and_then(|v| v.as_i64()).filter(|p| (1..=65535).contains(p)).ok_or_else(invalid)?;
            let certificate = value.get("certificate").and_then(decode).ok_or_else(invalid)?;
            servers.push(PinnedServer { host: host.to_string(), port: port as u16, certificate });
        }
        self.authorities = authorities;
        self.servers = servers;
        Ok(())
    }

    pub fn authority_certificates(&self) -> Vec<Vec<u8>> {
        self.authorities.iter().map(|a| a.der.clone()).collect()
    }

    pub fn pinned(&self, host: &str, port: u16) -> Option<Certificate> {
        let key = endpoint_key(host, port);
        self.servers.iter().find(|s| endpoint_key(&s.host, s.port) == key).map(|s| s.certificate.clone())
    }

    /// VncTrustStore::pin: "Always trust" for this host and port (re-read first so
    /// another window's changes are kept).
    pub fn pin(&mut self, host: &str, port: u16, der: &[u8]) -> Result<(), String> {
        self.load()?;
        let certificate = Certificate::describe(der).filter(|_| !host.is_empty() && port != 0).ok_or("The VNC server certificate could not be saved.")?;
        let key = endpoint_key(host, port);
        self.servers.retain(|s| endpoint_key(&s.host, s.port) != key);
        self.servers.push(PinnedServer { host: host.to_string(), port, certificate });
        self.save()
    }

    fn save(&mut self) -> Result<(), String> {
        if self.authorities.len() + self.servers.len() > MAX_ENTRIES {
            return Err("Too many VNC certificates are saved. Remove some first.".into());
        }
        let Some(path) = &self.path else { return Ok(()) };
        let b64 = |der: &[u8]| base64::engine::general_purpose::STANDARD.encode(der);
        let document = serde_json::json!({
            "version": 1,
            "authorities": self.authorities.iter().map(|a| b64(&a.der)).collect::<Vec<_>>(),
            "servers": self.servers.iter().map(|s| serde_json::json!({"host": s.host, "port": s.port, "certificate": b64(&s.certificate.der)})).collect::<Vec<_>>(),
        });
        // QJsonDocument::toJson: four-space indentation.
        let mut bytes = Vec::new();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
        let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, formatter);
        serde::Serialize::serialize(&document, &mut serializer).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        let temporary = path.with_file_name(".vnc-certificates.json.tmp");
        let write = || -> std::io::Result<()> {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            std::fs::rename(&temporary, path)
        };
        write().map_err(|e| format!("Cannot save the VNC certificate file: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cmremote_remote_protocols::CertificateReview;

    fn fixture(name: &str) -> Certificate {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tools/parity/fixtures/");
        Certificate::describe(&std::fs::read(format!("{path}vnc-review-{name}.der")).unwrap()).unwrap()
    }

    #[test]
    fn pins_round_trip_atomically() {
        let directory = std::env::temp_dir().join(format!("cmremote-vnc-trust-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("vnc-certificates.json");
        let leaf = fixture("leaf");
        let mut store = VncTrustStore::new(Some(path.clone()));
        store.pin("LocalHost", 5905, &leaf.der).unwrap();
        // Another endpoint and a replacement for the first one.
        store.pin("example.test", 5900, &fixture("previous").der).unwrap();
        store.pin("localhost", 5905, &leaf.der).unwrap();
        let mut reread = VncTrustStore::new(Some(path.clone()));
        reread.load().unwrap();
        assert_eq!(reread.pinned("LOCALHOST", 5905).map(|c| c.sha256), Some(leaf.sha256));
        assert_eq!(reread.servers.len(), 2);
        assert!(reread.pinned("localhost", 5900).is_none());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        // A damaged file keeps the last good lists.
        std::fs::write(&path, b"{").unwrap();
        assert!(reread.load().is_err());
        assert!(reread.pinned("localhost", 5905).is_some());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn review_text_matches_the_qt_dialog() {
        let review = CertificateReview { certificate: fixture("leaf"), previous: None, reason: "a reason".into() };
        let text = review_text("::1", 5905, &review);
        assert!(text.starts_with("The identity of [::1]:5905 could not be verified: a reason\n\nIssued to: CN=localhost\n"), "{text}");
        assert!(text.contains("\nValid: 2026-01-01 to 2035-12-30\nSHA-256: E3:CD:43:60:"), "{text}");
        let changed = CertificateReview { previous: Some(fixture("previous")), reason: String::new(), ..review };
        let text = review_text("host", 1, &changed);
        assert!(text.starts_with("The certificate of host:1 is not the one you chose to trust."), "{text}");
        assert!(text.contains("\n\nPreviously trusted SHA-256: 63:29:42:"), "{text}");
        assert!(text.ends_with("import the authority under Settings → Remote Desktop."), "{text}");
    }
}
