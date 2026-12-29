//! Keeping the clipboard the same on both machines while a session lasts. Text
//! goes at once. Of copied files only a list goes, and only when the person
//! does: on jumping to the other machine, or on coming back from it. They are
//! fetched when they are pasted (see `portal_core::paste`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use portal_core::paste::{Copied as CopiedFiles, Pasteboard};
use portal_core::protocol::MAX_CLIPBOARD_BYTES;
use tauri::async_runtime::{JoinHandle, spawn, spawn_blocking};
#[cfg(target_os = "linux")]
use tauri::{AppHandle, Manager};
use tokio::time::sleep;

use crate::app::App;

/// No system offers a portable "it changed" signal, so look now and then.
const POLL: Duration = Duration::from_millis(700);

#[derive(Clone, Debug, PartialEq)]
pub enum Copied {
    Text(String),
    /// With when each was last changed, so that one edited and copied again
    /// counts as new.
    Files(Vec<(PathBuf, SystemTime)>),
}

fn paths(files: Vec<(PathBuf, SystemTime)>) -> Vec<PathBuf> {
    files.into_iter().map(|(path, _)| path).collect()
}

#[derive(Default)]
pub struct Clipboard {
    /// Kept open: on Linux, copied text lives only as long as its owner.
    board: Option<arboard::Clipboard>,
    /// What was last sent or received. Without it the two machines would hand
    /// the same thing back and forth forever.
    seen: Option<Copied>,
}

impl Clipboard {
    fn board(&mut self) -> Result<&mut arboard::Clipboard, arboard::Error> {
        if self.board.is_none() {
            self.board = Some(arboard::Clipboard::new()?);
        }
        Ok(self.board.as_mut().expect("just opened"))
    }

    pub fn read(&mut self) -> Option<Copied> {
        let board = self.board().ok()?;
        // Files first: file managers offer their paths as text as well.
        match board.get().file_list() {
            Ok(files) if !files.is_empty() => {
                let dated = files.into_iter().map(|path| {
                    let changed = path.metadata()?.modified()?;
                    Ok((path, changed))
                });
                // Nothing at all if some are gone.
                dated.collect::<std::io::Result<_>>().ok().map(Copied::Files)
            }
            _ => board.get_text().ok().filter(|text| !text.is_empty()).map(Copied::Text),
        }
    }

    /// What's on it, if that's new and can be shared.
    fn fresh(&mut self) -> Option<Copied> {
        let now = self.read()?;
        let too_long = matches!(&now, Copied::Text(text) if text.len() > MAX_CLIPBOARD_BYTES);
        if too_long || self.seen.as_ref() == Some(&now) {
            return None;
        }
        self.seen = Some(now.clone());
        Some(now)
    }

    fn set_text(&mut self, text: String) -> Result<(), arboard::Error> {
        self.seen = Some(Copied::Text(text.clone()));
        self.board()?.set_text(text)
    }

    /// Puts files on it, as if they had been copied here. Waits for the main
    /// thread, so it can't be called from there.
    #[cfg(target_os = "linux")]
    fn set_files(&mut self, handle: &AppHandle, files: Vec<PathBuf>) -> Result<(), arboard::Error> {
        if !offer_files(handle, &files) {
            self.board()?.set().file_list(&files)?;
        }
        // As it reads back, which needn't be how it was written.
        self.seen = self.read();
        Ok(())
    }
}

/// Nemo, Nautilus and others paste only files offered in a format of their
/// own, which `arboard` doesn't write. False if this isn't the way to do it:
/// on Wayland, only a window in use may set the clipboard like this.
#[cfg(target_os = "linux")]
fn offer_files(handle: &AppHandle, files: &[PathBuf]) -> bool {
    let uris: Vec<String> = files
        .iter()
        .filter_map(|path| gtk::glib::filename_to_uri(path, None).ok())
        .map(|uri| uri.to_string())
        .collect();
    let (done, outcome) = std::sync::mpsc::channel();
    let asked = handle.run_on_main_thread(move || {
        let _ = done.send(own_clipboard(uris));
    });
    asked.is_ok() && outcome.recv().unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn own_clipboard(uris: Vec<String>) -> bool {
    use gtk::gdk::{self, prelude::*};
    use gtk::{TargetEntry, TargetFlags};

    if !gdk::Display::default().is_some_and(|display| display.backend().is_x11()) {
        return false;
    }
    let formats = ["text/uri-list", "x-special/gnome-copied-files"];
    let targets = [0, 1].map(|i| TargetEntry::new(formats[i as usize], TargetFlags::empty(), i));
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    clipboard.set_with_data(&targets, move |_, wanted, format| match format {
        0 => drop(wanted.set_uris(&uris.iter().map(String::as_str).collect::<Vec<_>>())),
        _ => wanted.set(&wanted.target(), 8, format!("copy\n{}", uris.join("\n")).as_bytes()),
    })
}

async fn fresh(app: &App) -> Option<Copied> {
    let clipboard = app.clipboard.clone();
    // Reading waits on whichever program owns what's there.
    spawn_blocking(move || clipboard.lock().unwrap().fresh()).await.ok().flatten()
}

/// Shares every copy made here until the task is aborted.
///
/// What is there already is only for the controlling side to send: copy here,
/// jump there, paste. The other side must not, or the two clipboards would
/// cross on the way and end up swapped. It only sends what is copied from then
/// on, and files not before the session ends (see `leave`).
pub fn share(app: Arc<App>, controlling: bool) -> JoinHandle<()> {
    spawn(async move {
        if let Err(e) = app.session.invite_files(app.port(), app.fingerprint.clone()).await {
            log::warn!("Could not offer to take copied files: {e}");
        }
        let mut first = true;
        loop {
            let push = controlling || !first;
            match fresh(&app).await {
                Some(Copied::Text(text)) if push => {
                    app.copied.lock().unwrap().files = None;
                    if let Err(e) = app.session.send_clipboard(text).await {
                        log::warn!("Could not share the clipboard: {e}");
                    }
                }
                // Nobody can copy files on the controlling side meanwhile, only
                // change them, and that shouldn't send them over and over.
                Some(Copied::Files(files)) if controlling == first => {
                    app.copied.lock().unwrap().files = Some(paths(files));
                    if controlling {
                        app.send_copied();
                    }
                }
                _ => {}
            }
            first = false;
            sleep(POLL).await;
        }
    })
}

/// Sends word of files copied here after whoever copied them, now that they
/// have gone back to their own machine.
pub fn leave(app: Arc<App>, controlled: bool) {
    spawn(async move {
        // Copying and leaving can both fit between two looks.
        if controlled && let Some(copied) = fresh(&app).await {
            app.copied.lock().unwrap().files = match copied {
                Copied::Files(files) => Some(paths(files)),
                Copied::Text(_) => None,
            };
        }
        app.send_copied();
        if app.copied.lock().unwrap().files.is_some() {
            log::warn!(
                "The files copied here can't be pasted there: that machine doesn't share its clipboard, or its \
                 Portal is too old"
            );
        }
    });
}

/// Puts files copied on the other machine on this one's clipboard. None of
/// their contents are here until something reads them.
pub fn receive_files(app: Arc<App>, copied: CopiedFiles) {
    if !app.store.settings().clipboard_sync {
        return;
    }
    app.copied.lock().unwrap().files = None; // replaced by these
    let (from, files) = (app.name_of(copied.from), copied.files);
    spawn(async move {
        let runtime = tokio::runtime::Handle::current();
        let put = spawn_blocking(move || put_files(&app, copied, runtime).map_err(|e| (app, e)));
        match put.await {
            Ok(Ok(())) => log::info!("{files} files copied on {from} can be pasted here"),
            Ok(Err((app, e))) => {
                app.problem(format!("The files copied on {from} can't be pasted here: {e}"));
            }
            Err(e) => log::error!("Copied files from {from}: {e}"),
        }
    });
}

fn put_files(app: &App, copied: CopiedFiles, runtime: tokio::runtime::Handle) -> std::io::Result<()> {
    let carrier = app.store.settings().transport;
    let mut lock = app.pasteboard.lock().unwrap();
    if lock.is_none() {
        #[cfg(target_os = "linux")]
        let new = {
            // Somewhere private that doesn't outlast the login.
            let dir = app.handle.path().runtime_dir().or_else(|_| app.handle.path().app_cache_dir());
            Pasteboard::new(&dir.map_err(std::io::Error::other)?.join("portal-paste"), runtime)?
        };
        #[cfg(windows)]
        let new = Pasteboard::new(runtime)?;
        *lock = Some(new);
    }
    let board = lock.as_ref().expect("just made");
    #[cfg(target_os = "linux")]
    {
        let paths = board.add(copied, carrier);
        // The main thread waits for this one when quitting, and the clipboard
        // waits for the main thread.
        drop(lock);
        app.clipboard.lock().unwrap().set_files(&app.handle, paths).map_err(std::io::Error::other)
    }
    #[cfg(windows)]
    board.offer(copied, carrier)
}

/// Puts the other machine's copy on this one's clipboard.
pub fn receive(app: &App, text: String) {
    if !app.store.settings().clipboard_sync {
        return;
    }
    app.copied.lock().unwrap().files = None; // replaced by this
    let clipboard = app.clipboard.clone();
    spawn_blocking(move || {
        if let Err(e) = clipboard.lock().unwrap().set_text(text) {
            log::warn!("Could not set the clipboard: {e}");
        }
    });
}
