//! View-model mapping: turns core state into the plain text and tone the screens show. No UI types, so it is unit-tested.
use crate::core::api::{Assignment, Station};
use crate::core::relay::{JobSummary, RelayStatus};
use crate::engine::model::{ConnectionType, PrinterState, WatchedPrinter};
use std::collections::BTreeMap;

/// 0 neutral, 1 good, 2 warning, 3 bad: the .slint side maps these to colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral = 0,
    Good = 1,
    Warn = 2,
    Bad = 3,
}

pub fn relay_label(s: &RelayStatus) -> (String, Tone) {
    match s {
        RelayStatus::Online => ("Online".into(), Tone::Good),
        RelayStatus::Connecting => ("Connecting...".into(), Tone::Warn),
        RelayStatus::Offline(why) if why.trim().is_empty() => ("Offline".into(), Tone::Bad),
        RelayStatus::Offline(why) => (format!("Offline: {}", why.trim()), Tone::Bad),
        RelayStatus::Replaced => ("Replaced by another computer".into(), Tone::Bad),
        RelayStatus::SignedOut => ("Signed out. Set this computer up again.".into(), Tone::Bad),
        RelayStatus::Stopped => ("Not running".into(), Tone::Neutral),
    }
}

/// True when only a fresh sign-in helps (the Home screen then offers "Set up again").
pub fn needs_setup_again(s: &RelayStatus) -> bool {
    matches!(s, RelayStatus::Replaced | RelayStatus::SignedOut)
}

pub fn printer_chip(s: Option<PrinterState>) -> (&'static str, Tone) {
    match s {
        Some(PrinterState::Ready) => ("Ready", Tone::Good),
        Some(PrinterState::PaperLow) => ("Paper low", Tone::Warn),
        Some(PrinterState::PaperOut) => ("Out of paper", Tone::Bad),
        Some(PrinterState::CoverOpen) => ("Cover open", Tone::Bad),
        Some(PrinterState::Error) => ("Error", Tone::Bad),
        Some(PrinterState::Offline) => ("Can't reach", Tone::Bad),
        Some(PrinterState::Unknown) | None => ("Unknown", Tone::Neutral),
    }
}

fn ago(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86_400),
    }
}

pub fn last_ticket_text(job: Option<&JobSummary>, now_unix: u64) -> String {
    let Some(j) = job else { return "No tickets printed yet.".into() };
    let when = ago(now_unix.saturating_sub(j.at_unix));
    if j.success {
        format!("Last ticket: order {} on {}, {when}", j.order_ref, j.station_name)
    } else {
        format!("Last ticket failed: order {} on {}, {when}. {}", j.order_ref, j.station_name, j.error.as_deref().unwrap_or(""))
            .trim_end()
            .to_string()
    }
}

/// The printer address line under a station name.
pub fn station_address(s: &Station) -> String {
    match s.connection_type.as_str() {
        "usb_driver" => format!("Windows printer: {}", s.target_address),
        "bluetooth_serial" => format!("Bluetooth: {}", s.target_address),
        _ if s.target_address.trim().is_empty() => "No printer set".into(),
        _ => format!("{}:{}", s.target_address, s.port.filter(|p| *p != 0).unwrap_or(9100)),
    }
}

/// A Home row: (id, name, address line, chip text, tone).
pub type HomeRow = (String, String, String, String, i32);

/// Home rows. Signed in: the server-fetched stations (active ones). Otherwise: what the relay was sent.
/// A relay entry without a name (older server) shows its address as the name.
pub fn home_rows(unlocked: Option<&[Station]>, watched: &[WatchedPrinter], printers: &BTreeMap<String, PrinterState>) -> Vec<HomeRow> {
    let from_watched: Vec<Station>;
    let stations = match unlocked {
        Some(s) => s,
        None => {
            from_watched = watched.iter().map(watched_station).collect();
            &from_watched
        }
    };
    stations
        .iter()
        .filter(|s| s.is_active)
        .map(|s| {
            let (chip, tone) = printer_chip(printers.get(&s.id).copied());
            let addr = station_address(s);
            let name = if s.name.is_empty() { addr.clone() } else { s.name.clone() };
            (s.id.clone(), name, addr, chip.to_string(), tone as i32)
        })
        .collect()
}

fn watched_station(w: &WatchedPrinter) -> Station {
    let ct = match w.connection_type {
        ConnectionType::NetworkIp => "network_ip",
        ConnectionType::NetworkHostname => "network_hostname",
        ConnectionType::UsbDriver => "usb_driver",
        ConnectionType::BluetoothSerial => "bluetooth_serial",
    };
    Station {
        id: w.station_id.clone(),
        name: w.name.clone().unwrap_or_default(),
        connection_type: ct.into(),
        target_address: w.target_address.clone(),
        port: w.port,
        mac_address: w.mac_address.clone(),
        paper_width: w.paper_width.clone().unwrap_or_else(|| "80mm".into()),
        is_default: w.is_default,
        is_active: true,
    }
}

// ---- printer editor ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Network,
    Usb,
    Bluetooth,
}

impl Kind {
    pub fn from_index(i: i32) -> Self {
        match i {
            1 => Self::Usb,
            2 => Self::Bluetooth,
            _ => Self::Network,
        }
    }
    pub fn of_station(connection_type: &str) -> Self {
        match connection_type {
            "usb_driver" => Self::Usb,
            "bluetooth_serial" => Self::Bluetooth,
            _ => Self::Network,
        }
    }
}

pub struct EditorInput<'a> {
    pub kind: Kind,
    pub ip: &'a str,
    pub port: &'a str,
    pub usb_printer: Option<&'a str>,
    pub com_port: &'a str,
    pub wide_paper: bool,
    /// MAC of the printer picked from "Find printers", with the IP it was found at.
    pub found: Option<(&'a str, &'a str)>,
    /// The station as saved now (its MAC survives when the IP is unchanged).
    pub current: Option<&'a Station>,
}

/// Validates the editor fields and builds what `controller.assign_printer` saves.
pub fn build_assignment(i: &EditorInput) -> Result<Assignment, String> {
    let paper_width = if i.wide_paper { "80mm" } else { "58mm" }.to_string();
    match i.kind {
        Kind::Network => {
            let ip = i.ip.trim();
            if ip.is_empty() || ip.contains(char::is_whitespace) {
                return Err("Type the printer's IP address, for example 192.168.1.50, or use Find printers.".into());
            }
            let port: u16 = match i.port.trim() {
                "" => 9100,
                p => p.parse().ok().filter(|p| *p != 0).ok_or("The port is a number from 1 to 65535. Most printers use 9100.")?,
            };
            let mac = i
                .found
                .filter(|(_, fip)| *fip == ip)
                .map(|(m, _)| m.to_string())
                .or_else(|| i.current.filter(|s| s.target_address == ip).and_then(|s| s.mac_address.clone()))
                .filter(|m| !m.is_empty());
            Ok(Assignment { connection_type: "network_ip".into(), target_address: ip.into(), port, mac_address: mac, paper_width })
        }
        Kind::Usb => {
            let name = i.usb_printer.map(str::trim).filter(|n| !n.is_empty()).ok_or("Choose a printer from the list. Install the printer in Windows first if it isn't there.")?;
            Ok(Assignment { connection_type: "usb_driver".into(), target_address: name.into(), port: 0, mac_address: None, paper_width })
        }
        Kind::Bluetooth => {
            let com = i.com_port.trim().to_uppercase();
            let digits = com.strip_prefix("COM").unwrap_or("");
            if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
                return Err("Type the Bluetooth COM port, for example COM5 (see Windows Bluetooth settings).".into());
            }
            Ok(Assignment { connection_type: "bluetooth_serial".into(), target_address: com, port: 0, mac_address: None, paper_width })
        }
    }
}

// ---- process ----

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Args {
    /// Started by Windows at login: stay in the tray.
    pub background: bool,
}

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Args {
    Args { background: args.into_iter().any(|a| a == "--background") }
}

/// The PC's name, the default for "this computer" on the branch screen.
pub fn default_device_name() -> String {
    std::env::var("COMPUTERNAME").ok().map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| "Counter PC".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn station(ct: &str, addr: &str, port: Option<u16>, mac: Option<&str>) -> Station {
        Station { id: "s".into(), name: "Kitchen".into(), connection_type: ct.into(), target_address: addr.into(), port, mac_address: mac.map(Into::into), paper_width: "80mm".into(), is_default: false, is_active: true }
    }

    fn input<'a>(kind: Kind) -> EditorInput<'a> {
        EditorInput { kind, ip: "", port: "", usb_printer: None, com_port: "", wide_paper: true, found: None, current: None }
    }

    #[test]
    fn status_text_and_tone() {
        assert_eq!(relay_label(&RelayStatus::Online), ("Online".to_string(), Tone::Good));
        assert_eq!(relay_label(&RelayStatus::Offline("Can't connect".into())).0, "Offline: Can't connect");
        assert_eq!(relay_label(&RelayStatus::Offline(" ".into())).0, "Offline");
        assert_eq!(relay_label(&RelayStatus::Replaced).0, "Replaced by another computer");
        assert!(needs_setup_again(&RelayStatus::SignedOut) && needs_setup_again(&RelayStatus::Replaced));
        assert!(!needs_setup_again(&RelayStatus::Online));
    }

    #[test]
    fn every_printer_state_has_a_chip() {
        assert_eq!(printer_chip(Some(PrinterState::PaperLow)), ("Paper low", Tone::Warn));
        assert_eq!(printer_chip(Some(PrinterState::PaperOut)).0, "Out of paper");
        assert_eq!(printer_chip(Some(PrinterState::CoverOpen)).0, "Cover open");
        assert_eq!(printer_chip(Some(PrinterState::Offline)).0, "Can't reach");
        assert_eq!(printer_chip(Some(PrinterState::Error)).1, Tone::Bad);
        assert_eq!(printer_chip(None), ("Unknown", Tone::Neutral));
    }

    #[test]
    fn last_ticket_wording() {
        assert_eq!(last_ticket_text(None, 0), "No tickets printed yet.");
        let mut j = JobSummary { job_id: "j".into(), station_id: "s".into(), station_name: "Bar".into(), order_ref: "ab12cd34".into(), success: true, error: None, at_unix: 1000 };
        assert_eq!(last_ticket_text(Some(&j), 1030), "Last ticket: order ab12cd34 on Bar, just now");
        assert_eq!(last_ticket_text(Some(&j), 1000 + 5 * 60), "Last ticket: order ab12cd34 on Bar, 5 min ago");
        j.success = false;
        j.error = Some("Printer offline".into());
        assert!(last_ticket_text(Some(&j), 1000 + 7200).ends_with("2 h ago. Printer offline"));
    }

    #[test]
    fn address_lines() {
        assert_eq!(station_address(&station("network_ip", "10.0.0.5", None, None)), "10.0.0.5:9100");
        assert_eq!(station_address(&station("network_ip", "10.0.0.5", Some(9101), None)), "10.0.0.5:9101");
        assert_eq!(station_address(&station("usb_driver", "EPSON TM", None, None)), "Windows printer: EPSON TM");
        assert_eq!(station_address(&station("bluetooth_serial", "COM5", None, None)), "Bluetooth: COM5");
        assert_eq!(station_address(&station("network_ip", "", None, None)), "No printer set");
    }

    #[test]
    fn home_rows_from_relay_list_without_sign_in() {
        let w: Vec<WatchedPrinter> = serde_json::from_value(serde_json::json!([
            {"stationId":"s1","name":"Main Kitchen","paperWidth":"80mm","isDefault":true,"connectionType":"network_ip","targetAddress":"192.168.1.200","port":9100,"macAddress":null},
            {"stationId":"s2","connectionType":"bluetooth_serial","targetAddress":"COM5"}
        ]))
        .unwrap();
        let mut printers = BTreeMap::new();
        printers.insert("s1".to_string(), PrinterState::Ready);
        let rows = home_rows(None, &w, &printers);
        assert_eq!(rows[0], ("s1".into(), "Main Kitchen".into(), "192.168.1.200:9100".into(), "Ready".into(), Tone::Good as i32));
        // old payload without a name: the address stands in
        assert_eq!((rows[1].1.as_str(), rows[1].2.as_str(), rows[1].3.as_str()), ("Bluetooth: COM5", "Bluetooth: COM5", "Unknown"));
        // signed in: the server list wins, inactive ones stay hidden
        let mut off = station("network_ip", "10.0.0.9", None, None);
        off.is_active = false;
        let signed = [station("usb_driver", "EPSON", None, None), off];
        let rows = home_rows(Some(&signed), &w, &printers);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, "Kitchen");
    }

    #[test]
    fn network_assignment_rules() {
        let mut i = input(Kind::Network);
        assert!(build_assignment(&i).is_err());
        i.ip = " 192.168.1.50 ";
        let a = build_assignment(&i).unwrap();
        assert_eq!((a.target_address.as_str(), a.port, a.paper_width.as_str(), a.mac_address.clone()), ("192.168.1.50", 9100, "80mm", None));
        i.port = "70000";
        assert!(build_assignment(&i).is_err());
        i.port = "9101";
        i.wide_paper = false;
        let a = build_assignment(&i).unwrap();
        assert_eq!((a.port, a.paper_width.as_str()), (9101, "58mm"));
    }

    #[test]
    fn mac_follows_the_ip_it_belongs_to() {
        let cur = station("network_ip", "192.168.1.50", None, Some("AA:BB:CC:DD:EE:FF"));
        let mut i = input(Kind::Network);
        i.ip = "192.168.1.50";
        i.current = Some(&cur);
        assert_eq!(build_assignment(&i).unwrap().mac_address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        i.ip = "192.168.1.51"; // typed a different IP: the old MAC would mis-heal it
        assert_eq!(build_assignment(&i).unwrap().mac_address, None);
        i.found = Some(("11:22:33:44:55:66", "192.168.1.51"));
        assert_eq!(build_assignment(&i).unwrap().mac_address.as_deref(), Some("11:22:33:44:55:66"));
    }

    #[test]
    fn usb_and_bluetooth_assignments() {
        let mut i = input(Kind::Usb);
        assert!(build_assignment(&i).is_err());
        i.usb_printer = Some("EPSON TM-T20");
        assert_eq!(build_assignment(&i).unwrap().connection_type, "usb_driver");
        let mut b = input(Kind::Bluetooth);
        b.com_port = "com7";
        assert_eq!(build_assignment(&b).unwrap().target_address, "COM7");
        b.com_port = "7";
        assert!(build_assignment(&b).is_err());
    }

    #[test]
    fn background_flag() {
        assert!(parse_args(["app.exe".to_string(), "--background".to_string()]).background);
        assert!(!parse_args(["app.exe".to_string()]).background);
        assert_eq!(Kind::from_index(2), Kind::Bluetooth);
        assert_eq!(Kind::of_station("usb_driver"), Kind::Usb);
    }
}
