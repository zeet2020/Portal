//! The activity log: what Settings → Logs shows, plus a file, so a dropped
//! session can still be worked out after a restart.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use jiff::ZonedDateTime;
use log::{Level, LevelFilter, Log, Metadata, Record};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

const IN_MEMORY: usize = 1000;
/// When the file rolls over to `portal.log.1`. Weeks of normal use.
const MAX_FILE: u64 = 5 << 20;

#[derive(Clone, Serialize)]
pub struct Entry {
    time: String,
    level: String,
    message: String,
}

struct Logger {
    app: AppHandle,
    path: PathBuf,
    state: Mutex<State>,
}

struct State {
    entries: VecDeque<Entry>,
    file: Option<File>,
    size: u64,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

pub fn now() -> String {
    ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

pub fn start(app: AppHandle, path: PathBuf) {
    let state = State { entries: VecDeque::new(), file: None, size: 0 };
    let logger = LOGGER.get_or_init(|| Logger { app, path, state: Mutex::new(state) });
    let opened = logger.open(&mut logger.state.lock().unwrap());
    if log::set_logger(logger).is_ok() {
        log::set_max_level(LevelFilter::Debug);
    }
    if let Err(e) = opened {
        log::warn!("Could not open {}: {e}. Logging to this window only", logger.path.display());
    }
}

/// Oldest first.
pub fn entries() -> Vec<Entry> {
    LOGGER.get().map_or(Vec::new(), |l| l.state.lock().unwrap().entries.iter().cloned().collect())
}

pub fn clear() {
    if let Some(logger) = LOGGER.get() {
        logger.state.lock().unwrap().entries.clear();
    }
    log::info!("Log cleared");
}

/// "" when there is no file.
pub fn file() -> String {
    LOGGER
        .get()
        .filter(|l| l.state.lock().unwrap().file.is_some())
        .map_or(String::new(), |l| l.path.display().to_string())
}

impl Logger {
    fn open(&self, state: &mut State) -> std::io::Result<()> {
        state.file = None;
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() >= MAX_FILE) {
            let _ = std::fs::rename(&self.path, self.path.with_extension("log.1"));
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&self.path)?;
        state.size = file.metadata()?.len();
        state.file = Some(file);
        Ok(())
    }
}

impl Log for Logger {
    /// Only what Portal itself says, not every library underneath it.
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.target().starts_with("portal") && metadata.level() <= Level::Debug
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let entry = Entry {
            time: now(),
            level: record.level().as_str().to_lowercase(),
            message: record.args().to_string(),
        };
        let stamp = ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S%.3f%:z");
        // One entry, one line: messages can quote what other machines send.
        let line = format!("{stamp} {:<5} {}\n", record.level(), entry.message.replace('\n', " "));

        let mut state = self.state.lock().unwrap();
        if state.entries.len() == IN_MEMORY {
            state.entries.pop_front();
        }
        state.entries.push_back(entry.clone());
        if let Some(Ok(())) = state.file.as_mut().map(|f| f.write_all(line.as_bytes())) {
            state.size += line.len() as u64;
            if state.size >= MAX_FILE {
                let _ = self.open(&mut state);
            }
        }
        drop(state);
        let _ = self.app.emit("log:append", entry);
    }

    fn flush(&self) {}
}

#[cfg(test)]
mod tests {
    #[test]
    fn times_are_ones_the_page_can_read() {
        let now = super::now();
        let read: jiff::Timestamp = now.parse().unwrap();
        assert!(read.duration_since(jiff::Timestamp::now()).abs().as_secs() < 5, "{now}");
        assert_eq!(now.len(), "2026-12-29T23:17:25+05:30".len(), "{now}");
    }
}
