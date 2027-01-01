use std::{ffi::c_int, mem::size_of, net::IpAddr, os::unix::ffi::OsStringExt, path::Path};

use libc::{AF_INET, AF_INET6, AF_UNIX, sockaddr_in};

use crate::redirect::{executable, is_outside_target, target_root};

const SHORTEST_IPV6_ADDRESS: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    socket_prefix: Vec<u8>,
    ports: Vec<u16>,
}

impl Refusal {
    pub fn from_parts(
        socket_prefix: Option<Vec<u8>>,
        ports: Option<&str>,
        target_root: Option<&Path>,
        executable: Option<&Path>,
    ) -> Option<Self> {
        if is_outside_target(target_root, executable) {
            return None;
        }

        if socket_prefix.is_none() && ports.is_none() {
            return None;
        }

        Some(Self {
            socket_prefix: socket_prefix.unwrap_or_default(),
            ports: ports
                .unwrap_or_default()
                .split(',')
                .filter_map(|port| port.parse().ok())
                .collect(),
        })
    }

    pub fn from_environment() -> Option<Self> {
        let socket_prefix = std::env::var_os(vibecord_surface::SHIM_REFUSE_SOCKET_PREFIX_ENV)
            .map(OsStringExt::into_vec);
        let ports = std::env::var(vibecord_surface::SHIM_REFUSE_PORTS_ENV).ok();

        Self::from_parts(
            socket_prefix,
            ports.as_deref(),
            target_root().as_deref(),
            executable().as_deref(),
        )
    }

    pub fn refuses(&self, address: &[u8]) -> bool {
        let Some((family, rest)) = address.split_first_chunk() else {
            return false;
        };

        match c_int::from(u16::from_ne_bytes(*family)) {
            AF_UNIX => self.refuses_name(rest),
            AF_INET if address.len() >= size_of::<sockaddr_in>() => self.refuses_port::<4>(rest, 2),
            AF_INET6 if address.len() >= SHORTEST_IPV6_ADDRESS => self.refuses_port::<16>(rest, 6),
            _ => false,
        }
    }

    fn refuses_name(&self, path: &[u8]) -> bool {
        let name = match path.split_first() {
            Some((0, abstract_name)) => abstract_name,
            _ => path.split(|&byte| byte == 0).next().unwrap_or_default(),
        };

        !self.socket_prefix.is_empty()
            && name
                .rsplit(|&byte| byte == b'/')
                .next()
                .is_some_and(|last| last.starts_with(&self.socket_prefix))
    }

    fn refuses_port<const OCTETS: usize>(&self, rest: &[u8], address_offset: usize) -> bool
    where
        IpAddr: From<[u8; OCTETS]>,
    {
        let port = rest.first_chunk().copied().map(u16::from_be_bytes);
        let address = rest
            .get(address_offset..)
            .and_then(<[u8]>::first_chunk::<OCTETS>)
            .map(|octets| IpAddr::from(*octets).to_canonical());

        port.is_some_and(|port| self.ports.contains(&port))
            && address.is_some_and(|address| address.is_loopback() || address.is_unspecified())
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    fn refusal() -> Refusal {
        Refusal::from_parts(
            Some(b"discord-ipc-".to_vec()),
            Some("6463,6472,not a port"),
            None,
            None,
        )
        .unwrap()
    }

    fn family(family: c_int) -> Vec<u8> {
        u16::try_from(family).unwrap().to_ne_bytes().to_vec()
    }

    fn unix(path: &[u8]) -> Vec<u8> {
        [family(AF_UNIX), path.to_vec()].concat()
    }

    fn ipv4(address: Ipv4Addr, port: u16) -> Vec<u8> {
        [
            family(AF_INET),
            port.to_be_bytes().to_vec(),
            address.octets().to_vec(),
            vec![0; 8],
        ]
        .concat()
    }

    fn ipv6(address: Ipv6Addr, port: u16) -> Vec<u8> {
        [
            family(AF_INET6),
            port.to_be_bytes().to_vec(),
            vec![0; 4],
            address.octets().to_vec(),
            vec![0; 4],
        ]
        .concat()
    }

    #[test]
    fn refuses_sockets_named_like_the_rpc_server_s() {
        let refusal = refusal();

        assert!(refusal.refuses(&unix(b"/run/user/1000/discord-ipc-0\0")));
        assert!(refusal.refuses(&unix(b"/tmp/discord-ipc-9")));
        assert!(refusal.refuses(&unix(b"discord-ipc-3")));
        assert!(refusal.refuses(&unix(b"\0discord-ipc-0")));
        assert!(refusal.refuses(&unix(b"\0/run/user/1000/discord-ipc-0\0\0")));
        assert!(refusal.refuses(&unix(b"/tmp/discord-ipc-0\0left over/other")));
    }

    #[test]
    fn passes_other_unix_sockets() {
        let refusal = refusal();

        assert!(!refusal.refuses(&unix(b"/run/user/1000/vibecord/control.sock\0")));
        assert!(!refusal.refuses(&unix(b"/tmp/discord-ipc-0/other")));
        assert!(!refusal.refuses(&unix(b"/tmp/my-discord-ipc-0")));
        assert!(!refusal.refuses(&unix(b"/tmp/discord-ipc")));
        assert!(!refusal.refuses(&unix(b"/tmp/other\0discord-ipc-0")));
        assert!(!refusal.refuses(&unix(b"\0other")));
        assert!(!refusal.refuses(&unix(b"\0")));
        assert!(!refusal.refuses(&unix(b"")));
    }

    #[test]
    fn refuses_rpc_ports_on_loopback_and_unspecified_addresses() {
        let refusal = refusal();

        assert!(refusal.refuses(&ipv4(Ipv4Addr::LOCALHOST, 6463)));
        assert!(refusal.refuses(&ipv4(Ipv4Addr::new(127, 0, 0, 2), 6472)));
        assert!(refusal.refuses(&ipv4(Ipv4Addr::UNSPECIFIED, 6463)));
        assert!(refusal.refuses(&ipv6(Ipv6Addr::LOCALHOST, 6463)));
        assert!(refusal.refuses(&ipv6(Ipv6Addr::UNSPECIFIED, 6472)));
        assert!(refusal.refuses(&ipv6(Ipv4Addr::LOCALHOST.to_ipv6_mapped(), 6463)));
    }

    #[test]
    fn passes_other_ports_addresses_and_families() {
        let refusal = refusal();
        let outside = Ipv4Addr::new(192, 168, 1, 2);

        assert!(!refusal.refuses(&ipv4(Ipv4Addr::LOCALHOST, 0)));
        assert!(!refusal.refuses(&ipv4(Ipv4Addr::LOCALHOST, 6462)));
        assert!(!refusal.refuses(&ipv4(outside, 6463)));
        assert!(!refusal.refuses(&ipv6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1), 6463)));
        assert!(!refusal.refuses(&ipv6(outside.to_ipv6_mapped(), 6463)));
        assert!(!refusal.refuses(&[family(libc::AF_NETLINK), vec![0; 14]].concat()));
    }

    #[test]
    fn passes_addresses_too_short_to_read() {
        let refusal = refusal();
        let ipv4 = ipv4(Ipv4Addr::LOCALHOST, 6463);
        let ipv6 = ipv6(Ipv6Addr::LOCALHOST, 6463);

        assert!(!refusal.refuses(&[]));
        assert!(!refusal.refuses(&[1]));
        assert!(!refusal.refuses(&ipv4[..15]));
        assert!(!refusal.refuses(&ipv6[..23]));
        assert!(refusal.refuses(&ipv6[..24]));
    }

    #[test]
    fn reads_what_the_environment_holds() {
        let prefix_only = Refusal::from_parts(Some(b"discord-ipc-".to_vec()), None, None, None);
        let ports_only = Refusal::from_parts(None, Some("6463"), None, None).unwrap();
        let empty = Refusal::from_parts(Some(Vec::new()), Some(""), None, None).unwrap();

        assert_eq!(Refusal::from_parts(None, None, None, None), None);
        assert!(prefix_only.is_some_and(|refusal| refusal.ports.is_empty()));
        assert!(!ports_only.refuses(&unix(b"/tmp/discord-ipc-0")));
        assert!(!empty.refuses(&unix(b"/tmp/discord-ipc-0")));
        assert!(!empty.refuses(&ipv4(Ipv4Addr::LOCALHOST, 6463)));
        assert_eq!(refusal().ports, vec![6463, 6472]);
    }

    #[test]
    fn stays_inert_outside_the_target_install() {
        let root = Path::new("/home/u/.config/discord/phoenix-2.0.1");
        let phoenix = root.join("bin/discord-phoenix");
        let refusal = |executable| Refusal::from_parts(None, Some("6463"), Some(root), executable);

        assert!(refusal(Some(phoenix.as_path())).is_some());
        assert!(refusal(Some(Path::new("/usr/bin/firefox"))).is_none());
        assert!(refusal(None).is_none());
    }
}
