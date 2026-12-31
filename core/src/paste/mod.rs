//! Files copied on one machine and pasted on the other.
//!
//! As with any copy, nothing moves until it's pasted. When the person crosses
//! over, a list of what was copied goes ahead of them, the way any file is
//! sent. This machine then offers those files to its own programs: as a folder
//! that isn't really there on Linux, as "virtual files" on Windows. What
//! reads them is reading from the other machine, a piece at a time.
//!
//! The pieces are asked for on a connection of their own: a `POST` with the
//! ticket from the list, then for each piece
//!
//! ```text
//! asked    number in the list (u32)  offset (u64)  length (u32)
//! answer   length (u32)  contents
//! ```
//!
//! Integers are big-endian. A length of `FAILED` says it can't be read.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;

#[cfg(target_os = "linux")]
pub use linux::Pasteboard;
#[cfg(windows)]
pub use windows::Pasteboard;
#[cfg(all(test, windows))]
pub(crate) use windows::paste_all;

use crate::Error;
use crate::secure;
use crate::transport::{Carrier, Io, Link, Offer, READ_PATH, Transfer, Verify, ask, dial, respond, send};
use crate::xfer::{Folder, safe_name};

/// The most that is asked for at once, so that a slow network's delays are
/// spread over plenty of data.
const MAX_PIECE: u32 = 4 << 20;
/// What reading starts with. Many programs only want the first few bytes.
const MIN_PIECE: u32 = 128 << 10;
const FAILED: u32 = u32::MAX;
/// Room for some hundred thousand files.
const MAX_LIST: u64 = 64 << 20;

const DIAL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one piece may take. A program is waiting for it, and would rather
/// have an error than hang.
const PIECE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a connection may go unused before it's hung up on.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

// ---- The machine it was copied on ----

/// What goes ahead: what there is, and where to get it.
#[derive(Serialize, Deserialize)]
struct List {
    port: u16,
    /// Fingerprint of the key that has to answer there.
    key: String,
    ticket: String,
    entries: Vec<Listed>,
}

#[derive(Serialize, Deserialize)]
struct Listed {
    path: String,
    /// `None` for a folder.
    size: Option<u64>,
    /// Seconds since 1970.
    modified: u64,
}

/// Files copied here, for whoever has the ticket. Nothing else can be read.
pub(crate) struct Shelf {
    pub ticket: String,
    folder: Folder,
}

impl Shelf {
    /// Looks at what was copied. Blocks on the disk.
    pub fn new(files: &[PathBuf]) -> io::Result<Shelf> {
        let folder = Folder::gather(files)?;
        if folder.skipped > 0 {
            log::warn!("Leaving {} links or special files out of what was copied", folder.skipped);
        }
        Ok(Shelf { ticket: secure::random_id(), folder })
    }

    pub fn files(&self) -> usize {
        self.folder.files
    }

    /// Tells the machine at `to` what is here. `port` and `key` are ours.
    pub async fn announce(&self, to: &Target, carrier: Carrier, port: u16, key: &str) -> Result<(), Error> {
        let entries = self.folder.entries.iter();
        let list = List {
            port,
            key: key.into(),
            ticket: self.ticket.clone(),
            entries: entries
                .map(|e| Listed { path: e.path.clone(), size: e.size, modified: seconds(e.modified) })
                .collect(),
        };
        let list = serde_json::to_vec(&list).map_err(io::Error::other)?;
        if list.len() as u64 > MAX_LIST {
            return Err(Error::Refused("there are too many files to copy at once".into()));
        }
        let offer = Offer {
            name: "copied",
            size: list.len() as u64,
            folder: Some(self.folder.files as u64),
            ticket: &to.ticket,
        };
        send(carrier, &to.host, to.port, Some(&only(&to.key)), "", offer, &list[..]).await
    }

    /// Answers one connection until it has had enough.
    pub async fn serve(self: Arc<Self>, mut link: Link) -> io::Result<()> {
        respond_ready(&mut link.io).await?;
        let mut last = None;
        loop {
            let asked = async {
                let number = link.io.read_u32().await?;
                Ok::<_, io::Error>((number, link.io.read_u64().await?, link.io.read_u32().await?))
            };
            // Hanging up is how the other side says it's done.
            let Ok(Ok((number, offset, length))) = timeout(IDLE_TIMEOUT, asked).await else { return Ok(()) };
            let shelf = self.clone();
            let read = tokio::task::spawn_blocking(move || {
                let piece = shelf.piece(&mut last, number, offset, length);
                (piece, last)
            });
            let (piece, open) = read.await.map_err(io::Error::other)?;
            last = open;
            let answer = async {
                match piece {
                    Ok(piece) => {
                        link.io.write_u32(piece.len() as u32).await?;
                        link.io.write_all(&piece).await?;
                    }
                    Err(e) => {
                        log::warn!("Copied files: {e}");
                        link.io.write_u32(FAILED).await?;
                    }
                }
                link.io.flush().await
            };
            timeout(IDLE_TIMEOUT, answer).await??;
        }
    }

    /// `last` is the file it read from before, which is usually the same one.
    fn piece(
        &self,
        last: &mut Option<(u32, File)>,
        number: u32,
        offset: u64,
        length: u32,
    ) -> io::Result<Vec<u8>> {
        let missing = || io::Error::other("asked for something that wasn't copied");
        let entry = self.folder.entries.get(number as usize).ok_or_else(missing)?;
        let size = entry.size.ok_or_else(missing)?;
        let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", entry.from.display()));
        if last.as_ref().is_none_or(|(open, _)| *open != number) {
            *last = Some((number, File::open(&entry.from).map_err(named)?));
        }
        let (_, file) = last.as_mut().expect("just opened");
        // Half of one version and half of another is no use to anybody.
        let now = file.metadata().map_err(named)?;
        if now.len() != size || now.modified().map_err(named)? != entry.modified {
            *last = None;
            return Err(named(io::Error::other("changed since it was copied")));
        }
        let mut piece = vec![0; size.saturating_sub(offset).min(length.min(MAX_PIECE).into()) as usize];
        file.seek(SeekFrom::Start(offset)).map_err(named)?;
        file.read_exact(&mut piece).map_err(named)?;
        Ok(piece)
    }
}

async fn respond_ready(io: &mut Io) -> io::Result<()> {
    respond(io, "200 OK", "").await
}

// ---- The machine it is pasted on ----

/// Where to send word of files copied here, for them to be pasted on the
/// machine at the other end of a session.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    /// Fingerprint of the key it has to answer with.
    pub key: String,
    pub ticket: String,
}

/// Accepts one key and no other.
fn only(key: &str) -> Box<Verify> {
    let key = key.to_string();
    Box::new(move |got| match got == key {
        true => Ok(()),
        false => Err(Error::Other("another machine answered".into())),
    })
}

/// Files copied on another machine, ready to be offered to programs here.
pub struct Copied {
    pub from: IpAddr,
    pub files: usize,
    /// The first is the folder that everything else is in.
    nodes: Vec<Node>,
    /// Nodes by the folder they are in and their name in lower case.
    #[cfg(target_os = "linux")]
    named: HashMap<(usize, String), usize>,
    list: Target,
}

struct Node {
    /// Usable on this system, and unlike any other in the same folder.
    name: String,
    parent: usize,
    children: Vec<usize>,
    /// Where it is in the list.
    number: u32,
    /// `None` for a folder.
    size: Option<u64>,
    modified: SystemTime,
}

impl Copied {
    /// Reads a list that has just arrived.
    pub(crate) async fn receive(transfer: &mut Transfer) -> io::Result<Copied> {
        if transfer.size.is_none_or(|size| size > MAX_LIST) {
            return Err(io::Error::other("too many files to copy at once"));
        }
        let from = transfer.peer;
        let mut list = Vec::new();
        transfer.accept().await?.read_to_end(&mut list).await?;
        // There can be enough of it to hold up everything else here.
        tokio::task::spawn_blocking(move || Copied::new(from, serde_json::from_slice(&list)?))
            .await
            .map_err(io::Error::other)?
    }

    /// Everything in a list is the other machine's word: names are cleaned,
    /// and nothing may be anywhere but inside a folder listed before it.
    fn new(from: SocketAddr, list: List) -> io::Result<Copied> {
        let bad = || io::Error::other("the list of files makes no sense");
        let from = from.ip().to_canonical();
        let top = Node {
            name: String::new(),
            parent: 0,
            children: Vec::new(),
            number: u32::MAX,
            size: None,
            modified: SystemTime::now(),
        };
        let mut nodes = vec![top];
        let mut folders = HashMap::from([(String::new(), 0)]); // by the path listed
        let mut named = HashMap::new();
        // How far the numbers that keep names apart have got, for each name.
        let mut repeats: HashMap<(usize, String), u32> = HashMap::new();
        for (number, listed) in list.entries.into_iter().enumerate() {
            let (above, name) = listed.path.rsplit_once('/').unwrap_or(("", &listed.path));
            let parent = *folders.get(above).ok_or_else(bad)?;
            let clean = safe_name(name).ok_or_else(bad)?;
            // Names can end up the same once cleaned. Keep both.
            let mut name = clean.clone();
            if named.contains_key(&(parent, name.to_lowercase())) {
                let i = repeats.entry((parent, clean.to_lowercase())).or_default();
                let split = clean.rfind('.').filter(|&dot| dot > 0).unwrap_or(clean.len());
                while named.contains_key(&(parent, name.to_lowercase())) {
                    *i += 1;
                    name = format!("{} ({i}){}", &clean[..split], &clean[split..]);
                }
            }
            let id = nodes.len();
            named.insert((parent, name.to_lowercase()), id);
            nodes[parent].children.push(id);
            if listed.size.is_none() && folders.insert(listed.path, id).is_some() {
                return Err(bad());
            }
            let modified = UNIX_EPOCH.checked_add(Duration::from_secs(listed.modified)).unwrap_or(UNIX_EPOCH);
            let number = number.try_into().map_err(io::Error::other)?;
            nodes.push(Node { name, parent, children: Vec::new(), number, size: listed.size, modified });
        }
        let files = nodes.iter().filter(|node| node.size.is_some()).count();
        // Never an address it names: only the one it is talking from.
        let list = Target { host: from.to_string(), port: list.port, key: list.key, ticket: list.ticket };
        Ok(Copied {
            from,
            files,
            nodes,
            #[cfg(target_os = "linux")]
            named,
            list,
        })
    }

    /// What goes by exactly this name in a folder.
    #[cfg(target_os = "linux")]
    fn child(&self, folder: usize, name: &str) -> Option<usize> {
        let id = *self.named.get(&(folder, name.to_lowercase()))?;
        (self.nodes[id].name == name).then_some(id)
    }

    /// Where a node is, from the top.
    fn path(&self, id: usize) -> Vec<&str> {
        let mut path = Vec::new();
        let mut at = id;
        while at != 0 {
            path.push(self.nodes[at].name.as_str());
            at = self.nodes[at].parent;
        }
        path.reverse();
        path
    }

    fn source(&self, carrier: Carrier) -> Arc<Source> {
        Arc::new(Source { carrier, at: self.list.clone(), link: Default::default() })
    }
}

/// The way to the files. One connection, opened when first needed.
struct Source {
    carrier: Carrier,
    at: Target,
    link: tokio::sync::Mutex<Option<Io>>,
}

impl Source {
    /// Exactly `length` bytes.
    async fn piece(&self, number: u32, offset: u64, length: u32) -> io::Result<Vec<u8>> {
        let mut link = self.link.lock().await;
        // Taken out, so that one given up on half-way is never used again.
        if let Some(mut io) = link.take()
            && let Ok(piece) = Self::ask(&mut io, number, offset, length).await
        {
            *link = Some(io);
            return piece;
        }
        // It hangs up on those that go quiet, so try afresh before giving up.
        let mut io = timeout(DIAL_TIMEOUT, self.open()).await??;
        let piece = Self::ask(&mut io, number, offset, length).await?;
        *link = Some(io);
        piece
    }

    async fn open(&self) -> io::Result<Io> {
        let Target { host, port, key, ticket } = &self.at;
        let link = dial(self.carrier, host, *port, Some(&only(key))).await.map_err(io::Error::other)?;
        ask(link, READ_PATH, ticket).await.map_err(io::Error::other)
    }

    /// The outer error is the connection's, the inner one the file's.
    async fn ask(io: &mut Io, number: u32, offset: u64, length: u32) -> io::Result<io::Result<Vec<u8>>> {
        let ask = async {
            io.write_u32(number).await?;
            io.write_u64(offset).await?;
            io.write_u32(length).await?;
            io.flush().await?;
            match io.read_u32().await? {
                FAILED => Ok(Err(io::Error::other(
                    "it was changed or removed there, or can't be read. Copy it again",
                ))),
                got if got == length => {
                    let mut piece = vec![0; length as usize];
                    io.read_exact(&mut piece).await?;
                    Ok(Ok(piece))
                }
                _ => Err(io::ErrorKind::InvalidData.into()),
            }
        };
        timeout(PIECE_TIMEOUT, ask).await?
    }
}

/// One file being read. Fetches ahead while it's read in order.
struct Reader {
    source: Arc<Source>,
    number: u32,
    size: u64,
    start: u64,
    piece: Vec<u8>,
    ahead: u32,
}

impl Reader {
    fn new(source: Arc<Source>, node: &Node) -> Reader {
        let size = node.size.unwrap_or(0);
        Reader { source, number: node.number, size, start: 0, piece: Vec::new(), ahead: MIN_PIECE }
    }

    /// Up to `length` bytes, and fewer only at the end of the file.
    async fn read(&mut self, offset: u64, length: u32) -> io::Result<&[u8]> {
        let length = self.size.saturating_sub(offset).min(length.min(MAX_PIECE).into()) as u32;
        if length == 0 {
            return Ok(&[]);
        }
        let end = self.start + self.piece.len() as u64;
        if offset < self.start || offset + u64::from(length) > end {
            self.ahead = match (self.start..=end).contains(&offset) && !self.piece.is_empty() {
                true => (self.ahead * 2).min(MAX_PIECE),
                false => MIN_PIECE,
            };
            let ahead = self.ahead.max(length).min((self.size - offset).try_into().unwrap_or(u32::MAX));
            self.piece = self.source.piece(self.number, offset, ahead).await?;
            self.start = offset;
        }
        let at = (offset - self.start) as usize;
        Ok(&self.piece[at..at + length as usize])
    }
}

#[cfg(test)]
mod tests;
