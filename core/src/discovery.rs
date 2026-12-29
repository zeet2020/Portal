//! Finding other machines on the network over mDNS.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use if_addrs::IfAddr;
use mdns_sd::{IfKind, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tokio::time::{interval, timeout};

use crate::Error;
use crate::transport::{networks, on_lan};

const SERVICE: &str = "_hidportal._tcp.local.";

const TICK: Duration = Duration::from_secs(10);
/// How long a listed machine goes between checks that it still answers.
const RECHECK: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
/// Announcing a machine takes one packet, and it needn't exist.
const MAX_KNOWN: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub struct Peer {
    /// Stable per install; what keys and trust hang off.
    pub id: String,
    pub name: String,
    pub os: String,
    pub host: String,
    pub port: u16,
}

pub enum Sighting {
    /// Also sent for a machine already known, whose details may have changed.
    Found(Peer),
    Lost(String),
}

/// Announces this machine and watches for others until dropped.
pub struct Discovery {
    daemon: ServiceDaemon,
    refresh: Arc<Notify>,
    watcher: AbortHandle,
}

impl Discovery {
    /// `key` is advertised for debugging only. It is not what makes a
    /// connection trustworthy; the remembered fingerprint is.
    pub fn start(
        id: &str,
        name: &str,
        port: u16,
        key: &str,
        on: impl Fn(Sighting) + Send + Sync + 'static,
    ) -> Result<Discovery, Error> {
        Self::start_as(SERVICE, id, name, port, key, on)
    }

    fn start_as(
        service: &'static str,
        id: &str,
        name: &str,
        port: u16,
        key: &str,
        on: impl Fn(Sighting) + Send + Sync + 'static,
    ) -> Result<Discovery, Error> {
        let mdns = |e: mdns_sd::Error| Error::Other(format!("discovery: {e}"));
        let short: String = id.chars().take(8).collect();
        let txt = [("id", id), ("name", name), ("os", std::env::consts::OS), ("ver", "1"), ("fp", key)];
        // A host name of our own: claiming the machine's real one would make
        // Avahi see a conflict and rename the system.
        let host = format!("portal-{short}.local.");
        let info = ServiceInfo::new(service, &format!("{name}-{short}"), &host, "", port, &txt[..])
            .map_err(mdns)?
            .enable_addr_auto();

        let daemon = ServiceDaemon::new().map_err(mdns)?;
        // Otherwise it announces 127.0.0.1 as well, which means something else
        // to everyone who hears it.
        daemon.disable_interface(vec![IfKind::LoopbackV4, IfKind::LoopbackV6]).map_err(mdns)?;
        daemon.register(info).map_err(mdns)?;
        // Checked here so a broken stack is reported rather than just silent.
        let events = daemon.browse(service).map_err(mdns)?;

        let refresh = Arc::new(Notify::new());
        let watcher =
            tokio::spawn(watch(service, daemon.clone(), events, refresh.clone(), id.to_string(), on));
        Ok(Discovery { daemon, refresh, watcher: watcher.abort_handle() })
    }

    /// Asks the network again now. Wi-Fi drops multicast freely, so a running
    /// machine can be missing until a query gets through.
    pub fn refresh(&self) {
        self.refresh.notify_one();
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.watcher.abort();
        // Sends the goodbye that takes this machine off other lists.
        let _ = self.daemon.shutdown();
    }
}

struct Known {
    peer: Peer,
    /// mDNS still has a record of it.
    announced: bool,
    listed: bool,
    checked: Instant,
}

async fn watch(
    service: &str,
    daemon: ServiceDaemon,
    mut events: mdns_sd::Receiver<ServiceEvent>,
    refresh: Arc<Notify>,
    self_id: String,
    on: impl Fn(Sighting),
) {
    let mut known: HashMap<String, Known> = HashMap::new(); // by mDNS name
    let mut tick = interval(TICK);
    loop {
        tokio::select! {
            event = events.recv_async() => match event {
                Ok(ServiceEvent::ServiceResolved(info)) => {
                    let Some(peer) = peer_from(&info).filter(|p| p.id != self_id) else { continue };
                    if known.len() >= MAX_KNOWN && !known.contains_key(&info.fullname) {
                        continue;
                    }
                    on(Sighting::Found(peer.clone()));
                    let entry = Known { peer, announced: true, listed: true, checked: Instant::now() };
                    known.insert(info.fullname.clone(), entry);
                }
                Ok(ServiceEvent::ServiceRemoved(_, name)) => {
                    if let Some(k) = known.get_mut(&name) {
                        k.announced = false;
                        check(k, &on).await;
                        if !k.listed {
                            known.remove(&name);
                        }
                    }
                }
                Ok(_) => {}
                Err(_) => return, // the daemon is gone
            },
            _ = refresh.notified() => {
                if let Ok(fresh) = daemon.browse(service) {
                    events = fresh;
                }
                for k in known.values_mut() {
                    check(k, &on).await;
                }
            }
            _ = tick.tick() => {
                // An unlisted one is checked every time: a machine back from
                // sleep announces nothing new, it just starts answering.
                for k in known.values_mut().filter(|k| !k.listed || k.checked.elapsed() > RECHECK) {
                    check(k, &on).await;
                }
                known.retain(|_, k| k.listed || k.announced);
            }
        }
    }
}

/// Lists or unlists a machine by whether it answers on the port it gave.
/// Silence over multicast proves little; a refused connection settles it.
///
/// ponytail: one at a time, up to a second each. Probe concurrently if
/// anyone ever has dozens of machines.
async fn check(known: &mut Known, on: &impl Fn(Sighting)) {
    let address = (known.peer.host.as_str(), known.peer.port);
    let answers = matches!(timeout(PROBE_TIMEOUT, tokio::net::TcpStream::connect(address)).await, Ok(Ok(_)));
    known.checked = Instant::now();
    if answers != known.listed {
        known.listed = answers;
        on(match answers {
            true => Sighting::Found(known.peer.clone()),
            false => Sighting::Lost(known.peer.id.clone()),
        });
    }
}

/// Everything in an announcement is written by whoever is on the network, and
/// ends up in menus, logs and file keys. `None` if it can't be used at all.
fn peer_from(info: &ResolvedService) -> Option<Peer> {
    let text = |key, max| clean(info.get_property_val_str(key).unwrap_or_default(), max);
    let addresses: Vec<IpAddr> = info.addresses.iter().map(|a| a.to_ip_addr()).collect();
    let peer = Peer {
        id: text("id", 64),
        name: text("name", 64),
        os: text("os", 16),
        host: reachable(&addresses, &networks())?.to_string(),
        port: info.port,
    };
    (!peer.id.is_empty() && peer.port != 0).then_some(peer)
}

fn clean(value: &str, max: usize) -> String {
    let kept: String = value.chars().filter(|c| !c.is_control()).take(max).collect();
    kept.trim().into()
}

/// A machine advertises every address it has, VPN and container adapters
/// included. Only one on a network we share will do, IPv4 if there is one. A
/// loopback one would lead back here, and so may one that is also ours, which
/// container adapters tend to have. IPv6 link-local ones can't be dialled
/// without knowing the interface.
fn reachable(addresses: &[IpAddr], networks: &[IfAddr]) -> Option<IpAddr> {
    let dialable = |ip: &&IpAddr| {
        on_lan(**ip, networks)
            && !ip.is_loopback()
            && !matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local())
    };
    let ours = |ip: &IpAddr| networks.iter().any(|n| n.ip() == *ip);
    addresses.iter().filter(dialable).min_by_key(|ip| (ours(ip), ip.is_ipv6(), **ip)).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::tests::attached;

    #[test]
    fn announcements_are_cleaned() {
        assert_eq!(clean(" a\nb\x1b[31m ", 64), "ab[31m");
        assert_eq!(clean(&"é".repeat(100), 64).chars().count(), 64);
    }

    #[test]
    fn addresses_that_lead_nowhere_are_never_picked() {
        let ours = [attached("192.168.1.9", 24), attached("172.17.0.1", 16), attached("fd00::9", 64)];
        let pick = |addresses: &[&str]| {
            let addresses: Vec<IpAddr> = addresses.iter().map(|a| a.parse().unwrap()).collect();
            reachable(&addresses, &ours).map(|ip| ip.to_string())
        };
        assert_eq!(pick(&["fe80::1", "127.0.0.1", "::1"]), None);
        assert_eq!(pick(&["2001:db8::1", "203.0.113.9", "10.9.8.7"]), None);
        assert_eq!(pick(&["fe80::1", "fd00::1"]).as_deref(), Some("fd00::1"));
        assert_eq!(pick(&["fd00::1", "192.168.1.5", "10.9.8.7"]).as_deref(), Some("192.168.1.5"));
        assert_eq!(pick(&["172.17.0.1", "192.168.1.5"]).as_deref(), Some("192.168.1.5"));
    }

    /// A machine that stops answering is unlisted, and comes back on its own.
    #[tokio::test]
    async fn listing_follows_whether_it_answers() {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let peer = Peer {
            id: "a".into(),
            name: "a".into(),
            os: "linux".into(),
            host: "127.0.0.1".into(),
            port: address.port(),
        };
        let mut known = Known { peer, announced: true, listed: true, checked: Instant::now() };
        let log = std::cell::RefCell::new(Vec::new());
        let on = |s| log.borrow_mut().push(matches!(s, Sighting::Found(_)));
        check(&mut known, &on).await;
        drop(socket);
        check(&mut known, &on).await;
        check(&mut known, &on).await;
        let _socket = tokio::net::TcpListener::bind(address).await.unwrap();
        check(&mut known, &on).await;
        assert_eq!(*log.borrow(), [false, true]);
    }
}
