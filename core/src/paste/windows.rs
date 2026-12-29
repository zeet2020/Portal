//! Files copied on other machines, as "virtual files" on the clipboard. The
//! file manager gets a list of names and sizes, and then reads the contents of
//! each from a stream. That is how Remote Desktop does it too.

use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::UNIX_EPOCH;

use tokio::runtime::Handle;
use windows::Win32::Foundation::{
    DV_E_FORMATETC, E_FAIL, E_NOTIMPL, E_POINTER, FILETIME, GlobalFree, LPARAM, OLE_E_ADVISENOTSUPPORTED,
    S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, STG_E_READFAULT, WPARAM,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IBindCtx, IDataObject, IDataObject_Impl,
    IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG,
    STATSTG, STGC, STGMEDIUM, STGMEDIUM_0, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END,
    STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{GetClipboardOwner, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{DROPEFFECT_COPY, OleInitialize, OleSetClipboard, OleUninitialize};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::{
    CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_PREFERREDDROPEFFECT, FD_ATTRIBUTES, FD_FILESIZE,
    FD_PROGRESSUI, FD_UNICODE, FD_WRITESTIME, FILEDESCRIPTORW, IDataObjectAsyncCapability,
    IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, GetWindowThreadProcessId, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, TranslateMessage, WM_APP, WM_QUIT,
};
use windows::core::{BOOL, Error, HRESULT, Ref, Result, implement};

use super::{Copied, Reader, Source};
use crate::transport::Carrier;

/// The list is one block of memory with 592 bytes for each.
const MAX_ITEMS: usize = 100_000;
/// Room for a path in that list, with the zero that ends it.
const MAX_PATH: usize = 260;

type Offered = (Copied, Carrier, mpsc::Sender<io::Result<()>>);

/// A thread that owns the clipboard while copied files are on it: whoever
/// pastes them calls into the thread that put them there.
pub struct Pasteboard {
    thread: u32,
    offers: mpsc::Sender<Offered>,
}

impl Pasteboard {
    pub fn new(runtime: Handle) -> io::Result<Pasteboard> {
        let (offers, offered) = mpsc::channel::<Offered>();
        let (ready, started) = mpsc::channel();
        std::thread::Builder::new().name("paste".into()).spawn(move || {
            // SAFETY: all on this one thread, and undone in reverse at the end.
            unsafe {
                if let Err(e) = OleInitialize(None) {
                    let _ = ready.send(Err(io::Error::other(e)));
                    return;
                }
                let mut message = MSG::default();
                // Makes the queue that messages are posted to.
                let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
                let _ = ready.send(Ok(GetCurrentThreadId()));
                while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                    if message.hwnd.is_invalid() && message.message == WM_APP {
                        while let Ok((copied, carrier, done)) = offered.try_recv() {
                            let _ = done.send(put(copied, carrier, &runtime));
                        }
                        continue;
                    }
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                // What is on the clipboard can't be had once this has ended.
                let ours = |owner| GetWindowThreadProcessId(owner, None) == GetCurrentThreadId();
                if GetClipboardOwner().is_ok_and(ours) {
                    let _ = OleSetClipboard(None);
                }
                OleUninitialize();
            }
        })?;
        let thread = started.recv().map_err(io::Error::other)??;
        Ok(Pasteboard { thread, offers })
    }

    /// Puts these files on the clipboard.
    pub fn offer(&self, copied: Copied, carrier: Carrier) -> io::Result<()> {
        let (done, outcome) = mpsc::channel();
        self.offers
            .send((copied, carrier, done))
            .map_err(|_| io::Error::other("the clipboard thread ended"))?;
        self.post(WM_APP)?;
        outcome.recv().map_err(io::Error::other)?
    }

    fn post(&self, message: u32) -> io::Result<()> {
        // SAFETY: takes plain numbers.
        unsafe { PostThreadMessageW(self.thread, message, WPARAM(0), LPARAM(0)) }.map_err(io::Error::other)
    }
}

impl Drop for Pasteboard {
    fn drop(&mut self) {
        let _ = self.post(WM_QUIT);
    }
}

fn put(copied: Copied, carrier: Carrier, runtime: &Handle) -> io::Result<()> {
    if copied.nodes.len() > MAX_ITEMS {
        return Err(io::Error::other("there are too many files to copy at once"));
    }
    for id in 1..copied.nodes.len() {
        let path = copied.path(id).join("\\");
        if path.encode_utf16().count() >= MAX_PATH {
            return Err(io::Error::other(format!("the path {path} is too long for Windows")));
        }
    }
    let source = copied.source(carrier);
    let files =
        Files { copied: Arc::new(copied), source, runtime: runtime.clone(), busy: AtomicBool::new(false) };
    let object: IDataObject = files.into();
    // Another program may have it open for a moment.
    let mut tries = 0;
    loop {
        // SAFETY: on the thread that `OleInitialize` was called on.
        match unsafe { OleSetClipboard(&object) } {
            Ok(()) => return Ok(()),
            Err(e) if tries == 10 => return Err(io::Error::other(e)),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
        tries += 1;
    }
}

/// What is on the clipboard.
#[implement(IDataObject, IDataObjectAsyncCapability)]
struct Files {
    copied: Arc<Copied>,
    source: Arc<Source>,
    runtime: Handle,
    busy: AtomicBool,
}

/// Kinds of data there are to be had: the list, the contents, and that this is
/// a copy rather than a move.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    List,
    Contents,
    Effect,
}

impl Kind {
    const ALL: [Kind; 3] = [Kind::List, Kind::Contents, Kind::Effect];

    fn format(self) -> FORMATETC {
        let (name, medium) = match self {
            Kind::List => (CFSTR_FILEDESCRIPTORW, TYMED_HGLOBAL),
            Kind::Contents => (CFSTR_FILECONTENTS, TYMED_ISTREAM),
            Kind::Effect => (CFSTR_PREFERREDDROPEFFECT, TYMED_HGLOBAL),
        };
        FORMATETC {
            // SAFETY: a constant string. The same name always gets the same number.
            cfFormat: unsafe { RegisterClipboardFormatW(name) } as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: medium.0 as u32,
        }
    }

    fn wanted(asked: &FORMATETC) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| {
            let ours = kind.format();
            asked.cfFormat == ours.cfFormat
                && asked.tymed & ours.tymed != 0
                && asked.dwAspect == ours.dwAspect
        })
    }
}

impl Files {
    fn list(&self) -> Vec<u8> {
        let nodes = &self.copied.nodes;
        let mut list = ((nodes.len() - 1) as u32).to_ne_bytes().to_vec();
        for (id, node) in nodes.iter().enumerate().skip(1) {
            let since_1970 = node.modified.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            // Tenths of microseconds since 1601.
            let written = (since_1970.saturating_add(11_644_473_600)).saturating_mul(10_000_000);
            let size = node.size.unwrap_or(0);
            let kind = if node.size.is_some() { FILE_ATTRIBUTE_NORMAL } else { FILE_ATTRIBUTE_DIRECTORY };
            let mut item = FILEDESCRIPTORW {
                dwFlags: (FD_ATTRIBUTES.0 | FD_FILESIZE.0 | FD_WRITESTIME.0 | FD_PROGRESSUI.0) as u32
                    | FD_UNICODE.0 as u32,
                dwFileAttributes: kind.0,
                ftLastWriteTime: FILETIME {
                    dwLowDateTime: written as u32,
                    dwHighDateTime: (written >> 32) as u32,
                },
                nFileSizeHigh: (size >> 32) as u32,
                nFileSizeLow: size as u32,
                ..Default::default()
            };
            let mut name = [0; MAX_PATH];
            // Known to fit, with a zero after it.
            for (to, from) in name.iter_mut().zip(self.copied.path(id).join("\\").encode_utf16()) {
                *to = from;
            }
            item.cFileName = name;
            // SAFETY: plain data with no padding: every field is made of 4 byte
            // numbers, or 2 byte ones in even numbers.
            list.extend_from_slice(unsafe {
                std::slice::from_raw_parts((&raw const item).cast::<u8>(), size_of::<FILEDESCRIPTORW>())
            });
        }
        list
    }
}

/// Copies `data` to memory that whoever asked for it will free.
fn global(data: &[u8]) -> Result<STGMEDIUM> {
    // SAFETY: as much is written as was allocated, while it is locked.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
        let to = GlobalLock(memory);
        if to.is_null() {
            let e = Error::from_thread();
            let _ = GlobalFree(Some(memory));
            return Err(e);
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), to.cast(), data.len());
        let _ = GlobalUnlock(memory);
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: memory },
            pUnkForRelease: Default::default(),
        })
    }
}

#[allow(non_snake_case)]
impl IDataObject_Impl for Files_Impl {
    fn GetData(&self, asked: *const FORMATETC) -> Result<STGMEDIUM> {
        // SAFETY: the caller's, and only looked at during the call.
        let asked = unsafe { asked.as_ref() }.ok_or(E_POINTER)?;
        match Kind::wanted(asked).ok_or(DV_E_FORMATETC)? {
            Kind::List => global(&self.list()),
            Kind::Effect => global(&DROPEFFECT_COPY.0.to_ne_bytes()),
            Kind::Contents => {
                // Its place in the list, which has everything but the top.
                let id = usize::try_from(asked.lindex).map_err(|_| Error::from(DV_E_FORMATETC))? + 1;
                let node =
                    self.copied.nodes.get(id).filter(|node| node.size.is_some()).ok_or(DV_E_FORMATETC)?;
                let stream: IStream = Stream {
                    copied: self.copied.clone(),
                    id,
                    runtime: self.runtime.clone(),
                    state: Mutex::new((Reader::new(self.source.clone(), node), 0)),
                }
                .into();
                Ok(STGMEDIUM {
                    tymed: TYMED_ISTREAM.0 as u32,
                    u: STGMEDIUM_0 { pstm: std::mem::ManuallyDrop::new(Some(stream)) },
                    pUnkForRelease: Default::default(),
                })
            }
        }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, asked: *const FORMATETC) -> HRESULT {
        // SAFETY: as in `GetData`.
        match unsafe { asked.as_ref() } {
            Some(asked) if Kind::wanted(asked).is_some() => S_OK,
            Some(_) => DV_E_FORMATETC,
            None => E_POINTER,
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: the caller's to be written to, if there is one.
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = std::ptr::null_mut();
        }
        E_NOTIMPL
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into()) // such as word of how the paste went
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        // SAFETY: it keeps a copy.
        unsafe { SHCreateStdEnumFmtEtc(&Kind::ALL.map(Kind::format)) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// Lets the file manager read in the background, so its window doesn't freeze.
#[allow(non_snake_case)]
impl IDataObjectAsyncCapability_Impl for Files_Impl {
    fn SetAsyncMode(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn GetAsyncMode(&self) -> Result<BOOL> {
        Ok(true.into())
    }
    fn StartOperation(&self, _: Ref<IBindCtx>) -> Result<()> {
        self.busy.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn InOperation(&self) -> Result<BOOL> {
        Ok(self.busy.load(Ordering::Relaxed).into())
    }
    fn EndOperation(&self, _: HRESULT, _: Ref<IBindCtx>, _: u32) -> Result<()> {
        self.busy.store(false, Ordering::Relaxed);
        Ok(())
    }
}

/// The contents of one file.
#[implement(IStream)]
struct Stream {
    copied: Arc<Copied>,
    id: usize,
    runtime: Handle,
    /// And how far it has been read.
    state: Mutex<(Reader, u64)>,
}

#[allow(non_snake_case)]
impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, to: *mut c_void, length: u32, read: *mut u32) -> HRESULT {
        if to.is_null() {
            return E_POINTER;
        }
        let (reader, at) = &mut *self.state.lock().unwrap();
        let mut done = 0;
        let mut outcome = S_OK;
        while done < length {
            // Not a thread of the runtime's, so it may wait here.
            match self.runtime.block_on(reader.read(*at, length - done)) {
                Ok([]) => {
                    outcome = S_FALSE; // the end
                    break;
                }
                Ok(data) => {
                    // SAFETY: the caller has room for `length`, and `data` is
                    // at most what is left of that.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            data.as_ptr(),
                            to.cast::<u8>().add(done as usize),
                            data.len(),
                        );
                    }
                    done += data.len() as u32;
                    *at += data.len() as u64;
                }
                Err(e) => {
                    let path = self.copied.path(self.id).join("\\");
                    log::error!("Could not paste {path} from {}: {e}", self.copied.from);
                    outcome = STG_E_READFAULT;
                    break;
                }
            }
        }
        // SAFETY: the caller's, if it wants to know.
        if let Some(read) = unsafe { read.as_mut() } {
            *read = done;
        }
        outcome
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

#[allow(non_snake_case)]
impl IStream_Impl for Stream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, now: *mut u64) -> Result<()> {
        let (reader, at) = &mut *self.state.lock().unwrap();
        let start = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *at,
            STREAM_SEEK_END => reader.size,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *at = start.checked_add_signed(by).ok_or(STG_E_INVALIDFUNCTION)?;
        // SAFETY: the caller's, if it wants to know.
        if let Some(now) = unsafe { now.as_mut() } {
            *now = *at;
        }
        Ok(())
    }

    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        // SAFETY: the caller's to be written to.
        let out = unsafe { out.as_mut() }.ok_or(E_POINTER)?;
        *out = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.state.lock().unwrap().0.size,
            ..Default::default()
        };
        Ok(())
    }

    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn Clone(&self) -> Result<IStream> {
        Err(E_FAIL.into())
    }
}

/// What a file manager does on Ctrl+V: names, and the contents of files.
#[cfg(test)]
pub(crate) fn paste_all() -> Vec<(String, Option<Vec<u8>>)> {
    use windows::Win32::System::Ole::{OleGetClipboard, ReleaseStgMedium};

    // SAFETY: a thread of its own, and memory that is as large as it says.
    unsafe {
        OleInitialize(None).unwrap();
        let object = OleGetClipboard().unwrap();
        let mut medium = object.GetData(&Kind::List.format()).unwrap();
        let list = GlobalLock(medium.u.hGlobal).cast::<u8>();
        let count = list.cast::<u32>().read_unaligned() as usize;
        let items: Vec<FILEDESCRIPTORW> =
            (0..count).map(|i| list.add(4).cast::<FILEDESCRIPTORW>().add(i).read_unaligned()).collect();
        let _ = GlobalUnlock(medium.u.hGlobal);
        ReleaseStgMedium(&mut medium);

        let mut pasted = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let name = item.cFileName;
            let end = name.iter().position(|&c| c == 0).unwrap();
            let name = String::from_utf16(&name[..end]).unwrap();
            if item.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                pasted.push((name, None));
                continue;
            }
            let format = FORMATETC { lindex: i as i32, ..Kind::Contents.format() };
            let mut medium = object.GetData(&format).unwrap();
            let stream = (*medium.u.pstm).clone().unwrap();
            let (mut contents, mut part, mut read) = (Vec::new(), vec![0u8; 100_000], 1);
            while read > 0 {
                stream.Read(part.as_mut_ptr().cast(), part.len() as u32, Some(&mut read)).ok().unwrap();
                contents.extend_from_slice(&part[..read as usize]);
            }
            assert_eq!(
                contents.len() as u64,
                u64::from(item.nFileSizeHigh) << 32 | u64::from(item.nFileSizeLow)
            );
            pasted.push((name, Some(contents)));
            drop(stream);
            ReleaseStgMedium(&mut medium);
        }
        drop(object);
        OleUninitialize();
        pasted
    }
}
