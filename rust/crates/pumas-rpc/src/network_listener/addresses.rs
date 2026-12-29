//! The addresses of this computer that network access can use, and who can
//! reach each (ADR 0020 sections 1 and 2).

pub(crate) use crate::contract::Reach;
use pumas_library::network::is_public;
use std::net::IpAddr;

/// One address of this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LocalAddress {
    pub(super) interface: String,
    pub(super) address: IpAddr,
    pub(super) prefix: u8,
}

impl LocalAddress {
    fn holds(&self, other: IpAddr) -> bool {
        let bits = |address: IpAddr| match address {
            IpAddr::V4(address) => (u128::from(u32::from(address)) << 96, true),
            IpAddr::V6(address) => (u128::from(address), false),
        };
        let ((own, own_v4), (other, other_v4)) = (bits(self.address), bits(other));
        let prefix = u32::from(self.prefix);
        own_v4 == other_v4 && (prefix == 0 || (own ^ other).leading_zeros() >= prefix)
    }
}

/// The addresses of every interface.
#[cfg(not(windows))]
fn every_address() -> Vec<LocalAddress> {
    sysinfo::Networks::new_with_refreshed_list()
        .iter()
        .flat_map(|(interface, network)| {
            network.ip_networks().iter().map(|network| LocalAddress {
                interface: interface.clone(),
                address: network.addr,
                prefix: network.prefix,
            })
        })
        .collect()
}

/// The addresses of every adapter that is up. `sysinfo` leaves out loopback
/// and most VPNs on Windows.
#[cfg(windows)]
fn every_address() -> Vec<LocalAddress> {
    pumas_library::platform::windows_adapters::adapter_addresses()
        .inspect_err(|error| tracing::warn!("Windows did not list its network adapters: {error}"))
        .unwrap_or_default()
        .into_iter()
        .map(|entry| LocalAddress {
            interface: entry.adapter,
            address: entry.address,
            prefix: entry.prefix,
        })
        .collect()
}

/// This computer's networks at one moment.
pub(super) struct LocalNetworks {
    addresses: Vec<LocalAddress>,
    /// The links, or why they cannot be read.
    #[cfg(target_os = "linux")]
    links: Result<Vec<super::link_kind::Link>, String>,
}

impl LocalNetworks {
    /// Read them from the system.
    pub(super) fn read() -> Self {
        let mut addresses = every_address();
        addresses.retain(|entry| usable(entry.address));
        addresses.sort_by_key(|entry| {
            (
                !entry.address.is_loopback(),
                entry.address.is_ipv6(),
                entry.interface.clone(),
                entry.address,
            )
        });
        addresses.dedup();
        Self {
            addresses,
            #[cfg(target_os = "linux")]
            links: super::link_kind::links(),
        }
    }

    pub(super) fn addresses(&self) -> &[LocalAddress] {
        &self.addresses
    }

    pub(super) fn has(&self, interface: &str, address: IpAddr) -> bool {
        self.addresses
            .iter()
            .any(|entry| entry.interface == interface && entry.address == address)
    }

    /// Why `interface` is not proved to be a virtual network that exists only
    /// on this computer.
    #[cfg(target_os = "linux")]
    fn why_not_virtual(&self, interface: &str) -> Option<String> {
        match &self.links {
            Ok(links) => super::link_kind::why_not_virtual(links, interface),
            Err(reason) => Some(reason.clone()),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn why_not_virtual(&self, _interface: &str) -> Option<String> {
        Some("Pumas cannot check on this system whether a network exists only on this computer; use 127.0.0.1, which Docker Desktop's containers reach as host.docker.internal".into())
    }

    /// Why plain HTTP is refused on an address, if it is.
    pub(super) fn plain_http_refusal(&self, interface: &str, address: IpAddr) -> Option<String> {
        if address.is_loopback() {
            return None;
        }
        self.why_not_virtual(interface).map(|reason| {
            format!("requests to {address} could leave this computer unencrypted: {reason}")
        })
    }

    /// Whether traffic from `peer` to this computer stays on it: `peer` is
    /// this computer, or on one of its proved virtual networks. Linux answers
    /// for an address on every interface, so the address listened on does not
    /// say where a caller is.
    pub(super) fn is_on_this_computer(&self, peer: IpAddr) -> bool {
        peer.is_loopback()
            || self.addresses.iter().any(|entry| entry.address == peer)
            || self
                .addresses
                .iter()
                .any(|entry| entry.holds(peer) && self.why_not_virtual(&entry.interface).is_none())
    }

    pub(super) fn reach(&self, entry: &LocalAddress) -> Reach {
        if entry.address.is_loopback() {
            Reach::ThisComputer
        } else if self.why_not_virtual(&entry.interface).is_none() {
            Reach::Containers
        } else if is_public(entry.address) {
            Reach::Internet
        } else if is_vpn(&entry.interface, entry.address) {
            Reach::Vpn
        } else {
            Reach::LocalNetwork
        }
    }
}

/// An address someone could be given. A link-local one needs the interface in
/// the URL, which most clients cannot say.
fn usable(address: IpAddr) -> bool {
    !address.is_unspecified()
        && !address.is_multicast()
        && match address {
            IpAddr::V4(address) => !address.is_link_local(),
            IpAddr::V6(address) => !address.is_unicast_link_local(),
        }
}

/// Only for the description: nothing is allowed because of it.
fn is_vpn(interface: &str, address: IpAddr) -> bool {
    let shared = matches!(address, IpAddr::V4(address)
        if address.octets()[0] == 100 && (64..128).contains(&address.octets()[1]));
    shared
        || ["tun", "utun", "wg", "tailscale", "zt", "ppp"]
            .iter()
            .any(|prefix| interface.to_ascii_lowercase().starts_with(prefix))
}

impl Reach {
    /// Who can connect, in plain words.
    pub(super) const fn description(self) -> &'static str {
        match self {
            Self::ThisComputer if cfg!(target_os = "linux") => {
                "Programs on this computer. Containers can use it only with host networking."
            }
            Self::ThisComputer => {
                "Programs on this computer, and Docker Desktop containers through host.docker.internal."
            }
            Self::Containers => "Containers and other programs on this computer.",
            Self::LocalNetwork => {
                "Programs on this computer and every device on this local network, such as others on your Wi-Fi."
            }
            Self::Vpn => "Programs on this computer and the devices on this VPN.",
            Self::Internet => {
                "Possibly anyone on the internet: this address is public. A VPN is safer."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(interface: &str, address: &str, prefix: u8) -> LocalAddress {
        LocalAddress {
            interface: interface.into(),
            address: address.parse().unwrap(),
            prefix,
        }
    }

    #[test]
    fn this_computers_loopback_address_is_always_offered() {
        let networks = LocalNetworks::read();
        let loopback = networks
            .addresses()
            .iter()
            .find(|entry| entry.address == IpAddr::from([127, 0, 0, 1]))
            .unwrap_or_else(|| panic!("{:?}", networks.addresses()));
        assert_eq!(networks.reach(loopback), Reach::ThisComputer);
    }

    #[test]
    fn a_subnet_holds_its_addresses_only() {
        let bridge = entry("docker0", "172.17.0.1", 16);
        for (peer, held) in [
            ("172.17.0.2", true),
            ("172.17.255.255", true),
            ("172.18.0.2", false),
            ("::ffff:172.17.0.2", false),
        ] {
            assert_eq!(bridge.holds(peer.parse().unwrap()), held, "{peer}");
        }
        let bridge = entry("br0", "fd00:1::1", 64);
        assert!(bridge.holds("fd00:1::2".parse().unwrap()));
        assert!(!bridge.holds("fd00:2::2".parse().unwrap()));
        assert!(!entry("a", "10.0.0.1", 32).holds("10.0.0.2".parse().unwrap()));
    }

    #[test]
    fn addresses_that_name_every_interface_or_need_one_named_are_not_offered() {
        for address in ["0.0.0.0", "::", "169.254.1.1", "fe80::1", "224.0.0.1"] {
            assert!(!usable(address.parse().unwrap()), "{address}");
        }
        for address in ["127.0.0.1", "::1", "192.168.1.2", "fd00::1"] {
            assert!(usable(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn who_can_reach_an_address_is_described() {
        let networks = LocalNetworks {
            addresses: Vec::new(),
            #[cfg(target_os = "linux")]
            links: Ok(vec![super::super::link_kind::Link {
                index: 1,
                name: "docker0".into(),
                kind: Some("bridge".into()),
                ..Default::default()
            }]),
        };
        for (interface, address, reach) in [
            ("lo", "127.0.0.1", Reach::ThisComputer),
            ("eth0", "192.168.1.2", Reach::LocalNetwork),
            ("eth0", "100.90.1.2", Reach::Vpn),
            ("wg0", "10.9.0.2", Reach::Vpn),
            ("eth0", "8.8.8.8", Reach::Internet),
            ("eth0", "2606:4700::1111", Reach::Internet),
        ] {
            assert_eq!(networks.reach(&entry(interface, address, 24)), reach);
        }
        // Only the kernel's word makes it a container network, not its name.
        let docker = networks.reach(&entry("docker0", "172.17.0.1", 16));
        if cfg!(target_os = "linux") {
            assert_eq!(docker, Reach::Containers);
        } else {
            assert_eq!(docker, Reach::LocalNetwork);
        }
    }
}
