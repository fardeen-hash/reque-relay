//! Windows printing: list printers, RAW jobs through the spooler (replaces win-spooler.ps1), Bluetooth/COM write.
use anyhow::{anyhow, Result};

/// Names of the printers installed on this PC (local + connections).
#[cfg(windows)]
pub fn list_printers() -> Result<Vec<String>> {
    use windows::Win32::Graphics::Printing::{EnumPrintersW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_INFO_4W};
    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    let (mut needed, mut count) = (0u32, 0u32);
    // First call fails with "insufficient buffer" and reports the size.
    let _ = unsafe { EnumPrintersW(flags, None, 4, None, &mut needed, &mut count) };
    if needed == 0 {
        return Ok(vec![]);
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    let bytes = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, needed as usize) };
    unsafe { EnumPrintersW(flags, None, 4, Some(bytes), &mut needed, &mut count) }.map_err(|e| anyhow!("EnumPrinters failed: {e}"))?;
    let infos = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const PRINTER_INFO_4W, count as usize) };
    let mut names: Vec<String> = infos.iter().filter_map(|i| unsafe { i.pPrinterName.to_string().ok() }).collect();
    names.sort();
    Ok(names)
}

/// Sends `data` to the named printer as a RAW document ("Requeue KOT Ticket").
#[cfg(windows)]
pub fn send_raw_to_printer(name: &str, data: &[u8]) -> Result<()> {
    use windows::core::{w, HSTRING, PWSTR};
    
    use windows::Win32::Graphics::Printing::*;
    let mut h = PRINTER_HANDLE::default();
    let wname = HSTRING::from(name);
    unsafe { OpenPrinterW(&wname, &mut h, None) }.map_err(|e| anyhow!("Couldn't open printer '{name}': {e}"))?;
    let result = (|| unsafe {
        let doc = DOC_INFO_1W { pDocName: PWSTR(w!("Requeue KOT Ticket").as_ptr() as *mut u16), pOutputFile: PWSTR::null(), pDatatype: PWSTR(w!("RAW").as_ptr() as *mut u16) };
        if StartDocPrinterW(h, 1, &doc) == 0 {
            return Err(anyhow!("StartDocPrinter failed for '{name}': {}", windows::core::Error::from_thread()));
        }
        let wrote = (|| {
            if !StartPagePrinter(h).as_bool() {
                return Err(anyhow!("StartPagePrinter failed for '{name}'"));
            }
            let mut written = 0u32;
            let ok = WritePrinter(h, data.as_ptr() as *const _, data.len() as u32, &mut written).as_bool();
            let _ = EndPagePrinter(h);
            if !ok || written as usize != data.len() {
                return Err(anyhow!("WritePrinter failed for '{name}' ({written}/{} bytes)", data.len()));
            }
            Ok(())
        })();
        let _ = EndDocPrinter(h);
        wrote
    })();
    let _ = unsafe { ClosePrinter(h) };
    result
}

#[cfg(not(windows))]
pub fn list_printers() -> Result<Vec<String>> {
    Ok(vec![])
}

#[cfg(not(windows))]
pub fn send_raw_to_printer(_name: &str, _data: &[u8]) -> Result<()> {
    Err(anyhow!("USB/driver printing is only supported on Windows"))
}

/// Writes to a Bluetooth serial (COM) port, e.g. "COM5". Baud 9600 like a default SPP printer.
pub fn send_to_com_port(port: &str, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut p = serialport::new(port, 9600)
        .timeout(std::time::Duration::from_millis(3500))
        .open()
        .map_err(|e| anyhow!("Couldn't open {port}: {e}"))?;
    p.write_all(data).map_err(|e| anyhow!("Write to {port} failed: {e}"))?;
    p.flush().map_err(|e| anyhow!("Write to {port} failed: {e}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn lists_printers_without_crashing() {
        let names = super::list_printers().unwrap();
        println!("printers: {names:?}");
    }
}
