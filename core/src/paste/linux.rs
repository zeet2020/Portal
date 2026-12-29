//! A folder in which files copied on other machines seem to be. File managers
//! paste paths and nothing else, so there has to be something at the path.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use fuser::{
    Config, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo, LockOwner,
    MountOption, OpenFlags, ReplyAttr, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, Request,
    SessionUnmounter,
};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use super::{Copied, Reader, Source};
use crate::transport::Carrier;

/// How many lots of files are kept. The clipboard only has the latest, but an
/// earlier one may still be being pasted.
const MAX_LOTS: usize = 4;
/// Nothing in here ever changes.
const TTL: Duration = Duration::from_secs(3600);

struct Lot {
    copied: Copied,
    source: Arc<Source>,
}

type Lots = Arc<Mutex<VecDeque<(u32, Arc<Lot>)>>>;

/// The folder. It is gone once this is dropped.
pub struct Pasteboard {
    dir: PathBuf,
    lots: Lots,
    unmounter: SessionUnmounter,
}

impl Pasteboard {
    /// Puts it at `dir`, for this user only. Blocks on the system.
    pub fn new(dir: &Path, runtime: Handle) -> io::Result<Pasteboard> {
        // One that ended without cleaning up leaves something that is neither
        // there nor not there. The system may still remember it as it was, so
        // this has to open it to find out.
        if std::fs::read_dir(dir).is_err_and(|e| e.raw_os_error() == Some(libc::ENOTCONN)) {
            let _ = Command::new("fusermount3").arg("-uz").arg(dir).status();
        }
        std::fs::create_dir_all(dir)?;
        let lots = Lots::default();
        let mut config = Config::default();
        config.mount_options = vec![
            MountOption::RO,
            MountOption::NoSuid,
            MountOption::NoDev,
            MountOption::FSName("portal".into()),
            MountOption::DefaultPermissions,
        ];
        let folder = Folder { lots: lots.clone(), runtime, open: Mutex::default(), next: AtomicU64::new(1) };
        let failed =
            |e: io::Error| io::Error::new(e.kind(), format!("could not set up {}: {e}", dir.display()));
        let mut session = fuser::Session::new(folder, dir, &config).map_err(failed)?;
        let unmounter = session.unmount_callable();
        // Dropping what this returns would wait for programs that still have
        // files open, and hold up quitting for that long. It ends by itself.
        std::mem::forget(session.spawn().map_err(failed)?);
        Ok(Pasteboard { dir: dir.into(), lots, unmounter })
    }

    /// Makes room for these files, and returns the paths to paste.
    pub fn add(&self, copied: Copied, carrier: Carrier) -> Vec<PathBuf> {
        let mut lots = self.lots.lock().unwrap();
        // Never one used before: the system remembers what was at a path.
        let id = lots.back().map_or(1, |(last, _)| last + 1);
        let dir = self.dir.join(id.to_string());
        let paths =
            copied.nodes[0].children.iter().map(|&child| dir.join(&copied.nodes[child].name)).collect();
        let source = copied.source(carrier);
        lots.push_back((id, Arc::new(Lot { copied, source })));
        if lots.len() > MAX_LOTS {
            lots.pop_front();
        }
        paths
    }
}

impl Drop for Pasteboard {
    fn drop(&mut self) {
        if let Err(e) = self.unmounter.unmount() {
            log::warn!("Could not take down {}: {e}", self.dir.display());
        }
    }
}

/// A request to read part of an open file.
type Wanted = (u64, u32, ReplyData);

struct Folder {
    lots: Lots,
    runtime: Handle,
    /// Each open file is read by a task of its own, in the order asked.
    open: Mutex<HashMap<u64, mpsc::UnboundedSender<Wanted>>>,
    next: AtomicU64,
}

/// The lot in the upper half, the file or folder in the lower. The top, which
/// has the lots in it, is lot 0.
fn split(ino: INodeNo) -> (u32, usize) {
    ((ino.0 >> 32) as u32, ino.0 as u32 as usize)
}

fn join(lot: u32, node: usize) -> INodeNo {
    INodeNo(u64::from(lot) << 32 | node as u64)
}

impl Folder {
    fn lot(&self, id: u32) -> Option<Arc<Lot>> {
        self.lots.lock().unwrap().iter().find(|(lot, _)| *lot == id).map(|(_, lot)| lot.clone())
    }

    fn attributes(&self, ino: INodeNo) -> Option<FileAttr> {
        let (id, node) = split(ino);
        let (size, modified) = match id {
            0 => (None, UNIX_EPOCH),
            id => self.lot(id)?.copied.nodes.get(node).map(|node| (node.size, node.modified))?,
        };
        // SAFETY: neither can fail.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        Some(FileAttr {
            ino,
            size: size.unwrap_or(0),
            blocks: size.unwrap_or(0).div_ceil(512),
            atime: modified,
            mtime: modified,
            ctime: modified,
            crtime: modified,
            kind: if size.is_some() { FileType::RegularFile } else { FileType::Directory },
            // What a paste gives the copy.
            perm: if size.is_some() { 0o644 } else { 0o755 },
            nlink: 1,
            uid,
            gid,
            rdev: 0,
            blksize: 128 << 10,
            flags: 0,
        })
    }
}

impl Filesystem for Folder {
    fn lookup(&self, _: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let found = || {
            let name = name.to_str()?;
            if parent == INodeNo::ROOT {
                return self.attributes(join(name.parse().ok().filter(|&lot| lot != 0)?, 0));
            }
            let (id, folder) = split(parent);
            let lot = self.lot(id)?;
            let nodes = &lot.copied.nodes;
            let child = nodes.get(folder)?.children.iter().find(|&&child| nodes[child].name == name)?;
            self.attributes(join(id, *child))
        };
        match found() {
            Some(attributes) => reply.entry(&TTL, &attributes, Generation(0)),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn getattr(&self, _: &Request, ino: INodeNo, _: Option<FileHandle>, reply: ReplyAttr) {
        match self.attributes(ino) {
            Some(attributes) => reply.attr(&TTL, &attributes),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn readdir(&self, _: &Request, ino: INodeNo, _: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        let (id, folder) = split(ino);
        let lot = self.lot(id);
        let children = match &lot {
            // The lots themselves aren't listed. Whoever pastes has the path.
            None if ino == INodeNo::ROOT => &[][..],
            None => return reply.error(Errno::ENOENT),
            Some(lot) => match lot.copied.nodes.get(folder) {
                Some(node) => &node.children[..],
                None => return reply.error(Errno::ENOENT),
            },
        };
        let dots = [".", ".."].map(|name| (ino, FileType::Directory, name)).into_iter();
        let children = children.iter().map(|&child| {
            let node = &lot.as_ref().expect("has children").copied.nodes[child];
            let kind = if node.size.is_some() { FileType::RegularFile } else { FileType::Directory };
            (join(id, child), kind, node.name.as_str())
        });
        for (i, (ino, kind, name)) in dots.chain(children).enumerate().skip(offset as usize) {
            if reply.add(ino, i as u64 + 1, kind, name) {
                break; // full; asked again from here
            }
        }
        reply.ok();
    }

    fn open(&self, _: &Request, ino: INodeNo, _: OpenFlags, _: bool, reply: ReplyOpen) {
        let (id, node) = split(ino);
        let Some(lot) = self.lot(id) else { return reply.error(Errno::ENOENT) };
        let Some(file) = lot.copied.nodes.get(node).filter(|node| node.size.is_some()) else {
            return reply.error(Errno::ENOENT);
        };
        let mut reader = Reader::new(lot.source.clone(), file);
        let (wanted, mut asked) = mpsc::unbounded_channel::<Wanted>();
        self.runtime.spawn(async move {
            let mut failed = false;
            while let Some((offset, length, reply)) = asked.recv().await {
                if failed {
                    // The system asks again by itself. That would only double
                    // the wait; trying again starts with opening it again.
                    reply.error(Errno::EIO);
                    continue;
                }
                match reader.read(offset, length).await {
                    Ok(data) => reply.data(data),
                    Err(e) => {
                        failed = true;
                        reply.error(Errno::EIO);
                        let path = lot.copied.path(node).join("/");
                        log::error!("Could not paste {path} from {}: {e}", lot.copied.from);
                    }
                }
            }
        });
        let handle = self.next.fetch_add(1, Ordering::Relaxed);
        self.open.lock().unwrap().insert(handle, wanted);
        reply.opened(FileHandle(handle), FopenFlags::empty());
    }

    fn read(
        &self,
        _: &Request,
        _: INodeNo,
        handle: FileHandle,
        offset: u64,
        size: u32,
        _: OpenFlags,
        _: Option<LockOwner>,
        reply: ReplyData,
    ) {
        match self.open.lock().unwrap().get(&handle.0) {
            // It takes requests for as long as the file is open.
            Some(wanted) => drop(wanted.send((offset, size, reply))),
            None => reply.error(Errno::EBADF),
        }
    }

    fn release(
        &self,
        _: &Request,
        _: INodeNo,
        handle: FileHandle,
        _: OpenFlags,
        _: Option<LockOwner>,
        _: bool,
        reply: ReplyEmpty,
    ) {
        self.open.lock().unwrap().remove(&handle.0);
        reply.ok();
    }
}
