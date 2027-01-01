//! SSH tunnels. An SSH session signs in to a jump host and, instead of opening a terminal,
//! serves a SOCKS5 proxy on the loopback interface for the sessions behind it.
//!
//! Every program and user on this computer can reach a loopback port. The proxy therefore
//! asks for a password that is made anew for each tunnel and never leaves this process.
use super::{Failure, ffi::Route, transport::BackendControl};
use russh::{ChannelOpenFailure, client};
use std::{sync::Arc, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional}, net::{TcpListener, TcpStream}, task::JoinSet, time::{interval, timeout}};

const USER: &str = "cmremote";
const HANDSHAKE: Duration = Duration::from_secs(10);
const STAGE: Duration = Duration::from_secs(30);
const CONNECTIONS: usize = 64;

const VERSION: u8 = 5; const PASSWORD: u8 = 2; const NO_METHOD: u8 = 255; const CONNECT: u8 = 1;
const IPV4: u8 = 1; const NAME: u8 = 3; const IPV6: u8 = 4;
const DONE: u8 = 0; const FAILED: u8 = 1; const NOT_ALLOWED: u8 = 2; const REFUSED: u8 = 5; const UNSUPPORTED: u8 = 7;

impl Route {
    /// Port 0 stands for a direct connection.
    pub fn direct() -> Self { Self { port: 0, secret: String::new() } }
    pub fn is_direct(&self) -> bool { self.port == 0 }
    fn new(port: u16) -> Self { Self { port, secret: format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple()) } }
    /// The proxy as a URL for WinRM's HTTP client. The jump host looks the server's name up.
    pub fn url(&self) -> String { format!("socks5h://{USER}:{}@127.0.0.1:{}", self.secret, self.port) }
}

/// Connects to host and port from the far end of the tunnel.
pub async fn connect(route: &Route, host: &str, port: u16) -> Result<TcpStream, Failure> {
    let name = u8::try_from(host.len()).map_err(|_| Failure::Resolve)?; let secret = u8::try_from(route.secret.len()).map_err(|_| Failure::Connect)?;
    let exchange = async {
        let mut socket = TcpStream::connect(("127.0.0.1", route.port)).await?; socket.set_nodelay(true)?;
        socket.write_all(&[VERSION, 1, PASSWORD]).await?;
        let mut answer = [0; 2]; socket.read_exact(&mut answer).await?;
        if answer != [VERSION, PASSWORD] { return Ok((socket, FAILED)); }
        socket.write_all(&[&[1, USER.len() as u8], USER.as_bytes(), &[secret], route.secret.as_bytes()].concat()).await?;
        socket.read_exact(&mut answer).await?; if answer[1] != 0 { return Ok((socket, FAILED)); }
        socket.write_all(&[&[VERSION, CONNECT, 0, NAME, name], host.as_bytes(), &port.to_be_bytes()].concat()).await?;
        // Our own proxy always answers with an IPv4 address.
        let mut reply = [0; 10]; socket.read_exact(&mut reply).await?;
        Ok::<_, std::io::Error>((socket, reply[1]))
    };
    match exchange.await {
        Ok((socket, DONE)) => Ok(socket),
        Ok((_, NOT_ALLOWED)) => Err(Failure::TunnelRefused),
        _ => Err(Failure::TunnelConnect),
    }
}

/// Serves the proxy until the session is stopped or the jump host goes away.
pub(super) async fn serve<H: client::Handler + 'static>(control: &BackendControl, connection: client::Handle<H>) -> Result<(), Failure> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|_| Failure::Runtime)?;
    let route = Route::new(listener.local_addr().map_err(|_| Failure::Runtime)?.port());
    control.publish(route.clone());
    let connection = Arc::new(connection); let mut tasks = JoinSet::new(); let mut alive = interval(Duration::from_millis(500));
    loop {
        tokio::select! { biased;
            _ = control.cancelled() => return Err(Failure::Cancelled),
            _ = alive.tick() => if connection.is_closed() { return Ok(()); },
            Some(_) = tasks.join_next() => {},
            accepted = listener.accept(), if tasks.len() < CONNECTIONS => {
                let Ok((socket, _)) = accepted else { continue };
                let (connection, secret) = (connection.clone(), route.secret.clone());
                tasks.spawn(async move { let _ = forward(socket, &connection, &secret).await; });
            },
        }
    }
}

async fn forward<H: client::Handler>(mut socket: TcpStream, connection: &client::Handle<H>, secret: &str) -> std::io::Result<()> {
    socket.set_nodelay(true)?;
    let Some((host, port)) = timeout(HANDSHAKE, request(&mut socket, secret)).await.map_err(std::io::Error::other)?? else { return Ok(()); };
    let opened = timeout(STAGE, connection.channel_open_direct_tcpip(host, port.into(), "127.0.0.1", 0)).await;
    let code = match &opened {
        Ok(Ok(_)) => DONE,
        Ok(Err(russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited))) => NOT_ALLOWED,
        Ok(Err(russh::Error::ChannelOpenFailure(ChannelOpenFailure::ConnectFailed))) => REFUSED,
        _ => FAILED,
    };
    answer(&mut socket, code).await?;
    if let Ok(Ok(channel)) = opened { copy_bidirectional(&mut socket, &mut channel.into_stream()).await?; }
    Ok(())
}
async fn answer(socket: &mut TcpStream, code: u8) -> std::io::Result<()> { socket.write_all(&[VERSION, code, 0, IPV4, 0, 0, 0, 0, 0, 0]).await }

// The requested host and port, or nothing for a client that may not use this proxy.
async fn request(socket: &mut TcpStream, secret: &str) -> std::io::Result<Option<(String, u16)>> {
    if socket.read_u8().await? != VERSION { return Ok(None); }
    if !field(socket).await?.contains(&PASSWORD) { socket.write_all(&[VERSION, NO_METHOD]).await?; return Ok(None); }
    socket.write_all(&[VERSION, PASSWORD]).await?;
    if socket.read_u8().await? != 1 { return Ok(None); }
    let (user, password) = (field(socket).await?, field(socket).await?);
    let differences = password.iter().zip(secret.as_bytes()).fold(0, |all, (a, b)| all | (a ^ b));
    if user != USER.as_bytes() || password.len() != secret.len() || differences != 0 { socket.write_all(&[1, 1]).await?; return Ok(None); }
    socket.write_all(&[1, 0]).await?;
    let mut head = [0; 4]; socket.read_exact(&mut head).await?;
    let host = match head[3] {
        IPV4 => { let mut address = [0; 4]; socket.read_exact(&mut address).await?; std::net::Ipv4Addr::from(address).to_string() },
        IPV6 => { let mut address = [0; 16]; socket.read_exact(&mut address).await?; std::net::Ipv6Addr::from(address).to_string() },
        NAME => String::from_utf8(field(socket).await?).map_err(std::io::Error::other)?,
        _ => return Ok(None),
    };
    let port = socket.read_u16().await?;
    if head[0] != VERSION { return Ok(None); }
    if head[1] != CONNECT { answer(socket, UNSUPPORTED).await?; return Ok(None); }
    Ok(Some((host, port)))
}
async fn field(socket: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0; socket.read_u8().await?.into()]; socket.read_exact(&mut bytes).await?; Ok(bytes)
}
