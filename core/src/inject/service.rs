//! Input on the lock screen and UAC prompts. Those are on a desktop of their
//! own that only the system account can reach, so a Windows service starts a
//! helper that can:
//!
//!   Portal, as the user  ──pipe──▶  helper, as the system, same sign-in
//!
//! The service only decides who gets a helper: the very program it was
//! installed from. It hands the pipe over without reading it.
//!
//! What that can't stop is something already running as the user taking over
//! the real Portal process. So the service isn't there until it's asked for,
//! and Portal uses it only while a PIN is required.
//!
//! While nobody is signed in there is no Portal, so the service starts a
//! stand-in for it (`sign_in`) that gets its helper the same way:
//!
//!   network  ──▶  stand-in, with next to no rights  ──pipe──▶  helper
//!
//! None of this has a window, so it all writes to `service.log`, next to the
//! program: only administrators can put anything there.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Pipes::*;
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::core::{PCWSTR, PWSTR, w};
use windows_service::service::*;
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use super::platform::Native;
use super::{Device, Injector};
use crate::protocol::Event;
use crate::sign_in::{Me, portal_port, stand_in};

const NAME: &str = "PortalInput";
const PIPE: &str = r"\\.\pipe\portal-input";
/// Read and write, but not FILE_APPEND_DATA: on a pipe that is the right to
/// serve it, which would let any program stand in for the service.
const PIPE_ACCESS: u32 = 0x0012_019B;
/// Every event fits, padded with zeros.
const FRAME: usize = 5;
/// The helper's first byte, once it knows it can reach the desktop.
const READY: u8 = 1;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// How often to look whether anyone is signed in.
const LOOK: Duration = Duration::from_secs(1);
/// How long to wait before trying again what just failed.
const RETRY: Duration = Duration::from_secs(10);
/// Others decide how much there is to say, wrong PINs for one.
const MAX_LOG: u64 = 5 << 20;

/// Does the job a special argument asks for and returns the exit code. `None`
/// means this is an ordinary start.
pub fn role() -> Option<i32> {
    let done = match std::env::args().nth(1)?.as_str() {
        "--service" => windows_service::service_dispatcher::start(NAME, ffi_service_main).map_err(plain),
        "--secure-input" => help(),
        "--stand-in" => be_stand_in(),
        "--install-service" => install(),
        "--remove-service" => remove(),
        _ => return None,
    };
    Some(done.map_or_else(
        |e| {
            log::error!("Stopped: {e}");
            e.raw_os_error().unwrap_or(1)
        },
        |()| 0,
    ))
}

// ---- Switching it on and off ----

pub fn installed() -> bool {
    status().is_ok()
}

/// The same question as on Linux, where it isn't always to be had.
pub fn switched_on() -> Option<bool> {
    Some(installed())
}

fn status() -> io::Result<ServiceStatus> {
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .and_then(|manager| manager.open_service(NAME, ServiceAccess::QUERY_STATUS))
        .and_then(|service| service.query_status())
        .map_err(plain)
}

/// Adds or removes the service, after Windows has asked the user. Blocks
/// until they answer. `dir` is where Portal keeps its settings and key, for
/// when nobody is signed in.
pub fn set_installed(on: bool, dir: &Path) -> io::Result<()> {
    if on {
        installed_for_everyone()?;
    }
    let exe = wide(std::env::current_exe()?);
    let arguments = wide(match on {
        true => format!("--install-service \"{}\"", dir.display()),
        false => "--remove-service".into(),
    });
    let mut run = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        ..Default::default()
    };
    let mut code = 0;
    // SAFETY: every string outlives the call, and the process handle it
    // returns is ours alone to wait on and close.
    unsafe {
        ShellExecuteExW(&mut run)?;
        let process = OwnedHandle::from_raw_handle(run.hProcess.0);
        WaitForSingleObject(HANDLE(process.as_raw_handle()), INFINITE);
        GetExitCodeProcess(HANDLE(process.as_raw_handle()), &mut code)?;
    }
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// A service running a file that any program could replace would hand the
/// whole machine to the first one that did.
fn installed_for_everyone() -> io::Result<PathBuf> {
    // SAFETY: the returned string is copied before it is freed.
    let folder = unsafe {
        let folder = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)?;
        let copy = folder.to_string();
        windows::Win32::System::Com::CoTaskMemFree(Some(folder.0 as *const c_void));
        copy.map_err(io::Error::other)?
    };
    let exe = std::env::current_exe()?;
    if exe.canonicalize()?.starts_with(Path::new(&folder).canonicalize()?) {
        return Ok(exe);
    }
    Err(io::Error::other(format!("this needs Portal to be installed in {folder}")))
}

fn install() -> io::Result<()> {
    let dir = std::env::args_os().nth(2).filter(|dir| Path::new(dir).is_absolute());
    let dir = dir.ok_or(io::ErrorKind::InvalidInput)?;
    let info = ServiceInfo {
        name: NAME.into(),
        display_name: "Portal lock screen input".into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: installed_for_everyone()?,
        launch_arguments: vec!["--service".into(), dir],
        dependencies: vec![],
        account_name: None, // the system account
        account_password: None,
    };
    let access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
    let manager = ServiceManager::local_computer(None::<&str>, access).map_err(plain)?;
    let service =
        manager.create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START).map_err(plain)?;
    let _ = service.set_description(
        "Lets machines that know the PIN control this one through Portal at the sign-in screen, the lock screen \
         and permission prompts.",
    );
    service.start::<&OsStr>(&[]).map_err(plain)
}

fn remove() -> io::Result<()> {
    let manager =
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).map_err(plain)?;
    let service = manager.open_service(NAME, ServiceAccess::STOP | ServiceAccess::DELETE).map_err(plain)?;
    let _ = service.stop(); // it may not be running
    service.delete().map_err(plain)
}

fn plain(e: windows_service::Error) -> io::Error {
    match e {
        windows_service::Error::Winapi(e) => e,
        e => io::Error::other(e),
    }
}

// ---- Portal's end ----

struct Helper(File);

impl Device for Helper {
    fn emit(&mut self, event: Event) -> io::Result<()> {
        let mut frame = event.encode();
        frame.resize(FRAME, 0);
        self.0.write_all(&frame)
    }
}

/// A device that reaches every desktop, if the service is there to give one.
pub fn connect() -> io::Result<Box<dyn Device>> {
    // On a thread of its own, so a service that hangs can't hang the session.
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || tell.send(open()));
    match told.recv_timeout(CONNECT_TIMEOUT) {
        Ok(helper) => Ok(Box::new(helper?)),
        Err(_) => Err(io::ErrorKind::TimedOut.into()),
    }
}

fn open() -> io::Result<Helper> {
    let mut pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .access_mode(PIPE_ACCESS)
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(PIPE)?;
    // Keystrokes go down this, passwords included. Any program can make a
    // pipe of this name while the service isn't running.
    let mut server = 0;
    // SAFETY: the handle is open for as long as `pipe` is.
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut server)? };
    if status()?.process_id != Some(server) {
        return Err(io::Error::other("something else is answering for the service"));
    }
    let mut ready = [0];
    pipe.read_exact(&mut ready)?;
    if ready != [READY] {
        return Err(io::Error::other("the helper gave the wrong answer"));
    }
    Ok(Helper(pipe))
}

// ---- The service ----

windows_service::define_windows_service!(ffi_service_main, service_main);

fn service_main(_: Vec<OsString>) {
    let (stop, stopped) = mpsc::channel();
    let failed = stop.clone();
    let on_control = move |control| match control {
        ServiceControl::Stop => {
            let _ = stop.send(0);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(handle) = service_control_handler::register(NAME, on_control) else { return };
    let report = |state, code| {
        let _ = handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: match state {
                ServiceState::Running => ServiceControlAccept::STOP,
                _ => ServiceControlAccept::empty(),
            },
            exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0,
            wait_hint: Duration::ZERO,
            process_id: None,
        });
    };
    report(ServiceState::Running, 0);
    // Starts over each time, so it can't grow for ever.
    let _ = log_path().and_then(File::create).and_then(|_| log_to(open_log()?));
    log::info!("Started");
    std::thread::spawn(|| {
        if let Some(dir) = std::env::args_os().nth(2) {
            mind_sign_in(Path::new(&dir));
        }
    });
    std::thread::spawn(move || {
        if let Err(e) = serve() {
            let _ = failed.send(e.raw_os_error().unwrap_or(1) as u32);
        }
    });
    let code = stopped.recv().unwrap_or(1);
    report(ServiceState::Stopped, code);
}

fn serve() -> io::Result<()> {
    let mut waiting = listen(FILE_FLAG_FIRST_PIPE_INSTANCE)?;
    loop {
        // SAFETY: the handle is ours and open.
        match unsafe { ConnectNamedPipe(HANDLE(waiting.as_raw_handle()), None) } {
            Err(e) if e.code() != ERROR_PIPE_CONNECTED.to_hresult() => {
                // It hung up already. Don't spin if that's all that happens.
                std::thread::sleep(Duration::from_millis(100));
                waiting = listen(FILE_FLAGS_AND_ATTRIBUTES(0))?;
                continue;
            }
            _ => {}
        }
        // The next one first, so there is always something to connect to.
        let client = std::mem::replace(&mut waiting, listen(FILE_FLAGS_AND_ATTRIBUTES(0))?);
        // Dropping the pipe is the refusal; Portal logs that at its end.
        match admit(client) {
            Ok(session) => log::info!("Giving input to sign-in {session}"),
            Err(e) => log::warn!("Gave a program no input: {e}"),
        }
    }
}

/// One end of the pipe, open to whoever is signed in at this machine, and to
/// the account the stand-in has.
fn listen(first: FILE_FLAGS_AND_ATTRIBUTES) -> io::Result<OwnedHandle> {
    let rights = wide(format!("D:P(A;;GA;;;SY)(A;;{PIPE_ACCESS:#x};;;IU)(A;;{PIPE_ACCESS:#x};;;LS)"));
    let name = wide(PIPE);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the strings outlive the calls. The descriptor is freed once the
    // pipe has been made with it, and the new handle is ours alone.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(rights.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let pipe = CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | first,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            Some(&security),
        );
        let error = io::Error::last_os_error();
        LocalFree(Some(HLOCAL(descriptor.0)));
        if pipe.is_invalid() { Err(error) } else { Ok(OwnedHandle::from_raw_handle(pipe.0)) }
    }
}

/// Starts a helper on the other end of `client`'s pipe, if it's Portal.
/// Returns the sign-in it's for.
fn admit(client: OwnedHandle) -> io::Result<u32> {
    let pipe = HANDLE(client.as_raw_handle());
    let exe = std::env::current_exe()?;
    let (mut pid, mut session) = (0, 0);
    // SAFETY: the pipe is open, and each handle made here goes straight into
    // an owner that closes it.
    unsafe {
        GetNamedPipeClientProcessId(pipe, &mut pid)?;
        GetNamedPipeClientSessionId(pipe, &mut session)?;
        let process = owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?);
        let mut path = [0; 1024];
        let mut length = path.len() as u32;
        QueryFullProcessImageNameW(
            HANDLE(process.as_raw_handle()),
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )?;
        let caller = PathBuf::from(String::from_utf16_lossy(&path[..length as usize]));
        if caller.canonicalize()? != exe.canonicalize()? {
            return Err(io::Error::other(format!("{} isn't Portal", caller.display())));
        }
        if session == 0 {
            // Services have one to themselves, with no screen. This is the
            // stand-in, and means the one on the machine's own.
            session = WTSGetActiveConsoleSessionId();
            if session == u32::MAX {
                return Err(io::Error::other("no sign-in is on the screen"));
            }
        }

        // This service's own rights, moved to where the caller is signed in.
        let (mut mine, mut token) = (HANDLE::default(), HANDLE::default());
        OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE, &mut mine)?;
        let mine = owned(mine);
        DuplicateTokenEx(
            HANDLE(mine.as_raw_handle()),
            TOKEN_ALL_ACCESS,
            None,
            SecurityIdentification,
            TokenPrimary,
            &mut token,
        )?;
        let token = owned(token);
        SetTokenInformation(
            HANDLE(token.as_raw_handle()),
            TokenSessionId,
            (&raw const session).cast::<c_void>(),
            size_of::<u32>() as u32,
        )?;

        // Told where to find the pipe rather than given it: handles aren't
        // inherited from one sign-in to another.
        let arguments = format!("--secure-input {} {}", std::process::id(), pipe.0 as usize);
        let helper = launch(&token, &arguments, r"winsta0\default", None)?;
        // Our end stays open until the helper is done, or was never able to
        // take it. Portal finds out by its closing.
        std::thread::spawn(move || {
            WaitForSingleObject(HANDLE(helper.as_raw_handle()), INFINITE);
            drop(client);
        });
    }
    Ok(session)
}

/// Starts this program again with the rights in `token`. With `io`, it gets
/// the first as its input and the second as its output.
fn launch(
    token: &OwnedHandle,
    arguments: &str,
    desktop: &str,
    io: Option<[HANDLE; 2]>,
) -> io::Result<OwnedHandle> {
    let exe = std::env::current_exe()?;
    let mut command = wide(format!("\"{}\" {arguments}", exe.display()));
    let mut desktop = wide(desktop);
    let mut startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    if let Some([input, output]) = io {
        startup.dwFlags = STARTF_USESTDHANDLES;
        startup.hStdInput = input;
        startup.hStdOutput = output;
        startup.hStdError = output;
    }
    let mut started = PROCESS_INFORMATION::default();
    // SAFETY: everything pointed to outlives the call, and the two handles it
    // returns each go straight into an owner that closes them.
    unsafe {
        CreateProcessAsUserW(
            Some(HANDLE(token.as_raw_handle())),
            PCWSTR(wide(&exe).as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            io.is_some(),
            CREATE_NO_WINDOW,
            None,
            None,
            &startup,
            &mut started,
        )?;
        drop(owned(started.hThread));
        Ok(owned(started.hProcess))
    }
}

/// SAFETY: `handle` must be open, and nothing else may close it.
unsafe fn owned(handle: HANDLE) -> OwnedHandle {
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn log_path() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("service.log"))
}

fn open_log() -> io::Result<File> {
    OpenOptions::new().append(true).open(log_path()?)
}

struct Log(File);

fn log_to(file: File) -> io::Result<()> {
    log::set_logger(Box::leak(Box::new(Log(file)))).map_err(|e| io::Error::other(e.to_string()))?;
    log::set_max_level(log::LevelFilter::Info);
    Ok(())
}

impl log::Log for Log {
    /// The libraries have plenty to say too.
    fn enabled(&self, about: &log::Metadata) -> bool {
        about.target().starts_with("portal")
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) && self.0.metadata().is_ok_and(|m| m.len() < MAX_LOG) {
            // SAFETY: takes nothing.
            let t = unsafe { GetLocalTime() };
            let line = format!(
                "{}-{:02}-{:02} {:02}:{:02}:{:02} [{}] {:5} {}\r\n",
                t.wYear,
                t.wMonth,
                t.wDay,
                t.wHour,
                t.wMinute,
                t.wSecond,
                std::process::id(),
                record.level(),
                record.args()
            );
            let _ = (&self.0).write_all(line.as_bytes()); // in one go, as others write here too
        }
    }
    fn flush(&self) {}
}

// ---- While nobody is signed in ----

/// A stand-in that is running.
struct StandIn {
    process: OwnedHandle,
    /// Gets a line once somebody signed in, and whenever that changes: the
    /// port Portal is on, or 0. The stand-in can't read that for itself.
    news: io::PipeWriter,
    told: Option<u16>,
    /// Takes the stand-in with it when this service goes, however it goes.
    _job: OwnedHandle,
}

/// Has a stand-in on the network for as long as nobody is signed in. After
/// that it's up to Portal, and the two at once would look like one machine at
/// two addresses.
fn mind_sign_in(dir: &Path) {
    let mut running: Option<StandIn> = None;
    let mut problem = String::new();
    loop {
        std::thread::sleep(LOOK);
        let nobody = nobody_signed_in().unwrap_or(false); // too early in the start to say
        match &mut running {
            Some(it) => {
                if !nobody {
                    let port = portal_port(dir).unwrap_or(0);
                    if it.told != Some(port) && writeln!(it.news, "{port}").is_ok() {
                        it.told = Some(port);
                    }
                }
                // SAFETY: the handle is open for as long as `it` is.
                if unsafe { WaitForSingleObject(HANDLE(it.process.as_raw_handle()), 0) } == WAIT_OBJECT_0 {
                    running = None;
                    if nobody {
                        std::thread::sleep(RETRY);
                    }
                }
            }
            None if nobody => match start_stand_in(dir) {
                Ok(it) => {
                    running = Some(it);
                    problem.clear();
                }
                Err(e) => {
                    let e = e.to_string();
                    if e != problem {
                        log::warn!("Can't be controlled until somebody signs in: {e}");
                        problem = e;
                    }
                    std::thread::sleep(RETRY);
                }
            },
            None => {}
        }
    }
}

/// Counts a sign-in that's locked, or that somebody switched away from.
fn nobody_signed_in() -> io::Result<bool> {
    let (mut sessions, mut count) = (std::ptr::null_mut(), 0);
    // SAFETY: Windows says how many it wrote, and each thing it allocated is
    // read before it's freed, once.
    unsafe {
        WTSEnumerateSessionsW(None, 0, 1, &mut sessions, &mut count)?;
        let ids: Vec<u32> =
            std::slice::from_raw_parts(sessions, count as usize).iter().map(|s| s.SessionId).collect();
        WTSFreeMemory(sessions.cast());
        // 0 is where services run.
        Ok(ids.into_iter().filter(|&id| id != 0).all(|id| {
            let (mut name, mut size) = (PWSTR::null(), 0);
            if WTSQuerySessionInformationW(None, id, WTSUserName, &mut name, &mut size).is_err() {
                return true; // it just ended, or isn't one that people use
            }
            let empty = name.is_null() || *name.0 == 0;
            WTSFreeMemory(name.0.cast());
            empty
        }))
    }
}

/// Starts one as the account Windows has for services that need no rights,
/// without even the few that has, and unable to start programs.
fn start_stand_in(dir: &Path) -> io::Result<StandIn> {
    let me = serde_json::to_string(&Me::read(dir)?)?;
    let (input, mut news) = io::pipe()?;
    let log = open_log()?;
    let (account, authority) = (w!("LocalService"), w!("NT AUTHORITY"));
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    // SAFETY: each new handle goes straight into an owner that closes it, and
    // `limits` is what the class says, at its real size.
    let (process, job) = unsafe {
        let (mut token, mut bare) = (HANDLE::default(), HANDLE::default());
        let none = PCWSTR::null(); // it has no password
        LogonUserW(account, authority, none, LOGON32_LOGON_SERVICE, LOGON32_PROVIDER_DEFAULT, &mut token)?;
        let token = owned(token);
        CreateRestrictedToken(
            HANDLE(token.as_raw_handle()),
            DISABLE_MAX_PRIVILEGE,
            None,
            None,
            None,
            &mut bare,
        )?;
        let bare = owned(bare);

        let job = owned(CreateJobObjectW(None, PCWSTR::null())?);
        SetInformationJobObject(
            HANDLE(job.as_raw_handle()),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        let io = [HANDLE(input.as_raw_handle()), HANDLE(log.as_raw_handle())];
        for handle in io {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
        }
        // "" has Windows make it a desktop. It may not use this service's.
        let process = launch(&bare, "--stand-in", "", Some(io))?;
        AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(process.as_raw_handle()))?;
        (process, job)
    };
    drop(input);
    // Not until now, and it does nothing before it has this.
    writeln!(news, "{me}")?;
    Ok(StandIn { process, news, told: None, _job: job })
}

/// The stand-in itself.
fn be_stand_in() -> io::Result<()> {
    log_to(File::from(io::stdout().as_handle().try_clone_to_owned()?))?;
    let mut me = String::new();
    io::stdin().read_line(&mut me)?;
    let me = serde_json::from_str(&me)?;
    let (somebody, signed_in) = tokio::sync::oneshot::channel::<()>();
    let port = Arc::new(AtomicU16::new(0));
    let news = port.clone();
    std::thread::spawn(move || {
        let mut somebody = Some(somebody);
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            news.store(line.parse().unwrap_or(0), Ordering::Relaxed);
            drop(somebody.take());
        }
    });
    let portal = move || Some(port.load(Ordering::Relaxed)).filter(|&port| port != 0);
    let input = || {
        let first = Renewed { helper: Some(connect()?), tried: Instant::now() };
        Ok(Injector::new(Box::new(first)))
    };
    let up = |port| log::info!("Nobody is signed in: standing in for Portal on port {port}");
    let over = async {
        drop(signed_in.await);
        log::info!("Somebody signed in: the rest is up to Portal");
    };
    tokio::runtime::Runtime::new()?
        .block_on(stand_in(me, Box::new(input), Box::new(portal), up, over))
        .map_err(io::Error::other)
}

/// A helper lives and dies with the sign-in it's in, and signing in may move
/// on to another. This gets a new one when that happens.
struct Renewed {
    helper: Option<Box<dyn Device>>,
    tried: Instant,
}

impl Device for Renewed {
    fn emit(&mut self, event: Event) -> io::Result<()> {
        if let Some(helper) = &mut self.helper
            && helper.emit(event).is_ok()
        {
            return Ok(());
        }
        self.helper = None;
        if self.tried.elapsed() < LOOK {
            return Err(io::ErrorKind::NotConnected.into());
        }
        self.tried = Instant::now();
        self.helper.insert(connect()?).emit(event)
    }
}

// ---- The helper ----

/// Performs what comes down the pipe until Portal closes it or is gone, or the
/// service stops, then lets go of anything still held.
fn help() -> io::Result<()> {
    let _ = open_log().and_then(log_to);
    let mut numbers = std::env::args().skip(2).filter_map(|n| n.parse::<usize>().ok());
    let (Some(service), Some(theirs)) = (numbers.next(), numbers.next()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    // SAFETY: both are new handles, and each goes straight into its owner.
    let (service, mut pipe) = unsafe {
        let access = PROCESS_SYNCHRONIZE | PROCESS_DUP_HANDLE;
        let service = owned(OpenProcess(access, false, service as u32)?);
        let mut pipe = HANDLE::default();
        DuplicateHandle(
            HANDLE(service.as_raw_handle()),
            HANDLE(theirs as *mut c_void),
            GetCurrentProcess(),
            &mut pipe,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )?;
        (service, File::from(owned(pipe)))
    };
    let mut device = CurrentDesktop { native: Native::new()?, desktop: HDESK::default() };
    device.follow()?; // no use saying we're ready otherwise
    let injector = Arc::new(Mutex::new(Some(Injector::new(Box::new(device)))));
    let held = injector.clone();
    std::thread::spawn(move || {
        // SAFETY: the handle is open for as long as `service` is.
        unsafe { WaitForSingleObject(HANDLE(service.as_raw_handle()), INFINITE) };
        drop(held.lock().unwrap().take());
        std::process::exit(0);
    });
    pipe.write_all(&[READY])?;
    log::info!("Ready for input");
    let mut frame = [0; FRAME];
    let mut problem = String::new();
    while pipe.read_exact(&mut frame).is_ok() {
        if let (Some(event), Some(injector)) = (Event::decode(&frame), injector.lock().unwrap().as_mut())
            && let Err(e) = injector.apply(event)
            && problem != e.to_string()
        {
            log::warn!("Windows took no input: {e}");
            problem = e.to_string();
        }
    }
    drop(injector.lock().unwrap().take());
    Ok(())
}

/// Input for whichever desktop is on screen: the usual one, or the one that
/// the lock screen and UAC prompts are on.
struct CurrentDesktop {
    native: Native,
    desktop: HDESK,
}

// SAFETY: a desktop handle belongs to the process, not to a thread.
unsafe impl Send for CurrentDesktop {}

impl CurrentDesktop {
    /// Nothing announces a change of desktop to a program without a window,
    /// so this asks before every event. It costs microseconds.
    fn follow(&mut self) -> io::Result<()> {
        // SAFETY: the old desktop is closed only once this thread has left it.
        unsafe {
            let now = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0))?;
            if let Err(e) = SetThreadDesktop(now) {
                let _ = CloseDesktop(now);
                return Err(e.into());
            }
            let before = std::mem::replace(&mut self.desktop, now);
            if !before.is_invalid() {
                let _ = CloseDesktop(before);
            }
        }
        Ok(())
    }
}

impl Device for CurrentDesktop {
    fn emit(&mut self, event: Event) -> io::Result<()> {
        self.follow()?;
        self.native.emit(event)
    }
}
