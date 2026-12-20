use std::net::Ipv4Addr;

// Only the Android intent-filter shape. The shared console checks query
// fields, resolves one existing host and verifies its pin before launching.
pub(super) fn link(url: &str, limit: usize) -> Option<Vec<u8>> {
    const PROGRAM: &[u8] = b"artemis-android\0";
    if url.len() > limit.saturating_sub(PROGRAM.len() + 1)
        || !url.is_ascii()
        || url
            .bytes()
            .any(|b| b <= b' ' || matches!(b, b'"' | b'#' | b'\\' | 127))
    {
        return None;
    }
    let query = url.strip_prefix("moonlightswitch://launch?")?;
    if query.is_empty() {
        return None;
    }
    Some([PROGRAM, url.as_bytes(), &[0]].concat())
}

pub(super) fn interface(address: &str, prefix: &str) -> Option<([u8; 4], [u8; 4])> {
    let ip = address.parse::<Ipv4Addr>().ok()?;
    let prefix = prefix.parse::<u8>().ok()?;
    if !(1..=30).contains(&prefix) || ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return None;
    }
    let mask = u32::MAX << (32 - prefix);
    let host = u32::from(ip) & !mask;
    (host != 0 && host != !mask).then_some((ip.octets(), mask.to_be_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_is_one_opaque_argument_including_escaped_characters() {
        let url = "moonlightswitch://launch?ip=desktop&appid=1&name=Foo%20Bar";
        let packed = format!("artemis-android\0{url}\0").into_bytes();
        assert_eq!(link(url, packed.len()), Some(packed.clone()));
        assert!(link(url, packed.len() - 1).is_none());
        for invalid in [
            "--home",
            "https://launch?appid=1",
            "moonlightswitch://launch@other?appid=1",
            "moonlightswitch://launch?",
            "moonlightswitch://launch?ip=x\0--home",
            "moonlightswitch://launch?ip=x --self-test",
            "moonlightswitch://launch?ip=x#fragment",
        ] {
            assert!(link(invalid, 8192).is_none(), "{invalid:?}");
        }
    }

    #[test]
    fn discovery_only_uses_an_assigned_ipv4_subnet() {
        assert_eq!(
            interface("192.168.1.31", "23"),
            Some(([192, 168, 7, 31], [255, 255, 254, 0]))
        );
        for (address, prefix) in [
            ("", ""),
            ("::1", "64"),
            ("127.0.0.1", "8"),
            ("10.0.0.255", "24"),
            ("10.0.0.0", "24"),
            ("10.0.0.1", "32"),
            ("10.0.0.1", "0"),
        ] {
            assert!(interface(address, prefix).is_none());
        }
    }
}
