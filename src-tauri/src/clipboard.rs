//! Keeping the clipboard the same on both machines while a session lasts.

use std::sync::Arc;
use std::time::Duration;

use portal_core::protocol::MAX_CLIPBOARD_BYTES;
use tauri::async_runtime::{JoinHandle, spawn, spawn_blocking};
use tokio::time::sleep;

use crate::app::App;

/// No system offers a portable "it changed" signal, so look now and then.
const POLL: Duration = Duration::from_millis(700);

#[derive(Default)]
pub struct Clipboard {
    /// Kept open: on Linux, copied text lives only as long as its owner.
    board: Option<arboard::Clipboard>,
    /// The last text sent or received. Without it the two machines would hand
    /// the same text back and forth forever.
    seen: String,
}

impl Clipboard {
    fn board(&mut self) -> Result<&mut arboard::Clipboard, arboard::Error> {
        if self.board.is_none() {
            self.board = Some(arboard::Clipboard::new()?);
        }
        Ok(self.board.as_mut().expect("just opened"))
    }

    /// What's on it, if that's text and new.
    fn fresh(&mut self) -> Option<String> {
        let text = self.board().ok()?.get_text().ok()?;
        if text.is_empty() || text.len() > MAX_CLIPBOARD_BYTES || text == self.seen {
            return None;
        }
        self.seen.clone_from(&text);
        Some(text)
    }

    fn set(&mut self, text: String) -> Result<(), arboard::Error> {
        self.seen.clone_from(&text);
        self.board()?.set_text(text)
    }
}

/// Shares every copy made here until the task is aborted.
///
/// `push_now` is for the controlling side: copy here, jump there, paste. The
/// other side must not, or the two clipboards would cross on the way and end
/// up swapped. It only sends what is copied from then on.
pub fn share(app: Arc<App>, push_now: bool) -> JoinHandle<()> {
    spawn(async move {
        let mut push = push_now;
        loop {
            let clipboard = app.clipboard.clone();
            // Reading waits on whichever program owns the text.
            let fresh = spawn_blocking(move || clipboard.lock().unwrap().fresh()).await;
            if let (true, Ok(Some(text))) = (push, fresh)
                && let Err(e) = app.session.send_clipboard(text).await
            {
                log::warn!("Could not share the clipboard: {e}");
            }
            push = true;
            sleep(POLL).await;
        }
    })
}

/// Puts the other machine's copy on this one's clipboard.
pub fn receive(app: &App, text: String) {
    if !app.store.settings().clipboard_sync {
        return;
    }
    let clipboard = app.clipboard.clone();
    spawn_blocking(move || {
        if let Err(e) = clipboard.lock().unwrap().set(text) {
            log::warn!("Could not set the clipboard: {e}");
        }
    });
}
