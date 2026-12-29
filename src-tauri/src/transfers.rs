//! Sending files and folders to another machine, and deciding what to do with
//! the ones it sends.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use portal_core::Error;
use portal_core::transport::{Offer, Transfer, send};
use portal_core::xfer::{self, Folder, MAX_BYTES};
use serde::Serialize;
use tauri::Emitter;
use tauri::async_runtime::spawn_blocking;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::app::{App, Attempt};
use crate::store::Machine;
use crate::{tray, words};

/// How long an incoming file waits for someone to answer. Shorter than the
/// sender is prepared to wait, so it hears a clean "no".
const PROMPT: Duration = Duration::from_secs(60);
/// Incoming transfers at once. A sender goes one at a time, so this is room
/// for two machines. More is likelier something trying to fill the disk.
pub const MAX_INCOMING: usize = 2;
/// The window can't use more updates than this.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// One card in the window. A finished one carries the outcome in `message`;
/// the details of a failure go to the log.
#[derive(Clone, Serialize)]
struct Status {
    direction: &'static str,
    phase: &'static str,
    name: String,
    peer: String,
    done: u64,
    /// -1 when unknown.
    total: i64,
    /// Position in the batch, from 1.
    index: usize,
    count: usize,
    message: String,
}

#[derive(Clone, Serialize)]
struct Question {
    id: String,
    name: String,
    size: i64,
    from: String,
    /// How many files, if it's a folder.
    files: Option<u64>,
}

/// Reports bytes going past to the window.
struct Progress<R> {
    inner: R,
    app: Arc<App>,
    status: Status,
    reported: Option<Instant>,
}

impl<R: AsyncRead + Unpin> AsyncRead for Progress<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.inner).poll_read(cx, buf))?;
        self.status.done += (buf.filled().len() - before) as u64;
        // The first read is also when a sender stops waiting for an answer.
        self.status.phase = "transferring";
        if self.reported.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
            self.reported = Some(Instant::now());
            self.app.emit("transfer:progress", &self.status);
        }
        Poll::Ready(Ok(()))
    }
}

fn base_name(path: &str) -> String {
    Path::new(path).file_name().map_or_else(|| path.into(), |n| n.to_string_lossy().into_owned())
}

/// Something about to be sent.
enum Item {
    File(tokio::fs::File),
    Folder(Folder),
}

impl App {
    fn finished(&self, direction: &'static str, name: &str, peer: &str, outcome: Result<String, String>) {
        let phase = if outcome.is_ok() { "done" } else { "failed" };
        let (Ok(message) | Err(message)) = outcome;
        let (name, peer) = (name.into(), peer.into());
        let status = Status { direction, phase, name, peer, done: 0, total: 0, index: 0, count: 0, message };
        self.emit("transfer:progress", status);
    }

    // ---- Sending ----

    /// Sends each path in turn. One failing says nothing about the rest, so
    /// all are tried. `typed` is a PIN just entered, "" for none.
    pub async fn send_all(
        self: &Arc<Self>,
        to: Machine,
        paths: Vec<String>,
        typed: &str,
    ) -> Result<(), String> {
        let who = to.label();
        let label = match &paths[..] {
            [] => return Err("no files to send".into()),
            [path] => base_name(path),
            _ => format!("{} items", paths.len()),
        };
        let pin = self.pin_for(&to, typed);
        let mut failed: Vec<(String, String)> = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            let name = base_name(path);
            let sent = self.send_one(&to, path, &name, (i + 1, paths.len()), &pin).await;
            match &sent {
                // Turned down by a person, so the PIN had already passed.
                Ok(()) | Err(Error::Refused(_)) => self.remember_pin(&to, &pin, true),
                Err(Error::WrongPin | Error::Unproven) => self.remember_pin(&to, &pin, false),
                Err(_) => {} // never got as far as the PIN
            }
            match sent {
                Ok(()) => {}
                // Every later one would be refused too: stop and ask.
                Err(Error::WrongPin) => {
                    self.finished("send", &label, &who, Err(format!("{who} needs its PIN.")));
                    let attempt = Attempt::Send(to, paths);
                    return Err(self.ask_pin(&who, !pin.is_empty(), attempt));
                }
                Err(e) => {
                    let friendly = words::send(&who, &name, self.store.settings().transport, &e);
                    log::error!("{friendly}  [{e}]");
                    failed.push((name, friendly));
                }
            }
        }

        let Some((_, first)) = failed.first().cloned() else {
            self.finished("send", &label, &who, Ok(format!("Sent to {who}.")));
            return Ok(());
        };
        let mut message = first.clone();
        if paths.len() > 1 {
            let names: Vec<_> = failed.iter().map(|(name, _)| name.as_str()).collect();
            message += &format!(" ({} of {} failed: {})", failed.len(), paths.len(), names.join(", "));
        }
        self.finished("send", &label, &who, Err(message));
        Err(first)
    }

    async fn send_one(
        self: &Arc<Self>,
        to: &Machine,
        path: &str,
        name: &str,
        (index, count): (usize, usize),
        pin: &str,
    ) -> Result<(), Error> {
        let mut status = Status {
            direction: "send",
            phase: "waiting",
            name: name.into(),
            peer: to.label(),
            done: 0,
            total: -1,
            index,
            count,
            message: String::new(),
        };
        self.emit("transfer:progress", &status);

        let (item, size) = open(path, name).await?;
        let folder = match &item {
            Item::Folder(folder) => Some(folder.files as u64),
            Item::File(_) => None,
        };
        let size_text = words::size(size);
        log::info!("Sending {name} ({}) to {}…", describe(folder, &size_text), to.label());
        if size > MAX_BYTES {
            let limit = words::size(MAX_BYTES);
            return Err(Error::Refused(format!("{name} is {size_text} — larger than the {limit} limit")));
        }
        status.total = size as i64;
        self.emit("transfer:progress", &status);

        let verify = self.verifier(to);
        let offer = Offer { name, size, folder, ticket: "" };
        let carrier = self.store.settings().transport;
        let progress = |inner| Progress { inner, app: self.clone(), status, reported: None };
        let sending = async {
            match item {
                Item::File(file) => {
                    let content: Box<dyn AsyncRead + Unpin + Send> = Box::new(file);
                    send(carrier, &to.host, to.port, verify.as_deref(), pin, offer, progress(content)).await
                }
                Item::Folder(folder) => {
                    let (content, mut pipe) = tokio::io::duplex(256 * 1024);
                    let content: Box<dyn AsyncRead + Unpin + Send> = Box::new(content);
                    let pack = async move { folder.pack(&mut pipe).await };
                    let (packed, sent) = tokio::join!(
                        pack,
                        send(carrier, &to.host, to.port, verify.as_deref(), pin, offer, progress(content))
                    );
                    match packed {
                        // Whatever stopped the reading is why the send failed.
                        // A broken pipe is the reverse: the send gave up first.
                        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
                            log::error!("Reading {name} failed: {e}");
                            Err(Error::Refused(format!("Something in {name} couldn't be read. See Logs.")))
                        }
                        _ => sent,
                    }
                }
            }
        };
        // Half an hour to answer and get going, and no slower than 1 MB/s.
        let limit = Duration::from_secs(30 * 60 + size / 1_000_000);
        timeout(limit, sending).await.map_err(|_| Error::Timeout)??;
        log::info!("Sent {name} to {}", to.label());
        Ok(())
    }

    // ---- Receiving ----

    pub async fn receive(self: Arc<Self>, mut transfer: Transfer) {
        let from = self.name_of(transfer.peer.ip());
        let outcome = self.take(&mut transfer, &from).await;
        transfer.finish(outcome.as_deref().map(|_| ()).map_err(String::as_str)).await;
    }

    /// Decides whether an offered file is wanted and saves it if so. Nothing
    /// has been sent yet when this is called, so a refusal costs nothing. The
    /// error is for the person at the other machine.
    async fn take(self: &Arc<Self>, transfer: &mut Transfer, from: &str) -> Result<String, String> {
        let Ok(_place) = self.incoming.try_acquire() else {
            log::warn!("Refused a file from {from}: already receiving {MAX_INCOMING}");
            return Err("that machine is already receiving files — try again shortly".into());
        };
        let Some(name) = xfer::safe_name(&transfer.name) else {
            log::warn!("Refused a file from {from}: unusable name {:?}", transfer.name);
            return Err("that file name can't be used on this machine".into());
        };
        let folder = transfer.folder;
        let what = describe(folder, &transfer.size.map_or("unknown size".into(), words::size));
        if transfer.size.is_some_and(|size| size > MAX_BYTES) {
            let limit = words::size(MAX_BYTES);
            log::warn!("Refused {name} from {from}: {what} is over the {limit} limit");
            return Err(format!("{name} is {what} — larger than the {limit} that machine accepts"));
        }
        let total = transfer.size.map_or(-1, |size| size as i64);
        if !self.store.settings().auto_accept_files {
            let question = Question {
                id: String::new(),
                name: name.clone(),
                size: total,
                from: from.into(),
                files: folder,
            };
            log::info!("{from} wants to send {name} ({what})");
            if !self.ask(question).await {
                return Err("declined on the other machine".into());
            }
        }

        let status = Status {
            direction: "receive",
            phase: "transferring",
            name: name.clone(),
            peer: from.into(),
            done: 0,
            total,
            index: 1,
            count: 1,
            message: String::new(),
        };
        self.emit("transfer:progress", &status);
        let dir = self.download_dir();
        let landed = async {
            let body =
                Progress { inner: transfer.accept().await?, app: self.clone(), status, reported: None };
            match folder {
                Some(_) => xfer::land_folder(&dir, &name, body, MAX_BYTES).await,
                None => xfer::land(&dir, &name, body, MAX_BYTES).await,
            }
        };
        match landed.await {
            Ok(path) => {
                log::info!("Received {name} from {from} — saved to {}", path.display());
                self.finished("receive", &name, from, Ok(format!("Saved to {}", path.display())));
                Ok(name)
            }
            Err(e) => {
                log::error!("Receiving {name} from {from} failed: {e}");
                let message = format!("Couldn't save {name}. See Logs for why.");
                self.finished("receive", &name, from, Err(message));
                Err(format!("{name} couldn't be saved on that machine"))
            }
        }
    }

    /// Puts an offer to the user.
    ///
    /// ponytail: the window shows one question at a time, so with two senders
    /// at once the first is left to time out. Queue them there if it matters.
    async fn ask(&self, mut question: Question) -> bool {
        question.id = self.next_question.fetch_add(1, Ordering::Relaxed).to_string();
        let (id, name, from) = (question.id.clone(), question.name.clone(), question.from.clone());
        let (answer, answered) = oneshot::channel();
        self.questions.lock().unwrap().insert(id.clone(), answer);
        // It may be sitting in the tray, where nobody would see the question.
        tray::show_window(&self.handle);
        self.emit("transfer:offer", question);
        let answer = timeout(PROMPT, answered).await;
        self.questions.lock().unwrap().remove(&id);
        match answer {
            Ok(yes) => {
                let yes = yes.unwrap_or(false);
                if !yes {
                    log::info!("Declined {name} from {from}");
                }
                yes
            }
            Err(_) => {
                self.emit("transfer:withdraw", id);
                log::warn!("No answer in time — refused {name} from {from}");
                false
            }
        }
    }

    fn emit(&self, event: &str, payload: impl Serialize + Clone) {
        let _ = self.handle.emit(event, payload);
    }
}

/// Errors are worded for the card in the window.
async fn open(path: &str, name: &str) -> Result<(Item, u64), Error> {
    let gone = |e: std::io::Error| {
        log::error!("Cannot read {path}: {e}");
        Error::Refused(format!("{name} can't be read any more — has it moved?"))
    };
    let info = tokio::fs::metadata(path).await.map_err(gone)?;
    if info.is_file() {
        return Ok((Item::File(tokio::fs::File::open(path).await.map_err(gone)?), info.len()));
    }
    if !info.is_dir() {
        return Err(Error::Refused(format!("{name} isn't a file or a folder")));
    }
    let root = PathBuf::from(path);
    let folder = spawn_blocking(move || Folder::scan(&root))
        .await
        .map_err(std::io::Error::other)
        .and_then(|scanned| scanned)
        .map_err(|e| {
            log::error!("Cannot read {path}: {e}");
            Error::Refused(format!("Something in {name} couldn't be read. See Logs."))
        })?;
    if folder.skipped > 0 {
        log::warn!("Leaving {} links or special files out of {name}", folder.skipped);
    }
    let size = folder.size;
    Ok((Item::Folder(folder), size))
}

fn describe(folder: Option<u64>, size: &str) -> String {
    match folder {
        Some(1) => format!("folder, 1 file, {size}"),
        Some(files) => format!("folder, {files} files, {size}"),
        None => size.into(),
    }
}
