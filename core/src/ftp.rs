//! FTP, encrypted with TLS or, when the user chose so, not at all.
use super::{BackendControl, Failure, ffi::{FileEntry, FtpTarget, HostKeyIdentity, Route}, files::{self, Attempt, Problem, Progress, Remote, UNKNOWN_MODE, UNKNOWN_TIME, refused, unix_time}, stream::StreamWorker, transport::Phase, winrm::{provider, sha256}};
use crate::{credentials::Secret, model::FtpSecurity};
use std::{fs::File, io::{Read, Write}, net::{IpAddr, SocketAddr}, sync::{Arc, Mutex}, time::Duration};
use suppaftp::{FtpError, FtpResult, Mode, Status, list::{File as Listed, ListParser, PosixPexQuery}, tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream}, types::FileType};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream, sync::oneshot, time::timeout};
use tokio_rustls::{TlsConnector, rustls::{self, pki_types::{CertificateDer, ServerName, UnixTime}}};

const STAGE: Duration = Duration::from_secs(30);
/// Longest wait for an answer, or for data to move.
const ANSWER: Duration = Duration::from_secs(60);
const DATA_CONNECTION: Duration = Duration::from_secs(15);
const CHUNK: usize = 64 * 1024;
const CERTIFICATES: usize = 16;

pub struct Backend { target: FtpTarget, security: FtpSecurity, password: Secret, control: BackendControl, output: StreamWorker, resolved: oneshot::Receiver<Vec<IpAddr>> }

pub fn create(target: FtpTarget, password: Secret, wake: impl Fn() + Send + Sync + 'static) -> Result<(BackendControl, Backend), Failure> {
    crate::model::validate_ftp_target(&target.host, target.port, &target.username).map_err(|_| Failure::Target)?;
    if target.username.is_empty() { return Err(Failure::Target); }
    let security = FtpSecurity::parse(&target.security).map_err(|_| Failure::Target)?;
    let (control, output) = BackendControl::new(wake); let resolved = control.expect_addresses();
    Ok((control.clone(), Backend { target, security, password, control, output, resolved }))
}
impl Backend {
    pub fn control(&self) -> Box<BackendControl> { Box::new(self.control.clone()) }
    // Like the SSH backend: called once on the session's own thread, and the final phase is
    // published only after the connection is gone.
    pub fn run(self) {
        let Self { target, security, password, control, mut output, resolved } = self;
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(_) => { control.complete(Err(Failure::Runtime)); return; },
        };
        let result = runtime.block_on(session(&target, security, &password, &control, resolved)); drop(runtime); drop(password);
        // The shared texts for these name SSH.
        match result {
            Err(Failure::Resolve) => control.describe("The host name could not be resolved.".into()),
            Err(Failure::Connect | Failure::Deadline) => control.describe("The server could not be reached.".into()),
            Err(Failure::Channel) => control.describe("The connection was lost.".into()),
            _ => {},
        }
        control.complete(result); output.finish();
    }
}

async fn session(target: &FtpTarget, security: FtpSecurity, password: &Secret, control: &BackendControl, resolved: oneshot::Receiver<Vec<IpAddr>>) -> Result<(), Failure> {
    let explain = |text: String| { control.describe(text); Failure::Files };
    let socket = control.open_socket(resolved, &target.host, target.port, &target.via).await?;
    let peer = socket.peer_addr().map_err(|_| Failure::Connect)?; let certificate = Arc::new(Certificate::new());
    let mut connector = Connector { target, security, password, peer, certificate: certificate.clone(), mode: Mode::ExtendedPassive, newest: false };
    control.phase(Phase::Handshaking);
    let mut stream = control.guard(STAGE, async {
        match connector.greet(socket).await {
            Err(Greeting::Encryption(_)) => {
                connector.newest = true; let socket = connector.connect().await.ok_or(Failure::Connect)?;
                connector.greet(socket).await
            },
            result => result,
        }.map_err(|error| explain(error.text()))
    }).await?;
    // The certificate is judged before anything private is sent, and only that one is accepted from then on.
    if security != FtpSecurity::None {
        let mut chain = certificate.seen().into_iter(); let leaf = chain.next().ok_or_else(|| explain("The server sent no certificate.".into()))?;
        let identity = HostKeyIdentity { host: target.host.clone(), port: target.port, algorithm: "x509".into(), fingerprint: sha256(&leaf), key: leaf.clone() };
        if !control.trust(identity, chain.collect()).await? { return Err(explain("The server certificate was not trusted.".into())); }
        certificate.pin(leaf);
    }
    control.phase(Phase::Authenticating);
    control.guard(STAGE, async { connector.sign_in(&mut stream).await.map_err(&explain) }).await?;
    let mut ftp = Ftp::new(stream, connector.mode).await.map_err(|_| Failure::Channel)?;
    // The first listing shows which kind of data connection reaches this server.
    if let Err(Problem::Lost) = control.guard(STAGE * 2, async { Ok(ftp.list("").await) }).await? { return Err(Failure::Channel); }
    connector.mode = ftp.mode; let connector = &connector;
    let another = async || {
        let connect = async {
            let mut stream = connector.greet(connector.connect().await?).await.ok()?; connector.sign_in(&mut stream).await.ok()?; Ftp::new(stream, connector.mode).await.ok()
        };
        timeout(STAGE, connect).await.ok().flatten().ok_or(Problem::Lost)
    };
    files::serve(control, ftp, another, std::future::pending()).await
}

// Connection ----------------------------------------------------------------------------------

struct Connector<'a> { target: &'a FtpTarget, security: FtpSecurity, password: &'a Secret, peer: SocketAddr, certificate: Arc<Certificate>, mode: Mode, newest: bool }
/// Why a connection could not be prepared for signing in.
enum Greeting { Refused(String), Encryption(String) }
impl Greeting { fn text(self) -> String { match self { Self::Refused(text) | Self::Encryption(text) => text } } }
impl Connector<'_> {
    /// Another connection to the same server.
    async fn connect(&self) -> Option<TcpStream> {
        let target = self.target;
        let socket = if target.via.is_direct() { TcpStream::connect(self.peer).await.ok()? } else { super::tunnel::connect(&target.via, &target.host, target.port).await.ok()? };
        socket.set_nodelay(true).ok()?; Some(socket)
    }
    /// Reads the server's greeting and starts encryption, without sending anything private.
    async fn greet(&self, socket: TcpStream) -> Result<AsyncRustlsFtpStream, Greeting> {
        // Many servers refuse data connections that do not resume the TLS session. A TLS 1.3
        // ticket works once, and servers send no new ones during uploads, so the third upload
        // would fail. TLS 1.2 sessions resume any number of times. TLS 1.3 is for servers that
        // accept nothing older.
        let versions: &[_] = if self.newest { rustls::ALL_VERSIONS } else { &[&rustls::version::TLS12] };
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider())).with_protocol_versions(versions).map_err(|error| Greeting::Refused(error.to_string()))?
            .dangerous().with_custom_certificate_verifier(self.certificate.clone()).with_no_client_auth();
        // Data connections use the same configuration, so they resume this connection's session.
        let tls = AsyncRustlsConnector::from(TlsConnector::from(Arc::new(config))); let host = self.target.host.as_str();
        let stream = match self.security {
            FtpSecurity::Implicit => AsyncRustlsFtpStream::connect_secure_implicit_with_stream(socket, tls, host).await
                .map_err(|error| Greeting::Encryption(format!("The server did not start an encrypted connection ({}). Most servers use explicit encryption, on port 21.", text(&error))))?,
            security => {
                let stream = AsyncRustlsFtpStream::connect_with_stream(socket).await.map_err(|error| Greeting::Refused(match error {
                    FtpError::UnexpectedResponse(_) => format!("The server does not accept connections now: {}", text(&error)),
                    _ => format!("The server did not answer like an FTP server ({}).", text(&error)),
                }))?;
                if security == FtpSecurity::None { stream } else {
                    stream.into_secure(tls, host).await.map_err(|error| match error {
                        FtpError::UnexpectedResponse(_) => Greeting::Refused("The server does not offer encryption. If you accept that others on the network can read the password and the files, set Encryption to None for this connection.".to_owned()),
                        _ => Greeting::Encryption(format!("The encrypted connection could not be started ({}).", text(&error))),
                    })?
                }
            },
        };
        let (via, host, peer) = (self.target.via.clone(), self.target.host.clone(), self.peer);
        // Servers behind a router announce private addresses here, and a hostile one could name
        // any computer. The data always comes from the server that was asked for.
        Ok(stream.passive_stream_builder(move |address| { let (via, host) = (via.clone(), host.clone()); Box::pin(data_connection(via, host, SocketAddr::new(peer.ip(), address.port()))) }))
    }
    async fn sign_in(&self, stream: &mut AsyncRustlsFtpStream) -> Result<(), String> {
        let password = std::str::from_utf8(self.password.expose()).map_err(|_| "The password is not valid text.".to_owned())?;
        stream.login(self.target.username.as_str(), password).await.map_err(|error| match &error {
            FtpError::UnexpectedResponse(_) => format!("The server did not accept the user name and password: {}", text(&error)),
            _ => "The connection was lost while signing in.".to_owned(),
        })?;
        // Explicit encryption asked for this already. Implicit servers may insist on it too, and
        // those that do not know it encrypt the data anyway.
        if self.security == FtpSecurity::Implicit {
            for command in ["PBSZ 0", "PROT P"] {
                if let Err(FtpError::ConnectionError(_)) = stream.custom_command(command, &[Status::CommandOk]).await { return Err("The connection was lost while signing in.".to_owned()); }
            }
        }
        Ok(())
    }
}
async fn data_connection(via: Route, host: String, address: SocketAddr) -> FtpResult<TcpStream> {
    // The caller needs a future that threads can share, which the tunnel's own is not.
    let (send, receive) = oneshot::channel();
    tokio::spawn(async move {
        let connect = async { if via.is_direct() { TcpStream::connect(address).await } else { super::tunnel::connect(&via, &host, address.port()).await.map_err(std::io::Error::other) } };
        let _ = send.send(timeout(DATA_CONNECTION, connect).await.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into())));
    });
    receive.await.unwrap_or_else(|_| Err(std::io::ErrorKind::NotConnected.into())).map_err(FtpError::ConnectionError)
}
/// Accepts any certificate until the application has judged one, then only that one. The
/// server must always prove that it holds the certificate's key.
#[derive(Debug)]
struct Certificate { seen: Mutex<Vec<Vec<u8>>>, pinned: Mutex<Option<Vec<u8>>>, provider: rustls::crypto::CryptoProvider }
impl Certificate {
    fn new() -> Self { Self { seen: Mutex::default(), pinned: Mutex::default(), provider: provider() } }
    fn seen(&self) -> Vec<Vec<u8>> { std::mem::take(&mut *self.seen.lock().unwrap()) }
    fn pin(&self, leaf: Vec<u8>) { *self.pinned.lock().unwrap() = Some(leaf); }
}
impl rustls::client::danger::ServerCertVerifier for Certificate {
    fn verify_server_cert(&self, leaf: &CertificateDer<'_>, chain: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        match &*self.pinned.lock().unwrap() {
            Some(pinned) if pinned != leaf.as_ref() => return Err(rustls::Error::General("the server changed its certificate".into())),
            Some(_) => {},
            None => *self.seen.lock().unwrap() = std::iter::once(leaf).chain(chain).take(CERTIFICATES).map(|der| der.to_vec()).collect(),
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> { self.provider.signature_verification_algorithms.supported_schemes() }
}

// Files ---------------------------------------------------------------------------------------

struct Ftp { stream: AsyncRustlsFtpStream, mode: Mode, settled: bool, mlsd: bool }
impl Ftp {
    async fn new(mut stream: AsyncRustlsFtpStream, mode: Mode) -> FtpResult<Self> {
        stream.set_mode(mode); stream.set_passive_nat_workaround(true);
        stream.transfer_type(FileType::Binary).await?;
        let features = match stream.feat().await { Ok(features) => features, Err(FtpError::ConnectionError(error)) => return Err(FtpError::ConnectionError(error)), Err(_) => Default::default() };
        let offers = |name: &str| features.keys().any(|feature| feature.trim().eq_ignore_ascii_case(name));
        // Without it, some servers send names in an old encoding of their own.
        if offers("UTF8") { let _ = stream.opts("UTF8", Some("ON")).await; }
        Ok(Self { mode, settled: mode != Mode::ExtendedPassive, mlsd: offers("MLST") || offers("MLSD"), stream })
    }
    async fn read_folder(&mut self) -> FtpResult<Vec<FileEntry>> {
        let lines = if self.mlsd { self.stream.mlsd(None).await? } else { self.stream.list(None).await? };
        Ok(lines.iter().filter_map(|line| if self.mlsd { parse_mlsd(line) } else { parse_list(line) }).filter(|entry| !matches!(entry.name.as_str(), "" | "." | "..")).collect())
    }
}
fn text(error: &FtpError) -> String {
    match error {
        FtpError::UnexpectedResponse(response) => { let text = String::from_utf8_lossy(&response.body); let text = text.trim(); text.get(4..).filter(|_| text.as_bytes()[..3].iter().all(u8::is_ascii_digit)).unwrap_or(text).to_owned() },
        FtpError::ConnectionError(error) => error.to_string(),
        error => error.to_string(),
    }
}
/// Waits for an answer. Afterwards, a silent server counts as gone.
async fn answer<T>(path: &str, future: impl Future<Output = FtpResult<T>>) -> Attempt<T> {
    match timeout(ANSWER, future).await {
        Ok(Ok(value)) => Ok(value),
        Err(_) | Ok(Err(FtpError::ConnectionError(_) | FtpError::BadResponse)) => Err(Problem::Lost),
        Ok(Err(error)) => refused(if path.is_empty() { text(&error) } else { format!("{path}: {}", text(&error)) }),
    }
}
fn parse_mlsd(line: &str) -> Option<FileEntry> {
    let lower = line.to_ascii_lowercase(); if lower.contains("type=cdir;") || lower.contains("type=pdir;") { return None; }
    // RFC 3659's own example of a link, which the parser does not know: type=OS.unix=slink:/target;
    let rewritten = lower.find("type=os.unix=s").and_then(|start| Some(format!("{}type=link;{}", &line[..start], &line[start + line[start..].find(';')? + 1..])));
    let mut entry = entry(&ListParser::parse_mlsd(rewritten.as_deref().unwrap_or(line)).ok()?);
    if !lower.contains("unix.mode=") { entry.mode = UNKNOWN_MODE; }
    Some(entry)
}
fn parse_list(line: &str) -> Option<FileEntry> {
    if let Ok(found) = ListParser::parse_posix(line) { return Some(entry(&found)); }
    let mut entry = entry(&ListParser::parse_dos(line).ok()?); entry.mode = UNKNOWN_MODE; Some(entry)
}
fn entry(found: &Listed) -> FileEntry {
    let mode = [PosixPexQuery::Owner, PosixPexQuery::Group, PosixPexQuery::Others].into_iter()
        .fold(0, |mode, who| mode << 3 | u32::from(found.can_read(who)) << 2 | u32::from(found.can_write(who)) << 1 | u32::from(found.can_execute(who)));
    FileEntry { name: found.name().to_owned(), folder: found.is_directory(), link: found.is_symlink(), special: false, size: found.size() as u64, modified: match unix_time(found.modified()) { 0 => UNKNOWN_TIME, time => time }, mode }
}
/// The parent folder and the name.
fn split(path: &str) -> (&str, &str) { match path.trim_end_matches('/').rsplit_once('/') { Some(("", name)) => ("/", name), Some(parts) => parts, None => ("", path) } }
impl Remote for Ftp {
    async fn list(&mut self, path: &str) -> Attempt<(String, Vec<FileEntry>)> {
        // Going to the folder first avoids quoting its name, and servers then report its full path.
        if !path.is_empty() { answer(path, self.stream.cwd(path)).await?; }
        let path = answer(path, self.stream.pwd()).await?;
        match timeout(ANSWER, self.read_folder()).await {
            Ok(Ok(entries)) => { self.settled = true; return Ok((path, entries)); },
            // Some servers and firewalls only know the older kind of data connection.
            Ok(Err(_)) if !self.settled => { self.settled = true; self.mode = Mode::Passive; self.stream.set_mode(self.mode); },
            Ok(Err(FtpError::ConnectionError(error))) if error.kind() == std::io::ErrorKind::TimedOut => return refused("The server's data connection could not be opened. A firewall may block it."),
            Ok(Err(error)) => return answer(&path, async { Err(error) }).await,
            Err(_) => return Err(Problem::Lost),
        }
        let entries = answer(&path, self.read_folder()).await?; Ok((path, entries))
    }
    async fn make_folder(&mut self, path: &str) -> Attempt<()> {
        answer(path, self.stream.custom_command(format!("MKD {path}"), &[Status::PathCreated, Status::RequestedFileActionOk, Status::CommandOk])).await.map(|_| ())
    }
    async fn rename(&mut self, from: &str, to: &str) -> Attempt<()> {
        // FTP servers replace an existing file without a word.
        let (folder, name) = split(to); let (_, entries) = self.list(folder).await?;
        if entries.iter().any(|entry| entry.name == name) { return refused(format!("{to} already exists.")); }
        answer(from, self.stream.rename(from, to)).await
    }
    async fn remove_file(&mut self, path: &str) -> Attempt<()> { answer(path, self.stream.rm(path)).await }
    async fn remove_folder(&mut self, path: &str) -> Attempt<()> {
        // Servers refuse to remove the folder that this connection is in.
        answer(path, self.stream.cwd(split(path).0)).await?; answer(path, self.stream.rmdir(path)).await
    }
    async fn set_mode(&mut self, path: &str, mode: u32) -> Attempt<()> { answer(path, self.stream.site(format!("CHMOD {:o} {path}", mode & 0o7777))).await.map(|_| ()) }
    async fn download(&mut self, path: &str, into: &mut File, progress: &mut Progress<'_>) -> Attempt<()> {
        let mut data = answer(path, self.stream.retr_as_stream(path)).await?; let mut buffer = vec![0; CHUNK];
        loop {
            let Ok(Ok(length)) = timeout(ANSWER, data.read(&mut buffer)).await else { return Err(Problem::Lost); }; if length == 0 { break; }
            into.write_all(&buffer[..length]).map_err(|error| Problem::Refused(error.to_string()))?; progress.add(length as u64);
        }
        answer(path, data.finish()).await
    }
    async fn upload(&mut self, from: &mut File, path: &str, progress: &mut Progress<'_>) -> Attempt<()> {
        let mut data = answer(path, self.stream.put_with_stream(path)).await?; let mut buffer = vec![0; CHUNK];
        loop {
            let length = from.read(&mut buffer).map_err(|error| Problem::Refused(format!("{path}: {error}. The file on the server is incomplete.")))?; if length == 0 { break; }
            match timeout(ANSWER, data.write_all(&buffer[..length])).await {
                Ok(Ok(())) => progress.add(length as u64),
                // The server closed the data connection. Its answer says why, such as a full disk.
                Ok(Err(_)) => return match answer(path, data.finish()).await { Err(Problem::Refused(text)) => refused(format!("{text} The file on the server is incomplete.")), _ => Err(Problem::Lost) },
                Err(_) => return Err(Problem::Lost),
            }
        }
        answer(path, data.finish()).await
    }
    async fn idle(&mut self) -> Attempt<()> { match answer("", self.stream.noop()).await { Err(Problem::Lost) => Err(Problem::Lost), _ => Ok(()) } }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn told(entry: Option<FileEntry>) -> Option<(String, bool, bool, u64, u32)> { entry.map(|entry| (entry.name, entry.folder, entry.link, entry.size, entry.mode)) }
    #[test]
    fn reads_the_listings_that_servers_send() {
        let some = |name: &str, folder, link, size, mode| Some((name.to_owned(), folder, link, size, mode));
        assert_eq!(told(parse_mlsd("type=dir;modify=20260102030405;UNIX.mode=0755; my folder")), some("my folder", true, false, 0, 0o755));
        assert_eq!(told(parse_mlsd("modify=20260102030405;size=12;type=file; a; b.txt")), some("a; b.txt", false, false, 12, UNKNOWN_MODE));
        assert_eq!(told(parse_mlsd("type=OS.unix=slink:/srv/x;size=3;UNIX.mode=0777; current")), some("current", false, true, 3, 0o777));
        for line in ["type=cdir;modify=20260102030405; .", "type=pdir;modify=20260102030405; .."] { assert!(parse_mlsd(line).is_none()); }
        assert_eq!(told(parse_list("-rw-r--r--    1 1000     1000         1234 Nov 05 13:46 read me.txt")), some("read me.txt", false, false, 1234, 0o644));
        assert_eq!(told(parse_list("lrwxrwxrwx    1 0        0               7 Nov 05  2025 lib -> usr/lib")), some("lib", false, true, 7, 0o777));
        assert_eq!(told(parse_list("04-08-26  03:09PM       <DIR>          Program Files")), some("Program Files", true, false, 0, UNKNOWN_MODE));
        assert!(parse_list("total 12").is_none());
        assert_eq!(files::join("/", "a"), "/a"); assert_eq!(split("/a/b"), ("/a", "b")); assert_eq!(split("/a"), ("/", "a"));
    }
}
