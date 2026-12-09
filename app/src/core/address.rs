//! The ReQue address the user types: https anywhere, http only on this computer or the shop's own LAN
//! (so a password never crosses the internet unencrypted). Result is `scheme://host[:port]`, nothing else.
use super::{CoreError, ErrorKind};
use reqwest::Url;
use std::net::{Ipv4Addr, Ipv6Addr};

fn err(msg: &str) -> CoreError {
    CoreError::new(ErrorKind::Address, msg)
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() // 10/8, 172.16/12, 192.168/16
}

pub fn normalize_address(input: &str) -> Result<String, CoreError> {
    let typed = input.trim();
    if typed.is_empty() {
        return Err(err("Type your ReQue address, for example reque.cloud."));
    }
    let with_scheme = if typed.contains("://") { typed.to_string() } else { format!("https://{typed}") };
    let url = Url::parse(&with_scheme).map_err(|_| err("That doesn't look like a web address. Copy it from your browser's address bar."))?;
    let host = url.host_str().ok_or_else(|| err("That doesn't look like a web address. Copy it from your browser's address bar."))?;
    match url.scheme() {
        "https" => {}
        "http" => {
            let bare = host.trim_start_matches('[').trim_end_matches(']');
            let local = host.eq_ignore_ascii_case("localhost")
                || bare.parse::<Ipv4Addr>().is_ok_and(is_private_v4)
                || bare.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback());
            if !local {
                return Err(err("Plain http:// is only allowed for this computer or a shop network address (like 192.168.1.10). Use https:// for anything on the internet."));
            }
        }
        _ => return Err(err("The address must start with https:// (or http:// for a computer on your shop network).")),
    }
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    Ok(format!("{}://{}{}", url.scheme(), host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> String {
        normalize_address(s).unwrap()
    }

    #[test]
    fn adds_https_and_strips_path() {
        assert_eq!(ok("reque.cloud"), "https://reque.cloud");
        assert_eq!(ok("  https://App.Reque.cloud/admin/x?y=1#z "), "https://app.reque.cloud");
        assert_eq!(ok("https://reque.cloud/"), "https://reque.cloud");
        assert_eq!(ok("https://reque.cloud:8443/a"), "https://reque.cloud:8443");
    }

    #[test]
    fn http_only_on_local_networks() {
        for good in ["http://localhost:3000", "http://127.0.0.1:3000", "http://[::1]:3000", "http://10.1.2.3", "http://172.16.0.5:3000", "http://172.31.255.1", "http://192.168.1.10:3000/"] {
            assert!(normalize_address(good).unwrap().starts_with("http://"), "{good}");
        }
        for bad in ["http://example.com", "http://172.32.0.1", "http://172.15.0.1", "http://8.8.8.8", "http://192.169.1.1", "http://localhost.evil.com"] {
            assert!(normalize_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_junk() {
        for bad in ["", "   ", "ftp://reque.cloud", "http://", "https://"] {
            assert!(normalize_address(bad).is_err(), "{bad:?}");
        }
        assert_eq!(ok("http://localhost:3000"), "http://localhost:3000");
        assert_eq!(ok("http://[::1]:3000"), "http://[::1]:3000");
    }
}
