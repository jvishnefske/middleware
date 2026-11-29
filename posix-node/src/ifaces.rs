//! The node's network interfaces: which IPv4 links it is discoverable on,
//! and when that set changes.
//!
//! Zenoh joins its multicast scouting group (`mwctl scout`) on every up,
//! multicast-capable interface, and advertises the addresses of a
//! `0.0.0.0` listener in its scouting replies, but it reads the host's
//! interfaces once per process (`zenoh-util`'s interface table): a link
//! that comes up later (a cable plugged in, Wi-Fi back with a new lease) is
//! never scouted on, and one that went away is still advertised. DNS-SD
//! (`crate::dnssd`) is announced per link from the same scan. So the node
//! watches its links ([`watch`]) and, when they have changed and stayed
//! changed, ends: the service manager starts it again, and the new process
//! scouts and announces on the links there are then. It never ends while
//! a root image is being written ([`TransferActivity::busy`]).
//!
//! What counts as a link ([`is_link`]): IPv4, up and running, multicast-
//! capable, not loopback and not point-to-point (VPN, `tun`, WireGuard:
//! their peers are not on a link), with a name not in the ignore list
//! (`MW_POSIX_NODE_IFACE_IGNORE`, [`DEFAULT_IGNORE`]: container bridges
//! and their veths, which come and go with every pod).
//!
//! The scan is `getifaddrs(3)`, so this works on every POSIX system the
//! node builds for (Linux; the BSDs and macOS have the same call).

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::time::Duration;

use crate::os::TransferActivity;

/// Interface names ignored by default: comma-separated, a trailing `*`
/// matches any suffix. Container and VM bridges and their per-guest links
/// (k3s's `cni0`/`flannel.*`/`veth*`, Docker's, libvirt's), and the
/// point-to-point kinds that [`is_link`] refuses anyway.
pub const DEFAULT_IGNORE: &str = "lo,cni*,flannel*,veth*,docker*,br-*,virbr*,vnet*,podman*,cali*,kube-*,tailscale*,wg*,tun*,tap*";
/// How often the watcher scans.
pub const POLL: Duration = Duration::from_secs(5);
/// How long a changed set must hold before the node restarts: a Wi-Fi
/// roam or a DHCP renewal that flickers settles first.
pub const SETTLE: Duration = Duration::from_secs(20);

/// One IPv4 address on one interface.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Link {
    /// The interface name (`enp1s0`).
    pub name: String,
    /// Its address.
    pub addr: Ipv4Addr,
    /// The subnet's prefix length.
    pub prefix: u8,
}

impl Link {
    /// The subnet's network address.
    pub fn network(&self) -> Ipv4Addr {
        let mask = prefix_mask(self.prefix);
        Ipv4Addr::from(u32::from(self.addr) & mask)
    }
}

fn prefix_mask(prefix: u8) -> u32 {
    match prefix {
        0 => 0,
        p if p >= 32 => u32::MAX,
        p => u32::MAX << (32 - u32::from(p)),
    }
}

/// Interface flags as far as [`is_link`] needs them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    /// `IFF_UP`.
    pub up: bool,
    /// `IFF_RUNNING`: the link has carrier.
    pub running: bool,
    /// `IFF_MULTICAST`.
    pub multicast: bool,
    /// `IFF_LOOPBACK`.
    pub loopback: bool,
    /// `IFF_POINTOPOINT`.
    pub point_to_point: bool,
}

/// The ignore list: names, a trailing `*` for a prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ignore(Vec<String>);

impl Ignore {
    /// Parses `a,b*,c` (spaces around entries are dropped; empty entries
    /// are skipped, so `""` ignores nothing).
    pub fn parse(list: &str) -> Ignore {
        Ignore(
            list.split(',')
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .map(str::to_owned)
                .collect(),
        )
    }

    /// From `MW_POSIX_NODE_IFACE_IGNORE`, or [`DEFAULT_IGNORE`] when unset.
    pub fn from_env() -> Ignore {
        Ignore::parse(
            &std::env::var("MW_POSIX_NODE_IFACE_IGNORE")
                .unwrap_or_else(|_| DEFAULT_IGNORE.to_owned()),
        )
    }

    /// Whether `name` is on the list.
    pub fn matches(&self, name: &str) -> bool {
        self.0.iter().any(|e| match e.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == e,
        })
    }
}

/// Whether an interface with `flags` and `name` carries a link the node is
/// discoverable on (module docs).
pub fn is_link(name: &str, flags: Flags, ignore: &Ignore) -> bool {
    flags.up
        && flags.running
        && flags.multicast
        && !flags.loopback
        && !flags.point_to_point
        && !ignore.matches(name)
}

/// The links there are now, sorted (empty if the scan fails).
pub fn scan(ignore: &Ignore) -> Vec<Link> {
    let mut links: Vec<Link> = system::addresses()
        .into_iter()
        .filter(|(name, flags, addr, _)| {
            is_link(name, *flags, ignore) && !addr.is_loopback() && !addr.is_unspecified()
        })
        .map(|(name, _, addr, prefix)| Link { name, addr, prefix })
        .collect();
    links.sort();
    links.dedup();
    links
}

/// The links to announce DNS-SD on: one per subnet. Two interfaces on the
/// same subnet (Wi-Fi and Ethernet on one LAN) would answer every querier
/// twice for the same host name with different addresses, each flushing
/// the other from its cache (RFC 6762 §10.2); one of them is announced,
/// the one whose address the kernel routes the mDNS group from
/// (`preferred`) if it is among them, else the first by name.
pub fn per_subnet(links: &[Link], preferred: Option<Ipv4Addr>) -> Vec<Link> {
    let mut by_subnet: Vec<Link> = Vec::new();
    for link in links {
        let net = (link.network(), link.prefix);
        match by_subnet
            .iter_mut()
            .find(|l| (l.network(), l.prefix) == net)
        {
            Some(kept) => {
                if Some(link.addr) == preferred && Some(kept.addr) != preferred {
                    *kept = link.clone();
                }
            }
            None => by_subnet.push(link.clone()),
        }
    }
    by_subnet
}

/// What changed between two scans, for the log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    /// Links in `now` that `then` lacked.
    pub added: Vec<Link>,
    /// Links in `then` that `now` lacks.
    pub removed: Vec<Link>,
}

impl Change {
    /// The difference from `then` to `now` (none: both empty).
    pub fn between(then: &[Link], now: &[Link]) -> Change {
        let then: BTreeSet<&Link> = then.iter().collect();
        let now: BTreeSet<&Link> = now.iter().collect();
        Change {
            added: now.difference(&then).map(|l| (*l).clone()).collect(),
            removed: then.difference(&now).map(|l| (*l).clone()).collect(),
        }
    }

    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

impl std::fmt::Display for Change {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut first = true;
        for (sign, links) in [('+', &self.added), ('-', &self.removed)] {
            for l in links {
                if !first {
                    f.write_str(" ")?;
                }
                first = false;
                write!(f, "{sign}{} {}/{}", l.name, l.addr, l.prefix)?;
            }
        }
        Ok(())
    }
}

/// The watcher's decision after a scan, a pure step so it can be tested
/// without a clock or a network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing to do.
    Wait,
    /// The change held for [`SETTLE`] and no transfer is under way:
    /// restart now.
    Restart(Change),
}

/// Watcher state: the links the process started with, and since when the
/// current scan has differed from them.
#[derive(Debug, Clone)]
pub struct Watch {
    start: Vec<Link>,
    differs_for: Option<Duration>,
}

impl Watch {
    /// Watches for changes from `start` (the links at the node's start).
    pub fn new(start: Vec<Link>) -> Watch {
        Watch {
            start,
            differs_for: None,
        }
    }

    /// One scan, `elapsed` after the previous one: `now` are the links,
    /// `busy` whether a root image is being written.
    pub fn step(&mut self, now: &[Link], elapsed: Duration, busy: bool) -> Step {
        let change = Change::between(&self.start, now);
        if change.is_empty() {
            self.differs_for = None; // changed and changed back: settled as it was
            return Step::Wait;
        }
        let held = match self.differs_for {
            None => Duration::ZERO,
            Some(d) => d + elapsed,
        };
        self.differs_for = Some(held);
        if held >= SETTLE && !busy {
            Step::Restart(change)
        } else {
            Step::Wait
        }
    }
}

/// Resolves when the node's links have changed (for [`SETTLE`], with no
/// root transfer under way), with what changed. Never resolves otherwise.
pub async fn watch(start: Vec<Link>, ignore: Ignore, activity: Option<TransferActivity>) -> Change {
    let mut watch = Watch::new(start);
    let mut deferred = false;
    loop {
        tokio::time::sleep(POLL).await;
        let now = scan(&ignore);
        let busy = activity.as_ref().is_some_and(TransferActivity::busy);
        match watch.step(&now, POLL, busy) {
            Step::Restart(change) => return change,
            Step::Wait => {
                let pending = watch.differs_for.is_some_and(|d| d >= SETTLE);
                if pending && busy && !deferred {
                    eprintln!(
                        "mw-posix-node: links changed ({}); restart deferred while a root image is written",
                        Change::between(&watch.start, &now)
                    );
                }
                deferred = pending && busy;
            }
        }
    }
}

mod system {
    use super::Flags;
    use nix::ifaddrs::getifaddrs;
    use nix::net::if_::InterfaceFlags;
    use std::net::Ipv4Addr;

    /// Every IPv4 address of every interface: name, flags, address and
    /// prefix length.
    pub fn addresses() -> Vec<(String, Flags, Ipv4Addr, u8)> {
        let Ok(addrs) = getifaddrs() else {
            return Vec::new();
        };
        addrs
            .filter_map(|ifa| {
                let addr = ifa.address.as_ref()?.as_sockaddr_in()?.ip();
                let prefix = ifa
                    .netmask
                    .as_ref()
                    .and_then(|m| m.as_sockaddr_in())
                    .map(|m| u32::from(m.ip()).leading_ones() as u8)
                    .unwrap_or(32);
                let f = ifa.flags;
                let flags = Flags {
                    up: f.contains(InterfaceFlags::IFF_UP),
                    running: f.contains(InterfaceFlags::IFF_RUNNING),
                    multicast: f.contains(InterfaceFlags::IFF_MULTICAST),
                    loopback: f.contains(InterfaceFlags::IFF_LOOPBACK),
                    point_to_point: f.contains(InterfaceFlags::IFF_POINTOPOINT),
                };
                Some((ifa.interface_name, flags, addr, prefix))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(name: &str, addr: [u8; 4], prefix: u8) -> Link {
        Link {
            name: name.to_owned(),
            addr: Ipv4Addr::from(addr),
            prefix,
        }
    }

    const LAN: Flags = Flags {
        up: true,
        running: true,
        multicast: true,
        loopback: false,
        point_to_point: false,
    };

    #[test]
    fn a_link_is_an_up_running_multicast_lan_interface_not_ignored() {
        let ignore = Ignore::parse(DEFAULT_IGNORE);
        assert!(is_link("enp1s0", LAN, &ignore));
        assert!(is_link("wlp2s0", LAN, &ignore));
        assert!(
            !is_link(
                "enp1s0",
                Flags {
                    running: false,
                    ..LAN
                },
                &ignore
            ),
            "no carrier"
        );
        assert!(!is_link("enp1s0", Flags { up: false, ..LAN }, &ignore));
        assert!(!is_link(
            "enp1s0",
            Flags {
                multicast: false,
                ..LAN
            },
            &ignore
        ));
        assert!(!is_link(
            "lo",
            Flags {
                loopback: true,
                ..LAN
            },
            &ignore
        ));
        assert!(!is_link(
            "ppp0",
            Flags {
                point_to_point: true,
                ..LAN
            },
            &ignore
        ));
        for name in [
            "cni0",
            "flannel.1",
            "veth1f5501cf",
            "docker0",
            "wg0",
            "tailscale0",
        ] {
            assert!(!is_link(name, LAN, &ignore), "{name} is ignored by default");
        }
    }

    #[test]
    fn the_ignore_list_takes_names_and_prefixes() {
        let i = Ignore::parse(" eth9 , usb* ,,");
        assert!(i.matches("eth9"));
        assert!(!i.matches("eth90"), "a name without * is exact");
        assert!(i.matches("usb0") && i.matches("usb"));
        assert!(!i.matches("enp1s0"));
        assert!(
            !Ignore::parse("").matches("anything"),
            "empty ignores nothing"
        );
    }

    #[test]
    fn a_link_knows_its_network() {
        assert_eq!(
            link("e", [192, 168, 1, 157], 24).network(),
            Ipv4Addr::new(192, 168, 1, 0)
        );
        assert_eq!(
            link("e", [10, 42, 3, 9], 16).network(),
            Ipv4Addr::new(10, 42, 0, 0)
        );
        assert_eq!(
            link("e", [10, 0, 0, 1], 32).network(),
            Ipv4Addr::new(10, 0, 0, 1)
        );
        assert_eq!(link("e", [10, 0, 0, 1], 0).network(), Ipv4Addr::UNSPECIFIED);
    }

    #[test]
    fn one_link_per_subnet_is_announced_preferring_the_routed_one() {
        // wyse: Wi-Fi and Ethernet on the same LAN, and a second LAN.
        let wifi = link("wlp2s0", [192, 168, 1, 143], 24);
        let wired = link("enp1s0", [192, 168, 1, 157], 24);
        let lab = link("enp3s0", [10, 7, 0, 2], 24);
        let links = [wired.clone(), lab.clone(), wifi.clone()];
        assert_eq!(
            per_subnet(&links, Some(wifi.addr)),
            vec![wifi.clone(), lab.clone()]
        );
        assert_eq!(
            per_subnet(&links, Some(wired.addr)),
            vec![wired.clone(), lab.clone()]
        );
        // No preference (or one on no link): the first of each subnet.
        assert_eq!(per_subnet(&links, None), vec![wired.clone(), lab.clone()]);
        assert_eq!(per_subnet(&[], None), vec![]);
        // Same network address, different prefixes: different subnets.
        let wide = link("enp4s0", [192, 168, 1, 9], 16);
        assert_eq!(per_subnet(&[wired.clone(), wide.clone()], None).len(), 2);
    }

    #[test]
    fn a_change_lists_what_was_added_and_removed() {
        let wifi = link("wlp2s0", [192, 168, 1, 143], 24);
        let wired = link("enp1s0", [192, 168, 1, 157], 24);
        let c = Change::between(std::slice::from_ref(&wifi), std::slice::from_ref(&wired));
        assert_eq!(
            (c.added, c.removed),
            (vec![wired.clone()], vec![wifi.clone()])
        );
        assert!(
            Change::between(std::slice::from_ref(&wifi), std::slice::from_ref(&wifi)).is_empty()
        );
        let shown =
            Change::between(std::slice::from_ref(&wifi), std::slice::from_ref(&wired)).to_string();
        assert_eq!(shown, "+enp1s0 192.168.1.157/24 -wlp2s0 192.168.1.143/24");
    }

    #[test]
    fn the_watcher_restarts_once_a_change_has_settled() {
        let wifi = link("wlp2s0", [192, 168, 1, 143], 24);
        let wired = link("enp1s0", [192, 168, 1, 157], 24);
        let mut w = Watch::new(vec![wifi.clone()]);
        assert_eq!(
            w.step(std::slice::from_ref(&wifi), POLL, false),
            Step::Wait,
            "no change"
        );
        let both = [wifi.clone(), wired.clone()];
        let mut waited = Duration::ZERO;
        loop {
            match w.step(&both, POLL, false) {
                Step::Wait => waited += POLL,
                Step::Restart(c) => {
                    assert_eq!(c.added, vec![wired.clone()]);
                    assert!(c.removed.is_empty());
                    break;
                }
            }
            assert!(waited <= SETTLE + POLL, "never restarted");
        }
        assert!(
            waited >= SETTLE - POLL,
            "restarted before the change settled"
        );
    }

    #[test]
    fn a_change_that_reverts_before_settling_restarts_nothing() {
        let wifi = link("wlp2s0", [192, 168, 1, 143], 24);
        let mut w = Watch::new(vec![wifi.clone()]);
        // Wi-Fi drops (a roam), and is back before SETTLE.
        assert_eq!(w.step(&[], POLL, false), Step::Wait);
        assert_eq!(w.step(&[], POLL, false), Step::Wait);
        assert_eq!(w.step(std::slice::from_ref(&wifi), POLL, false), Step::Wait);
        // The clock starts again: another drop needs the full SETTLE.
        assert_eq!(w.step(&[], POLL, false), Step::Wait);
        assert_eq!(
            w.step(&[], SETTLE - Duration::from_secs(1), false),
            Step::Wait
        );
        assert!(matches!(w.step(&[], POLL, false), Step::Restart(_)));
    }

    #[test]
    fn a_transfer_defers_the_restart_until_it_ends() {
        let wifi = link("wlp2s0", [192, 168, 1, 143], 24);
        let wired = link("enp1s0", [192, 168, 1, 157], 24);
        let mut w = Watch::new(vec![wifi.clone()]);
        let now = [wired.clone()];
        assert_eq!(w.step(&now, POLL, true), Step::Wait);
        assert_eq!(w.step(&now, SETTLE * 10, true), Step::Wait, "busy: never");
        match w.step(&now, POLL, false) {
            Step::Restart(c) => assert_eq!(c.added, vec![wired]),
            s => panic!("{s:?}: the transfer ended, the restart is due"),
        }
    }

    #[test]
    fn the_scan_finds_only_links() {
        // Whatever this machine has: every result passes is_link's rules.
        for l in scan(&Ignore::parse(DEFAULT_IGNORE)) {
            assert!(!l.addr.is_loopback() && !l.addr.is_unspecified(), "{l:?}");
            assert!(!Ignore::parse(DEFAULT_IGNORE).matches(&l.name), "{l:?}");
            assert!(l.prefix <= 32);
        }
    }
}
