//! Which addresses belong to the public internet, and which networks this computer
//! is directly connected to.

use std::fs;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::ptr;

use anyhow::Context;

const IPV4_ROUTES: &str = "/proc/net/route";
const IPV6_ROUTES: &str = "/proc/net/ipv6_route";
/// Shorter routes do not count as networks. They are the way to the internet: a
/// default route, or the parts of one with which a VPN carries all traffic.
///
/// A VPN can also have many smaller parts, to leave something out. These count, so
/// public addresses in them cannot be reached. That is on purpose: from here, they
/// look like a network of its own, and a refusal with a reason is better than a way
/// into one.
const MIN_IPV4_LENGTH: u32 = 8;
const MIN_IPV6_LENGTH: u32 = 16;

/// IPv4 networks that are not public, with the length of their prefix.
const LOCAL_V4: &[(Ipv4Addr, u32)] = &[
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 88, 99, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];
/// The only IPv6 network with public addresses.
const GLOBAL_V6: (Ipv6Addr, u32) = (Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3);
/// The parts of it that are not public, or that lead to an IPv4 address.
const LOCAL_V6: &[(Ipv6Addr, u32)] = &[
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23),
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16),
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20),
];

/// Whether an address belongs to the public internet. It can still be in the
/// network of this computer.
pub fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let inside = |(network, length): &(Ipv4Addr, u32)| {
                (address.to_bits() ^ network.to_bits()) >> (32 - length) == 0
            };
            !LOCAL_V4.iter().any(inside)
        }
        IpAddr::V6(address) => {
            let inside = |(network, length): &(Ipv6Addr, u32)| {
                (address.to_bits() ^ network.to_bits()) >> (128 - length) == 0
            };
            inside(&GLOBAL_V6) && !LOCAL_V6.iter().any(inside)
        }
    }
}

/// Whether an address is public and in none of these networks.
pub(super) fn may_reach(address: IpAddr, networks: &[Network]) -> bool {
    is_public(address) && !networks.iter().any(|network| network.contains(address))
}

/// A network that this computer is directly connected to.
#[derive(Debug, PartialEq)]
pub(super) struct Network {
    /// Any address in it.
    pub(super) address: IpAddr,
    mask: IpAddr,
}

impl Network {
    fn contains(&self, other: IpAddr) -> bool {
        match (self.address, self.mask, other) {
            (IpAddr::V4(address), IpAddr::V4(mask), IpAddr::V4(other)) => {
                (address.to_bits() ^ other.to_bits()) & mask.to_bits() == 0
            }
            (IpAddr::V6(address), IpAddr::V6(mask), IpAddr::V6(other)) => {
                (address.to_bits() ^ other.to_bits()) & mask.to_bits() == 0
            }
            _ => false,
        }
    }
}

/// All networks that this computer is directly connected to, as they are now.
pub(super) fn own_networks() -> anyhow::Result<Vec<Network>> {
    let mut networks = networks_of_interfaces().context("cannot read the interfaces")?;
    let (ipv4, ipv6) = (fs::read(IPV4_ROUTES), fs::read(IPV6_ROUTES));
    networks.extend(networks_of_routes(ipv4, ipv6)?);
    Ok(networks)
}

/// The networks that are not behind a gateway. An interface does not name all of
/// them: its own address can stand alone, with the network only in a route, and the
/// other end of a tunnel is in no network of its own.
///
/// The arguments are what was read from the two files.
fn networks_of_routes(
    ipv4: io::Result<Vec<u8>>,
    ipv6: io::Result<Vec<u8>>,
) -> anyhow::Result<Vec<Network>> {
    // The name of an interface can have any bytes.
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    let ipv4 = ipv4.with_context(|| format!("cannot read {IPV4_ROUTES}"))?;
    let ipv4 = ipv4_routes(&text(ipv4));
    let mut networks = ipv4.with_context(|| format!("cannot understand {IPV4_ROUTES}"))?;
    match ipv6 {
        Ok(ipv6) => {
            let ipv6 = ipv6_routes(&text(ipv6));
            networks.extend(ipv6.with_context(|| format!("cannot understand {IPV6_ROUTES}"))?);
        }
        // IPv6 is switched off.
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("cannot read {IPV6_ROUTES}")),
    }
    Ok(networks)
}

/// The directly connected networks in the text of `/proc/net/route`. `None` if it is
/// not as expected.
fn ipv4_routes(text: &str) -> Option<Vec<Network>> {
    let columns = "Iface Destination Gateway Flags RefCnt Use Metric Mask".split(' ');
    let mut lines = text.lines();
    let titles = lines.next()?.split_ascii_whitespace();
    if !titles.take(columns.clone().count()).eq(columns) {
        return None;
    }
    // A number of this computer, whose bytes in memory are those of the address.
    let address = |text: &str| {
        let number = u32::from_str_radix(text, 16).ok()?;
        Some(Ipv4Addr::from(number.to_ne_bytes()))
    };
    let mut networks = Vec::new();
    for line in lines {
        let fields: Vec<&str> = line.split_ascii_whitespace().collect();
        let [interface, destination, _, flags, _, _, _, mask, ..] = fields[..] else {
            return None;
        };
        let (destination, mask) = (address(destination)?, address(mask)?);
        let direct = is_direct(u32::from_str_radix(flags, 16).ok()?);
        // Routes that drop everything have no interface, and not always the flag.
        if direct && interface != "*" && mask.to_bits().leading_ones() >= MIN_IPV4_LENGTH {
            networks.push(Network {
                address: destination.into(),
                mask: mask.into(),
            });
        }
    }
    Some(networks)
}

/// The same for the text of `/proc/net/ipv6_route`, which has no titles.
fn ipv6_routes(text: &str) -> Option<Vec<Network>> {
    let mut networks = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_ascii_whitespace().collect();
        let [destination, length, _, _, _, _, _, _, flags, _] = fields[..] else {
            return None;
        };
        let destination = u128::from_str_radix(destination, 16).ok()?;
        let length = u32::from_str_radix(length, 16).ok()?;
        let after = u128::BITS.checked_sub(length)?;
        let direct = is_direct(u32::from_str_radix(flags, 16).ok()?);
        if direct && length >= MIN_IPV6_LENGTH {
            networks.push(Network {
                address: Ipv6Addr::from_bits(destination).into(),
                mask: Ipv6Addr::from_bits(u128::MAX << after).into(),
            });
        }
    }
    Some(networks)
}

/// Whether a route with these flags is in use and leads straight to its addresses.
fn is_direct(flags: u32) -> bool {
    let [up, gateway, reject] = [libc::RTF_UP, libc::RTF_GATEWAY, libc::RTF_REJECT].map(u32::from);
    flags & (up | gateway | reject) == up
}

/// The networks in which the interfaces of this computer have an address.
pub(super) fn networks_of_interfaces() -> io::Result<Vec<Network>> {
    let mut first = ptr::null_mut();
    // SAFETY: only writes to the pointer.
    if unsafe { libc::getifaddrs(&mut first) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut networks = Vec::new();
    let mut next = first;
    // SAFETY: the list and what it points to are valid until they are freed.
    while let Some(interface) = unsafe { next.as_ref() } {
        // SAFETY: as above.
        let (address, mask) = unsafe { (ip(interface.ifa_addr), ip(interface.ifa_netmask)) };
        // Other kinds of addresses, such as those of the hardware, have no part in
        // this.
        if let (Some(address), Some(mask)) = (address, mask) {
            networks.push(Network { address, mask });
        }
        next = interface.ifa_next;
    }
    // SAFETY: comes from `getifaddrs`, and nothing uses it any more.
    unsafe { libc::freeifaddrs(first) };
    Ok(networks)
}

/// The IP address in `address`, if it is one.
///
/// # Safety
///
/// `address` is null, or points to an address of the kind that it names.
unsafe fn ip(address: *const libc::sockaddr) -> Option<IpAddr> {
    // SAFETY: as the caller promises.
    match i32::from(unsafe { address.as_ref() }?.sa_family) {
        libc::AF_INET => {
            // SAFETY: it is of this kind.
            let address = unsafe { &*address.cast::<libc::sockaddr_in>() };
            // In the order of the network, as the bytes of the address are.
            Some(Ipv4Addr::from(address.sin_addr.s_addr.to_ne_bytes()).into())
        }
        libc::AF_INET6 => {
            // SAFETY: it is of this kind.
            let address = unsafe { &*address.cast::<libc::sockaddr_in6>() };
            Some(Ipv6Addr::from(address.sin6_addr.s6_addr).into())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by the kernel for routes that were made for this, with fewer spaces.
    /// The first and the last one of `t0` are the halves of a VPN, and the one between
    /// them is the other end of a tunnel. The last line is from a home network.
    const IPV4: &str = "\
Iface    Destination    Gateway    Flags    RefCnt    Use    Metric    Mask    MTU    Window    IRTT
t0    00000000    00000000    0001    0    0    0    00000080    0    0    0
d0    00000000    010200C0    0003    0    0    0    00000000    0    0    0
*    00060606    00000000    0201    0    0    0    00FFFFFF    0    0    0
*    00070606    00000000    0001    0    0    0    00FFFFFF    0    0    0
d0    00000707    010200C0    0003    0    0    0    0000FFFF    0    0    0
d0    00040808    00000000    0001    0    0    0    00FFFFFF    0    0    0
t0    01090909    00000000    0005    0    0    0    FFFFFFFF    0    0    0
t0    00000080    00000000    0001    0    0    0    00000080    0    0    0
wlp6s0    0001A8C0    00000000    0001    0    0    600    00FFFFFF    0    0    0
";
    /// The same for IPv6.
    const IPV6: &str = "\
26064700000100020000000000000003 80 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001       d0
26064700000100020000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00000001       d0
2a000001000000000000000000000000 20 00000000000000000000000000000000 00 20010db8000000000000000000000001 00000400 00000001 00000000 00000003       d0
2a000002000000000000000000000000 20 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00200200       lo
00000000000000000000000000000000 01 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00000001       d0
fe800000000000000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001       d0
80000000000000000000000000000000 01 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000001 00000000 00000001       d0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 20010db8000000000000000000000001 00000400 00000001 00000000 00000003       d0
00000000000000000000000000000001 80 00000000000000000000000000000000 00 00000000000000000000000000000000 00000000 00000001 00000000 80200001       lo
ff000000000000000000000000000000 08 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001       d0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000001 00000000 00200200       lo
";

    fn network(address: &str, mask: &str) -> Network {
        Network {
            address: address.parse().unwrap(),
            mask: mask.parse().unwrap(),
        }
    }

    fn read(text: &str) -> io::Result<Vec<u8>> {
        Ok(text.into())
    }

    #[test]
    fn addresses_that_are_not_public() {
        // The first and the last address of each range.
        for address in [
            "0.0.0.0",
            "0.255.255.255",
            "10.0.0.0",
            "10.255.255.255",
            "100.64.0.0",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.255",
            "169.254.0.0",
            "169.254.169.254",
            "169.254.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.0.0.0",
            "192.0.0.255",
            "192.0.2.0",
            "192.0.2.255",
            "192.88.99.0",
            "192.88.99.255",
            "192.168.0.0",
            "192.168.255.255",
            "198.18.0.0",
            "198.19.255.255",
            "198.51.100.0",
            "198.51.100.255",
            "203.0.113.0",
            "203.0.113.255",
            "224.0.0.0",
            "239.255.255.255",
            "240.0.0.0",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:1.1.1.1",
            "64:ff9b::7f00:1",
            "64:ff9b::101:101",
            "100::1",
            "1fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "2001::",
            "2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff",
            "2001:db8::",
            "2001:db8:ffff:ffff:ffff:ffff:ffff:ffff",
            "2002::",
            "2002:7f00:1::",
            "2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "3fff::",
            "3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff",
            "4000::",
            "fc00::1",
            "fd00::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ] {
            assert!(!is_public(address.parse().unwrap()), "{address}");
        }
        // Their neighbours.
        for address in [
            "1.0.0.0",
            "1.1.1.1",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "126.255.255.255",
            "128.0.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "191.255.255.255",
            "192.0.1.0",
            "192.0.3.0",
            "192.88.98.255",
            "192.88.100.0",
            "192.167.255.255",
            "192.169.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "198.51.99.255",
            "198.51.101.0",
            "203.0.112.255",
            "203.0.114.0",
            "223.255.255.255",
            "2000::",
            "2001:200::",
            "2001:db7:ffff:ffff:ffff:ffff:ffff:ffff",
            "2001:db9::",
            "2003::",
            "2606:4700::1111",
            "3ffe:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "3fff:1000::",
        ] {
            assert!(is_public(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn an_own_network_is_refused_even_if_it_is_public() {
        let networks = [
            network("1.2.3.4", "255.255.254.0"),
            network("2606:4700:1:2::3", "ffff:ffff:ffff:ffff::"),
        ];
        let allowed = |address: &str| may_reach(address.parse().unwrap(), &networks);

        for address in ["1.2.3.4", "1.2.2.0", "1.2.3.255", "2606:4700:1:2::3"] {
            assert!(!allowed(address), "{address}");
        }
        assert!(!allowed("2606:4700:1:2:ffff::"));
        assert!(!allowed("10.0.0.1"));
        for address in ["1.2.1.255", "1.2.4.0", "2606:4700:1:3::3"] {
            assert!(allowed(address), "{address}");
        }
    }

    #[test]
    fn this_computer_is_in_one_of_its_networks() {
        let found = own_networks().unwrap();

        assert!(found.contains(&network("127.0.0.1", "255.0.0.0")));
    }

    #[test]
    fn routes_without_a_gateway_lead_to_own_networks() {
        let ipv4 = [
            network("8.8.4.0", "255.255.255.0"),
            network("9.9.9.1", "255.255.255.255"),
            network("192.168.1.0", "255.255.255.0"),
        ];
        assert_eq!(ipv4_routes(IPV4).unwrap(), ipv4);
        let all = "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff";
        let ipv6 = [
            network("2606:4700:1:2::3", all),
            network("2606:4700:1:2::", "ffff:ffff:ffff:ffff::"),
            network("fe80::", "ffff:ffff:ffff:ffff::"),
            network("::1", all),
        ];
        assert_eq!(ipv6_routes(IPV6).unwrap(), ipv6);

        let networks = networks_of_routes(read(IPV4), read(IPV6)).unwrap();
        for address in ["8.8.4.5", "9.9.9.1", "2606:4700:1:2::99"] {
            let address = address.parse().unwrap();
            assert!(!may_reach(address, &networks), "{address}");
        }
        for address in [
            "1.1.1.1",
            "4.8.8.0",
            "7.7.7.7",
            "8.8.5.5",
            "9.9.9.2",
            "2606:4700:1:3::99",
            "2a00:1::1",
        ] {
            let address = address.parse().unwrap();
            assert!(may_reach(address, &networks), "{address}");
        }
    }

    #[test]
    fn a_route_counts_if_it_is_in_use_and_direct() {
        for flags in [0x1, 0x5, 0x8020_0001] {
            assert!(is_direct(flags), "{flags:x}");
        }
        // Down, with a gateway, and rejected.
        for flags in [0x0, 0x4, 0x3, 0x7, 0x201, 0x20_0200, 0x20_0201] {
            assert!(!is_direct(flags), "{flags:x}");
        }
    }

    #[test]
    fn only_short_routes_are_the_way_to_the_internet() {
        let titles = IPV4.lines().next().unwrap();
        let ipv4 = |mask| {
            let text = format!("{titles}\nt0 00000008 00000000 0001 0 0 0 {mask} 0 0 0\n");
            ipv4_routes(&text).unwrap().len()
        };
        assert_eq!(ipv4("000000FE"), 0);
        assert_eq!(ipv4("000000FF"), 1);
        let line = IPV6.lines().next().unwrap();
        let ipv6 = |length| {
            let text = line.replacen(" 80 ", &format!(" {length} "), 1);
            ipv6_routes(&text).unwrap().len()
        };
        assert_eq!(ipv6("0f"), 0);
        assert_eq!(ipv6("10"), 1);
    }

    #[test]
    fn routes_that_cannot_be_read_are_an_error() {
        let titles = IPV4.lines().next().unwrap();
        for text in [
            "",
            "\n",
            "8.8.4.0/24 dev d0 scope link\n",
            &IPV4.replacen("Mask", "MTU", 1),
            &IPV4.replacen("00040808", "8.8.4.0", 1),
            &IPV4.replacen("0201", "UG", 1),
            &format!("{titles}\nd0 00040808 00000000 0001\n"),
            &format!("{titles}\n\n"),
        ] {
            let error = networks_of_routes(read(text), read(IPV6)).err().unwrap();
            assert_eq!(error.to_string(), "cannot understand /proc/net/route");
        }
        for text in [
            "\n",
            &IPV6.replacen(" 80 ", " 81 ", 1),
            &IPV6.replacen("2606", "2606:", 1),
            &IPV6.replacen("00000001 ", "", 1),
        ] {
            let error = networks_of_routes(read(IPV4), read(text)).err().unwrap();
            assert_eq!(error.to_string(), "cannot understand /proc/net/ipv6_route");
        }

        let failed = |kind: ErrorKind| Err(kind.into());
        for kind in [ErrorKind::NotFound, ErrorKind::PermissionDenied] {
            assert!(networks_of_routes(failed(kind), read(IPV6)).is_err());
        }
        assert!(networks_of_routes(read(IPV4), failed(ErrorKind::PermissionDenied)).is_err());
        // Then IPv6 is switched off.
        let networks = networks_of_routes(read(IPV4), failed(ErrorKind::NotFound));
        assert_eq!(networks.unwrap().len(), 3);
    }
}
