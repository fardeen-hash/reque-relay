//! Local printer discovery (port of src/scanner.ts): subnet list, port-9100 probe, ARP table, find by MAC.
use super::model::DiscoveredPrinter;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::timeout;

/// "AA-BB-.." / "aa:bb:.." -> lowercase colon form, like the Node code.
pub fn normalize_mac(mac: &str) -> String {
    mac.trim().replace('-', ":").to_lowercase()
}

/// "192.168.1.45" -> "192.168.1"
fn subnet_of(ip: &str) -> Option<String> {
    let p: Vec<&str> = ip.split('.').collect();
    (p.len() == 4).then(|| format!("{}.{}.{}", p[0], p[1], p[2]))
}

/// Active IPv4 /24 prefixes (loopback excluded); falls back to 192.168.1 like Node.
pub fn get_local_subnets() -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out: Vec<String> = local_ipv4s()
        .iter()
        .filter(|ip| !ip.starts_with("127.") && *ip != "0.0.0.0")
        .filter_map(|ip| subnet_of(ip))
        .filter(|s| seen.insert(s.clone()))
        .collect();
    if out.is_empty() {
        out.push("192.168.1".into());
    }
    out
}

/// Probe one ip:port with a short timeout. Returns (open, elapsed ms).
pub async fn probe_port(ip: &str, port: u16, timeout_ms: u64) -> (bool, u64) {
    let start = Instant::now();
    let ok = matches!(timeout(Duration::from_millis(timeout_ms), TcpStream::connect((ip, port))).await, Ok(Ok(_)));
    (ok, start.elapsed().as_millis() as u64)
}

/// IP -> MAC from the OS neighbour table.
pub async fn get_arp_table() -> HashMap<String, String> {
    tokio::task::spawn_blocking(arp_entries).await.unwrap_or_default()
}

/// Scan /24 subnets for printers on `port` in batches of 40 hosts.
pub async fn scan_subnet_for_printers(subnet_prefix: Option<&str>, port: u16) -> Vec<DiscoveredPrinter> {
    let subnets = subnet_prefix.map(|s| vec![s.to_string()]).unwrap_or_else(get_local_subnets);
    let arp = get_arp_table().await;
    let mut found = Vec::new();
    for subnet in subnets {
        let ips: Vec<String> = (1..=254).map(|i| format!("{subnet}.{i}")).collect();
        for batch in ips.chunks(40) {
            let mut set = JoinSet::new();
            for ip in batch {
                let ip = ip.clone();
                set.spawn(async move {
                    let (open, ms) = probe_port(&ip, port, 350).await;
                    (ip, open, ms)
                });
            }
            let mut batch_found = Vec::new();
            while let Some(Ok((ip, open, ms))) = set.join_next().await {
                if open {
                    batch_found.push(DiscoveredPrinter { mac: arp.get(&ip).cloned(), ip, port, hostname: None, response_time_ms: ms });
                }
            }
            batch_found.sort_by(|a, b| a.ip.cmp(&b.ip));
            found.extend(batch_found);
        }
    }
    found
}

/// Current IP of the printer with this MAC (scan, then a fresh ARP read), or None. Used for auto-heal.
pub async fn find_printer_by_mac(mac: &str, port: u16) -> Option<String> {
    let target = normalize_mac(mac);
    for p in scan_subnet_for_printers(None, port).await {
        if p.mac.as_deref().map(normalize_mac).as_deref() == Some(target.as_str()) {
            return Some(p.ip);
        }
    }
    for (ip, m) in get_arp_table().await {
        if m == target && probe_port(&ip, port, 350).await.0 {
            return Some(ip);
        }
    }
    None
}

#[cfg(windows)]
fn local_ipv4s() -> Vec<String> {
    use windows::Win32::NetworkManagement::IpHelper::{GetIpAddrTable, MIB_IPADDRTABLE};
    let mut size = 0u32;
    // First call only reports the needed size.
    unsafe { GetIpAddrTable(None, &mut size, false) };
    if size == 0 {
        return vec![];
    }
    let mut buf = vec![0u64; (size as usize).div_ceil(8)]; // u64 keeps the table aligned
    let table = buf.as_mut_ptr() as *mut MIB_IPADDRTABLE;
    if unsafe { GetIpAddrTable(Some(table), &mut size, false) } != 0 {
        return vec![];
    }
    unsafe {
        let n = (*table).dwNumEntries as usize;
        let rows = std::slice::from_raw_parts((*table).table.as_ptr(), n);
        rows.iter().map(|r| std::net::Ipv4Addr::from(r.dwAddr.to_le_bytes()).to_string()).collect()
    }
}

#[cfg(not(windows))]
fn local_ipv4s() -> Vec<String> {
    vec![]
}

#[cfg(windows)]
fn arp_entries() -> HashMap<String, String> {
    use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIpNetTable2, MIB_IPNET_TABLE2};
    use windows::Win32::Networking::WinSock::AF_INET;
    let mut map = HashMap::new();
    let mut table: *mut MIB_IPNET_TABLE2 = std::ptr::null_mut();
    if unsafe { GetIpNetTable2(AF_INET, &mut table) }.0 != 0 || table.is_null() {
        return map;
    }
    unsafe {
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        for r in rows {
            // State 0 = unreachable, 1 = incomplete: no usable MAC.
            if r.PhysicalAddressLength != 6 || r.State.0 < 2 {
                continue;
            }
            let m = &r.PhysicalAddress[..6];
            if m.iter().all(|&b| b == 0xff) {
                continue;
            }
            let ip = std::net::Ipv4Addr::from(r.Address.Ipv4.sin_addr.S_un.S_addr.to_le_bytes()).to_string();
            map.insert(ip, m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"));
        }
        FreeMibTable(table as *const _);
    }
    map
}

#[cfg(not(windows))]
fn arp_entries() -> HashMap<String, String> {
    HashMap::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_local_subnets_or_provides_a_safe_fallback() {
        let s = get_local_subnets();
        assert!(!s.is_empty());
        let parts: Vec<&str> = s[0].split('.').collect();
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.parse::<u8>().is_ok()));
    }

    #[tokio::test]
    async fn probes_an_unused_ip_and_returns_closed_within_timeout() {
        // 192.0.2.1 is TEST-NET-1, guaranteed unreachable
        let (open, _ms) = probe_port("192.0.2.1", 9100, 150).await;
        assert!(!open);
    }

    #[tokio::test]
    async fn probes_an_open_loopback_port() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(probe_port("127.0.0.1", port, 500).await.0);
    }

    #[test]
    fn normalizes_macs() {
        assert_eq!(normalize_mac("AA-BB-CC-DD-EE-FF"), "aa:bb:cc:dd:ee:ff");
        assert_eq!(normalize_mac("aa:BB:cc:dd:ee:ff"), "aa:bb:cc:dd:ee:ff");
    }

    #[tokio::test]
    async fn reads_arp_table_and_local_ips() {
        let arp = get_arp_table().await;
        println!("arp: {arp:?} ips: {:?}", local_ipv4s());
        assert!(arp.keys().all(|k| k.parse::<std::net::Ipv4Addr>().is_ok()));
    }

    #[test]
    fn subnet_prefix() {
        assert_eq!(subnet_of("192.168.1.45").as_deref(), Some("192.168.1"));
        assert_eq!(subnet_of("nope"), None);
    }
}
