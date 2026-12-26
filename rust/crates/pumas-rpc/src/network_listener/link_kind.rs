//! What kind of network an interface is, as the kernel says (Linux).
//!
//! Plain HTTP is accepted on a virtual network that exists only on this
//! computer. That is proved here, never guessed from a name: the interface is
//! a bridge, and every port of it is one end of a `veth` pair whose other end
//! is in another network namespace, as a container's is. A bridge with any
//! other port (a network card, a VLAN, a tunnel, a virtual machine) may lead
//! out of the computer.
//!
//! What the other namespace does with its end is not visible from here: an
//! administrator who connects it to a network card there makes a way out that
//! this does not see.

use rustix::net::{
    bind, netlink::SocketAddrNetlink, recv, sendto, socket_with, sockopt, AddressFamily, RecvFlags,
    SendFlags, SocketFlags, SocketType,
};
use std::time::Duration;

const RTM_NEWLINK: u16 = 16;
const RTM_GETLINK: u16 = 18;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
/// `NLM_F_REQUEST | NLM_F_DUMP`.
const REQUEST_DUMP: u16 = 0x301;
/// The links changed while they were listed.
const NLM_F_DUMP_INTR: u16 = 0x10;
const IFLA_IFNAME: u16 = 3;
const IFLA_MASTER: u16 = 10;
const IFLA_LINKINFO: u16 = 18;
const IFLA_LINK_NETNSID: u16 = 37;
const IFLA_INFO_KIND: u16 = 1;
/// An attribute's type without its flags.
const ATTRIBUTE_TYPE: u16 = 0x3fff;

const HEADER: usize = 16;
const REPLY_WAIT: Duration = Duration::from_secs(2);

/// One network link of this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Link {
    pub(super) index: u32,
    pub(super) name: String,
    /// The bridge (or other device) it is a port of.
    pub(super) master: Option<u32>,
    /// The kernel driver's kind, such as `bridge` or `veth`; none for a
    /// network card.
    pub(super) kind: Option<String>,
    /// Whether the other end of the link is in another network namespace.
    pub(super) peer_elsewhere: bool,
}

/// Why `interface` is not proved to be a virtual network that exists only on
/// this computer; `None` when it is.
pub(super) fn why_not_virtual(links: &[Link], interface: &str) -> Option<String> {
    let Some(link) = links.iter().find(|link| link.name == interface) else {
        return Some(format!("{interface} is not a network of this computer now"));
    };
    if link.kind.as_deref() != Some("bridge") {
        return Some(format!(
            "{interface} is not a bridge between programs on this computer"
        ));
    }
    links
        .iter()
        .filter(|port| port.master == Some(link.index))
        .find(|port| port.kind.as_deref() != Some("veth") || !port.peer_elsewhere)
        .map(|port| {
            format!(
                "{} is connected to {interface}, and it may lead out of this computer",
                port.name
            )
        })
}

/// Every link of this network namespace, asked of the kernel.
pub(super) fn links() -> Result<Vec<Link>, String> {
    let failed = |error: rustix::io::Errno| {
        format!("the kernel did not say what kind of network this is: {error}")
    };
    // A list that changed while it was read is asked for again.
    for _ in 0..3 {
        if let Some(links) = dump().map_err(failed)? {
            return Ok(links);
        }
    }
    Err("this computer's networks kept changing while they were checked".into())
}

fn dump() -> rustix::io::Result<Option<Vec<Link>>> {
    let socket = socket_with(
        AddressFamily::NETLINK,
        SocketType::RAW,
        SocketFlags::CLOEXEC,
        None,
    )?;
    sockopt::set_socket_timeout(&socket, sockopt::Timeout::Recv, Some(REPLY_WAIT))?;
    bind(&socket, &SocketAddrNetlink::new(0, 0))?;
    let mut request = [0u8; HEADER + 16];
    request[0..4].copy_from_slice(&((HEADER + 16) as u32).to_ne_bytes());
    request[4..6].copy_from_slice(&RTM_GETLINK.to_ne_bytes());
    request[6..8].copy_from_slice(&REQUEST_DUMP.to_ne_bytes());
    // The rest, `ifinfomsg` included, is zero: every link.
    sendto(
        &socket,
        &request,
        SendFlags::empty(),
        &SocketAddrNetlink::new(0, 0),
    )?;
    let mut links = Vec::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let (length, whole) = recv(&socket, &mut buffer[..], RecvFlags::TRUNC)?;
        if whole > length || length == 0 {
            return Err(rustix::io::Errno::MSGSIZE);
        }
        match read_messages(&buffer[..length], &mut links) {
            Some(Read::More) => {}
            Some(Read::Done) => return Ok(Some(links)),
            Some(Read::Changed) => return Ok(None),
            None => return Err(rustix::io::Errno::PROTO),
        }
    }
}

enum Read {
    More,
    Done,
    /// The list is not of one moment.
    Changed,
}

fn read_messages(mut messages: &[u8], links: &mut Vec<Link>) -> Option<Read> {
    while !messages.is_empty() {
        let length = u32_at(messages, 0)? as usize;
        let message = messages.get(..length).filter(|_| length >= HEADER)?;
        if u16_at(message, 6)? & NLM_F_DUMP_INTR != 0 {
            return Some(Read::Changed);
        }
        match u16_at(message, 4)? {
            NLMSG_DONE => return Some(Read::Done),
            NLMSG_ERROR => return None,
            RTM_NEWLINK => links.push(link(&message[HEADER..])?),
            _ => {}
        }
        messages = messages.get(length.next_multiple_of(4)..).unwrap_or(&[]);
    }
    Some(Read::More)
}

/// A `RTM_NEWLINK` payload: `ifinfomsg`, then attributes.
fn link(payload: &[u8]) -> Option<Link> {
    let mut link = Link {
        index: u32_at(payload, 4)?,
        ..Link::default()
    };
    attributes(payload.get(16..)?, |kind, value| {
        match kind {
            IFLA_IFNAME => link.name = text(value)?,
            IFLA_MASTER => link.master = Some(u32_at(value, 0)?),
            IFLA_LINK_NETNSID => link.peer_elsewhere = true,
            IFLA_LINKINFO => attributes(value, |kind, value| {
                if kind == IFLA_INFO_KIND {
                    link.kind = Some(text(value)?);
                }
                Some(())
            })?,
            _ => {}
        }
        Some(())
    })?;
    Some(link)
}

fn attributes(mut rest: &[u8], mut each: impl FnMut(u16, &[u8]) -> Option<()>) -> Option<()> {
    while rest.len() >= 4 {
        let length = u16_at(rest, 0)? as usize;
        let value = rest.get(4..length)?;
        each(u16_at(rest, 2)? & ATTRIBUTE_TYPE, value)?;
        rest = rest.get(length.next_multiple_of(4)..).unwrap_or(&[]);
    }
    Some(())
}

fn text(value: &[u8]) -> Option<String> {
    let end = value.iter().position(|byte| *byte == 0)?;
    String::from_utf8(value[..end].to_vec()).ok()
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(index: u32, name: &str, kind: Option<&str>, master: Option<u32>) -> Link {
        Link {
            index,
            name: name.into(),
            master,
            kind: kind.map(str::to_owned),
            peer_elsewhere: kind == Some("veth"),
        }
    }

    #[test]
    fn only_a_bridge_whose_ports_all_lead_to_containers_is_virtual() {
        let docker = link(3, "docker0", Some("bridge"), None);
        let container = link(4, "veth1", Some("veth"), Some(3));
        let mut links = vec![docker, container];
        assert_eq!(why_not_virtual(&links, "docker0"), None);
        assert!(why_not_virtual(&links, "veth1").is_some());
        assert!(why_not_virtual(&links, "eth0").is_some());
        for port in [
            link(5, "eth0", None, Some(3)),
            link(5, "vxlan0", Some("vxlan"), Some(3)),
            link(5, "tap0", Some("tun"), Some(3)),
            link(5, "eth0.7", Some("vlan"), Some(3)),
            // Both ends on this computer: the other may be on a bridge that
            // leads out.
            Link {
                peer_elsewhere: false,
                ..link(5, "patch", Some("veth"), Some(3))
            },
        ] {
            let name = port.name.clone();
            links.push(port);
            let reason = why_not_virtual(&links, "docker0").unwrap();
            assert!(reason.starts_with(&name), "{reason}");
            links.pop();
        }
        // A port of another bridge says nothing about this one.
        links.push(link(6, "br0", Some("bridge"), None));
        links.push(link(5, "eth0", None, Some(6)));
        assert_eq!(why_not_virtual(&links, "docker0"), None);
        assert!(why_not_virtual(&links, "br0").is_some());
    }

    #[test]
    fn the_kernel_lists_this_computers_links() {
        let links = links().unwrap();
        let loopback = links.iter().find(|link| link.name == "lo").unwrap();
        assert_eq!(loopback.master, None);
        assert!(why_not_virtual(&links, "lo").is_some());
    }

    #[test]
    fn a_message_cut_short_is_not_read_as_links() {
        let mut links = Vec::new();
        for bytes in [
            &[1u8, 0, 0][..],
            &[4, 0, 0, 0, 16, 0, 0, 0],
            &[40, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        ] {
            assert!(read_messages(bytes, &mut links).is_none());
        }
        assert!(links.is_empty());
    }
}
