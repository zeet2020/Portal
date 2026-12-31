// No console window behind the app on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod clipboard;
mod logs;
mod store;
mod transfers;
mod tray;
mod update;
mod words;

use std::sync::Arc;

use tauri::webview::WebviewWindowBuilder;
use tauri::window::Color;
use tauri::{Manager, RunEvent, WebviewUrl, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use crate::app::App;
use crate::store::Store;

fn main() {
    // The same program is also the service for when nobody is signed in and,
    // on Windows, for the lock screen.
    if let Some(code) = portal_core::service::role() {
        std::process::exit(code);
    }

    let built = tauri::Builder::default()
        // Windows stops calling a program's keyboard hook while one of its own
        // windows is in front, if it also asks for raw keyboard input. Tauri's
        // window library does by default. Jumping from the window then sent
        // the mouse but no keys, not even the ones that end the session.
        .device_event_filter(tauri::DeviceEventFilter::Always)
        // First, so a second launch goes no further than raising the window of
        // the one already running. Two would fight over the keyboard.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| tray::show_window(app)))
        .plugin(tauri_plugin_dialog::init())
        // The name the Go version registered under, so this takes over its
        // login entry instead of adding a second one.
        .plugin(tauri_plugin_autostart::Builder::new().app_name("portal").arg("--hidden").build())
        .invoke_handler(tauri::generate_handler![
            app::about,
            app::check_update,
            app::choose_download_dir,
            app::clear_logs,
            app::connect,
            app::connect_manual,
            app::disconnect,
            app::forget_recent,
            app::get_logs,
            app::get_settings,
            app::list_devices,
            app::list_recent,
            app::log_file,
            app::open_url,
            app::quit,
            app::refresh_devices,
            app::respond_transfer,
            app::select_files,
            app::self_info,
            app::send_files,
            app::session_state,
            app::set_pin,
            app::set_switch,
            app::set_transport,
            app::submit_pin,
        ])
        .setup(|tauri| setup(tauri.handle()))
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let handle = window.app_handle();
                if tray::shown(handle) && !handle.state::<Arc<App>>().quitting() {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!());

    match built {
        Ok(tauri) => tauri.run(|handle, event| {
            if let RunEvent::Exit = event
                && let Some(app) = handle.try_state::<Arc<App>>()
            {
                tauri::async_runtime::block_on(app.stop());
            }
        }),
        Err(e) => {
            eprintln!("portal: {e}");
            std::process::exit(1);
        }
    }
}

fn setup(handle: &tauri::AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "linux")]
    if !only_instance() {
        eprintln!("Portal is already running for this user in another session");
        std::process::exit(0);
    }

    #[cfg(target_os = "linux")]
    if let (Ok(home), Ok(binary)) = (handle.path().home_dir(), tauri::process::current_binary(&handle.env()))
    {
        repoint(&home.join(".config/autostart/portal.desktop"), GO_BINARY, &binary);
    }

    let dir = store::config_dir(&handle.path().config_dir()?);
    std::fs::create_dir_all(&dir)?;
    logs::start(handle.clone(), dir.join("portal.log"));
    let (store, warning) = Store::open(dir.clone());
    let tray_enabled = store.settings().tray_enabled;
    tauri::async_runtime::block_on(App::start(handle.clone(), dir, store))?;

    if tray_enabled && let Err(e) = tray::show(handle) {
        log::error!("Could not show the tray icon: {e}");
    }
    // Hiding with no tray icon would leave it running with no way in.
    let hidden = std::env::args().any(|arg| arg == "--hidden") && tray::shown(handle);
    WebviewWindowBuilder::new(handle, "main", WebviewUrl::default())
        .title("Portal")
        .inner_size(960.0, 640.0)
        // Fixed-width columns: any larger is only more empty space.
        .min_inner_size(960.0, 640.0)
        .max_inner_size(960.0, 640.0)
        // The limits alone fix the size on Linux. A window GTK calls not
        // resizable takes its height from the page instead.
        .resizable(cfg!(target_os = "linux"))
        .maximizable(false)
        .background_color(Color(6, 7, 15, 255))
        .visible(!hidden)
        .build()?;

    if let Some(warning) = warning {
        log::error!("{warning}");
        handle.dialog().message(warning).title("Portal").kind(MessageDialogKind::Warning).show(|_| {});
    }
    Ok(())
}

#[cfg(target_os = "linux")]
const GO_BINARY: &str = "/usr/local/bin/portal";

/// The Go version was installed elsewhere. Once it is gone, a login entry it
/// left would start nothing. Only the path changes: the desktop's own settings
/// may have switched the entry off, and that has to last.
#[cfg(target_os = "linux")]
fn repoint(entry: &std::path::Path, old: &str, new: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(entry) else { return };
    let was = format!("Exec={old} ");
    if text.contains(&was) && !std::path::Path::new(old).exists() {
        let _ = std::fs::write(entry, text.replace(&was, &format!("Exec={} ", new.display())));
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn a_dead_login_entry_is_repointed() {
    let dir = std::env::temp_dir().join(format!("portal-login-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (entry, old, new) = (dir.join("portal.desktop"), dir.join("old"), dir.join("new"));
    let before = format!("[Desktop Entry]\nExec={} --hidden\nHidden=true\n", old.display());
    std::fs::write(&entry, &before).unwrap();

    std::fs::write(&old, "").unwrap();
    repoint(&entry, old.to_str().unwrap(), &new);
    assert_eq!(std::fs::read_to_string(&entry).unwrap(), before, "the old one still works");

    std::fs::remove_file(&old).unwrap();
    repoint(&entry, old.to_str().unwrap(), &new);
    let after = std::fs::read_to_string(&entry).unwrap();
    assert_eq!(after, before.replace("/old ", "/new "));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Takes a lock shared by every session of this user. The single-instance
/// plugin only sees its own desktop session, and `ssh -X` makes another. The
/// Go version takes the same lock, so the two can't run side by side either.
#[cfg(target_os = "linux")]
fn only_instance() -> bool {
    use std::fs::{File, TryLockError};
    static LOCK: std::sync::OnceLock<File> = std::sync::OnceLock::new();

    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else { return true };
    let path = std::path::Path::new(&dir).join("portal.lock");
    let opened = File::options().read(true).write(true).create(true).truncate(false).open(&path);
    match opened.map(|file| (file.try_lock(), file)) {
        Ok((Ok(()), file)) => LOCK.set(file).is_ok(),
        Ok((Err(TryLockError::WouldBlock), _)) => false,
        // Trouble with the lock itself must never stop the app.
        Ok((Err(TryLockError::Error(e)), _)) | Err(e) => {
            eprintln!("portal: instance lock {}: {e}", path.display());
            true
        }
    }
}
