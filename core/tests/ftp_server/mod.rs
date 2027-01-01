//! An FTP server for tests, on this computer only. It is as strict as the strictest real ones:
//! encrypted data connections must resume the TLS session, and data connections are only
//! announced, never opened by the server.
#[path = "../certificates/mod.rs"]
mod certificates;
pub use certificates::{CERTIFICATES, bytes};
use std::{fs, io::{self, Read, Write}, net::{TcpListener, TcpStream}, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}, thread, time::Duration};
use tokio_rustls::rustls::{HandshakeKind, ServerConfig, ServerConnection, StreamOwned, crypto::ring, pki_types::{CertificateDer, PrivateKeyDer}, version::{TLS12, TLS13}};

pub const USER: &str = "someone";
pub const PASSWORD: &str = "synthetic-ftp-password";

#[derive(Clone, Copy, PartialEq)]
pub enum Tls { None, Explicit, Implicit }
#[derive(Clone)]
pub struct Server {
    pub root: PathBuf, pub tls: Tls,
    /// Only TLS 1.3, whose tickets need not be used here.
    pub newest: bool,
    /// Knows EPSV, MLSD, FEAT and UTF8.
    pub modern: bool,
    /// Connections at a time.
    pub limit: usize,
    /// The certificate of each connection in turn; the last one is used from then on.
    pub certificates: Vec<usize>,
    /// Every command, from all connections.
    pub log: Arc<Mutex<Vec<String>>>,
    /// How many connections there were, and are.
    pub accepted: Arc<AtomicUsize>, pub open: Arc<AtomicUsize>,
}
impl Server {
    pub fn new(root: &Path, tls: Tls) -> Self { Self { root: root.into(), tls, newest: false, modern: true, limit: 8, certificates: vec![0], log: Default::default(), accepted: Default::default(), open: Default::default() } }
    /// Returns the port.
    pub fn start(&self) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap(); let port = listener.local_addr().unwrap().port(); let server = self.clone();
        thread::spawn(move || for socket in listener.incoming() {
            let server = server.clone(); let index = server.accepted.fetch_add(1, Ordering::SeqCst); server.open.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || { let _ = server.session(socket.unwrap(), index); server.open.fetch_sub(1, Ordering::SeqCst); });
        });
        port
    }
    #[allow(dead_code)]
    pub fn commands(&self) -> Vec<String> { self.log.lock().unwrap().clone() }
    #[allow(deprecated)]
    fn config(&self, index: usize) -> Arc<ServerConfig> {
        let (certificate, key) = CERTIFICATES[self.certificates[index.min(self.certificates.len() - 1)]];
        let versions: &[_] = if self.newest { &[&TLS13] } else { &[&TLS12, &TLS13] };
        Arc::new(ServerConfig::builder_with_provider(Arc::new(ring::default_provider())).with_protocol_versions(versions).unwrap().with_no_client_auth()
            .with_single_cert(vec![CertificateDer::from(bytes(certificate))], PrivateKeyDer::try_from(bytes(key)).unwrap()).unwrap())
    }
    fn session(&self, socket: TcpStream, index: usize) -> io::Result<()> {
        let config = self.config(index); let mut line = Line { stream: Stream::Plain(socket) }; let mut private = self.tls == Tls::Implicit; let mut protected = false;
        if private { line.stream = line.stream.encrypt(&config)?; }
        if self.open.load(Ordering::SeqCst) > self.limit { return line.say("421 Too many connections."); }
        line.say("220-Welcome\r\n to this server\r\n220 Ready.")?; let (mut signed_in, mut folder, mut data, mut from) = (false, self.root.clone(), None::<TcpListener>, None::<PathBuf>);
        loop {
            let text = line.read()?; self.log.lock().unwrap().push(text.clone()); let (command, value) = text.split_once(' ').unwrap_or((&text, "")); let path = folder.join(value);
            match command {
                "AUTH" if self.tls == Tls::Explicit && value == "TLS" => { line.say("234 Go on.")?; line.stream = line.stream.encrypt(&config)?; private = true; },
                "PBSZ" if private => line.say("200 Fine.")?,
                "PROT" if private => { protected = value == "P"; line.say("200 Fine.")?; },
                "USER" if self.tls != Tls::None && !private => line.say("530 Encryption is required.")?,
                "USER" => line.say("331 Password?")?,
                "PASS" if value == PASSWORD => { signed_in = true; line.say("230 Welcome.")?; },
                "PASS" => line.say("530 Login incorrect.")?,
                "QUIT" => return line.say("221 Bye."),
                _ if !signed_in => line.say("530 Sign in first.")?,
                "TYPE" => { assert_eq!(value, "I"); line.say("200 Fine.")?; },
                "FEAT" if self.modern => line.say("211-Features:\r\n EPSV\r\n MLST type*;size*;modify*;UNIX.mode*;\r\n UTF8\r\n211 End")?,
                "OPTS" if self.modern => line.say("200 Fine.")?,
                "NOOP" => line.say("200 Fine.")?,
                "PWD" => line.say(&format!("257 \"{}\" is the current folder", folder.display()))?,
                "CWD" if path.is_dir() => { folder = path; line.say("250 Fine.")?; },
                // The address is one that nobody can reach, as from a server behind a router.
                "PASV" => { let listener = TcpListener::bind("127.0.0.1:0")?; let port = listener.local_addr()?.port(); data = Some(listener); line.say(&format!("227 Entering Passive Mode (10,255,255,1,{},{}).", port >> 8, port & 255))?; },
                "EPSV" if self.modern => { let listener = TcpListener::bind("127.0.0.1:0")?; let port = listener.local_addr()?.port(); data = Some(listener); line.say(&format!("229 Entering Extended Passive Mode (|||{port}|)"))?; },
                "MLSD" | "LIST" if self.modern == (command == "MLSD") => { let listing = self.listing(&folder)?; self.transfer(&mut line, &mut data, protected, &config, |stream| stream.write_all(listing.as_bytes()))?; },
                "RETR" => match fs::read(&path) { Ok(content) => self.transfer(&mut line, &mut data, protected, &config, |stream| stream.write_all(&content))?, Err(_) => line.say("550 No such file.")? },
                "STOR" => { let mut file = fs::File::create(&path)?; self.transfer(&mut line, &mut data, protected, &config, |stream| io::copy(stream, &mut file).map(|_| ()))?; },
                "MKD" => line.result(fs::create_dir(&path), "257 \"it\" created.")?,
                "RMD" => line.result(if folder == path { Err(io::ErrorKind::ResourceBusy.into()) } else { fs::remove_dir(&path) }, "250 Gone.")?,
                "DELE" => line.result(fs::remove_file(&path), "250 Gone.")?,
                "RNFR" if path.exists() => { from = Some(path); line.say("350 To what?")?; },
                "RNTO" => { let from = from.take().unwrap(); line.result(fs::rename(from, &path), "250 Renamed.")?; },
                #[cfg(unix)]
                "SITE" => { let (mode, name) = value.strip_prefix("CHMOD ").unwrap().split_once(' ').unwrap(); let mode = u32::from_str_radix(mode, 8).unwrap(); line.result(fs::set_permissions(folder.join(name), std::os::unix::fs::PermissionsExt::from_mode(mode)), "200 Fine.")?; },
                "CWD" | "RNFR" => line.say("550 No such file or folder.")?,
                _ => line.say("500 Unknown command.")?,
            }
        }
    }
    fn listing(&self, folder: &Path) -> io::Result<String> {
        let mut text = String::new();
        for entry in fs::read_dir(folder)? {
            let entry = entry?; let about = entry.metadata()?; let name = entry.file_name().into_string().unwrap();
            #[cfg(unix)] let mode = std::os::unix::fs::PermissionsExt::mode(&about.permissions()) & 0o777; #[cfg(not(unix))] let mode = 0o644;
            if self.modern { text += &format!("type={};size={};modify=20260102030405;UNIX.mode={mode:04o}; {name}\r\n", if about.is_dir() { "dir" } else { "file" }, about.len()); }
            else { text += &format!("{}{}   1 owner    group    {:>12} Jan 02  2026 {name}\r\n", if about.is_dir() { "d" } else { "-" }, (0..9).map(|bit| if mode >> (8 - bit) & 1 == 1 { "rwx".as_bytes()[bit % 3] as char } else { '-' }).collect::<String>(), about.len()); }
        }
        Ok(text)
    }
    fn transfer(&self, line: &mut Line, data: &mut Option<TcpListener>, protected: bool, config: &Arc<ServerConfig>, work: impl FnOnce(&mut Stream) -> io::Result<()>) -> io::Result<()> {
        let Some(listener) = data.take() else { return line.say("425 No data connection."); };
        if self.tls != Tls::None && !protected { return line.say("522 Data connections must be encrypted."); }
        line.say("150 Here it comes.")?; let mut stream = Stream::Plain(listener.accept()?.0);
        if protected {
            stream = stream.encrypt(config)?;
            if let Stream::Tls(stream) = &stream && !self.newest && stream.conn.handshake_kind() != Some(HandshakeKind::Resumed) { return line.say("522 The TLS session was not resumed."); }
        }
        let result = work(&mut stream).and_then(|()| stream.end()); drop(stream);
        line.say(if result.is_ok() { "226 Done." } else { "426 Interrupted." })
    }
}
enum Stream { Plain(TcpStream), Tls(Box<StreamOwned<ServerConnection, TcpStream>>), Gone }
impl Stream {
    fn encrypt(&mut self, config: &Arc<ServerConfig>) -> io::Result<Self> {
        let Self::Plain(mut socket) = std::mem::replace(self, Self::Gone) else { panic!("encrypted twice") }; socket.set_read_timeout(Some(Duration::from_secs(20)))?;
        let mut connection = ServerConnection::new(config.clone()).unwrap(); while connection.is_handshaking() || connection.wants_write() { connection.complete_io(&mut socket)?; }
        Ok(Self::Tls(Box::new(StreamOwned::new(connection, socket))))
    }
    fn end(&mut self) -> io::Result<()> { if let Self::Tls(stream) = self { stream.conn.send_close_notify(); stream.flush()?; } Ok(()) }
}
impl Read for Stream { fn read(&mut self, into: &mut [u8]) -> io::Result<usize> { match self { Self::Plain(stream) => stream.read(into), Self::Tls(stream) => stream.read(into), Self::Gone => Ok(0) } } }
impl Write for Stream {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> { match self { Self::Plain(stream) => stream.write(from), Self::Tls(stream) => stream.write(from), Self::Gone => Ok(0) } }
    fn flush(&mut self) -> io::Result<()> { match self { Self::Plain(stream) => stream.flush(), Self::Tls(stream) => stream.flush(), Self::Gone => Ok(()) } }
}
struct Line { stream: Stream }
impl Line {
    fn say(&mut self, text: &str) -> io::Result<()> { self.stream.write_all(format!("{text}\r\n").as_bytes())?; self.stream.flush() }
    fn result(&mut self, result: io::Result<()>, good: &str) -> io::Result<()> { match result { Ok(()) => self.say(good), Err(error) => self.say(&format!("550 {error}")) } }
    fn read(&mut self) -> io::Result<String> {
        let mut text = Vec::new(); let mut byte = [0];
        while !text.ends_with(b"\r\n") { if self.stream.read(&mut byte)? == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); } text.push(byte[0]); }
        text.truncate(text.len() - 2); Ok(String::from_utf8(text).unwrap())
    }
}
