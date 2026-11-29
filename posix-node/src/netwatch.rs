//! The interfaces a listening node is found on.
//!
//! The node's Zenoh listener (`MW_ZENOH_LISTEN`, `tcp/0.0.0.0:7447`) takes
//! connections on every IPv4 interface. Being *found* is narrower: Zenoh
//! joins the multicast scouting group (`mwctl scout`, `just lan`) on the
//! interfaces that are up and have an IPv4 address when the session opens
//! (its `scouting/multicast/interface: "auto"`), and never again, and the
//! DNS-SD announcement carries the address of that moment. An interface
//! that gets its address later (Wi-Fi after Ethernet, a cable plugged in,
//! a renumbered DHCP lease) was never scouted.
//!
//! [`until_changed`] watches the same set Zenoh joined ([`multicast_links`]:
//! up, running, multicast, not loopback, the first IPv4 address of each, as
//! Zenoh picks them). When it changes and stays changed for [`SETTLE`], the
//! node stops (app.rs) and its service manager starts it again (the NixOS
//! unit has `Restart=always`): the new session joins every interface and
//! the announcement is made again. Interfaces without IPv4 (a k8s pod's
//! veth) are not in the set, so they never restart the node.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::time::Duration;

/// An interface Zenoh scouts on: its name and IPv4 address.
pub type Links = BTreeSet<(String, Ipv4Addr)>;

/// How often the interfaces are looked at.
pub const POLL: Duration = Duration::from_secs(5);
/// How long a change must last before the node restarts for it: DHCP may
/// take an address and give it back while a link comes up.
pub const SETTLE: Duration = Duration::from_secs(10);

/// The interfaces Zenoh's `"auto"` multicast selection takes now: up,
/// running and multicast, not loopback, with the first IPv4 address of each.
pub fn multicast_links() -> Links {
    pnet_datalink::interfaces()
        .into_iter()
        .filter(|i| i.is_up() && i.is_running() && i.is_multicast() && !i.is_loopback())
        .filter_map(|i| {
            i.ips.iter().find_map(|ip| match ip.ip() {
                std::net::IpAddr::V4(v4) => Some((i.name.clone(), v4)),
                std::net::IpAddr::V6(_) => None,
            })
        })
        .collect()
}

/// What changed from `joined` to `now`, for the log; `None` when nothing did.
pub fn change(joined: &Links, now: &Links) -> Option<String> {
    if joined == now {
        return None;
    }
    let show = |s: &mut dyn Iterator<Item = &(String, Ipv4Addr)>| {
        s.map(|(n, a)| format!("{n} {a}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let added = show(&mut now.difference(joined));
    let gone = show(&mut joined.difference(now));
    Some(match (added.is_empty(), gone.is_empty()) {
        (false, true) => format!("new {added}"),
        (true, false) => format!("gone {gone}"),
        _ => format!("new {added}; gone {gone}"),
    })
}

/// Completes when the interfaces differ from `joined` and still differ the
/// same way [`SETTLE`] later; returns what changed. `look` is
/// [`multicast_links`] (a test passes its own).
pub async fn until_changed(joined: Links, look: impl Fn() -> Links) -> String {
    loop {
        tokio::time::sleep(POLL).await;
        let now = look();
        if now == joined {
            continue;
        }
        tokio::time::sleep(SETTLE).await;
        let again = look();
        if again == now
            && let Some(c) = change(&joined, &again)
        {
            return c;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn links(l: &[(&str, [u8; 4])]) -> Links {
        l.iter()
            .map(|(n, a)| ((*n).to_owned(), Ipv4Addr::from(*a)))
            .collect()
    }

    #[test]
    fn a_change_names_what_came_and_went() {
        let eth = links(&[("eth0", [192, 168, 1, 127])]);
        let both = links(&[("eth0", [192, 168, 1, 127]), ("wlan0", [192, 168, 1, 90])]);
        let renumbered = links(&[("eth0", [192, 168, 1, 130])]);
        assert_eq!(change(&eth, &eth), None);
        assert_eq!(change(&eth, &both).unwrap(), "new wlan0 192.168.1.90");
        assert_eq!(change(&both, &eth).unwrap(), "gone wlan0 192.168.1.90");
        assert_eq!(
            change(&eth, &renumbered).unwrap(),
            "new eth0 192.168.1.130; gone eth0 192.168.1.127"
        );
        assert_eq!(
            change(&Links::new(), &eth).unwrap(),
            "new eth0 192.168.1.127"
        );
    }

    #[test]
    fn the_links_are_never_loopback() {
        assert!(multicast_links().iter().all(|(_, a)| !a.is_loopback()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lasting_change_ends_the_wait_a_blip_does_not() {
        let eth = links(&[("eth0", [10, 0, 0, 2])]);
        let both = links(&[("eth0", [10, 0, 0, 2]), ("wlan0", [10, 0, 0, 3])]);
        // What the interfaces look like at each look, in order.
        let seq = Arc::new(Mutex::new(vec![
            eth.clone(),  // unchanged
            both.clone(), // a blip: changed ...
            eth.clone(),  // ... and back before SETTLE
            both.clone(), // a lasting change ...
            both.clone(), // ... still there after SETTLE
        ]));
        let s = seq.clone();
        let look = move || {
            let mut v = s.lock().unwrap();
            if v.len() > 1 {
                v.remove(0)
            } else {
                v[0].clone()
            }
        };
        let why = until_changed(eth, look).await;
        assert_eq!(why, "new wlan0 10.0.0.3");
        assert!(seq.lock().unwrap().len() <= 1, "every look was used");
    }
}
