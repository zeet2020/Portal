//! Finding other machines on the network over mDNS.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdns_sd::{IfKind, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tokio::time::{interval, timeout};

use crate::Error;
use crate::transport::is_lan;

const SERVICE: &str = "_hidportal._tcp.local.";

const TICK: Duration = Duration::from_secs(10);
/// How long a listed machine goes between checks that it still answers.
const RECHECK: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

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
        host: reachable(&addresses)?.to_string(),
        port: info.port,
    };
    (!peer.id.is_empty() && peer.port != 0).then_some(peer)
}

fn clean(value: &str, max: usize) -> String {
    let kept: String = value.chars().filter(|c| !c.is_control()).take(max).collect();
    kept.trim().into()
}

/// A machine advertises every address it has, VPN and container adapters
/// included. Prefer one on a subnet we share, then any IPv4. Public ones are
/// refused at both ends, a loopback one would lead back here, and IPv6
/// link-local ones can't be dialled without knowing the interface.
fn reachable(addresses: &[IpAddr]) -> Option<IpAddr> {
    let local = if_addrs::get_if_addrs().unwrap_or_default();
    let shares_subnet = |ip: &IpAddr| {
        local.iter().filter(|i| !i.is_loopback()).any(|i| match (&i.addr, ip) {
            (if_addrs::IfAddr::V4(ours), IpAddr::V4(ip)) => {
                let mask = u32::from(ours.netmask);
                u32::from(ours.ip) & mask == u32::from(*ip) & mask
            }
            _ => false,
        })
    };
    let dialable = |ip: &&IpAddr| {
        is_lan(**ip) && !ip.is_loopback() && !matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local())
    };
    let mut candidates: Vec<_> = addresses.iter().filter(dialable).collect();
    candidates.sort_by_key(|ip| (!shares_subnet(ip), ip.is_ipv6(), **ip));
    candidates.first().map(|ip| **ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcements_are_cleaned() {
        assert_eq!(clean(" a\nb\x1b[31m ", 64), "ab[31m");
        assert_eq!(clean(&"é".repeat(100), 64).chars().count(), 64);
    }

    #[test]
    fn addresses_that_lead_nowhere_are_never_picked() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(reachable(&[ip("fe80::1"), ip("127.0.0.1"), ip("::1")]), None);
        assert_eq!(reachable(&[ip("fe80::1"), ip("fd00::1")]), Some(ip("fd00::1")));
        assert_eq!(reachable(&[ip("2001:db8::1"), ip("203.0.113.9")]), None);
        assert_eq!(reachable(&[ip("2001:db8::1"), ip("10.9.8.7"), ip("fd00::1")]), Some(ip("10.9.8.7")));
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
