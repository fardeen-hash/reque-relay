//! Wire types exactly as the server sends them (camelCase JSON), see `RelayPrintJob` in src/index.ts.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionType {
    NetworkIp,
    NetworkHostname,
    UsbDriver,
    BluetoothSerial,
}

impl ConnectionType {
    pub fn is_network(self) -> bool {
        matches!(self, Self::NetworkIp | Self::NetworkHostname)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintItem {
    pub name: String,
    pub quantity: u32,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayPrintJob {
    pub job_id: String,
    pub order_id: String,
    pub branch_id: String,
    pub station_id: String,
    pub station_name: String,
    pub connection_type: ConnectionType,
    pub target_address: String,
    /// 0 / missing means 9100.
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub mac_address: Option<String>,
    /// "80mm" | "58mm"
    #[serde(default)]
    pub paper_width: String,
    #[serde(default)]
    pub table_label: String,
    #[serde(default)]
    pub order_notes: Option<String>,
    #[serde(default)]
    pub items: Vec<PrintItem>,
    #[serde(default)]
    pub raw_text: String,
    pub escpos_base64: String,
    #[serde(default)]
    pub created_at: String,
}

impl RelayPrintJob {
    pub fn port_or_default(&self) -> u16 {
        if self.port == 0 { 9100 } else { self.port }
    }
}

/// A printer the server asks us to watch (`printer-health-request` payload).
/// The server sends every active station, so this is also the Home list when nobody is signed in.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedPrinter {
    pub station_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub paper_width: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    pub connection_type: ConnectionType,
    pub target_address: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub mac_address: Option<String>,
}

/// Strings are exactly what the server accepts (`PRINTER_STATES` in server/socket.ts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrinterState {
    Ready,
    PaperLow,
    PaperOut,
    CoverOpen,
    Error,
    /// Not reachable on the network.
    Offline,
    /// Reachable but doesn't answer status requests.
    Unknown,
}

/// One printer found by a subnet scan (`scan-printers-response` item).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredPrinter {
    pub ip: String,
    pub port: u16,
    pub mac: Option<String>,
    pub hostname: Option<String>,
    pub response_time_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_server_job_and_serializes_states() {
        let j: RelayPrintJob = serde_json::from_str(
            r#"{"jobId":"j","orderId":"o","branchId":"b","stationId":"s","stationName":"Kitchen","connectionType":"network_ip",
            "targetAddress":"10.0.0.5","port":9100,"macAddress":null,"paperWidth":"80mm","tableLabel":"T1","items":[{"name":"x","quantity":2}],
            "rawText":"","escposBase64":"AA==","createdAt":"now"}"#,
        )
        .unwrap();
        assert_eq!(j.connection_type, ConnectionType::NetworkIp);
        assert_eq!(j.port_or_default(), 9100);
        assert_eq!(serde_json::to_string(&PrinterState::PaperLow).unwrap(), "\"paper_low\"");
        assert_eq!(serde_json::to_string(&PrinterState::CoverOpen).unwrap(), "\"cover_open\"");
    }
}
