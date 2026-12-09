//! Small Windows-only helpers: single instance, "show the window" request between instances, start at login,
//! the remembered ReQue address, opening a link.
use crate::core::store::Store;
use std::path::PathBuf;

pub const DEFAULT_ADDRESS: &str = "https://reque.cloud";
const APP_NAME: &str = "ReQue Print";

fn last_address_path() -> PathBuf {
    Store::default_path().with_file_name("last-address.txt")
}

pub fn load_last_address() -> String {
    std::fs::read_to_string(last_address_path()).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_ADDRESS.into())
}

pub fn save_last_address(address: &str) {
    let p = last_address_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, address);
}

fn auto() -> Result<auto_launch::AutoLaunch, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    auto_launch::AutoLaunchBuilder::new().set_app_name(APP_NAME).set_app_path(&exe.to_string_lossy()).set_args(&["--background"]).build().map_err(|e| e.to_string())
}

pub fn autostart_enabled() -> bool {
    auto().and_then(|a| a.is_enabled().map_err(|e| e.to_string())).unwrap_or(false)
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    let a = auto()?;
    if on { a.enable() } else { a.disable() }.map_err(|e| e.to_string())
}

#[cfg(windows)]
mod win {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, SetForegroundWindow, SW_SHOWNORMAL};

    /// Keeps the instance mutex and the "show" event alive for the life of the process.
    pub struct Instance {
        _mutex: HANDLE,
        show: HANDLE,
    }

    pub enum Start {
        First(Instance),
        /// Another copy is running; it was asked to show its window.
        Existing,
    }

    pub fn start() -> Start {
        unsafe {
            let mutex = CreateMutexW(None, false, w!("Local\\ReQuePrintSingleInstance")).ok();
            let already = GetLastError() == ERROR_ALREADY_EXISTS;
            let show = CreateEventW(None, false, false, w!("Local\\ReQuePrintShow")).ok();
            match (mutex, show) {
                (Some(m), Some(s)) if !already => Start::First(Instance { _mutex: m, show: s }),
                (_, Some(s)) if already => {
                    let _ = AllowSetForegroundWindow(u32::MAX); // let the running copy come to the front
                    let _ = SetEvent(s);
                    Start::Existing
                }
                // Couldn't create the objects (very unusual): run anyway rather than refuse to print.
                _ => Start::First(Instance { _mutex: HANDLE::default(), show: HANDLE::default() }),
            }
        }
    }

    impl Instance {
        /// True once if a second copy asked us to show the window.
        pub fn show_requested(&self) -> bool {
            !self.show.is_invalid() && unsafe { WaitForSingleObject(self.show, 0) } == WAIT_OBJECT_0
        }
    }

    pub fn bring_to_front() {
        unsafe {
            if let Ok(h) = FindWindowW(None, w!("ReQue Print")) {
                if !h.is_invalid() {
                    let _ = SetForegroundWindow(h);
                }
            }
        }
    }

    pub fn open_url(url: &str) {
        let u = windows::core::HSTRING::from(url);
        unsafe { ShellExecuteW(None, w!("open"), &u, None, None, SW_SHOWNORMAL) };
    }
}

#[cfg(windows)]
pub use win::{bring_to_front, open_url, start, Instance, Start};
