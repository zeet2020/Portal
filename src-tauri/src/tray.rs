//! The tray icon and its menu. Everything here runs on the main thread, where
//! the desktop toolkits want it.

use std::sync::Arc;

use portal_core::session::State;
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

use crate::app::App;
use crate::store::Machine;

const ID: &str = "portal";
/// Machines offered directly. The window is there for the rest.
const MAX_JUMPS: usize = 3;

/// What the tray says. Kept to tell when it needs redrawing: on Linux every
/// change republishes the whole menu, under the pointer if it's open.
#[derive(Debug, PartialEq)]
pub struct Contents {
    status: String,
    exit: String,
    in_session: bool,
    /// (instance id, name)
    jumps: Vec<(String, String)>,
}

impl Contents {
    pub fn new(state: State, peer: &str, machines: impl Iterator<Item = Machine>) -> Contents {
        let peer = if peer.is_empty() { "remote machine" } else { peer };
        // The exit item names the machine: "Quit Portal" sits right below it.
        let (status, exit) = match state {
            State::Controlling => (format!("Controlling {peer}"), format!("Exit {peer}")),
            State::BeingControlled => (format!("Controlled by {peer}"), format!("Exit {peer}")),
            State::Idle => ("Idle".into(), "Exit portal".into()),
        };
        let in_session = state != State::Idle;
        let mut jumps: Vec<_> = machines.map(|m| (m.instance_id, m.name)).collect();
        // By name, then by id since names repeat: the order must not change
        // between looking at the menu and clicking in it.
        jumps.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
        jumps.truncate(if in_session { 0 } else { MAX_JUMPS });
        Contents { status, exit, in_session, jumps }
    }
}

/// Whether there is an icon to come back from. Without one, closing the
/// window has to quit rather than hide.
pub fn shown(app: &AppHandle) -> bool {
    app.tray_by_id(ID).is_some()
}

pub fn show(app: &AppHandle) -> tauri::Result<()> {
    if shown(app) {
        return Ok(());
    }
    TrayIconBuilder::with_id(ID)
        .icon(tauri::include_image!("icons/tray.png"))
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| on_menu(app, event.id().as_ref()))
        .on_tray_icon_event(|tray, event| {
            let clicked = matches!(
                event,
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
            );
            if clicked {
                show_window(tray.app_handle());
            }
        })
        .build(app)?;
    refresh(&app.state::<Arc<App>>(), true)
}

pub fn hide(app: &AppHandle) {
    drop(app.remove_tray_by_id(ID));
}

/// Redraws the tray if what it says has changed, or if told to.
pub fn refresh(app: &App, redraw: bool) -> tauri::Result<()> {
    let Some(tray) = app.handle.tray_by_id(ID) else { return Ok(()) };
    let contents = app.tray_contents();
    let mut shown = app.tray.lock().unwrap();
    if !redraw && shown.as_ref() == Some(&contents) {
        return Ok(());
    }

    let item = |id: &str, text: &str, enabled| {
        MenuItemBuilder::with_id(id, text).enabled(enabled).build(&app.handle)
    };
    let mut menu = MenuBuilder::new(&app.handle).item(&item("status", &contents.status, false)?).separator();
    for (id, name) in &contents.jumps {
        // The id, not the position: a click always reaches the machine named.
        menu = menu.item(&item(&format!("jump:{id}"), &format!("Jump to {name}"), true)?);
    }
    if !contents.jumps.is_empty() {
        menu = menu.separator();
    }
    let menu = menu
        .item(&item("exit", &contents.exit, contents.in_session)?)
        .separator()
        .item(&item("show", "Show Portal", true)?)
        .separator()
        .item(&item("quit", "Quit Portal", true)?)
        .build()?;
    tray.set_menu(Some(menu))?;
    let mut tooltip = contents.status.clone();
    tooltip[..1].make_ascii_lowercase();
    tray.set_tooltip(Some(format!("Portal — {tooltip}")))?;
    *shown = Some(contents);
    Ok(())
}

fn on_menu(handle: &AppHandle, id: &str) {
    let app = handle.state::<Arc<App>>().inner().clone();
    match id {
        "show" => show_window(handle),
        "quit" => app.quit(),
        "exit" => {
            tauri::async_runtime::spawn(async move { app.session.disconnect().await });
        }
        id => {
            if let Some(machine) = id.strip_prefix("jump:").and_then(|id| app.find(id).ok()) {
                // Failures are reported on the way.
                tauri::async_runtime::spawn(async move { app.jump(machine, "").await });
            }
        }
    }
}

/// Brings the window back from the tray, and in front of whatever is there.
pub fn show_window(handle: &AppHandle) {
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jumps_are_stable_and_only_offered_when_idle() {
        let machines = || {
            [("3", "b"), ("2", "a"), ("1", "b"), ("9", "z")].into_iter().map(|(id, name)| Machine {
                instance_id: id.into(),
                name: name.into(),
                ..Default::default()
            })
        };
        let idle = Contents::new(State::Idle, "", machines());
        let ids: Vec<_> = idle.jumps.iter().map(|j| j.0.as_str()).collect();
        assert_eq!(ids, ["2", "1", "3"]);
        assert_eq!((idle.exit.as_str(), idle.in_session), ("Exit portal", false));
        let busy = Contents::new(State::Controlling, "desk", machines());
        assert_eq!((busy.status.as_str(), busy.exit.as_str()), ("Controlling desk", "Exit desk"));
        assert!(busy.jumps.is_empty());
    }
}
