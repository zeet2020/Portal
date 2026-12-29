//! The lock screen service for real: installs it, drives input through it and
//! removes it. Needs administrator rights and changes the machine, so it only
//! runs with PORTAL_SERVICE_TEST set, as CI does.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    use portal_core::inject::service;

    // Installed, this very program is the service and the helper too.
    if let Some(code) = service::role() {
        std::process::exit(code);
    }
    if std::env::args().any(|a| a == "--drive") {
        return windows::drive();
    }
    if std::env::var_os("PORTAL_SERVICE_TEST").is_none() {
        return println!("skipped: PORTAL_SERVICE_TEST is not set");
    }
    windows::install_drive_remove();
}

#[cfg(windows)]
mod windows {
    use std::path::Path;
    use std::process::Command;
    use std::time::Duration;

    use portal_core::inject::service;
    use portal_core::protocol::Event;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::System::Shutdown::LockWorkStation;
    use windows::Win32::System::StationsAndDesktops::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    pub fn install_drive_remove() {
        let exe = std::env::current_exe().unwrap();
        // Where Portal's settings would be. Not needed while somebody is signed in.
        let run = |exe: &Path, arg: &str| Command::new(exe).arg(arg).arg(r"C:\none").status().unwrap().code();
        assert_ne!(run(&exe, "--install-service"), Some(0), "installed from a folder anyone can write to");
        assert!(!service::installed());

        let folder = Path::new(&std::env::var("ProgramFiles").unwrap()).join("Portal lock screen test");
        std::fs::create_dir_all(&folder).unwrap();
        let installed = folder.join("portal test.exe");
        std::fs::copy(&exe, &installed).unwrap();
        assert_eq!(run(&installed, "--install-service"), Some(0));

        let there = service::installed();
        // This is a copy elsewhere, so to the service it's some other program.
        let stranger = service::connect().map(drop);
        let driven = run(&installed, "--drive");
        let removed = run(&installed, "--remove-service");
        std::thread::sleep(Duration::from_secs(1));
        let gone = !service::installed();
        println!("{}", std::fs::read_to_string(folder.join("service.log")).unwrap_or_default());
        let _ = std::fs::remove_dir_all(&folder);

        println!("stranger: {stranger:?}");
        assert!(there && gone && removed == Some(0), "{there} {gone} {removed:?}");
        assert!(stranger.is_err(), "another program was let in");
        assert_eq!(driven, Some(0));
    }

    pub fn drive() {
        let mut device = service::connect().expect("no helper");
        let mut works = |what: &str| {
            let before = last_input();
            std::thread::sleep(Duration::from_millis(50)); // the clock ticks every 16
            for (dx, dy) in [(40, 30), (-15, -10)] {
                device.emit(Event::Move { dx, dy }).unwrap();
            }
            std::thread::sleep(Duration::from_millis(200));
            let felt = last_input() != before;
            println!("{what}: desktop {:?}, input felt: {felt}, cursor {:?}", desktop(), cursor());
            felt
        };
        assert!(works("unlocked"));

        // SAFETY: takes nothing. Locks this session, as Win+L does.
        let locked = unsafe { LockWorkStation() };
        std::thread::sleep(Duration::from_secs(3));
        println!("lock: {locked:?}");
        if desktop().as_deref() == Some("Default") {
            return println!("this machine doesn't lock; the lock screen went untested");
        }
        assert!(works("locked"), "the lock screen felt nothing");
    }

    /// When this sign-in last saw any input, from its own clock.
    fn last_input() -> u32 {
        let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: the struct says its own size.
        assert!(unsafe { GetLastInputInfo(&mut info) }.as_bool());
        info.dwTime
    }

    fn cursor() -> Option<(i32, i32)> {
        let mut at = POINT::default();
        // SAFETY: writes one POINT.
        unsafe { GetCursorPos(&mut at) }.ok().map(|()| (at.x, at.y))
    }

    /// The desktop on screen, or `None` if it's one we may not even look at.
    fn desktop() -> Option<String> {
        let mut name = [0u16; 64];
        // SAFETY: the size given is the buffer's, in bytes.
        unsafe {
            let desktop = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).ok()?;
            let read = GetUserObjectInformationW(
                windows::Win32::Foundation::HANDLE(desktop.0),
                UOI_NAME,
                Some(name.as_mut_ptr().cast()),
                size_of_val(&name) as u32,
                None,
            );
            let _ = CloseDesktop(desktop);
            read.ok()?;
        }
        Some(String::from_utf16_lossy(&name).trim_end_matches('\0').into())
    }
}
