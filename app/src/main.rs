//! ReQue Print: window, tray and glue. All the rules live in the library (`reque_print`); this file only wires the Slint
//! screens to the controller. The UI thread never waits: every action runs on the tokio runtime and answers through
//! `Weak::upgrade_in_event_loop`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use reque_print::core::address::normalize_address;
use reque_print::core::api::{Branch, Station};
use reque_print::core::controller::{Controller, SavedInfo};
use reque_print::core::store::Store;
use reque_print::core::{CoreError, ErrorKind};
use reque_print::engine::model::DiscoveredPrinter;
use reque_print::vm::{self, Kind, Tone};
use reque_print::{platform, updater};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

slint::include_modules!();

const SCREEN_SIGN_IN: i32 = 0;
const SCREEN_BRANCH: i32 = 1;
const SCREEN_HOME: i32 = 2;
const SCREEN_EDITOR: i32 = 3;
const SCREEN_SETTINGS: i32 = 4;

/// What to do once the password dialog succeeds.
enum Pending {
    Test(String),
    Save(String, reque_print::core::api::Assignment),
    ShowStations,
}

#[derive(Default)]
struct Local {
    branches: Vec<Branch>,
    pending: Option<Pending>,
    editing: Option<Station>,
    found: Vec<DiscoveredPrinter>,
    picked: Option<(String, String)>, // (mac, ip) of the printer picked from Find printers
    usb: Vec<String>,
}

struct App {
    rt: tokio::runtime::Handle,
    ctrl: Arc<Controller>,
    ui: Weak<MainWindow>,
    local: Mutex<Local>,
}

impl App {
    fn set(&self, f: impl FnOnce(&AppState) + Send + 'static) {
        let _ = self.ui.upgrade_in_event_loop(move |ui| f(&ui.global::<AppState>()));
    }
    fn run(self: &Arc<Self>, f: impl Future<Output = ()> + Send + 'static) {
        self.rt.spawn(f);
    }
    fn local(&self) -> std::sync::MutexGuard<'_, Local> {
        self.local.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn ss(s: impl AsRef<str>) -> SharedString {
    s.as_ref().into()
}

fn strings(v: &[String]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.iter().map(ss).collect::<Vec<_>>()))
}

// ---- home ----

async fn push_home(app: &Arc<App>) {
    #[cfg(debug_assertions)]
    if std::env::var_os("REQUE_PRINT_DEMO").is_some() {
        return; // keep the sample data
    }
    let st = app.ctrl.relay().state();
    let unlocked = if app.ctrl.is_unlocked().await { Some(app.ctrl.stations().await) } else { None };
    let saved = app.ctrl.saved().await;
    let (relay_text, tone) = vm::relay_label(&st.status);
    let restart = vm::needs_setup_again(&st.status);
    let last = vm::last_ticket_text(st.last_job.as_ref(), now());
    let title = saved.map(|s| format!("{} on {}", s.branch_name, s.device_name)).unwrap_or_default();
    let rows = vm::home_rows(unlocked.as_deref(), &st.stations, &st.printers);
    use reque_print::core::relay::RelayStatus;
    // Only while connecting: once online, an empty list means the branch has no printers yet, so keep "Show stations".
    let waiting = unlocked.is_none() && matches!(st.status, RelayStatus::Connecting);
    let ready = rows.iter().filter(|r| r.4 == vm::Tone::Good as i32).count() as i32;
    app.set(move |g| {
        g.set_relay_text(ss(relay_text));
        g.set_ready_count(ready);
        g.set_relay_tone(tone as i32);
        g.set_relay_restart(restart);
        g.set_stations_waiting(waiting);
        g.set_last_ticket(ss(last));
        g.set_branch_title(ss(title));
        let rows: Vec<StationRow> = rows.into_iter().map(|(id, name, address, chip, tone)| StationRow { id: ss(id), name: ss(name), address: ss(address), chip: ss(chip), tone }).collect();
        g.set_stations(ModelRc::new(VecModel::from(rows)));
    });
}

/// Shows a one-line note on Home. It clears itself (8 s, errors 30 s) unless a newer note replaced it.
fn note(app: &App, text: String, tone: Tone) {
    let shown = text.clone();
    app.set(move |g| {
        g.set_note(ss(text));
        g.set_note_tone(tone as i32);
    });
    let keep = Duration::from_secs(if tone == Tone::Bad { 30 } else { 8 });
    let ui = app.ui.clone();
    app.rt.spawn(async move {
        tokio::time::sleep(keep).await;
        let _ = ui.upgrade_in_event_loop(move |ui| {
            let g = ui.global::<AppState>();
            if g.get_note() == shown.as_str() {
                g.set_note(ss(""));
            }
        });
    });
}

// ---- sign in / branch ----

async fn finish_setup(app: &Arc<App>, branch: Branch, device: String) {
    match app.ctrl.choose_branch(&branch, &device).await {
        Ok(_) => {
            if let Err(e) = platform::set_autostart(true) {
                eprintln!("start at login not set: {e}"); // not worth stopping set-up for
            }
            app.local().branches.clear();
            app.set(|g| {
                g.set_password(ss(""));
                g.set_error(ss(""));
                g.set_busy(false);
                g.set_note(ss(""));
                g.set_screen(SCREEN_HOME);
            });
            push_home(app).await;
        }
        Err(e) => fail_sign_in(app, e),
    }
}

fn fail_sign_in(app: &App, e: CoreError) {
    app.set(move |g| {
        g.set_error(ss(e.message));
        g.set_busy(false);
    });
}

async fn sign_in(app: Arc<App>, address: String, identifier: String, password: String) {
    app.set(|g| {
        g.set_busy(true);
        g.set_error(ss(""));
    });
    match app.ctrl.sign_in(&address, &identifier, &password).await {
        Ok(branches) => {
            platform::save_last_address(&normalize_address(&address).unwrap_or(address));
            if let [only] = branches.as_slice() {
                finish_setup(&app, only.clone(), vm::default_device_name()).await; // a manager: straight to their own branch
                return;
            }
            let names: Vec<String> = branches.iter().map(|b| b.name.clone()).collect();
            app.local().branches = branches;
            app.set(move |g| {
                g.set_branches(strings(&names));
                g.set_branch_index(0);
                g.set_password(ss(""));
                g.set_busy(false);
                g.set_screen(SCREEN_BRANCH);
            });
        }
        Err(e) => fail_sign_in(&app, e),
    }
}

async fn continue_branch(app: Arc<App>, index: i32, device: String) {
    let branch = app.local().branches.get(index.max(0) as usize).cloned();
    let Some(branch) = branch else { return };
    app.set(|g| {
        g.set_busy(true);
        g.set_error(ss(""));
    });
    finish_setup(&app, branch, device).await;
}

// ---- unlock (fresh sign-in for changes, decision 6) ----

fn ask_password(app: &App, reason: &str, pending: Pending) {
    app.local().pending = Some(pending);
    let reason = reason.to_string();
    app.set(move |g| {
        g.set_unlock_reason(ss(reason));
        g.set_unlock_error(ss(""));
        g.set_unlock_password(ss(""));
        g.set_unlock_open(true);
    });
}

async fn unlock(app: Arc<App>, identifier: String, password: String) {
    app.set(|g| {
        g.set_unlock_busy(true);
        g.set_unlock_error(ss(""));
    });
    match app.ctrl.unlock(&identifier, &password).await {
        Ok(()) => {
            app.set(|g| {
                g.set_unlock_open(false);
                g.set_unlock_busy(false);
                g.set_unlock_password(ss(""));
            });
            let pending = app.local().pending.take();
            match pending {
                Some(Pending::Test(id)) => test_print(app.clone(), id).await,
                Some(Pending::Save(id, a)) => save(app.clone(), id, a).await,
                _ => {}
            }
            push_home(&app).await;
        }
        Err(e) => app.set(move |g| {
            g.set_unlock_error(ss(e.message));
            g.set_unlock_busy(false);
        }),
    }
}

async fn test_print(app: Arc<App>, id: String) {
    if !app.ctrl.is_unlocked().await {
        ask_password(&app, "Sign in to send a test print.", Pending::Test(id));
        return;
    }
    let name = app.ctrl.stations().await.iter().find(|s| s.id == id).map(|s| s.name.clone()).unwrap_or_default();
    match app.ctrl.test_print(&id).await {
        Ok(()) => note(&app, format!("Test slip sent to {name}. If nothing prints, check the printer."), Tone::Good),
        Err(e) if e.kind == ErrorKind::NeedsSignIn => ask_password(&app, "Sign in to send a test print.", Pending::Test(id)),
        Err(e) => note(&app, e.message, Tone::Bad),
    }
}

// ---- printer editor ----

async fn edit_station(app: Arc<App>, id: String) {
    let Some(st) = app.ctrl.stations().await.into_iter().find(|s| s.id == id) else { return };
    let ctrl = app.ctrl.clone();
    let usb = tokio::task::spawn_blocking(move || ctrl.local_printers()).await.ok().and_then(Result::ok).unwrap_or_default();
    let kind = Kind::of_station(&st.connection_type);
    let usb_index = if kind == Kind::Usb { usb.iter().position(|n| *n == st.target_address).map_or(-1, |i| i as i32) } else { -1 };
    {
        let mut l = app.local();
        l.editing = Some(st.clone());
        l.found.clear();
        l.picked = None;
        l.usb = usb.clone();
    }
    app.set(move |g| {
        g.set_editor_title(ss(format!("Printer for {}", st.name)));
        g.set_kind(match kind {
            Kind::Network => 0,
            Kind::Usb => 1,
            Kind::Bluetooth => 2,
        });
        g.set_ip(ss(if kind == Kind::Network { st.target_address.as_str() } else { "" }));
        g.set_port(ss(st.port.filter(|p| *p != 0).unwrap_or(9100).to_string()));
        g.set_com_port(ss(if kind == Kind::Bluetooth { st.target_address.as_str() } else { "" }));
        g.set_paper(if st.paper_width == "58mm" { 1 } else { 0 });
        g.set_usb_printers(strings(&usb));
        g.set_usb_index(usb_index);
        g.set_found(ModelRc::new(VecModel::from(Vec::<FoundRow>::new())));
        g.set_scan_note(ss(""));
        g.set_editor_error(ss(""));
        g.set_editor_busy(false);
        g.set_screen(SCREEN_EDITOR);
    });
}

async fn find_printers(app: Arc<App>) {
    app.set(|g| {
        g.set_scanning(true);
        g.set_scan_note(ss("Looking on your network. This takes a few seconds."));
    });
    let found = app.ctrl.find_printers().await;
    let rows: Vec<String> = found.iter().map(|p| format!("{}   {}", p.ip, p.mac.as_deref().map(|m| format!("MAC {m}")).unwrap_or_else(|| "MAC unknown".into()))).collect();
    let msg = if found.is_empty() { "No printers found. Check it is on and on the same network, or type its IP.".to_string() } else { match found.len() { 1 => "1 printer found".to_string(), n => format!("{n} printers found") } };
    app.local().found = found;
    app.set(move |g| {
        g.set_found(ModelRc::new(VecModel::from(rows.into_iter().map(|text| FoundRow { text: ss(text) }).collect::<Vec<_>>())));
        g.set_scan_note(ss(msg));
        g.set_scanning(false);
    });
}

fn pick_found(app: &App, i: i32) {
    let p = app.local().found.get(i.max(0) as usize).cloned();
    let Some(p) = p else { return };
    app.local().picked = Some((p.mac.clone().unwrap_or_default(), p.ip.clone()));
    app.set(move |g| {
        g.set_ip(ss(&p.ip));
        g.set_port(ss(p.port.to_string()));
    });
}

fn save_clicked(app: Arc<App>, kind: i32, ip: String, port: String, usb_index: i32, com: String, paper: i32) {
    let (assignment, id) = {
        let l = app.local();
        let Some(st) = l.editing.as_ref() else { return };
        let picked = l.picked.as_ref().map(|(m, i)| (m.as_str(), i.as_str()));
        let input = vm::EditorInput {
            kind: Kind::from_index(kind),
            ip: &ip,
            port: &port,
            usb_printer: l.usb.get(usb_index.max(0) as usize).map(String::as_str).filter(|_| usb_index >= 0),
            com_port: &com,
            wide_paper: paper == 0,
            found: picked,
            current: Some(st),
        };
        (vm::build_assignment(&input), st.id.clone())
    };
    match assignment {
        Err(msg) => app.set(move |g| g.set_editor_error(ss(msg))),
        Ok(a) => {
            app.set(|g| g.set_editor_error(ss("")));
            let app2 = app.clone();
            app.run(async move { save(app2, id, a).await });
        }
    }
}

async fn save(app: Arc<App>, id: String, a: reque_print::core::api::Assignment) {
    if !app.ctrl.is_unlocked().await {
        ask_password(&app, "Changing a printer needs a fresh sign-in", Pending::Save(id, a));
        return;
    }
    app.set(|g| g.set_editor_busy(true));
    match app.ctrl.assign_printer(&id, &a).await {
        Ok(_) => {
            let name = app.local().editing.as_ref().map(|s| s.name.clone()).unwrap_or_default();
            app.set(|g| {
                g.set_editor_busy(false);
                g.set_screen(SCREEN_HOME);
            });
            note(&app, format!("Saved. {name} will print on {}.", a.target_address), Tone::Good);
            push_home(&app).await;
        }
        Err(e) if e.kind == ErrorKind::NeedsSignIn => {
            app.set(|g| g.set_editor_busy(false));
            ask_password(&app, "Changing a printer needs a fresh sign-in", Pending::Save(id, a));
        }
        Err(e) => app.set(move |g| {
            g.set_editor_busy(false);
            g.set_editor_error(ss(e.message));
        }),
    }
}

// ---- settings ----

async fn open_settings(app: Arc<App>) {
    let address = app.ctrl.saved().await.map(|s: SavedInfo| s.address).unwrap_or_default();
    let on = platform::autostart_enabled();
    app.set(move |g| {
        g.set_settings_address(ss(address));
        g.set_autostart(on);
        g.set_version(ss(updater::CURRENT_VERSION));
        g.set_update_text(ss(""));
        g.set_screen(SCREEN_SETTINGS);
    });
}

fn quit() {
    let _ = slint::invoke_from_event_loop(|| {
        let _ = slint::quit_event_loop();
    });
}

async fn check_updates(app: Arc<App>) {
    app.set(|g| {
        g.set_update_busy(true);
        g.set_update_text(ss("Checking..."));
    });
    let text = match updater::check(updater::CURRENT_VERSION).await {
        Ok(None) => "You have the latest version".to_string(),
        Ok(Some(u)) => match updater::download(&u).await {
            Ok(path) if updater::run_installer(&path, false).is_ok() => {
                quit();
                format!("Updating to {}. ReQue Print will restart.", u.version)
            }
            _ => "Found a new version but couldn't install it. Try again later.".to_string(),
        },
        Err(_) => "Couldn't check right now. Try again later.".to_string(),
    };
    app.set(move |g| {
        g.set_update_text(ss(text));
        g.set_update_busy(false);
    });
}

/// Daily, silent. Offline / GitHub down / bad signature: nothing is shown and it tries again tomorrow.
async fn background_updates() {
    tokio::time::sleep(Duration::from_secs(90)).await;
    loop {
        if let Ok(Some(u)) = updater::check(updater::CURRENT_VERSION).await {
            if let Ok(path) = updater::download(&u).await {
                if updater::run_installer(&path, true).is_ok() {
                    quit();
                    return;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
    }
}

async fn sign_out(app: Arc<App>) {
    match app.ctrl.sign_out().await {
        Ok(revoked) => {
            let msg = if revoked { String::new() } else { "Signed out on this computer. The server couldn't be reached, so ask the owner to remove this computer in ReQue if needed.".to_string() };
            app.set(move |g| {
                g.set_error(ss(msg));
                g.set_password(ss(""));
                g.set_stations(ModelRc::new(VecModel::from(Vec::<StationRow>::new())));
                g.set_note(ss(""));
                g.set_screen(SCREEN_SIGN_IN);
            });
            *app.local() = Local::default();
        }
        Err(e) => app.set(move |g| g.set_update_text(ss(e.message))),
    }
}

// ---- wiring ----

fn wire(app: &Arc<App>, ui: &MainWindow) {
    let g = ui.global::<AppState>();
    // `on!(setter, handler, args...)`: runs `handler(app, args...)` for each click; handlers spawn their own async work.
    macro_rules! on {
        ($setter:ident, $f:expr, $($a:ident),*) => {{
            let app = app.clone();
            let f = $f;
            g.$setter(move |$($a),*| f(app.clone(), $($a),*));
        }};
    }
    on!(on_sign_in, |app: Arc<App>, a: SharedString, i: SharedString, p: SharedString| app.clone().run(sign_in(app, a.into(), i.into(), p.into())), a, i, p);
    on!(on_continue_branch, |app: Arc<App>, i: i32, d: SharedString| app.clone().run(continue_branch(app, i, d.into())), i, d);
    on!(on_open_settings, |app: Arc<App>| app.clone().run(open_settings(app)),);
    on!(on_show_stations, |app: Arc<App>| ask_password(&app, "Sign in to see this branch's stations.", Pending::ShowStations),);
    on!(
        on_set_up_again,
        |app: Arc<App>| {
            let a = app.clone();
            app.run(async move {
                let address = a.ctrl.saved().await.map(|s| s.address).unwrap_or_default();
                a.set(move |g| {
                    g.set_address(ss(address));
                    g.set_error(ss(""));
                    g.set_screen(SCREEN_SIGN_IN);
                });
            });
        },
    );
    on!(on_test_print, |app: Arc<App>, id: SharedString| app.clone().run(test_print(app, id.into())), id);
    on!(on_edit_station, |app: Arc<App>, id: SharedString| app.clone().run(edit_station(app, id.into())), id);
    on!(
        on_back,
        |app: Arc<App>| {
            let a = app.clone();
            app.run(async move {
                let screen = if a.ctrl.saved().await.is_some() { SCREEN_HOME } else { SCREEN_SIGN_IN };
                a.set(move |g| {
                    g.set_editor_error(ss(""));
                    g.set_screen(screen);
                });
            });
        },
    );
    on!(on_unlock_submit, |app: Arc<App>, i: SharedString, p: SharedString| app.clone().run(unlock(app, i.into(), p.into())), i, p);
    on!(
        on_unlock_cancel,
        |app: Arc<App>| {
            app.local().pending = None;
            app.set(|g| {
                g.set_unlock_open(false);
                g.set_unlock_password(ss(""));
            });
        },
    );
    on!(on_find_printers, |app: Arc<App>| app.clone().run(find_printers(app)),);
    on!(on_pick_found, |app: Arc<App>, i: i32| pick_found(&app, i), i);
    on!(
        on_save_station,
        |app: Arc<App>, k: i32, ip: SharedString, port: SharedString, u: i32, c: SharedString, p: i32| save_clicked(app, k, ip.into(), port.into(), u, c.into(), p),
        k, ip, port, u, c, p
    );
    on!(
        on_toggle_autostart,
        |app: Arc<App>, on: bool| {
            if platform::set_autostart(on).is_err() {
                app.set(move |g| {
                    g.set_autostart(!on);
                    g.set_update_text(ss("Couldn't change the Windows startup setting."));
                });
            }
        },
        on
    );
    on!(on_check_updates, |app: Arc<App>| app.clone().run(check_updates(app)),);
    on!(on_sign_out, |app: Arc<App>| app.clone().run(sign_out(app)),);
    g.on_open_slint(|| platform::open_url("https://slint.dev"));
}

/// Debug builds only: `REQUE_PRINT_DEMO=home|editor|settings|branch|signin|unlock` shows a screen with sample data, no server
/// needed. `REQUE_PRINT_DEMO_THEME=dark|light` forces a theme.
#[cfg(debug_assertions)]
fn demo(ui: &MainWindow) {
    let Ok(which) = std::env::var("REQUE_PRINT_DEMO") else { return };
    let g = ui.global::<AppState>();
    let row = |id: &str, name: &str, addr: &str, chip: &str, tone| StationRow { id: ss(id), name: ss(name), address: ss(addr), chip: ss(chip), tone };
    g.set_stations(ModelRc::new(VecModel::from(vec![row("1", "Kitchen", "192.168.1.50:9100", "Ready", 1), row("2", "Bar", "Windows printer: EPSON TM-T20", "Paper low", 2), row("3", "Grill", "192.168.1.51:9100", "Can't reach", 3), row("4", "Dessert", "Bluetooth: COM5", "Unknown", 0)])));
    g.set_relay_text(ss("Online"));
    g.set_relay_tone(1);
    g.set_ready_count(1);
    g.set_last_ticket(ss("Last ticket: order ab12cd34 on Kitchen, 2 min ago"));
    g.set_branch_title(ss("Main Street on Counter PC"));
    g.set_branches(strings(&["Main Street".to_string(), "Airport".to_string()]));
    g.set_editor_title(ss("Printer for Kitchen"));
    g.set_ip(ss("192.168.1.50"));
    g.set_found(ModelRc::new(VecModel::from(vec![FoundRow { text: ss("192.168.1.50   MAC AA:BB:CC:DD:EE:FF") }])));
    g.set_scan_note(ss("1 printer found"));
    g.set_settings_address(ss("https://reque.cloud"));
    g.set_version(ss(updater::CURRENT_VERSION));
    g.set_update_text(ss("You have the latest version"));
    g.set_screen(match which.as_str() {
        "branch" => SCREEN_BRANCH,
        "editor" => SCREEN_EDITOR,
        "settings" => SCREEN_SETTINGS,
        "signin" => SCREEN_SIGN_IN,
        _ => SCREEN_HOME,
    });
    match std::env::var("REQUE_PRINT_DEMO_THEME").as_deref() {
        Ok("dark") => ui.global::<Palette>().set_color_scheme(slint::language::ColorScheme::Dark),
        Ok("light") => ui.global::<Palette>().set_color_scheme(slint::language::ColorScheme::Light),
        _ => {}
    }
    if which == "unlock" {
        g.set_unlock_reason(ss("Changing a printer needs a fresh sign-in"));
        g.set_unlock_open(true);
    }
}

fn show(ui: &MainWindow) {
    let _ = ui.show();
    platform::bring_to_front();
}

fn main() {
    let args = vm::parse_args(std::env::args());
    let instance = match platform::start() {
        platform::Start::Existing => return, // the running copy was asked to show its window
        platform::Start::First(i) => i,
    };
    if let Some(dir) = Store::default_path().parent().map(|p| p.join("updates")) {
        let _ = std::fs::remove_dir_all(dir); // leftovers of an earlier update
    }

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("async runtime");
    let ctrl = Arc::new(Controller::new(Store::default_store()));
    let resumed = rt.block_on(ctrl.resume()); // starts printing if this computer is already set up
    let (saved, resume_error) = match resumed {
        Ok(s) => (s, None),
        Err(e) => (None, Some(e.message)),
    };

    let ui = MainWindow::new().expect("window");
    ui.window().on_close_requested(|| CloseRequestResponse::HideWindow); // keep printing from the tray
    let app = Arc::new(App { rt: rt.handle().clone(), ctrl: ctrl.clone(), ui: ui.as_weak(), local: Mutex::default() });
    {
        let g = ui.global::<AppState>();
        g.set_address(ss(platform::load_last_address()));
        g.set_device_name(ss(vm::default_device_name()));
        g.set_version(ss(updater::CURRENT_VERSION));
        g.set_reduce_motion(!platform::animations_on());
        g.set_screen(if saved.is_some() { SCREEN_HOME } else { SCREEN_SIGN_IN });
        if let Some(m) = resume_error {
            g.set_error(ss(m));
        }
        if let Some(s) = &saved {
            g.set_address(ss(&s.address));
        }
    }
    wire(&app, &ui);
    #[cfg(debug_assertions)]
    demo(&ui);

    // Keep Home current: relay changes at once, and every 30 s so "5 min ago" moves.
    {
        let app = app.clone();
        let mut rx = ctrl.relay().subscribe();
        rt.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(30));
            loop {
                tokio::select! {
                    r = rx.changed() => if r.is_err() { break },
                    _ = tick.tick() => {}
                }
                push_home(&app).await;
            }
        });
    }
    rt.spawn(background_updates());
    rt.spawn({
        let app = app.clone();
        async move { push_home(&app).await }
    });

    // Tray: Open / Check for updates / Quit. Events are polled from the UI loop.
    let menu = Menu::new();
    let open_item = MenuItem::new("Open ReQue Print", true, None);
    let update_item = MenuItem::new("Check for updates", true, None);
    let quit_item = MenuItem::new("Quit", true, None);
    let _ = menu.append_items(&[&open_item, &update_item, &quit_item]);
    let tray = Icon::from_resource(1, None).ok().and_then(|icon| TrayIconBuilder::new().with_menu(Box::new(menu)).with_menu_on_left_click(false).with_tooltip("ReQue Print").with_icon(icon).build().ok());
    if tray.is_none() {
        eprintln!("tray icon could not be created");
    }

    let weak = ui.as_weak();
    let poll_app = app.clone();
    let (open_id, update_id, quit_id) = (open_item.id().clone(), update_item.id().clone(), quit_item.id().clone());
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
        let Some(ui) = weak.upgrade() else { return };
        if instance.show_requested() {
            show(&ui);
        }
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if ev.id == open_id {
                show(&ui);
            } else if ev.id == update_id {
                show(&ui);
                let a = poll_app.clone();
                poll_app.run(async move {
                    open_settings(a.clone()).await;
                    check_updates(a).await;
                });
            } else if ev.id == quit_id {
                let _ = slint::quit_event_loop();
            }
        }
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if matches!(ev, TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } | TrayIconEvent::DoubleClick { .. }) {
                show(&ui);
            }
        }
    });

    // First start (or not set up yet): show the window. Started by Windows at login with a saved sign-in: stay in the tray.
    if !(args.background && saved.is_some()) {
        show(&ui);
    }
    let _ = slint::run_event_loop_until_quit();
    drop(tray);
    std::process::exit(0); // ends the relay and background tasks with the process
}
