//! Raw ESC/POS bytes over TCP (port of `sendEscposOverTcp`).
use anyhow::{anyhow, Result};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};

pub const DEFAULT_TIMEOUT_MS: u64 = 3500;

/// Connects, writes, waits 150 ms for the printer to take the buffer, closes.
/// Timeout error text matches Node: `Connection to host:port timed out after 3500ms`.
pub async fn send_escpos_over_tcp(host: &str, port: u16, data: &[u8], timeout_ms: u64) -> Result<()> {
    let timed_out = || anyhow!("Connection to {host}:{port} timed out after {timeout_ms}ms");
    let dur = Duration::from_millis(timeout_ms);
    let mut sock = timeout(dur, TcpStream::connect((host, port)))
        .await
        .map_err(|_| timed_out())?
        .map_err(|e| anyhow!("connect to {host}:{port} failed: {e}"))?;
    timeout(dur, async {
        sock.write_all(data).await?;
        sock.flush().await
    })
    .await
    .map_err(|_| timed_out())??;
    sleep(Duration::from_millis(150)).await;
    let _ = sock.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{model::PrinterState, status::query_status_over_tcp};
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn sends_bytes_and_reads_status_over_a_loopback_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            // 1st connection: a print job, 2nd: a status query answered "paper low".
            let (mut a, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            a.read_to_end(&mut got).await.unwrap();
            let (mut b, _) = listener.accept().await.unwrap();
            let mut req = [0u8; 9];
            b.read_exact(&mut req).await.unwrap();
            b.write_all(&[0x12, 0x12, 0x12 | 0x0c]).await.unwrap();
            (got, req)
        });
        send_escpos_over_tcp("127.0.0.1", port, b"\x1b@hello", 3500).await.unwrap();
        assert_eq!(query_status_over_tcp("127.0.0.1", port, 2500).await, PrinterState::PaperLow);
        let (got, req) = server.await.unwrap();
        assert_eq!(got, b"\x1b@hello");
        assert_eq!(req, [0x10, 0x04, 0x01, 0x10, 0x04, 0x02, 0x10, 0x04, 0x04]);
    }

    #[tokio::test]
    async fn refused_connection_is_an_error_and_offline() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        assert!(send_escpos_over_tcp("127.0.0.1", port, b"x", 500).await.is_err());
        assert_eq!(query_status_over_tcp("127.0.0.1", port, 500).await, PrinterState::Offline);
    }
}
