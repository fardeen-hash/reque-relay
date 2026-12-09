//! Runs a print job (port of `dispatchRelayJob`) and the health check (`checkPrinters`), both with MAC auto-heal.
use super::model::{ConnectionType, PrinterState, RelayPrintJob, WatchedPrinter};
use super::net_print::{send_escpos_over_tcp, DEFAULT_TIMEOUT_MS};
use super::scanner::{find_printer_by_mac, normalize_mac};
use super::status::query_status_over_tcp;
use super::winprint;
use anyhow::{anyhow, Result};
use base64::Engine;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::task::JoinSet;

const STATUS_TIMEOUT_MS: u64 = 2500;

/// MAC -> last known working IP (in memory only).
#[derive(Debug, Default, Clone)]
pub struct IpCache(HashMap<String, String>);

impl IpCache {
    pub fn get(&self, mac: &str) -> Option<&str> {
        self.0.get(&normalize_mac(mac)).map(String::as_str)
    }
    pub fn set(&mut self, mac: &str, ip: &str) {
        self.0.insert(normalize_mac(mac), ip.to_string());
    }
    /// Address to use now: the healed IP if we know one, else what the server says.
    pub fn resolve(&self, mac: Option<&str>, address: &str) -> String {
        mac.and_then(|m| self.get(m)).unwrap_or(address).to_string()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DispatchResult {
    pub success: bool,
    pub error: Option<String>,
    /// (stationId, newIp) when the printer had moved and we found it: B2 emits `printer-moved`.
    pub healed_ip: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StationHealth {
    pub station_id: String,
    pub state: PrinterState,
    pub healed_ip: Option<String>,
}

/// One FIFO lane per printer so tickets and status checks never collide on a printer's port,
/// with a 120 ms gap after each (thermal printers need time to cut).
#[derive(Debug, Default, Clone)]
pub struct PrintQueues(Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>);

impl PrintQueues {
    pub async fn run<T>(&self, key: &str, task: impl std::future::Future<Output = T>) -> T {
        let lane = self.0.lock().await.entry(key.to_string()).or_default().clone();
        let _turn = lane.lock().await; // tokio's mutex is fair, so waiters go in arrival order
        let out = task.await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        out
    }
}

/// Queue key for a job or watched printer, same shape as Node (`type:address:port`).
pub fn queue_key(ct: ConnectionType, address: &str, port: u16) -> String {
    format!("{}:{address}:{port}", serde_json::to_value(ct).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| anyhow!("print task failed: {e}"))?
}

/// Sends one KOT. On a TCP failure with a known MAC, looks for the printer's new IP, retries there and reports it.
pub async fn dispatch_job(job: &RelayPrintJob, cache: &mut IpCache) -> DispatchResult {
    let mut healed = None;
    match dispatch_inner(job, cache, &mut healed).await {
        Ok(()) => DispatchResult { success: true, error: None, healed_ip: healed },
        Err(e) => DispatchResult { success: false, error: Some(e.to_string()), healed_ip: healed },
    }
}

async fn dispatch_inner(job: &RelayPrintJob, cache: &mut IpCache, healed: &mut Option<(String, String)>) -> Result<()> {
    let data = base64::engine::general_purpose::STANDARD.decode(job.escpos_base64.trim()).map_err(|e| anyhow!("Bad ticket data: {e}"))?;
    let target = cache.resolve(job.mac_address.as_deref(), &job.target_address);
    let port = job.port_or_default();
    match job.connection_type {
        ConnectionType::NetworkIp | ConnectionType::NetworkHostname => {
            let Err(tcp_err) = send_escpos_over_tcp(&target, port, &data, DEFAULT_TIMEOUT_MS).await else { return Ok(()) };
            if let Some(mac) = job.mac_address.as_deref().filter(|m| !m.is_empty()) {
                if let Some(new_ip) = find_printer_by_mac(mac, port).await.filter(|ip| *ip != target) {
                    cache.set(mac, &new_ip);
                    *healed = Some((job.station_id.clone(), new_ip.clone()));
                    return send_escpos_over_tcp(&new_ip, port, &data, DEFAULT_TIMEOUT_MS).await;
                }
            }
            Err(tcp_err)
        }
        ConnectionType::UsbDriver => blocking(move || winprint::send_raw_to_printer(&target, &data)).await,
        ConnectionType::BluetoothSerial => blocking(move || winprint::send_to_com_port(&target, &data)).await,
    }
}

/// Status to report right after a job: network printers are asked, USB/Bluetooth only know the print result.
pub async fn status_after_job(job: &RelayPrintJob, success: bool, cache: &IpCache) -> PrinterState {
    if job.connection_type.is_network() {
        if !success {
            return PrinterState::Offline;
        }
        let target = cache.resolve(job.mac_address.as_deref(), &job.target_address);
        query_status_over_tcp(&target, job.port_or_default(), STATUS_TIMEOUT_MS).await
    } else if success {
        PrinterState::Ready
    } else {
        PrinterState::Error
    }
}

/// The 1-minute health check. Only network printers are asked (USB/Bluetooth have no status channel).
/// An unreachable printer with a known MAC is searched for on the network; if found, the new IP is cached and returned.
pub async fn check_printers(watched: &[WatchedPrinter], cache: &mut IpCache, queues: &PrintQueues) -> Vec<StationHealth> {
    let mut set = JoinSet::new();
    for (i, p) in watched.iter().enumerate().filter(|(_, p)| p.connection_type.is_network()) {
        let port = p.port.filter(|&x| x != 0).unwrap_or(9100);
        let target = cache.resolve(p.mac_address.as_deref(), &p.target_address);
        let key = queue_key(p.connection_type, &p.target_address, port);
        let queues = queues.clone();
        set.spawn(async move {
            let state = queues.run(&key, query_status_over_tcp(&target, port, STATUS_TIMEOUT_MS)).await;
            (i, target, port, state)
        });
    }
    let mut results = Vec::new();
    while let Some(Ok(r)) = set.join_next().await {
        results.push(r);
    }
    results.sort_by_key(|r| r.0);

    let mut out = Vec::new();
    for (i, target, port, mut state) in results {
        let p = &watched[i];
        let mut healed_ip = None;
        if state == PrinterState::Offline {
            if let Some(mac) = p.mac_address.as_deref().filter(|m| !m.is_empty()) {
                if let Some(new_ip) = find_printer_by_mac(mac, port).await.filter(|ip| *ip != target) {
                    cache.set(mac, &new_ip);
                    state = query_status_over_tcp(&new_ip, port, STATUS_TIMEOUT_MS).await;
                    healed_ip = Some(new_ip);
                }
            }
        }
        out.push(StationHealth { station_id: p.station_id.clone(), state, healed_ip });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    fn job(ct: ConnectionType, addr: &str, port: u16, mac: Option<&str>) -> RelayPrintJob {
        serde_json::from_value(serde_json::json!({
            "jobId": "j", "orderId": "o1234567890", "branchId": "b", "stationId": "st1", "stationName": "Kitchen",
            "connectionType": ct, "targetAddress": addr, "port": port, "macAddress": mac,
            "escposBase64": "G0BoaQ==", "createdAt": ""
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn prints_over_tcp_without_healing() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut v = Vec::new();
            s.read_to_end(&mut v).await.unwrap();
            v
        });
        let r = dispatch_job(&job(ConnectionType::NetworkIp, "127.0.0.1", port, None), &mut IpCache::default()).await;
        assert_eq!(r, DispatchResult { success: true, error: None, healed_ip: None });
        assert_eq!(srv.await.unwrap(), b"\x1b@hi");
    }

    #[tokio::test]
    async fn failure_without_mac_reports_the_error() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let r = dispatch_job(&job(ConnectionType::NetworkIp, "127.0.0.1", port, None), &mut IpCache::default()).await;
        assert!(!r.success && r.error.is_some() && r.healed_ip.is_none());
    }

    #[tokio::test]
    async fn bad_base64_fails_cleanly() {
        let mut j = job(ConnectionType::NetworkIp, "127.0.0.1", 9100, None);
        j.escpos_base64 = "!!!".into();
        assert!(!dispatch_job(&j, &mut IpCache::default()).await.success);
    }

    #[test]
    fn cache_prefers_healed_ip_and_normalizes_macs() {
        let mut c = IpCache::default();
        assert_eq!(c.resolve(Some("AA-BB-CC-DD-EE-FF"), "10.0.0.5"), "10.0.0.5");
        c.set("aa:bb:cc:dd:ee:ff", "10.0.0.9");
        assert_eq!(c.resolve(Some("AA-BB-CC-DD-EE-FF"), "10.0.0.5"), "10.0.0.9");
        assert_eq!(c.resolve(None, "10.0.0.5"), "10.0.0.5");
    }

    #[test]
    fn queue_key_matches_node_shape() {
        assert_eq!(queue_key(ConnectionType::NetworkIp, "1.2.3.4", 9100), "network_ip:1.2.3.4:9100");
    }

    #[tokio::test]
    async fn check_printers_skips_usb_and_reports_offline() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let w: Vec<WatchedPrinter> = serde_json::from_value(serde_json::json!([
            {"stationId":"a","connectionType":"usb_driver","targetAddress":"X","port":null},
            {"stationId":"b","connectionType":"network_ip","targetAddress":"127.0.0.1","port":port}
        ]))
        .unwrap();
        let r = check_printers(&w, &mut IpCache::default(), &PrintQueues::default()).await;
        assert_eq!(r, vec![StationHealth { station_id: "b".into(), state: PrinterState::Offline, healed_ip: None }]);
    }
}
