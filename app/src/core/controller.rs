//! The flow the UI calls. No UI types here: everything is async and returns `CoreResult`.
//!
//! First run:  `sign_in` -> `choose_branch` (login dropped, relay token saved, relay started).
//! Next runs:  `resume`.
//! Changing printers (decision 6, the relay token can't do it): `unlock` with a fresh sign-in, then `assign_printer` /
//! `test_print` / `refresh_stations`; `lock` (or 15 idle minutes) forgets the login again.
use super::address::normalize_address;
use super::api::{Api, Assignment, Branch, Session, SessionUser, Station};
use super::relay::RelayHandle;
use super::store::{RelayConfig, Store};
use super::{CoreError, CoreResult, ErrorKind};
use crate::engine::model::DiscoveredPrinter;
use crate::engine::scanner::scan_subnet_for_printers;
use crate::engine::winprint;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const UNLOCK_FOR: Duration = Duration::from_secs(15 * 60);

/// Saved sign-in without the token, for the Home / Settings screens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedInfo {
    pub address: String,
    pub branch_id: String,
    pub branch_name: String,
    pub device_name: String,
}

impl From<&RelayConfig> for SavedInfo {
    fn from(c: &RelayConfig) -> Self {
        Self { address: c.address.clone(), branch_id: c.branch_id.clone(), branch_name: c.branch_name.clone(), device_name: c.device_name.clone() }
    }
}

struct Pending {
    address: String,
    session: Session,
    branches: Vec<Branch>,
}

#[derive(Default)]
struct Inner {
    pending: Option<Pending>,
    unlocked: Option<(Session, Instant)>,
    saved: Option<RelayConfig>,
    stations: Vec<Station>,
}

pub struct Controller {
    store: Store,
    relay: RelayHandle,
    inner: Mutex<Inner>,
}

fn need_sign_in() -> CoreError {
    CoreError::new(ErrorKind::NeedsSignIn, "Sign in again to change printers.")
}

/// Owners and managers only (decision 5).
pub fn ensure_can_set_up(u: &SessionUser) -> CoreResult<()> {
    let ok = u.role == "RestaurantAdmin" || u.role == "SuperAdmin" || (u.role == "Staff" && u.is_manager);
    if ok {
        Ok(())
    } else {
        Err(CoreError::new(ErrorKind::Server, "Only the owner or a manager can set up printers. Ask them to sign in."))
    }
}

pub fn clean_device_name(name: &str) -> CoreResult<String> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > 60 {
        return Err(CoreError::new(ErrorKind::Other, "Give this computer a name of up to 60 characters, like Counter PC."));
    }
    Ok(n.to_string())
}

impl Controller {
    pub fn new(store: Store) -> Self {
        Self { store, relay: RelayHandle::new(), inner: Mutex::default() }
    }

    pub fn relay(&self) -> RelayHandle {
        self.relay.clone()
    }

    /// Step 1. Returns the branches this account can set up (an owner's, or a manager's own).
    pub async fn sign_in(&self, address: &str, identifier: &str, password: &str) -> CoreResult<Vec<Branch>> {
        let address = normalize_address(address)?;
        let api = Api::new(&address);
        let session = api.login(identifier, password).await?;
        ensure_can_set_up(&session.user)?;
        let branches = api.list_branches(&session).await?;
        if branches.is_empty() {
            return Err(CoreError::new(ErrorKind::Server, "This account has no branch to print for."));
        }
        self.inner.lock().await.pending = Some(Pending { address, session, branches: branches.clone() });
        Ok(branches)
    }

    /// Step 2. Swaps the login for a relay token, saves it, starts printing, forgets the login.
    pub async fn choose_branch(&self, branch: &Branch, device_name: &str) -> CoreResult<SavedInfo> {
        let device = clean_device_name(device_name)?;
        let pending = self.inner.lock().await.pending.take().ok_or_else(|| CoreError::new(ErrorKind::NeedsSignIn, "Sign in first."))?;
        if !pending.branches.contains(branch) {
            self.inner.lock().await.pending = Some(pending);
            return Err(CoreError::new(ErrorKind::Other, "That branch isn't on this account."));
        }
        let api = Api::new(&pending.address);
        let token = match api.issue_relay_token(&pending.session, &branch.id, &device).await {
            Ok(t) => t,
            Err(e) => {
                self.inner.lock().await.pending = Some(pending); // let the user retry without typing the password again
                return Err(e);
            }
        };
        let cfg = RelayConfig { address: pending.address.clone(), branch_id: branch.id.clone(), branch_name: branch.name.clone(), relay_id: token.relay_id, relay_token: token.token, device_name: device };
        self.store.save(&cfg)?;
        // Show the stations now: the relay token itself can't list them (station.list is for signed-in users).
        let stations = api.list_stations(&pending.session, &branch.id).await.unwrap_or_default();
        self.relay.start(&cfg).await;
        let info = SavedInfo::from(&cfg);
        let mut i = self.inner.lock().await;
        i.saved = Some(cfg);
        i.stations = stations;
        Ok(info) // `pending` (the login) is dropped here
    }

    /// On app start: start printing if a sign-in is saved.
    pub async fn resume(&self) -> CoreResult<Option<SavedInfo>> {
        let Some(cfg) = self.store.load()? else { return Ok(None) };
        self.relay.start(&cfg).await;
        let info = SavedInfo::from(&cfg);
        self.inner.lock().await.saved = Some(cfg);
        Ok(Some(info))
    }

    pub async fn saved(&self) -> Option<SavedInfo> {
        self.inner.lock().await.saved.as_ref().map(SavedInfo::from)
    }

    /// Fresh sign-in for printer changes (decision 6). Must be able to manage the saved branch.
    pub async fn unlock(&self, identifier: &str, password: &str) -> CoreResult<()> {
        let cfg = self.inner.lock().await.saved.clone().ok_or_else(|| CoreError::new(ErrorKind::NeedsSignIn, "Set up this computer first."))?;
        let api = Api::new(&cfg.address);
        let session = api.login(identifier, password).await?;
        ensure_can_set_up(&session.user)?;
        if !api.list_branches(&session).await?.iter().any(|b| b.id == cfg.branch_id) {
            return Err(CoreError::new(ErrorKind::Server, format!("That account can't manage {}.", cfg.branch_name)));
        }
        let stations = api.list_stations(&session, &cfg.branch_id).await?;
        let mut i = self.inner.lock().await;
        i.unlocked = Some((session, Instant::now()));
        i.stations = stations;
        Ok(())
    }

    pub async fn lock(&self) {
        self.inner.lock().await.unlocked = None;
    }

    pub async fn is_unlocked(&self) -> bool {
        self.live_session().await.is_ok()
    }

    async fn live_session(&self) -> CoreResult<(Api, Session, RelayConfig)> {
        let mut i = self.inner.lock().await;
        let cfg = i.saved.clone().ok_or_else(|| CoreError::new(ErrorKind::NeedsSignIn, "Set up this computer first."))?;
        match i.unlocked.as_mut() {
            Some((s, at)) if at.elapsed() < UNLOCK_FOR => {
                *at = Instant::now();
                Ok((Api::new(&cfg.address), s.clone(), cfg))
            }
            _ => {
                i.unlocked = None;
                Err(need_sign_in())
            }
        }
    }

    /// Stations as last fetched (at set-up or the last unlock / change).
    pub async fn stations(&self) -> Vec<Station> {
        self.inner.lock().await.stations.clone()
    }

    pub async fn refresh_stations(&self) -> CoreResult<Vec<Station>> {
        let (api, s, cfg) = self.live_session().await?;
        let stations = api.list_stations(&s, &cfg.branch_id).await?;
        self.inner.lock().await.stations = stations.clone();
        Ok(stations)
    }

    /// Saves where a station prints (IP + MAC for network printers) and returns the fresh list. Needs `unlock`.
    pub async fn assign_printer(&self, station_id: &str, a: &Assignment) -> CoreResult<Vec<Station>> {
        if a.target_address.trim().is_empty() {
            return Err(CoreError::new(ErrorKind::Other, "Choose or type a printer first."));
        }
        let (api, s, cfg) = self.live_session().await?;
        api.update_station(&s, &cfg.branch_id, station_id, a).await?;
        self.refresh_stations().await
    }

    /// Prints a test slip on the station (the server sends it to this relay). Needs `unlock`.
    pub async fn test_print(&self, station_id: &str) -> CoreResult<()> {
        let (api, s, cfg) = self.live_session().await?;
        api.test_print(&s, &cfg.branch_id, station_id).await
    }

    /// Local scan for network printers (port 9100), with MAC where the ARP table knows it.
    pub async fn find_printers(&self) -> Vec<DiscoveredPrinter> {
        scan_subnet_for_printers(None, 9100).await
    }

    /// Names of printers installed in Windows (USB / driver printers).
    pub fn local_printers(&self) -> CoreResult<Vec<String>> {
        winprint::list_printers().map_err(|e| CoreError::new(ErrorKind::Other, format!("Couldn't list Windows printers: {e}")))
    }

    /// Revokes this relay on the server (when online), stops printing, forgets everything saved.
    /// Returns false when the server couldn't be told (offline); the saved sign-in is gone either way.
    pub async fn sign_out(&self) -> CoreResult<bool> {
        let revoked = self.relay.sign_out(&self.store).await?;
        *self.inner.lock().await = Inner::default();
        Ok(revoked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(role: &str, manager: bool) -> SessionUser {
        SessionUser { role: role.into(), is_manager: manager, branch_id: None, branch_name: None, restaurant_id: None, name: "x".into() }
    }

    #[test]
    fn only_owner_or_manager_may_set_up() {
        assert!(ensure_can_set_up(&user("RestaurantAdmin", false)).is_ok());
        assert!(ensure_can_set_up(&user("Staff", true)).is_ok());
        assert!(ensure_can_set_up(&user("Staff", false)).is_err());
    }

    #[test]
    fn device_name_rules() {
        assert_eq!(clean_device_name("  Counter PC ").unwrap(), "Counter PC");
        assert!(clean_device_name("  ").is_err());
        assert!(clean_device_name(&"x".repeat(61)).is_err());
    }

    #[tokio::test]
    async fn changing_printers_needs_a_fresh_sign_in() {
        let dir = std::env::temp_dir().join(format!("reque-print-ctl-{}", std::process::id()));
        let c = Controller::new(Store::at(dir.join("relay.json")));
        assert_eq!(c.resume().await.unwrap(), None);
        assert_eq!(c.test_print("s").await.unwrap_err().kind, ErrorKind::NeedsSignIn);
        assert!(c.choose_branch(&Branch { id: "b".into(), name: "B".into() }, "PC").await.is_err());
        assert!(!c.sign_out().await.unwrap());
    }
}
