//! VNC server certificates (app/VncCertificates.h): one X.509 certificate described for
//! review and trust decisions, and the review a VeNCrypt X509 handshake waits on.

use crate::ffi;
use std::ffi::{c_int, c_void, CStr};

/// VncCertificate: one DER certificate and what the review shows of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Certificate {
    pub der: Vec<u8>,
    pub sha256: [u8; 32],
    /// RFC 2253 names.
    pub subject: String,
    pub issuer: String,
    /// Validity in Unix seconds (None when unreadable).
    pub not_before: Option<i64>,
    pub not_after: Option<i64>,
    /// basicConstraints CA:TRUE.
    pub authority: bool,
}

impl Certificate {
    /// describeVncCertificate: None for anything but exactly one DER certificate.
    pub fn describe(der: &[u8]) -> Option<Certificate> {
        let mut out = ffi::Certificate::default();
        if unsafe { ffi::cmr_x509_describe(der.as_ptr(), der.len() as c_int, &mut out) } == 0 {
            return None;
        }
        let text = |p: *mut std::ffi::c_char| if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() };
        let time = |t: i64| (t >= 0).then_some(t);
        let result = Certificate {
            der: der.to_vec(),
            sha256: out.sha256,
            subject: text(out.subject),
            issuer: text(out.issuer),
            not_before: time(out.not_before),
            not_after: time(out.not_after),
            authority: out.authority != 0,
        };
        unsafe { ffi::cmr_certificate_free(&mut out) };
        Some(result)
    }

    /// VncCertificate::fingerprint: SHA-256 as AB:CD:….
    pub fn fingerprint(&self) -> String {
        self.sha256.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
    }

    /// VncCertificate::name: the common name, or the whole subject.
    pub fn name(&self) -> String {
        self.subject
            .split(',')
            .map(str::trim)
            .find_map(|part| part.strip_prefix("CN="))
            .map(str::to_string)
            .unwrap_or_else(|| self.subject.clone())
    }
}

/// readVncCertificates: every certificate in PEM text (any number of CERTIFICATE blocks)
/// or one DER certificate.
pub fn read_certificates(bytes: &[u8]) -> Vec<Vec<u8>> {
    unsafe extern "C" fn visit(user: *mut c_void, der: *const u8, length: c_int) {
        let out = unsafe { &mut *(user as *mut Vec<Vec<u8>>) };
        out.push(unsafe { std::slice::from_raw_parts(der, length as usize) }.to_vec());
    }
    let mut out: Vec<Vec<u8>> = Vec::new();
    unsafe { ffi::cmr_x509_read(bytes.as_ptr(), bytes.len() as c_int, visit, &mut out as *mut _ as *mut c_void) };
    out
}

/// verifyVncCertificate: whether the platform trust store or `authorities` verify `leaf`
/// (with `chain`) for `host`, and why not.
pub fn verify_certificate(host: &str, leaf: &[u8], chain: &[Vec<u8>], authorities: &[Vec<u8>]) -> (bool, String) {
    let der = |bytes: &[u8]| ffi::Der { bytes: bytes.as_ptr(), length: bytes.len() as c_int };
    let chain: Vec<ffi::Der> = chain.iter().map(|c| der(c)).collect();
    let authorities: Vec<ffi::Der> = authorities.iter().map(|c| der(c)).collect();
    let Ok(host) = std::ffi::CString::new(host) else { return (false, "The host name could not be checked.".into()) };
    let mut reason = vec![0 as std::ffi::c_char; 512];
    let leaf = der(leaf);
    let trusted = unsafe {
        ffi::cmr_x509_verify(
            host.as_ptr(),
            &leaf,
            chain.as_ptr(),
            chain.len() as c_int,
            authorities.as_ptr(),
            authorities.len() as c_int,
            reason.as_mut_ptr(),
            reason.len() as c_int,
        )
    } != 0;
    (trusted, unsafe { CStr::from_ptr(reason.as_ptr()) }.to_string_lossy().into_owned())
}

/// VncWorker::Options' trust inputs: imported authorities (DER) and the certificate the
/// user chose to always trust for this host and port.
#[derive(Clone, Debug, Default)]
pub struct VncTrust {
    pub authorities: Vec<Vec<u8>>,
    pub pinned: Option<Vec<u8>>,
}

/// VncCertificateReview: a certificate OpenSSL and the platform could not verify.
#[derive(Clone, Debug)]
pub struct CertificateReview {
    pub certificate: Certificate,
    /// Set when a different certificate was pinned for this server.
    pub previous: Option<Certificate>,
    pub reason: String,
}

/// VncWorker::CertificateTrust.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateTrust {
    Reject,
    Once,
    Always,
}
