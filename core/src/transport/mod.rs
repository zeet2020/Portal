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

use if_addrs::IfAddr;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::Error;
use crate::secure::{self, BINDING_LABEL, Binding, Identity};

pub use conn::{Conn, Frame, Reader};
pub(crate) use http::{READ_PATH, ask, respond};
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

/// How many connections may be open here at once, from the first packet to
/// the end of whatever they came for. One session, a few files and some probes
/// is normal. Anyone on the network can open more, and each takes memory.
const MAX_OPEN: usize = 64;

const ALPN: &[u8] = b"portal";

/// How many routers what we send may pass, plus one. Each takes one off and
/// drops what reaches zero, so nothing gets beyond the local network, not even
/// by way of a router set to forward Portal's port.
const ONE_HOP: u32 = 1;

pub(crate) trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}
pub(crate) type Io = BufReader<Box<dyn Stream>>;

/// An open, encrypted byte stream to one peer.
pub struct Link {
    pub(crate) io: Io,
    pub(crate) binding: Binding,
    pub(crate) peer: SocketAddr,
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
    let mut tcp = Err(Error::NotLocal);
    for addr in addrs {
        tcp = connect(*addr).await.map_err(Error::from);
        if tcp.is_ok() {
            break;
        }
    }
    let tcp = tcp?;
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

async fn connect(addr: SocketAddr) -> io::Result<TcpStream> {
    let socket = if addr.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
    match addr {
        SocketAddr::V4(_) => socket2::SockRef::from(&socket).set_ttl_v4(ONE_HOP)?,
        SocketAddr::V6(_) => socket2::SockRef::from(&socket).set_unicast_hops_v6(ONE_HOP)?,
    }
    socket.connect(addr).await
}

async fn dial_quic(
    mut tls: tokio_rustls::rustls::ClientConfig,
    addr: SocketAddr,
) -> Result<(Link, String), Error> {
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = QuicClientConfig::try_from(tls).map_err(|e| Error::Other(e.to_string()))?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(quic_transport());

    let udp = bind(socket2::Type::DGRAM, 0)?;
    let runtime = Arc::new(quinn::TokioRuntime);
    let endpoint = quinn::Endpoint::new(quinn::EndpointConfig::default(), None, udp.into(), runtime)?;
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
    /// Someone pasting files copied here, and the ticket they have for it.
    Read(Link, String),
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
    let slots = Arc::new(Semaphore::new(MAX_OPEN));
    let quic = match udp.map_err(Error::from).and_then(|udp| listen_quic(tls.clone(), udp)) {
        Ok(endpoint) => {
            tasks.spawn(accept_quic(endpoint, slots.clone(), on.clone()));
            true
        }
        Err(e) => {
            log::warn!("QUIC is unavailable on this machine: {e}");
            false
        }
    };
    tasks.spawn(accept_tcp(tcp, TlsAcceptor::from(Arc::new(tls)), slots, on));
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
            socket.set_unicast_hops_v6(ONE_HOP)?;
        }
        socket.set_ttl_v4(ONE_HOP)?; // for IPv4 on a shared socket too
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
    config.max_incoming(MAX_OPEN);
    let runtime = Arc::new(quinn::TokioRuntime);
    Ok(quinn::Endpoint::new(quinn::EndpointConfig::default(), Some(config), udp.into(), runtime)?)
}

async fn accept_tcp<F, Fut>(listener: TcpListener, tls: TlsAcceptor, slots: Arc<Semaphore>, on: F)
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
        serve(peer, &slots, on.clone(), async move {
            tcp.set_nodelay(true)?;
            let stream = tls.accept(tcp).await?;
            let session = stream.get_ref().1;
            let binding =
                session.export_keying_material(Binding::default(), BINDING_LABEL, None).map_err(tls_error)?;
            Ok(Link::new(stream, binding, peer))
        });
    }
}

async fn accept_quic<F, Fut>(endpoint: quinn::Endpoint, slots: Arc<Semaphore>, on: F)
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
        serve(peer, &slots, on.clone(), async move {
            let conn = incoming.await.map_err(quic_error)?;
            let binding = quic_binding(&conn)?;
            let (send, recv) = conn.accept_bi().await.map_err(quic_error)?;
            Ok(Link::new(tokio::io::join(recv, send), binding, peer))
        });
    }
}

/// Finishes opening one connection off the accept loop, finds out what it
/// wants, and hands it on. Hangs up on it if there are too many.
fn serve<F, Fut>(
    peer: SocketAddr,
    slots: &Arc<Semaphore>,
    on: F,
    open: impl Future<Output = Result<Link, Error>> + Send + 'static,
) where
    F: Fn(Incoming) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let Ok(slot) = slots.clone().try_acquire_owned() else {
        return log::debug!("Dropped connection from {peer}: {MAX_OPEN} are open already");
    };
    tokio::spawn(async move {
        let _slot = slot;
        match timeout(OPENING_TIMEOUT, async { http::route(open.await?).await }).await {
            Ok(Ok(Some(incoming))) => on(incoming).await,
            Ok(Ok(None)) => {}
            // Hung up without a word. Every other Portal does that once a
            // minute, to see whether this one is still there.
            Ok(Err(Error::Io(e))) if e.kind() == io::ErrorKind::UnexpectedEof => {}
            // Port scans land here too, hence debug.
            Ok(Err(e)) => log::debug!("Connection from {peer} went nowhere: {e}"),
            Err(_) => log::debug!("Connection from {peer} said nothing in time"),
        }
    });
}

/// Whether an address is on the local network: this machine, or one on a
/// network it is attached to itself.
pub(crate) fn is_lan(ip: IpAddr) -> bool {
    on_lan(ip, &networks())
}

/// The networks this machine is attached to. Not VPNs that lead to a single
/// far end, and none at all if the system won't say.
pub(crate) fn networks() -> Vec<IfAddr> {
    let interfaces = if_addrs::get_if_addrs().unwrap_or_default();
    interfaces.into_iter().filter(|i| !i.is_p2p()).map(|i| i.addr).collect()
}

/// A private address isn't enough: a VPN or an office router leads to other
/// networks that use those as well. An IPv4 caller on a dual-stack socket
/// shows up v6-mapped.
pub(crate) fn on_lan(ip: IpAddr, networks: &[IfAddr]) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let attached = |n: &IfAddr| match n {
                IfAddr::V4(n) => {
                    u32::from(n.ip) & u32::from(n.netmask) == u32::from(ip) & u32::from(n.netmask)
                }
                IfAddr::V6(_) => false,
            };
            ip.is_loopback() || (ip.is_private() || ip.is_link_local()) && networks.iter().any(attached)
        }
        IpAddr::V6(ip) => {
            let attached = |n: &IfAddr| match n {
                IfAddr::V6(n) => {
                    u128::from(n.ip) & u128::from(n.netmask) == u128::from(ip) & u128::from(n.netmask)
                }
                IfAddr::V4(_) => false,
            };
            // Link-local ones can't come from anywhere else.
            ip.is_loopback()
                || ip.is_unicast_link_local()
                || ip.is_unique_local() && networks.iter().any(attached)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn only_lan_addresses_pass() {
        let attached = [attached("192.168.1.9", 24), attached("10.8.0.2", 32), attached("fd00::9", 64)];
        let passes = |ip: &str| on_lan(ip.parse().unwrap(), &attached);
        for ip in ["127.0.0.1", "192.168.1.5", "::1", "fe80::1", "fd00::1", "::ffff:192.168.1.5"] {
            assert!(passes(ip), "{ip} refused");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "100.64.0.1", "2001:4860::1", "::ffff:8.8.8.8", "0.0.0.0"] {
            assert!(!passes(ip), "{ip} let in");
        }
        // Private, but on some other network.
        for ip in ["192.168.2.5", "10.8.0.1", "172.16.0.1", "169.254.1.1", "fd00:1::1", "::ffff:10.1.2.3"] {
            assert!(!passes(ip), "{ip} let in");
        }
        assert!(!on_lan("192.168.1.5".parse().unwrap(), &[]), "let in without knowing the networks");
    }

    pub(crate) fn attached(ip: &str, prefixlen: u8) -> IfAddr {
        match ip.parse().unwrap() {
            IpAddr::V4(ip) => {
                let netmask = u32::MAX.checked_shl(32 - u32::from(prefixlen)).unwrap_or(0).into();
                IfAddr::V4(if_addrs::Ifv4Addr { ip, netmask, prefixlen, broadcast: None })
            }
            IpAddr::V6(ip) => {
                let netmask = u128::MAX.checked_shl(128 - u32::from(prefixlen)).unwrap_or(0).into();
                IfAddr::V6(if_addrs::Ifv6Addr { ip, netmask, prefixlen, broadcast: None })
            }
        }
    }

    /// Checked at both ends of a connection, on IPv4 and IPv6: an accepted
    /// one has to take the limit over from the listener.
    #[tokio::test]
    async fn nothing_sent_can_pass_a_router() {
        let (listener, udp) = bind_pair().unwrap();
        let listener = TcpListener::from_std(listener.into()).unwrap();
        let port = listener.local_addr().unwrap().port();
        for ip in ["127.0.0.1", "::1"] {
            let v6 = ip.contains(':');
            let hops = |socket: socket2::SockRef| match v6 {
                true => socket.unicast_hops_v6().unwrap(),
                false => socket.ttl_v4().unwrap(),
            };
            let ours = connect(SocketAddr::new(ip.parse().unwrap(), port)).await.unwrap();
            let (theirs, _) = listener.accept().await.unwrap();
            assert_eq!(hops(socket2::SockRef::from(&ours)), 1, "dialled {ip}");
            assert_eq!(hops(socket2::SockRef::from(&theirs)), 1, "accepted {ip}");
            assert_eq!(hops(socket2::SockRef::from(udp.as_ref().unwrap())), 1, "QUIC {ip}");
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
