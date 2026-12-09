//! Saved sign-in for the relay: `%LOCALAPPDATA%\ReQue Print\relay.json`. The relay token is encrypted with Windows DPAPI
//! (this user on this PC only); everything else is plain. The login token is never stored.
use super::{CoreError, CoreResult, ErrorKind};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, PartialEq, Eq)]
pub struct RelayConfig {
    pub address: String,
    pub branch_id: String,
    pub branch_name: String,
    pub relay_id: String,
    pub relay_token: String,
    pub device_name: String,
}

impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayConfig").field("address", &self.address).field("branch_id", &self.branch_id).finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OnDisk {
    address: String,
    branch_id: String,
    branch_name: String,
    relay_id: String,
    relay_token_enc: String, // base64 of the DPAPI blob
    device_name: String,
}

#[derive(Debug, Clone)]
pub struct Store {
    path: PathBuf,
}

fn storage(msg: impl Into<String>) -> CoreError {
    CoreError::new(ErrorKind::Storage, msg)
}

impl Store {
    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        base.join("ReQue Print").join("relay.json")
    }

    pub fn default_store() -> Self {
        Self::at(Self::default_path())
    }

    /// `Ok(None)` when nothing is saved. A file that can't be read or decrypted (other Windows user, damaged) counts as not signed in.
    pub fn load(&self) -> CoreResult<Option<RelayConfig>> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(storage(format!("Couldn't read the saved sign-in: {e}"))),
        };
        let Ok(d) = serde_json::from_str::<OnDisk>(&text) else { return Ok(None) };
        let Ok(blob) = base64::engine::general_purpose::STANDARD.decode(&d.relay_token_enc) else { return Ok(None) };
        let Ok(token) = unprotect(&blob) else { return Ok(None) };
        let Ok(relay_token) = String::from_utf8(token) else { return Ok(None) };
        Ok(Some(RelayConfig { address: d.address, branch_id: d.branch_id, branch_name: d.branch_name, relay_id: d.relay_id, relay_token, device_name: d.device_name }))
    }

    pub fn save(&self, c: &RelayConfig) -> CoreResult<()> {
        let blob = protect(c.relay_token.as_bytes()).map_err(|e| storage(format!("Couldn't protect the saved sign-in: {e}")))?;
        let d = OnDisk {
            address: c.address.clone(),
            branch_id: c.branch_id.clone(),
            branch_name: c.branch_name.clone(),
            relay_id: c.relay_id.clone(),
            relay_token_enc: base64::engine::general_purpose::STANDARD.encode(blob),
            device_name: c.device_name.clone(),
        };
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| storage(format!("Couldn't create {}: {e}", dir.display())))?;
        }
        std::fs::write(&self.path, serde_json::to_vec_pretty(&d).expect("serialize")).map_err(|e| storage(format!("Couldn't save the sign-in: {e}")))
    }

    /// Sign-out: forget the relay on this PC.
    pub fn clear(&self) -> CoreResult<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(storage(format!("Couldn't remove the saved sign-in: {e}"))),
        }
    }
}

#[cfg(windows)]
fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(&input, None, None, None, None, 0, &mut out).map_err(|e| e.to_string())?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        Ok(v)
    }
}

#[cfg(windows)]
fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&input, None, None, None, None, 0, &mut out).map_err(|e| e.to_string())?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        Ok(v)
    }
}

// Not Windows: tests only (the app ships for Windows). Obfuscated, NOT encrypted.
#[cfg(not(windows))]
fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
    Ok(data.iter().map(|b| b ^ 0x5a).collect())
}

#[cfg(not(windows))]
fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    protect(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> RelayConfig {
        RelayConfig { address: "https://reque.cloud".into(), branch_id: "b1".into(), branch_name: "Main".into(), relay_id: "r1".into(), relay_token: "secret.jwt.token".into(), device_name: "Counter PC".into() }
    }

    #[test]
    fn round_trip_encrypts_token_and_clear_forgets() {
        let dir = std::env::temp_dir().join(format!("reque-print-test-{}", std::process::id()));
        let store = Store::at(dir.join("relay.json"));
        assert_eq!(store.load().unwrap(), None);
        store.save(&cfg()).unwrap();
        let raw = std::fs::read_to_string(dir.join("relay.json")).unwrap();
        assert!(!raw.contains("secret.jwt.token") && raw.contains("Counter PC"));
        assert_eq!(store.load().unwrap(), Some(cfg()));
        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), None);
        store.clear().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn damaged_file_means_not_signed_in() {
        let dir = std::env::temp_dir().join(format!("reque-print-test-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("relay.json"), "{nope").unwrap();
        assert_eq!(Store::at(dir.join("relay.json")).load().unwrap(), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
