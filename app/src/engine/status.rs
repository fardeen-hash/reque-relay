//! Printer health from the ESC/POS real-time status bytes (port of src/status.ts).
use super::model::PrinterState;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

/// Every real-time status byte has bits 1 and 4 set and bits 0 and 7 clear.
fn is_status_byte(b: u8) -> bool {
    b & 0x93 == 0x12
}

/// Reads the replies to DLE EOT 1 (printer), 2 (offline cause) and 4 (paper roll sensor).
/// Anything that isn't three valid status bytes is `Unknown`.
pub fn parse_status(bytes: &[u8]) -> PrinterState {
    if bytes.len() < 3 || !bytes[..3].iter().all(|&b| is_status_byte(b)) {
        return PrinterState::Unknown;
    }
    let (printer, offline, paper) = (bytes[0], bytes[1], bytes[2]);
    if paper & 0x60 != 0 || offline & 0x20 != 0 {
        PrinterState::PaperOut
    } else if offline & 0x04 != 0 {
        PrinterState::CoverOpen
    } else if offline & 0x40 != 0 || printer & 0x08 != 0 {
        PrinterState::Error
    } else if paper & 0x0c != 0 {
        PrinterState::PaperLow
    } else {
        PrinterState::Ready
    }
}

const STATUS_REQUEST: [u8; 9] = [0x10, 0x04, 0x01, 0x10, 0x04, 0x02, 0x10, 0x04, 0x04];

/// Asks a network printer for its status. Not reachable -> `Offline`; reachable but silent -> `Unknown`.
pub async fn query_status_over_tcp(host: &str, port: u16, timeout_ms: u64) -> PrinterState {
    let dur = Duration::from_millis(timeout_ms);
    let Ok(Ok(mut sock)) = timeout(dur, TcpStream::connect((host, port))).await else {
        return PrinterState::Offline;
    };
    if sock.write_all(&STATUS_REQUEST).await.is_err() {
        return PrinterState::Offline;
    }
    let mut got = Vec::new();
    let mut buf = [0u8; 16];
    // Like the Node socket timeout, the clock restarts on each read; a close or error ends it too.
    while got.len() < 3 {
        match timeout(dur, sock.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => got.extend_from_slice(&buf[..n]),
            _ => break,
        }
    }
    parse_status(&got)
}

#[cfg(test)]
mod tests {
    use super::*;
    const OK: u8 = 0x12; // bits 1 and 4 only: nothing wrong

    #[test]
    fn reads_a_healthy_printer_as_ready() {
        assert_eq!(parse_status(&[OK, OK, OK]), PrinterState::Ready);
    }

    #[test]
    fn flags_paper() {
        assert_eq!(parse_status(&[OK, OK, OK | 0x0c]), PrinterState::PaperLow);
        assert_eq!(parse_status(&[OK, OK, OK | 0x60]), PrinterState::PaperOut);
        assert_eq!(parse_status(&[OK, OK | 0x20, OK]), PrinterState::PaperOut);
    }

    #[test]
    fn flags_cover_open_and_errors() {
        assert_eq!(parse_status(&[OK | 0x08, OK | 0x04, OK]), PrinterState::CoverOpen);
        assert_eq!(parse_status(&[OK, OK | 0x40, OK]), PrinterState::Error);
        assert_eq!(parse_status(&[OK | 0x08, OK, OK]), PrinterState::Error);
    }

    #[test]
    fn is_unknown_when_the_printer_does_not_answer_properly() {
        assert_eq!(parse_status(&[]), PrinterState::Unknown);
        assert_eq!(parse_status(&[OK, OK]), PrinterState::Unknown);
        assert_eq!(parse_status(&[0x00, OK, OK]), PrinterState::Unknown);
    }

    #[test]
    fn state_strings_match_the_server() {
        let s = |p| serde_json::to_string(&p).unwrap();
        assert_eq!(s(PrinterState::Offline), "\"offline\"");
        assert_eq!(s(PrinterState::Unknown), "\"unknown\"");
        assert_eq!(s(PrinterState::PaperOut), "\"paper_out\"");
    }
}
