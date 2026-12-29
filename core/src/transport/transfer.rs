//! Sending one file or folder, on a connection of its own.
//!
//! A `POST` that waits for `100 Continue` before any of the file moves,
//! so a refusal costs nothing. When the receiver has a PIN, both prove it
//! first: the receiver in `103 Early Hints` responses, the sender in a line of
//! its own between them. The sender sends nothing more without that.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf};
use tokio::select;
use tokio::time::{Instant, Sleep, sleep, timeout};

use super::http::{FILE_PATH, FOLDER_PATH, Head, TICKET, bad, read_head, respond};
use super::{Carrier, Io, Link, Verify, dial};
use crate::Error;
use crate::secure::{self, Binding};

const DIAL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the receiver may think about it. Longer than its own prompt
/// stays up, so its timeout arrives as a clean refusal.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(90);
/// How long to let the far end read a final response before hanging up.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// How long a sender may go quiet half-way. One that went to sleep never says
/// goodbye, and would otherwise tie up this machine's receiving for good.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the sender may take to prove the PIN, which it does by itself.
const PROOF_TIMEOUT: Duration = Duration::from_secs(5);

// ---- Receiving ----

/// An incoming file or folder, before any of it has been sent.
pub struct Transfer {
    pub peer: SocketAddr,
    pub name: String,
    /// `None` when the sender didn't say.
    pub size: Option<u64>,
    /// How many files are in it, if it's a folder. The sender's word only.
    pub folder: Option<u64>,
    /// Whether it's a list of files copied on the other machine (see `paste`).
    pub(crate) to_paste: bool,
    /// What it gets in by: the ticket if it's such a list, else the start of
    /// proving the PIN. Checked by the session before anyone else sees this.
    pub(crate) auth: String,
    pub(crate) binding: Binding,
    chunked: bool,
    io: Io,
}

impl Transfer {
    pub(super) fn new(link: Link, head: &Head) -> Transfer {
        let ticket = head.header(TICKET);
        Transfer {
            peer: link.peer,
            name: head.header("x-portal-name").into(),
            size: head.header("content-length").parse().ok(),
            folder: (head.path == FOLDER_PATH).then(|| head.header("x-portal-files").parse().unwrap_or(0)),
            to_paste: !ticket.is_empty(),
            auth: if ticket.is_empty() { head.header("x-portal-auth") } else { ticket }.into(),
            binding: link.binding,
            chunked: head.header("transfer-encoding").eq_ignore_ascii_case("chunked"),
            io: link.io,
        }
    }

    /// Answers the sender's `auth`, and returns its proof of the PIN.
    pub(crate) async fn ask_proof(&mut self, answer: &str) -> io::Result<String> {
        self.hint("X-Portal-Auth", answer).await?;
        let proof = timeout(PROOF_TIMEOUT, read_head(&mut self.io)).await??;
        Ok(String::from_utf8_lossy(&proof).trim().into())
    }

    /// Shows the sender this machine knows the PIN.
    pub(crate) async fn prove(&mut self, proof: &str) -> io::Result<()> {
        self.hint("X-Portal-Proof", proof).await
    }

    async fn hint(&mut self, header: &str, value: &str) -> io::Result<()> {
        let hint = format!("HTTP/1.1 103 Early Hints\r\n{header}: {value}\r\n\r\n");
        self.io.write_all(hint.as_bytes()).await?;
        self.io.flush().await
    }

    /// Says yes, and returns the bytes: a file's contents, or a folder as
    /// packed by `xfer::Folder`.
    pub async fn accept(&mut self) -> io::Result<Body<'_>> {
        self.io.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        self.io.flush().await?;
        let left = match self.size {
            Some(size) => size,
            // Go sends an empty file chunked, since it can't tell "empty" from
            // "unknown length". Every other file has a length.
            None if self.chunked => {
                let mut line = String::new();
                (&mut self.io).take(16).read_line(&mut line).await?;
                if line.trim_end() != "0" {
                    return Err(bad("file of unknown size"));
                }
                0
            }
            None => return Err(bad("file of unknown size")),
        };
        Ok(Body { io: &mut self.io, left, stalled: Box::pin(sleep(STALL_TIMEOUT)) })
    }

    /// Reports how it went: `Err` carries the reason, worded for the person
    /// at the sending machine.
    pub async fn finish(mut self, outcome: Result<(), &str>) {
        let sent = match outcome {
            Ok(()) => respond(&mut self.io, "204 No Content", "").await,
            Err(why) => respond(&mut self.io, "403 Forbidden", why).await,
        };
        if sent.is_ok() && self.io.shutdown().await.is_ok() {
            // Same reason as in `conn`: don't reset the socket under the reply.
            let _ = timeout(CLOSE_GRACE, tokio::io::copy(&mut self.io, &mut tokio::io::sink())).await;
        }
    }
}

/// What is being sent. Fails if the connection drops or goes quiet before the
/// end, so a truncated file can't pass for a whole one.
pub struct Body<'a> {
    io: &'a mut Io,
    left: u64,
    stalled: Pin<Box<Sleep>>,
}

impl AsyncRead for Body<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.left == 0 || buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let want = buf.remaining().min(self.left.try_into().unwrap_or(usize::MAX));
        let mut part = ReadBuf::new(buf.initialize_unfilled_to(want));
        if Pin::new(&mut *self.io).poll_read(cx, &mut part)?.is_pending() {
            return self.stalled.as_mut().poll(cx).map(|()| Err(io::ErrorKind::TimedOut.into()));
        }
        let n = part.filled().len();
        if n == 0 {
            return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
        }
        buf.advance(n);
        self.left -= n as u64;
        self.stalled.as_mut().reset(Instant::now() + STALL_TIMEOUT);
        Poll::Ready(Ok(()))
    }
}

// ---- Sending ----

pub struct Offer<'a> {
    pub name: &'a str,
    pub size: u64,
    /// How many files are in it, if it's a folder.
    pub folder: Option<u64>,
    /// From the receiver's `PasteHere`, for a list of copied files. It takes
    /// the place of the PIN. "" for files sent in the ordinary way.
    pub ticket: &'a str,
}

/// Sends the `offer.size` bytes of `content`. Returns once the receiver has
/// saved it. `pin` is the receiver's, "" for none.
pub async fn send(
    carrier: Carrier,
    host: &str,
    port: u16,
    verify: Option<&Verify>,
    pin: &str,
    offer: Offer<'_>,
    content: impl AsyncRead + Unpin,
) -> Result<(), Error> {
    let Offer { name, size, folder, ticket } = offer;
    let link =
        timeout(DIAL_TIMEOUT, dial(carrier, host, port, verify)).await.map_err(|_| Error::Timeout)??;
    let (mut reader, mut writer) = tokio::io::split(link.io);
    let mut reader = tokio::io::BufReader::new(&mut reader);

    let (mut opening, auth) = match pin {
        "" => (None, String::new()),
        pin => {
            let (opening, auth) = secure::open(pin, &link.binding)?;
            (Some(opening), format!("X-Portal-Auth: {auth}\r\n"))
        }
    };
    // A file name may contain a newline; a header must not.
    let name: String = name.chars().map(|c| if c.is_control() { '_' } else { c }).collect();
    let (path, files) = match folder {
        Some(files) => (FOLDER_PATH, format!("X-Portal-Files: {files}\r\n")),
        None => (FILE_PATH, String::new()),
    };
    let ticket = match ticket {
        "" => String::new(),
        ticket => format!("{TICKET}: {ticket}\r\n"),
    };
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: portal\r\nX-Portal-Name: {name}\r\n{files}{auth}{ticket}\
         Expect: 100-continue\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
    );
    writer.write_all(request.as_bytes()).await?;
    writer.flush().await?;

    let mut proven = pin.is_empty();
    let mut expected = None;
    loop {
        let head = timeout(ANSWER_TIMEOUT, read_head(&mut reader)).await.map_err(|_| Error::Timeout)??;
        let head = Head::response(&head)?;
        match head.status {
            100 => break,
            103 => match opening.take() {
                Some(opening) => {
                    let proofs = opening.finish(head.header("x-portal-auth")).ok_or(Error::Unproven)?;
                    writer.write_all(format!("{}\r\n\r\n", proofs.caller).as_bytes()).await?;
                    writer.flush().await?;
                    expected = Some(proofs.answerer);
                }
                None => proven |= expected.as_deref() == Some(head.header("x-portal-proof")),
            },
            404 if folder.is_some() => {
                return Err(Error::Refused(
                    "that machine's Portal is too old to receive folders — send the files inside it instead"
                        .into(),
                ));
            }
            _ => {
                return match outcome(head, &mut reader).await {
                    // It never got to the PIN.
                    Err(Error::WrongPin) if opening.is_some() => Err(Error::Refused(
                        "that machine's Portal is too old to check the PIN — update it".into(),
                    )),
                    outcome => outcome,
                };
            }
        }
    }
    if !proven {
        return Err(Error::Unproven);
    }

    // The receiver can give up part-way (disk full), so listen while sending.
    let mut reply = pin!(async {
        let head = Head::response(&read_head(&mut reader).await?)?;
        outcome(head, &mut reader).await
    });
    let upload = async {
        if tokio::io::copy(&mut content.take(size), &mut writer).await? < size {
            return Err(bad("the file got shorter while it was being sent"));
        }
        writer.flush().await
    };
    select! {
        biased;
        reply = &mut reply => reply,
        uploaded = upload => match uploaded {
            Ok(()) => reply.await,
            // Its reply, if there is one, explains the broken pipe better.
            Err(e) => match timeout(Duration::from_secs(1), reply).await {
                Ok(Err(refused @ (Error::Refused(_) | Error::WrongPin))) => Err(refused),
                _ => Err(e.into()),
            },
        },
    }
}

/// Turns the final response into a result.
async fn outcome(head: Head, reader: &mut (impl AsyncBufRead + Unpin)) -> Result<(), Error> {
    if head.status / 100 == 2 {
        return Ok(());
    }
    if head.status == 404 {
        return Err(Error::Refused("that machine's Portal is too old to receive files".into()));
    }
    let mut body = Vec::new();
    let length = head.header("content-length").parse().unwrap_or(0).min(512);
    reader.take(length).read_to_end(&mut body).await?;
    let reason = String::from_utf8_lossy(&body).trim().to_string();
    Err(match reason.as_str() {
        "" => Error::Refused(format!("refused by the other machine (status {})", head.status)),
        _ => Error::refused(reason),
    })
}
