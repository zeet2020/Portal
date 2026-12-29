//! Encrypted connections between two machines.
//!
//! Two carriers: TLS over TCP ("WebSocket", the default and the only one the
//! Go releases speak) and QUIC over UDP. Either way the result is a `Link`:
//! one ordered byte stream to a peer whose key has been checked. Everything
//! above that, the WebSocket session (`conn`) and file sends (`transfer`), is
//! the same bytes on both.
//!
//! Every machine listens on both, on the same port number, so only the
//! connecting side chooses.

mod conn;
mod http;
mod transfer;

use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::Error;
use crate::secure::{self, BINDING_LABEL, Binding, Identity};

pub use conn::{Conn, Frame, Reader};
pub use transfer::{Body, Offer, Transfer, send};

/// How this machine reaches others.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Carrier {
    #[default]
    WebSocket,
    Quic,
}

impl std::fmt::Display for Carrier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Carrier::WebSocket => "WebSocket",
            Carrier::Quic => "QUIC",
        })
    }
}

/// How long a new connection may take to get through its handshake and say
/// what it wants. Without it, a silent peer would hold a socket forever.
const OPENING_TIMEOUT: Duration = Duration::from_secs(10);

const ALPN: &[u8] = b"portal";

pub(crate) trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}
pub(crate) type Io = BufReader<Box<dyn Stream>>;

/// An open, encrypted byte stream to one peer.
pub(crate) struct Link {
    pub io: Io,
    pub binding: Binding,
    pub peer: SocketAddr,
}

impl Link {
    fn new(io: impl Stream + 'static, binding: Binding, peer: SocketAddr) -> Link {
        Link { io: BufReader::new(Box::new(io)), binding, peer }
    }
}

/// Checks the fingerprint of the key a peer proved it holds. `None` where a
/// verifier is expected means encrypted but unidentified: all that's possible
/// for a typed address, and what the PIN is for.
pub type Verify = dyn Fn(&str) -> Result<(), Error> + Send + Sync;

// ---- Connecting ----

/// Opens a link and checks the peer's key before anything is sent on it. Only
/// to the local network, the same rule incoming connections are held to.
pub(crate) async fn dial(
    carrier: Carrier,
    host: &str,
    port: u16,
    verify: Option<&Verify>,
) -> Result<Link, Error> {
    let mut addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
    addrs.retain(|addr| is_lan(addr.ip()));
    let first = *addrs.first().ok_or(Error::NotLocal)?;

    let tls = secure::client_config().map_err(tls_error)?;
    let (link, key) = match carrier {
        Carrier::WebSocket => dial_tcp(tls, &addrs).await?,
        Carrier::Quic => dial_quic(tls, first).await?,
    };
    if let Some(verify) = verify {
        verify(&key)?;
    }
    Ok(link)
}

async fn dial_tcp(
    tls: tokio_rustls::rustls::ClientConfig,
    addrs: &[SocketAddr],
) -> Result<(Link, String), Error> {
    let tcp = TcpStream::connect(addrs).await?;
    // Input frames are tiny; batching them would be felt as lag.
    tcp.set_nodelay(true)?;
    let peer = tcp.peer_addr()?;
    // The name is never sent or checked; peers are known by key.
    let name = ServerName::from(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let stream = TlsConnector::from(Arc::new(tls)).connect(name, tcp).await?;
    let session = stream.get_ref().1;
    let key = key_of(session.peer_certificates())?;
    let binding =
        session.export_keying_material(Binding::default(), BINDING_LABEL, None).map_err(tls_error)?;
    Ok((Link::new(stream, binding, peer), key))
}

async fn dial_quic(
    mut tls: tokio_rustls::rustls::ClientConfig,
    addr: SocketAddr,
) -> Result<(Link, String), Error> {
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = QuicClientConfig::try_from(tls).map_err(|e| Error::Other(e.to_string()))?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(quic_transport());

    let any = if addr.is_ipv4() { IpAddr::V4(Ipv4Addr::UNSPECIFIED) } else { Ipv6Addr::UNSPECIFIED.into() };
    let endpoint = quinn::Endpoint::client((any, 0).into())?;
    let conn = endpoint
        .connect_with(config, addr, "portal")
        .map_err(|e| Error::Other(e.to_string()))?
        .await
        .map_err(quic_error)?;

    let certs = conn.peer_identity().and_then(|id| id.downcast::<Vec<CertificateDer>>().ok());
    let key = key_of(certs.as_deref().map(Vec::as_slice))?;
    let binding = quic_binding(&conn)?;
    let (send, recv) = conn.open_bi().await.map_err(quic_error)?;
    Ok((Link::new(tokio::io::join(recv, send), binding, addr), key))
}

fn key_of(certs: Option<&[CertificateDer<'_>]>) -> Result<String, Error> {
    let cert =
        certs.and_then(|c| c.first()).ok_or_else(|| Error::Other("peer presented no certificate".into()))?;
    Ok(secure::fingerprint(cert))
}

fn quic_binding(conn: &quinn::Connection) -> Result<Binding, Error> {
    let mut binding = Binding::default();
    conn.export_keying_material(&mut binding, BINDING_LABEL, b"")
        .map_err(|_| Error::Other("no TLS channel binding".into()))?;
    Ok(binding)
}

fn quic_transport() -> Arc<quinn::TransportConfig> {
    let mut config = quinn::TransportConfig::default();
    // One stream per connection. Dead peers are noticed by the session's own
    // pings; this only has to outlast a file prompt nobody answers.
    config.max_concurrent_bidi_streams(1u8.into());
    config.max_concurrent_uni_streams(0u8.into());
    config.keep_alive_interval(Some(Duration::from_secs(3)));
    config.max_idle_timeout(Some(quinn::VarInt::from_u32(15_000).into()));
    Arc::new(config)
}

fn tls_error(e: tokio_rustls::rustls::Error) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, e))
}

fn quic_error(e: quinn::ConnectionError) -> Error {
    match e {
        quinn::ConnectionError::TimedOut => Error::Timeout,
        e => Error::Io(e.into()),
    }
}

// ---- Listening ----

pub enum Incoming {
    Session(Arc<Conn>, Reader),
    Transfer(Transfer),
}

/// The listening half of this machine. Dropping it stops both listeners;
/// connections already handed out carry on.
pub struct Listener {
    pub port: u16,
    /// False when UDP couldn't be bound, so only WebSocket is offered.
    pub quic: bool,
    _tasks: JoinSet<()>,
}

/// Listens on an OS-assigned port, calling `on` for each connection that
/// gets as far as asking for something.
pub fn listen<F, Fut>(identity: &Identity, on: F) -> Result<Listener, Error>
where
    F: Fn(Incoming) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let tls = identity.server_config().map_err(tls_error)?;
    let (tcp, udp) = bind_pair()?;
    let tcp = TcpListener::from_std(tcp.into())?;
    let port = tcp.local_addr()?.port();

    let mut tasks = JoinSet::new();
    let quic = match udp.map_err(Error::from).and_then(|udp| listen_quic(tls.clone(), udp)) {
        Ok(endpoint) => {
            tasks.spawn(accept_quic(endpoint, on.clone()));
            true
        }
        Err(e) => {
            log::warn!("QUIC is unavailable on this machine: {e}");
            false
        }
    };
    tasks.spawn(accept_tcp(tcp, TlsAcceptor::from(Arc::new(tls)), on));
    Ok(Listener { port, quic, _tasks: tasks })
}

/// The same port number on TCP and UDP. Free on one doesn't mean free on the
/// other: Windows sets aside whole blocks of ports for just one of them. If
/// none will do for both, TCP goes ahead without UDP.
fn bind_pair() -> io::Result<(socket2::Socket, io::Result<socket2::Socket>)> {
    let mut unsuitable = Vec::new(); // held, so they aren't offered again
    let why = loop {
        let udp = match bind(socket2::Type::DGRAM, 0) {
            Ok(udp) => udp,
            Err(e) => break e,
        };
        let port = udp.local_addr()?.as_socket().map_or(0, |addr| addr.port());
        match bind(socket2::Type::STREAM, port) {
            Ok(tcp) => return Ok((tcp, Ok(udp))),
            Err(e) if unsuitable.len() == 200 => break e,
            Err(_) => unsuitable.push(udp),
        }
    };
    Ok((bind(socket2::Type::STREAM, 0)?, Err(why)))
}

/// Binds every interface, IPv4 and IPv6 on one socket where the OS allows it.
fn bind(kind: socket2::Type, port: u16) -> io::Result<socket2::Socket> {
    let open = |ip: IpAddr| {
        let addr = SocketAddr::from((ip, port));
        let socket = socket2::Socket::new(socket2::Domain::for_address(addr), kind, None)?;
        if addr.is_ipv6() {
            socket.set_only_v6(false)?; // Windows defaults to v6 only
        }
        socket.set_nonblocking(true)?;
        socket.bind(&addr.into())?;
        if kind == socket2::Type::STREAM {
            socket.listen(128)?;
        }
        Ok(socket)
    };
    open(Ipv6Addr::UNSPECIFIED.into()).or_else(|_: io::Error| open(Ipv4Addr::UNSPECIFIED.into()))
}

fn listen_quic(
    mut tls: tokio_rustls::rustls::ServerConfig,
    udp: socket2::Socket,
) -> Result<quinn::Endpoint, Error> {
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = QuicServerConfig::try_from(tls).map_err(|e| Error::Other(e.to_string()))?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(quic_transport());
    // The LAN check happens when a connection is accepted. Letting one move
    // to another address afterwards would step around it.
    config.migration(false);
    let runtime = Arc::new(quinn::TokioRuntime);
    Ok(quinn::Endpoint::new(quinn::EndpointConfig::default(), Some(config), udp.into(), runtime)?)
}

async fn accept_tcp<F, Fut>(listener: TcpListener, tls: TlsAcceptor, on: F)
where
    F: Fn(Incoming) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    loop {
        let (tcp, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                // Out of file descriptors, most likely. Don't spin on it.
                log::error!("Could not accept a connection: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        // Before TLS, before anything: off-network callers learn nothing.
        if !is_lan(peer.ip()) {
            log::debug!("Dropped connection from {peer}: not on the local network");
            continue;
        }
        let tls = tls.clone();
        serve(peer, on.clone(), async move {
            tcp.set_nodelay(true)?;
            let stream = tls.accept(tcp).await?;
            let session = stream.get_ref().1;
            let binding =
                session.export_keying_material(Binding::default(), BINDING_LABEL, None).map_err(tls_error)?;
            Ok(Link::new(stream, binding, peer))
        });
    }
}

async fn accept_quic<F, Fut>(endpoint: quinn::Endpoint, on: F)
where
    F: Fn(Incoming) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    while let Some(incoming) = endpoint.accept().await {
        let peer = incoming.remote_address();
        if !is_lan(peer.ip()) {
            log::debug!("Dropped connection from {peer}: not on the local network");
            incoming.ignore();
            continue;
        }
        serve(peer, on.clone(), async move {
            let conn = incoming.await.map_err(quic_error)?;
            let binding = quic_binding(&conn)?;
            let (send, recv) = conn.accept_bi().await.map_err(quic_error)?;
            Ok(Link::new(tokio::io::join(recv, send), binding, peer))
        });
    }
}

/// Finishes opening one connection off the accept loop, finds out what it
/// wants, and hands it on.
fn serve<F, Fut>(peer: SocketAddr, on: F, open: impl Future<Output = Result<Link, Error>> + Send + 'static)
where
    F: Fn(Incoming) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        match timeout(OPENING_TIMEOUT, async { http::route(open.await?).await }).await {
            Ok(Ok(Some(incoming))) => on(incoming).await,
            Ok(Ok(None)) => {}
            // Port scans and liveness probes land here too, hence debug.
            Ok(Err(e)) => log::debug!("Connection from {peer} went nowhere: {e}"),
            Err(_) => log::debug!("Connection from {peer} said nothing in time"),
        }
    });
}

/// Whether an address is on the local network: loopback, private, or
/// link-local. An IPv4 caller on a dual-stack socket shows up v6-mapped.
pub(crate) fn is_lan(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lan_addresses_pass() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.5",
            "169.254.1.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:192.168.1.5",
        ] {
            assert!(is_lan(ip.parse().unwrap()), "{ip} refused");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "100.64.0.1", "2001:4860::1", "::ffff:8.8.8.8", "0.0.0.0"] {
            assert!(!is_lan(ip.parse().unwrap()), "{ip} let in");
        }
    }

    #[tokio::test]
    async fn addresses_off_the_network_are_never_dialled() {
        for carrier in [Carrier::WebSocket, Carrier::Quic] {
            let refused = dial(carrier, "8.8.8.8", 443, None).await.err();
            assert!(matches!(refused, Some(Error::NotLocal)), "{refused:?}");
        }
    }

    /// Windows hands out ports in order, so many at once walk into the blocks
    /// it has set aside.
    #[test]
    fn both_protocols_get_the_same_port() {
        let held: Vec<_> = (0..200).map(|_| bind_pair().unwrap()).collect();
        for (tcp, udp) in &held {
            let port = |socket: &socket2::Socket| socket.local_addr().unwrap().as_socket().unwrap().port();
            assert_eq!(port(tcp), port(udp.as_ref().unwrap()));
        }
    }

    #[test]
    fn carrier_is_stored_as_a_plain_word() {
        assert_eq!(serde_json::to_string(&Carrier::default()).unwrap(), r#""websocket""#);
        assert_eq!(serde_json::from_str::<Carrier>(r#""quic""#).unwrap(), Carrier::Quic);
    }
}
