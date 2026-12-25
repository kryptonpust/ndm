//! Which devices share an internet line, without asking a service on the internet.
//!
//! Signs that two devices do:
//! - their person gave both lines the same name (`ndm devices settings --line`);
//! - their router is the same one: the hardware address of the default gateway. Its IP
//!   address says nothing, half of all homes have 192.168.1.1;
//! - one reaches the other at an address in its own local network (the network its default
//!   route goes through, so that a VPN does not count).
//!
//! Without a sign they are taken for separate, and `target` finds out by trying: a device on
//! the same line does not make the download faster.

use std::net::IpAddr;

use ndm_swarm::SwarmId;
use serde::{Deserialize, Serialize};

/// What a device tells about its line.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LineFacts {
    /// The name its person gave it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A hash of its router's hardware address, different for each download.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub router: Option<String>,
}

/// This device's line, seen from here.
#[derive(Debug, Clone, Default)]
pub struct Here {
    pub facts: LineFacts,
    /// The local network with the default route, as address and prefix length.
    nets: Vec<(IpAddr, u8)>,
}

impl Here {
    /// Look at the network interfaces. Sends nothing.
    pub async fn look(name: Option<String>, swarm: SwarmId) -> Self {
        let i = tokio::task::spawn_blocking(netdev::get_default_interface).await;
        let Ok(Ok(i)) = i else {
            tracing::debug!("no default network interface found");
            return Self {
                facts: LineFacts { name, router: None },
                nets: Vec::new(),
            };
        };
        let mac = i.gateway.map(|g| g.mac_addr.octets());
        let router = mac.filter(|m| *m != [0; 6]).map(|m| {
            let mut h = blake3::Hasher::new_derive_key("ndm-together 2026-12 router");
            h.update(&swarm.0).update(&m);
            h.finalize().to_hex()[..32].to_owned()
        });
        let v4 = i
            .ipv4
            .iter()
            .map(|n| (IpAddr::V4(n.addr()), n.prefix_len()));
        let v6 = i
            .ipv6
            .iter()
            .map(|n| (IpAddr::V6(n.addr()), n.prefix_len()));
        Self {
            facts: LineFacts { name, router },
            nets: v4.chain(v6).collect(),
        }
    }

    /// Whether the device with these facts, reached at `addr`, is on this line. False also
    /// when there is no sign of it.
    pub fn shares_with(&self, them: &LineFacts, addr: Option<IpAddr>) -> bool {
        if self.facts.name.is_some() || them.name.is_some() {
            return self.facts.name == them.name;
        }
        self.facts.same_router(them)
            || addr.is_some_and(|a| self.nets.iter().any(|(net, len)| within(a, *net, *len)))
    }
}

impl LineFacts {
    fn same_router(&self, other: &Self) -> bool {
        self.router.is_some() && self.router == other.router
    }

    /// Whether two other devices share a line, as far as this can be told.
    pub fn same_as(&self, other: &Self) -> bool {
        if self.name.is_some() || other.name.is_some() {
            return self.name == other.name;
        }
        self.same_router(other)
    }
}

fn within(a: IpAddr, net: IpAddr, len: u8) -> bool {
    let bits = |ip: IpAddr| match ip.to_canonical() {
        IpAddr::V4(a) => (u128::from(a.to_bits()) << 96, true),
        IpAddr::V6(a) => (a.to_bits(), false),
    };
    let ((a, a4), (n, n4)) = (bits(a), bits(net));
    let shift = 128 - u32::from(len.min(128));
    // A network without a prefix contains everything: a point-to-point or odd setup.
    a4 == n4 && len > 0 && a.checked_shr(shift) == n.checked_shr(shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().expect("ip")
    }

    fn facts(name: Option<&str>, router: Option<&str>) -> LineFacts {
        LineFacts {
            name: name.map(Into::into),
            router: router.map(Into::into),
        }
    }

    #[test]
    fn networks() {
        assert!(within(ip("192.168.1.77"), ip("192.168.1.2"), 24));
        assert!(!within(ip("192.168.2.77"), ip("192.168.1.2"), 24));
        assert!(!within(ip("10.8.0.2"), ip("192.168.1.2"), 24));
        assert!(within(ip("::ffff:192.168.1.77"), ip("192.168.1.2"), 24));
        assert!(within(ip("2001:db8:1:2::9"), ip("2001:db8:1:2::1"), 64));
        assert!(!within(ip("2001:db8:1:3::9"), ip("2001:db8:1:2::1"), 64));
        assert!(!within(ip("1.2.3.4"), ip("10.0.0.1"), 0));
        assert!(within(ip("10.0.0.1"), ip("10.0.0.1"), 32));
    }

    #[test]
    fn signs_of_a_shared_line() {
        let here = |name, router| Here {
            facts: facts(name, router),
            nets: vec![(ip("192.168.1.2"), 24)],
        };
        let lan = Some(ip("192.168.1.50"));
        let vpn = Some(ip("10.8.0.3"));
        // The same router, or in the same network.
        assert!(here(None, Some("a")).shares_with(&facts(None, Some("a")), None));
        assert!(here(None, Some("a")).shares_with(&facts(None, Some("b")), lan));
        assert!(here(None, None).shares_with(&facts(None, None), lan));
        // Nothing known, or known to be elsewhere.
        assert!(!here(None, None).shares_with(&facts(None, None), vpn));
        assert!(!here(None, Some("a")).shares_with(&facts(None, Some("b")), vpn));
        // What the person says counts more.
        assert!(!here(Some("fibre"), Some("a")).shares_with(&facts(Some("5g"), Some("a")), lan));
        assert!(here(Some("fibre"), None).shares_with(&facts(Some("fibre"), None), vpn));
        assert!(!here(None, Some("a")).shares_with(&facts(Some("5g"), Some("a")), lan));
        assert!(facts(None, Some("a")).same_as(&facts(None, Some("a"))));
        assert!(!facts(None, None).same_as(&facts(None, None)));
    }

    #[tokio::test]
    async fn looking_does_not_fail() {
        let h = Here::look(Some("x".into()), SwarmId([1; 32])).await;
        assert_eq!(h.facts.name.as_deref(), Some("x"));
    }
}
