//! Files and folders on disk: landing what is received, and packing a folder
//! to be sent. The sender picks the names, so nothing in them is trusted.
//!
//! A folder travels as one stream of entries, parents before their contents:
//!
//! ```text
//! 0  path length (u16)  path                          a folder
//! 1  path length (u16)  path  size (u64)  contents    a file
//! ```
//!
//! Integers are big-endian; paths are UTF-8, relative, separated by "/". There
//! is deliberately no way to express a link, a device or a permission.

use std::io;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Far past anything anyone means to send; a stop for a runaway stream.
pub const MAX_BYTES: u64 = 64 << 30;
/// The same for the number of things in a folder, which cost disk space even
/// when they're empty.
pub const MAX_ENTRIES: usize = 1_000_000;

/// Writes `body` into `dir` under a safe version of `name`, never replacing
/// an existing file. Nothing is left behind on failure: bytes go to a
/// temporary file that only takes its real name once complete.
pub async fn land(dir: &Path, name: &str, body: impl AsyncRead + Unpin, max: u64) -> io::Result<PathBuf> {
    let name = safe_name(name).ok_or_else(|| io::Error::other("unusable file name"))?;
    tokio::fs::create_dir_all(dir).await?;
    // Deletes itself on drop unless persisted.
    let temp = tempfile::Builder::new().prefix(".portal-").suffix(".part").tempfile_in(dir)?;

    let mut file = tokio::fs::File::from_std(temp.reopen()?);
    let written = tokio::io::copy(&mut body.take(max + 1), &mut file).await?;
    file.flush().await?;
    drop(file);
    if written > max {
        return Err(io::Error::other(format!("over the {max} byte limit")));
    }
    // As readable as a browser download, not the temporary file's 0600.
    #[cfg(unix)]
    std::fs::set_permissions(temp.path(), std::os::unix::fs::PermissionsExt::from_mode(0o644))?;

    let path = reserve(dir, &name)?;
    if let Err(e) = temp.persist(&path) {
        let _ = std::fs::remove_file(&path);
        return Err(e.error);
    }
    Ok(path)
}

/// Creates an empty file under the first free name: "a.txt", "a (1).txt", …
fn reserve(dir: &Path, name: &str) -> io::Result<PathBuf> {
    let split = name.rfind('.').filter(|&dot| dot > 0).unwrap_or(name.len());
    let (stem, ext) = name.split_at(split);
    first_free(dir, stem, ext, |path| std::fs::File::create_new(path).map(drop))
}

/// Tries `take` on "stem.ext", "stem (1).ext", … until a name isn't in use.
fn first_free(
    dir: &Path,
    stem: &str,
    ext: &str,
    take: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    for i in 0..1000 {
        let path = dir.join(if i == 0 { format!("{stem}{ext}") } else { format!("{stem} ({i}){ext}") });
        match take(&path) {
            Ok(()) => return Ok(path),
            Err(_) if path.symlink_metadata().is_ok() => {} // taken
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other(format!("too many things named {stem:?}")))
}

// ---- Folders ----

/// Unpacks a folder sent by `Folder::pack` into `dir`, under a safe version of
/// `name` that isn't in use. Like `land`, it appears complete or not at all.
pub async fn land_folder(
    dir: &Path,
    name: &str,
    body: impl AsyncRead + Unpin,
    max: u64,
) -> io::Result<PathBuf> {
    let name = safe_name(name).ok_or_else(|| io::Error::other("unusable folder name"))?;
    tokio::fs::create_dir_all(dir).await?;
    // Ours alone until it's renamed, and deletes itself if it never is.
    let temp = tempfile::Builder::new().prefix(".portal-").suffix(".part").tempdir_in(dir)?;
    unpack(temp.path(), &mut body.take(max + 1), max).await?;
    #[cfg(unix)]
    std::fs::set_permissions(temp.path(), std::os::unix::fs::PermissionsExt::from_mode(0o755))?;

    let path = first_free(dir, &name, "", |path| {
        // Renaming replaces an empty folder on some systems, so look first.
        match path.symlink_metadata() {
            Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
            Err(_) => std::fs::rename(temp.path(), path),
        }
    })?;
    let _ = temp.keep(); // moved, so there is nothing left to delete
    Ok(path)
}

async fn unpack(root: &Path, body: &mut (impl AsyncRead + Unpin), max: u64) -> io::Result<()> {
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_string());
    let mut total = 0;
    for _ in 0..MAX_ENTRIES {
        let mut kind = [0];
        if body.read(&mut kind).await? == 0 {
            return Ok(()); // a lost connection is an error, so this is the real end
        }
        let mut path = vec![0; body.read_u16().await?.into()];
        body.read_exact(&mut path).await?;
        let path = String::from_utf8(path).map_err(|_| bad("path is not text"))?;

        let mut parts = path.split('/').map(|part| safe_name(part).ok_or_else(|| bad("unusable path")));
        let name = parts.next_back().expect("split always yields one")?;
        let parent = parts.try_fold(root.to_path_buf(), |dir, part| Ok::<_, io::Error>(dir.join(part?)))?;
        match kind[0] {
            0 => tokio::fs::create_dir_all(parent.join(name)).await?,
            1 => {
                let size = body.read_u64().await?;
                total = size.saturating_add(total);
                if total > max {
                    return Err(io::Error::other(format!("over the {max} byte limit")));
                }
                tokio::fs::create_dir_all(&parent).await?;
                // Names that differ over there can be the same once cleaned
                // up, or on a disk that ignores case. Keep both.
                let mut file = tokio::fs::File::create(reserve(&parent, &name)?).await?;
                if tokio::io::copy(&mut (&mut *body).take(size), &mut file).await? < size {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                file.flush().await?;
            }
            _ => return Err(bad("unknown entry")),
        }
    }
    Err(io::Error::other("too many files"))
}

/// A folder about to be sent: what was in it when it was looked at.
pub struct Folder {
    entries: Vec<Entry>,
    /// Bytes `pack` will write.
    pub size: u64,
    pub files: usize,
    /// Links and special files, which are left out. Following a link could
    /// send things from outside the folder, or go round in circles.
    pub skipped: usize,
}

struct Entry {
    from: PathBuf,
    /// Relative to the folder, with "/" on every system.
    path: String,
    /// `None` for a folder.
    size: Option<u64>,
}

impl Folder {
    /// Lists everything under `root`. Blocks on the disk.
    pub fn scan(root: &Path) -> io::Result<Folder> {
        let mut folder = Folder { entries: Vec::new(), size: 0, files: 0, skipped: 0 };
        let mut unread = vec![(root.to_path_buf(), String::new())];
        while let Some((dir, prefix)) = unread.pop() {
            let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", dir.display()));
            for item in std::fs::read_dir(&dir).map_err(named)? {
                let item = item.map_err(named)?;
                let path = format!("{prefix}{}", item.file_name().to_string_lossy());
                if path.len() > u16::MAX.into() || folder.entries.len() == MAX_ENTRIES {
                    return Err(io::Error::other("too many files, or too deeply nested"));
                }
                let kind = item.file_type().map_err(named)?; // doesn't follow links
                let size = if kind.is_dir() {
                    unread.push((item.path(), format!("{path}/")));
                    None
                } else if kind.is_file() {
                    folder.files += 1;
                    Some(item.metadata().map_err(named)?.len())
                } else {
                    folder.skipped += 1;
                    continue;
                };
                folder.size += 1 + 2 + path.len() as u64 + size.map_or(0, |s| 8 + s);
                folder.entries.push(Entry { from: item.path(), path, size });
            }
        }
        Ok(folder)
    }

    /// Writes out exactly `size` bytes, or fails.
    pub async fn pack(&self, to: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        for entry in &self.entries {
            to.write_u8(entry.size.is_some().into()).await?;
            to.write_u16(entry.path.len() as u16).await?;
            to.write_all(entry.path.as_bytes()).await?;
            let Some(size) = entry.size else { continue };
            to.write_u64(size).await?;
            let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", entry.path));
            let file = tokio::fs::File::open(&entry.from).await.map_err(named)?;
            if tokio::io::copy(&mut file.take(size), to).await? < size {
                return Err(io::Error::other(format!("{} changed while it was being sent", entry.path)));
            }
        }
        to.flush().await
    }
}

/// The last path component of `name`, with characters Windows refuses and
/// control characters replaced. `None` when nothing usable is left.
pub fn safe_name(name: &str) -> Option<String> {
    let name = name.trim().rsplit(['/', '\\']).next().unwrap_or_default().trim();
    if matches!(name, "" | "." | "..") {
        return None;
    }
    let name: String =
        name.chars().map(|c| if c.is_control() || r#"<>:"|?*"#.contains(c) { '_' } else { c }).collect();

    let base = name.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let numbered = |p| base.strip_prefix(p).is_some_and(|n: &str| matches!(n.as_bytes(), [b'1'..=b'9']));
    let reserved =
        matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT");
    Some(if reserved { format!("_{name}") } else { name })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_escape_the_folder() {
        for (given, want) in [
            ("notes.txt", Some("notes.txt")),
            ("../../etc/passwd", Some("passwd")),
            (r"C:\Users\me\notes.txt", Some("notes.txt")),
            (r"..\..\Windows\System32\a", Some("a")),
            ("  spaced.txt  ", Some("spaced.txt")),
            ("weird:name?.txt", Some("weird_name_.txt")),
            ("new\nline", Some("new_line")),
            ("..", None),
            (".", None),
            ("", None),
            ("/", None),
            ("dir/", None),
            (".bashrc", Some(".bashrc")),
            ("CON", Some("_CON")),
            ("con.txt", Some("_con.txt")),
            ("lpt9.log", Some("_lpt9.log")),
            ("COM0", Some("COM0")),
            ("console.txt", Some("console.txt")),
        ] {
            assert_eq!(safe_name(given).as_deref(), want, "{given:?}");
        }
    }

    #[tokio::test]
    async fn lands_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let first = land(dir.path(), "../../notes.txt", &b"one"[..], 10).await.unwrap();
        let second = land(dir.path(), "notes.txt", &b"two"[..], 10).await.unwrap();
        let hidden = land(dir.path(), ".rc", &b""[..], 10).await.unwrap();
        let hidden2 = land(dir.path(), ".rc", &b""[..], 10).await.unwrap();
        assert_eq!(first, dir.path().join("notes.txt"));
        assert_eq!(second, dir.path().join("notes (1).txt"));
        assert_eq!((hidden, hidden2), (dir.path().join(".rc"), dir.path().join(".rc (1)")));
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&first).unwrap().permissions().mode() & 0o777, 0o644);
        }
    }

    #[tokio::test]
    async fn oversize_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        assert!(land(dir.path(), "big.bin", &b"0123456789"[..], 4).await.is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    async fn packed(root: &Path) -> (Folder, Vec<u8>) {
        let folder = Folder::scan(root).unwrap();
        let mut bytes = Vec::new();
        folder.pack(&mut bytes).await.unwrap();
        assert_eq!(bytes.len() as u64, folder.size, "the announced size is wrong");
        (folder, bytes)
    }

    #[tokio::test]
    async fn a_folder_arrives_as_it_was() {
        let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let root = from.path().join("trip v1.2");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir(root.join("empty")).unwrap();
        std::fs::write(root.join("top.txt"), "top").unwrap();
        std::fs::write(root.join("a/b/déjà vu.bin"), vec![7; 300_000]).unwrap();
        std::fs::write(root.join("a/nothing"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();

        let (folder, bytes) = packed(&root).await;
        assert_eq!((folder.files, folder.skipped), (3, cfg!(unix) as usize));
        let landed = land_folder(to.path(), "trip v1.2", &bytes[..], MAX_BYTES).await.unwrap();
        assert_eq!(landed, to.path().join("trip v1.2"));
        assert_eq!(std::fs::read(landed.join("top.txt")).unwrap(), b"top");
        assert_eq!(std::fs::read(landed.join("a/b/déjà vu.bin")).unwrap(), vec![7; 300_000]);
        assert_eq!(std::fs::read(landed.join("a/nothing")).unwrap(), b"");
        assert!(landed.join("empty").is_dir());
        assert!(landed.join("link").symlink_metadata().is_err());

        // Again: beside the first, never merged into it.
        let again = land_folder(to.path(), "trip v1.2", &bytes[..], MAX_BYTES).await.unwrap();
        assert_eq!(again, to.path().join("trip v1.2 (1)"));
    }

    #[tokio::test]
    async fn a_hostile_or_broken_folder_leaves_nothing_behind() {
        let file = |path: &str, size: u64, data: &[u8]| {
            let mut entry = vec![1];
            entry.extend((path.len() as u16).to_be_bytes());
            entry.extend(path.as_bytes());
            entry.extend(size.to_be_bytes());
            entry.extend(data);
            entry
        };
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("downloads");
        for (what, bytes) in [
            ("climbs out", file("../../evil", 1, b"x")),
            ("climbs out half-way", file("a/../../evil", 1, b"x")),
            ("absolute", file("/etc/evil", 1, b"x")),
            ("empty name", file("", 1, b"x")),
            ("cut short", file("a", 5, b"x")),
            ("cut in the header", vec![1, 0]),
            ("over the limit", file("a", 200, &[0; 200])),
            ("a size that overflows", [file("a", 1, b"x"), file("b", u64::MAX, b"x")].concat()),
            ("unknown kind", vec![9, 0, 1, b'a']),
        ] {
            assert!(land_folder(&dir, "folder", &bytes[..], 100).await.is_err(), "{what} was accepted");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "{what} left something behind");
        }
        assert_eq!(std::fs::read_dir(base.path()).unwrap().count(), 1, "something escaped");

        // Names that clash once cleaned up are both kept.
        let clash = [file("a?b", 1, b"1"), file("a*b", 1, b"2")].concat();
        let landed = land_folder(&dir, "folder", &clash[..], 100).await.unwrap();
        assert_eq!(std::fs::read(landed.join("a_b")).unwrap(), b"1");
        assert_eq!(std::fs::read(landed.join("a_b (1)")).unwrap(), b"2");
    }
}
