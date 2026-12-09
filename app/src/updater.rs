//! Self-update from GitHub Releases. The feed is `latest.json` (same shape cargo-packager-updater reads); the setup exe is only
//! run after its minisign signature checks out against `PUBLIC_KEY`, so control of the download URL alone can't run code here.
//! Any failure is reported to the caller as text and never touches printing.
use base64::Engine;
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;

pub const FEED_URL: &str = "https://github.com/fardeen-hash/reque-relay/releases/latest/download/latest.json";
/// Base64 of the minisign public key file made by `cargo packager signer generate`. The private half lives only in the
/// GitHub Actions secrets (UPDATER_PRIVATE_KEY / UPDATER_KEY_PASSWORD).
pub const PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDE3NUU0RjVDMUU4Njg4QjMKUldTemlJWWVYRTllRjVQMHVPVzFnVEJUWStxdU5FUnNablIyaFNscFFQb01HY05WK1ZIN09EVXcK";
pub const PLATFORM: &str = "windows-x86_64";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_SETUP_BYTES: usize = 150 * 1024 * 1024;

#[derive(Deserialize)]
struct Feed {
    version: String,
    #[serde(default)]
    notes: Option<String>,
    platforms: HashMap<String, Target>,
}

#[derive(Deserialize)]
struct Target {
    url: String,
    signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub version: String,
    pub notes: String,
    pub url: String,
    pub signature: String,
}

/// "v1.2.3" / "1.2.3-beta.1" -> (1, 2, 3, is_prerelease). Missing parts count as 0.
fn parse_version(v: &str) -> Option<(u64, u64, u64, bool)> {
    let v = v.trim().trim_start_matches('v');
    let core = v.split(['-', '+']).next()?;
    let pre = v.contains('-');
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    let major = it.next()??;
    let minor = it.next().unwrap_or(Some(0))?;
    let patch = it.next().unwrap_or(Some(0))?;
    Some((major, minor, patch, pre))
}

pub fn is_newer(current: &str, candidate: &str) -> bool {
    match (parse_version(current), parse_version(candidate)) {
        (Some(c), Some(n)) => (n.0, n.1, n.2, !n.3) > (c.0, c.1, c.2, !c.3), // 1.2.0 beats 1.2.0-beta
        _ => false,
    }
}

/// `Ok(None)` when the feed is not newer than `current` or has no build for this platform.
pub fn parse_feed(json: &str, current: &str) -> Result<Option<Update>, String> {
    let feed: Feed = serde_json::from_str(json).map_err(|_| "The update feed isn't readable.".to_string())?;
    if !is_newer(current, &feed.version) {
        return Ok(None);
    }
    let Some(t) = feed.platforms.get(PLATFORM) else { return Ok(None) };
    if !t.url.starts_with("https://") {
        return Err("The update feed points at a non-secure address.".into());
    }
    Ok(Some(Update { version: feed.version.trim_start_matches('v').to_string(), notes: feed.notes.unwrap_or_default(), url: t.url.clone(), signature: t.signature.clone() }))
}

pub fn verify(data: &[u8], signature_b64: &str, public_key_b64: &str) -> Result<(), String> {
    let text = |b64: &str| -> Result<String, String> {
        let raw = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|_| "bad base64".to_string())?;
        String::from_utf8(raw).map_err(|_| "bad text".to_string())
    };
    let key = PublicKey::decode(&text(public_key_b64)?).map_err(|e| format!("bad public key: {e}"))?;
    let sig = Signature::decode(&text(signature_b64)?).map_err(|e| format!("bad signature: {e}"))?;
    key.verify(data, &sig, false).map_err(|e| format!("signature mismatch: {e}"))
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().timeout(std::time::Duration::from_secs(300)).user_agent(concat!("ReQuePrint/", env!("CARGO_PKG_VERSION"))).build().map_err(|e| e.to_string())
}

/// Asks GitHub for the latest release. `Err` means "couldn't check" (offline etc.): callers stay quiet and retry later.
pub async fn check(current: &str) -> Result<Option<Update>, String> {
    let body = client()?.get(FEED_URL).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?.text().await.map_err(|e| e.to_string())?;
    parse_feed(&body, current)
}

/// Downloads the setup exe and verifies it. Returns the path only for a file that passed.
pub async fn download(u: &Update) -> Result<PathBuf, String> {
    let bytes = client()?.get(&u.url).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > MAX_SETUP_BYTES {
        return Err("The update is unexpectedly large.".into());
    }
    verify(&bytes, &u.signature, PUBLIC_KEY)?;
    let dir = crate::core::store::Store::default_path().parent().map(|p| p.join("updates")).unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("ReQuePrint-setup-{}.exe", u.version));
    std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Starts the per-user setup silently (no window, no UAC) and then the new app. The caller must exit right after so the
/// installer can replace the files. `background`: reopen in the tray (automatic updates) instead of with the window.
pub fn run_installer(path: &std::path::Path, background: bool) -> std::io::Result<()> {
    let app = std::env::current_exe()?;
    let flag = if background { " --background" } else { "" };
    let mut cmd = std::process::Command::new("cmd.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // `/S` silent, `/NS` keep existing shortcuts as they are. The setup exe returns when it has finished.
        cmd.raw_arg(format!("/C \"\"{}\" /S /NS && start \"\" \"{}\"{flag}\"", path.display(), app.display()));
        cmd.creation_flags(0x0000_0008 | 0x0800_0000); // DETACHED_PROCESS | CREATE_NO_WINDOW
    }
    cmd.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(version: &str, url: &str) -> String {
        format!(r#"{{"version":"{version}","notes":"Fixes","platforms":{{"windows-x86_64":{{"url":"{url}","signature":"c2ln"}}}}}}"#)
    }

    #[test]
    fn version_compare() {
        assert!(is_newer("0.1.0", "0.1.1"));
        assert!(is_newer("0.9.9", "v1.0.0"));
        assert!(is_newer("1.2.0-beta.1", "1.2.0"));
        assert!(!is_newer("1.2.0", "1.2.0"));
        assert!(!is_newer("1.2.0", "1.2.0-beta.1"));
        assert!(!is_newer("1.10.0", "1.9.9"));
        assert!(is_newer("1.9.9", "1.10.0"));
        assert!(!is_newer("1.0.0", "garbage"));
    }

    #[test]
    fn feed_parsing() {
        let u = parse_feed(&feed("v0.2.0", "https://example.com/s.exe"), "0.1.0").unwrap().unwrap();
        assert_eq!((u.version.as_str(), u.notes.as_str(), u.url.as_str()), ("0.2.0", "Fixes", "https://example.com/s.exe"));
        assert_eq!(parse_feed(&feed("0.1.0", "https://example.com/s.exe"), "0.1.0").unwrap(), None);
        assert!(parse_feed(&feed("0.2.0", "http://example.com/s.exe"), "0.1.0").is_err());
        assert!(parse_feed("not json", "0.1.0").is_err());
        let other = r#"{"version":"9.0.0","platforms":{"linux-x86_64":{"url":"https://x","signature":"s"}}}"#;
        assert_eq!(parse_feed(other, "0.1.0").unwrap(), None);
    }

    /// Signed with the real updater key by `cargo packager signer sign`; proves the key and the verify path match.
    #[test]
    fn verifies_a_real_signature_and_rejects_tampering() {
        let data = include_bytes!("../tests/fixtures/updater-sample.bin");
        let sig = include_str!("../tests/fixtures/updater-sample.bin.sig").trim();
        verify(data, sig, PUBLIC_KEY).unwrap();
        assert!(verify(b"tampered", sig, PUBLIC_KEY).is_err());
        assert!(verify(data, "AAAA", PUBLIC_KEY).is_err());
    }
}
