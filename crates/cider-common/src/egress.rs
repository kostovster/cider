//! How every egress guard classes an outbound address.
//!
//! The settings write boundary, the webhook destination and the artwork proxy
//! each map an address's [`AddressClass`] to their own verdict; the classes,
//! and the v4-in-v6 fold they are judged after, are one fact here.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::Host;

/// The range an outbound address falls in. The ranges are disjoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressClass {
    /// `169.254.0.0/16` (cloud metadata included) and `fe80::/10`.
    LinkLocal,
    /// `0.0.0.0/8`, `255.255.255.255`, `224.0.0.0/4`, `::` and `ff00::/8`.
    Unroutable,
    /// `127.0.0.0/8` and `::1`.
    Loopback,
    /// RFC 1918, CGNAT `100.64.0.0/10` and ULA `fc00::/7`.
    Private,
    /// Every other address.
    Public,
}

impl AddressClass {
    /// The class of `ip`, judged after the v4-in-v6 fold.
    #[must_use]
    pub fn of(ip: IpAddr) -> Self {
        match judged_address(ip) {
            IpAddr::V4(v4) => Self::of_ipv4(v4),
            IpAddr::V6(v6) => Self::of_ipv6(v6),
        }
    }

    /// The class of a URL's `host` where its text alone tells it: an IP literal,
    /// or `localhost` and every name under it (RFC 6761), trailing dots and case
    /// aside. `None` for any other name, whose addresses only resolving tells.
    #[must_use]
    pub fn of_host(host: &Host<&str>) -> Option<Self> {
        const LOCALHOST_NAME: &str = "localhost";
        const LOCALHOST_SUFFIX: &str = ".localhost";
        match host {
            Host::Ipv4(v4) => Some(Self::of(IpAddr::V4(*v4))),
            Host::Ipv6(v6) => Some(Self::of(IpAddr::V6(*v6))),
            Host::Domain(name) => {
                let name = name.trim_end_matches('.').to_ascii_lowercase();
                (name == LOCALHOST_NAME || name.ends_with(LOCALHOST_SUFFIX))
                    .then_some(Self::Loopback)
            }
        }
    }

    /// Whether an address of this class is on this machine or a home network,
    /// the ones the operator's local-network switch admits.
    #[must_use]
    pub const fn is_local(self) -> bool {
        matches!(self, Self::Loopback | Self::Private)
    }

    const fn of_ipv4(addr: Ipv4Addr) -> Self {
        // The whole block, not just `0.0.0.0`: RFC 1122 reserves it for "this network" and several stacks route it to the local host.
        const THIS_NETWORK_FIRST_OCTET: u8 = 0;
        const CGNAT_FIRST_OCTET: u8 = 100;
        const CGNAT_SECOND_OCTET_MASK: u8 = 0b1100_0000;
        const CGNAT_SECOND_OCTET_PREFIX: u8 = 0b0100_0000;
        let [first, second, ..] = addr.octets();
        // `Ipv4Addr::is_private` leaves CGNAT out, but many networks route it internally (Tailscale hands out addresses from it).
        let cgnat = first == CGNAT_FIRST_OCTET
            && (second & CGNAT_SECOND_OCTET_MASK) == CGNAT_SECOND_OCTET_PREFIX;
        if addr.is_link_local() {
            Self::LinkLocal
        } else if addr.is_broadcast() || addr.is_multicast() || first == THIS_NETWORK_FIRST_OCTET {
            Self::Unroutable
        } else if addr.is_loopback() {
            Self::Loopback
        } else if addr.is_private() || cgnat {
            Self::Private
        } else {
            Self::Public
        }
    }

    const fn of_ipv6(addr: Ipv6Addr) -> Self {
        if addr.is_unicast_link_local() {
            Self::LinkLocal
        } else if addr.is_unspecified() || addr.is_multicast() {
            Self::Unroutable
        } else if addr.is_loopback() {
            Self::Loopback
        } else if addr.is_unique_local() {
            Self::Private
        } else {
            Self::Public
        }
    }
}

/// The address an egress guard judges `ip` as: the IPv4 address a v6 literal
/// merely wraps, else `ip` itself.
#[must_use]
pub fn judged_address(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => ipv4_within_ipv6(v6).map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

// The `::ffff:a.b.c.d` mapped and `::a.b.c.d` compatible forms (RFC 4291 §2.5.5.1) fold, so rewriting a v4 literal into either cannot bypass the v4 rules; `::` and `::1` stay v6, since folding them would read v6 loopback as `0.0.0.1` and refuse it always. Named residual: the fold is exactly what `Ipv6Addr::to_ipv4` recognises, so 6to4 (`2002::/16`), both NAT64 prefixes (`64:ff9b::/96`, `64:ff9b:1::/48`) and the IPv4-translated form (`::ffff:0:0:0/96`) stay public v6: reaching an internal host through one needs a translating gateway on the path, and folding them would refuse legitimate public traffic.
const fn ipv4_within_ipv6(addr: Ipv6Addr) -> Option<Ipv4Addr> {
    if addr.is_unspecified() || addr.is_loopback() {
        return None;
    }
    addr.to_ipv4()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use url::Url;

    use super::{AddressClass, ipv4_within_ipv6, judged_address};

    #[test]
    fn folds_only_what_to_ipv4_recognises() {
        const LOOPBACK: Ipv4Addr = Ipv4Addr::LOCALHOST;

        for (raw, expected) in [
            ("::ffff:127.0.0.1", Some(LOOPBACK)),
            ("::7f00:1", Some(LOOPBACK)),
            // v6 addresses in their own right, never read as 0.0.0.0 / 0.0.0.1.
            ("::", None),
            ("::1", None),
            ("2606:4700:4700::1111", None),
            // The named residual, pinned: each of these embeds a v4 address and
            // still classifies as ordinary public v6.
            ("2002:7f00:1::", None),     // 6to4
            ("64:ff9b::7f00:1", None),   // NAT64, well-known prefix
            ("64:ff9b:1::7f00:1", None), // NAT64, RFC 8215 local-use prefix
            ("::ffff:0:7f00:1", None),   // IPv4-translated
        ] {
            let addr: Ipv6Addr = raw.parse().expect("valid v6 literal");
            assert_eq!(expected, ipv4_within_ipv6(addr), "fold verdict for {raw}");
        }
    }

    #[test]
    fn the_class_of_each_range_boundary() {
        for (raw, expected) in [
            ("169.253.255.255", AddressClass::Public),
            ("169.254.0.0", AddressClass::LinkLocal),
            ("169.254.169.254", AddressClass::LinkLocal),
            ("169.254.255.255", AddressClass::LinkLocal),
            ("169.255.0.0", AddressClass::Public),
            ("0.0.0.0", AddressClass::Unroutable),
            ("0.255.255.255", AddressClass::Unroutable),
            ("1.0.0.0", AddressClass::Public),
            ("223.255.255.255", AddressClass::Public),
            ("224.0.0.1", AddressClass::Unroutable),
            ("239.255.255.255", AddressClass::Unroutable),
            ("240.0.0.0", AddressClass::Public),
            ("255.255.255.255", AddressClass::Unroutable),
            ("126.255.255.255", AddressClass::Public),
            ("127.0.0.0", AddressClass::Loopback),
            ("127.255.255.255", AddressClass::Loopback),
            ("128.0.0.0", AddressClass::Public),
            ("10.0.0.0", AddressClass::Private),
            ("172.16.0.0", AddressClass::Private),
            ("172.31.255.255", AddressClass::Private),
            ("192.168.255.255", AddressClass::Private),
            ("100.63.255.255", AddressClass::Public),
            ("100.64.0.0", AddressClass::Private),
            ("100.127.255.255", AddressClass::Private),
            ("100.128.0.0", AddressClass::Public),
            ("fe7f:ffff::", AddressClass::Public),
            ("fe80::", AddressClass::LinkLocal),
            ("febf:ffff::", AddressClass::LinkLocal),
            ("fec0::", AddressClass::Public),
            ("fbff:ffff::", AddressClass::Public),
            ("fc00::", AddressClass::Private),
            ("fdff::", AddressClass::Private),
            ("fe00::", AddressClass::Public),
            ("::", AddressClass::Unroutable),
            ("ff00::", AddressClass::Unroutable),
            ("::1", AddressClass::Loopback),
            ("2606:4700::1111", AddressClass::Public),
            ("::ffff:127.0.0.1", AddressClass::Loopback),
            ("::ffff:100.64.0.1", AddressClass::Private),
            ("::ffff:169.254.169.254", AddressClass::LinkLocal),
            ("::7f00:1", AddressClass::Loopback),
            ("::0.1.2.3", AddressClass::Unroutable),
            ("2002:7f00:1::", AddressClass::Public),
        ] {
            let ip: IpAddr = raw.parse().expect("valid ip literal");
            assert_eq!(expected, AddressClass::of(ip), "class of {raw}");
        }
    }

    #[test]
    fn a_host_s_text_tells_its_class_only_for_a_literal_or_localhost() {
        for (url, expected) in [
            ("http://10.0.0.5:8080/", Some(AddressClass::Private)),
            (
                "http://[::ffff:169.254.169.254]/",
                Some(AddressClass::LinkLocal),
            ),
            ("http://LocalHost../", Some(AddressClass::Loopback)),
            ("http://api.localhost/", Some(AddressClass::Loopback)),
            ("http://notlocalhost/", None),
            ("http://qbittorrent:8080/", None),
        ] {
            let url = Url::parse(url).expect("a test URL parses");
            let host = url.host().expect("the URL has a host");
            assert_eq!(expected, AddressClass::of_host(&host), "{url}");
        }
    }

    #[test]
    fn only_this_machine_and_the_home_network_are_local() {
        for (raw, expected) in [
            ("127.0.0.1", true),
            ("::1", true),
            ("::ffff:127.0.0.1", true),
            ("::7f00:1", true),
            ("10.0.0.5", true),
            ("172.16.0.1", true),
            ("192.168.1.20", true),
            ("100.64.0.1", true),
            ("fd00::1", true),
            ("::ffff:192.168.1.20", true),
            ("169.254.169.254", false),
            ("::ffff:169.254.169.254", false),
            ("::a9fe:a9fe", false),
            ("fe80::1", false),
            ("0.0.0.0", false),
            ("::", false),
            ("224.0.0.1", false),
            ("255.255.255.255", false),
            ("ff02::1", false),
            ("93.184.216.34", false),
            ("2606:4700::1111", false),
        ] {
            let ip: IpAddr = raw.parse().expect("valid ip literal");
            assert_eq!(expected, AddressClass::of(ip).is_local(), "{raw}");
        }
    }

    #[test]
    fn judged_address_names_the_folded_address() {
        for (raw, expected) in [
            ("::ffff:127.0.0.1", "127.0.0.1"),
            ("::7f00:1", "127.0.0.1"),
            ("::", "::"),
            ("::1", "::1"),
            ("2002:7f00:1::", "2002:7f00:1::"),
            ("10.0.0.1", "10.0.0.1"),
        ] {
            let ip: IpAddr = raw.parse().expect("valid ip literal");
            let expected: IpAddr = expected.parse().expect("valid ip literal");
            assert_eq!(expected, judged_address(ip), "judged address of {raw}");
        }
    }
}
