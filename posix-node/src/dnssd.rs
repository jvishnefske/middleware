//! DNS-SD announcement of the node (RFC 6763), through the middleware's
//! [`Announce`] trait: [`MdnsAnnouncer`] (multicast DNS, RFC 6762) puts the
//! node on the local link, so a browser finds it by its service type.
//!
//! The service kind is [`KIND`] (`mw/node`, the DNS-SD type `_mw-node._tcp`),
//! the instance is the node id in hex, and the endpoint is the node's Zenoh
//! listener at `<host>.local:<port>`. Each announcer is driven by its own
//! task; on shutdown the task sends the goodbye (TTL 0) and ends.
//!
//! A node on several links ([`crate::ifaces::per_subnet`]) runs one
//! announcer per link, each kept to its interface and announcing that
//! link's address, so a browser on any of them finds the node at an
//! address it can reach. Without a link the node falls back to a single
//! announcer on the interface the kernel picks.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

use middleware::Key;
use middleware::discovery::{Announce, Endpoint, Service, ServiceKind};
use middleware::mdns::announce::MdnsAnnouncer;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// The service kind this node announces.
pub const KIND: &str = "mw/node";
/// Seconds an announcement stays valid (RFC 6762 recommends 120 for SRV).
const TTL_S: u32 = 120;

/// A running announcement on one link or more: stop it with
/// [`Announcement::stop`], which waits for the goodbyes.
pub struct Announcement {
    tasks: Vec<(oneshot::Sender<()>, JoinHandle<()>)>,
    /// Where it announces: the interface names, or `default` for the
    /// fallback.
    pub on: Vec<String>,
}

impl Announcement {
    /// Sends the goodbyes and waits for the announcer tasks to end.
    pub async fn stop(self) {
        for (stop, task) in self.tasks {
            let _ = stop.send(());
            let _ = task.await;
        }
    }
}

/// The IPv4 address the node reaches the local link with: the source address
/// the kernel picks for the mDNS group (a UDP `connect` sends nothing).
/// `None` when there is no route, or the address is loopback or unspecified.
pub fn link_address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(224, 0, 0, 251), 5353)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// Starts announcing the node `instance` at `host.local:port` on each of
/// `links` (one per subnet, [`crate::ifaces::per_subnet`]), or, with none,
/// on the interface the kernel picks. If an announcer cannot be kept to its
/// link, that is reported and the node announces on the interface the
/// kernel picks instead; this fails only if that fails too (the node keeps
/// running without DNS-SD then, and the caller reports why).
pub async fn start(
    host: String,
    instance: String,
    port: u16,
    links: &[crate::ifaces::Link],
) -> Result<Announcement, String> {
    // Validates the kind once, before anything is sent.
    let _ = kind()?;
    let mut tasks = Vec::new();
    let mut on = Vec::new();
    let mut errors = Vec::new();
    if links.is_empty() {
        let addr = link_address().map(|ip| SocketAddr::new(ip.into(), port));
        tasks.push(start_one(&host, &instance, port, None, addr).await?);
        on.push("default".to_owned());
    }
    for link in links {
        let addr = SocketAddr::new(link.addr.into(), port);
        match start_one(&host, &instance, port, Some(link), Some(addr)).await {
            Ok(t) => {
                tasks.push(t);
                on.push(link.name.clone());
            }
            Err(e) => errors.push(format!("{} {}: {e}", link.name, link.addr)),
        }
    }
    if !errors.is_empty() {
        // A link the system would not keep an announcer to (Linux before
        // 5.7 without CAP_NET_RAW, a seccomp filter, an emulator without
        // SO_BINDTODEVICE): per-link sockets that are not each bound to their
        // device would hear each other's queries, so none are kept. One
        // announcer on the interface the kernel picks, as before links.
        eprintln!(
            "mw-posix-node: dns-sd per link refused ({}); announcing on the default interface",
            errors.join("; ")
        );
        Announcement { tasks, on }.stop().await;
        let addr = link_address().map(|ip| SocketAddr::new(ip.into(), port));
        let t = start_one(&host, &instance, port, None, addr).await?;
        return Ok(Announcement {
            tasks: vec![t],
            on: vec!["default".to_owned()],
        });
    }
    Ok(Announcement { tasks, on })
}

/// One announcer: kept to `interface` when given, announcing `addr` (with
/// the address the announcement carries the A record, so a browser needs
/// no mDNS resolver to reach the node).
async fn start_one(
    host: &str,
    instance: &str,
    port: u16,
    interface: Option<&crate::ifaces::Link>,
    addr: Option<SocketAddr>,
) -> Result<(oneshot::Sender<()>, JoinHandle<()>), String> {
    let mut builder = MdnsAnnouncer::builder().host(&format!("{host}.local"));
    if let Some(link) = interface {
        builder = builder.interface(&link.name, link.addr);
    }
    let mut announcer = builder
        .build()
        .await
        .map_err(|e| format!("mdns socket: {e:?}"))?;
    {
        let kind = kind()?;
        let service = service(kind, instance, host, port, addr);
        announcer
            .announce(&service)
            .await
            .map_err(|e| format!("dns-sd announce: {e:?}"))?;
    }
    let instance = instance.to_owned();
    let where_ = interface.map_or_else(|| "default".to_owned(), |l| l.name.clone());
    let (stop, mut stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                r = announcer.step() => {
                    if let Err(e) = r {
                        eprintln!("mw-posix-node: dns-sd on {where_}: {e:?}; no longer announcing there");
                        return;
                    }
                }
                _ = &mut stopped => {
                    let kind = match kind() {
                        Ok(k) => k,
                        Err(_) => return,
                    };
                    if let Err(e) = announcer.withdraw(kind, &instance).await {
                        eprintln!("mw-posix-node: dns-sd goodbye on {where_}: {e:?}");
                    }
                    return;
                }
            }
        }
    });
    Ok((stop, task))
}

fn kind() -> Result<ServiceKind<'static>, String> {
    Key::new(KIND)
        .map(ServiceKind::new)
        .map_err(|e| format!("dns-sd kind {KIND:?}: {e:?}"))
}

fn service<'a>(
    kind: ServiceKind<'a>,
    instance: &'a str,
    host: &'a str,
    port: u16,
    addr: Option<SocketAddr>,
) -> Service<'a> {
    Service {
        kind,
        instance,
        node: None,
        endpoint: match addr {
            Some(a) => Endpoint::Socket(a),
            None => Endpoint::Host { name: host, port },
        },
        txt: &[],
        ttl_s: TTL_S,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_address_is_announced_as_a_socket_and_none_falls_back_to_the_host() {
        let kind = kind().unwrap();
        let addr: SocketAddr = "192.168.1.152:7447".parse().unwrap();
        let with = service(kind, "n", "host", 7447, Some(addr));
        assert!(matches!(with.endpoint, Endpoint::Socket(a) if a == addr));
        let without = service(kind, "n", "host", 7447, None);
        assert!(matches!(
            without.endpoint,
            Endpoint::Host {
                name: "host",
                port: 7447
            }
        ));
    }

    #[test]
    fn the_link_address_is_never_loopback_or_unspecified() {
        if let Some(ip) = link_address() {
            assert!(!ip.is_loopback() && !ip.is_unspecified());
        }
    }
}
