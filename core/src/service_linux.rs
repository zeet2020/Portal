//! The system service that stands in for Portal while nobody is signed in, so
//! a machine that was just started can be controlled. The lock screen needs no
//! help here: uinput works below all of that.
//!
//! systemd runs it from startup as the user who switched it on, who can read
//! their own settings and key. It has no more rights than Portal, and the unit
//! takes most of those away: see `portal-sign-in@.service`.

use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use tokio::time::sleep;
use zbus::{Connection, OwnedObjectPath, proxy};

use crate::inject::Injector;
use crate::sign_in::{Me, portal_port, stand_in};

const UNIT: &str = "/usr/lib/systemd/system/portal-sign-in@.service";
/// By its full path: this one is run as root.
const SYSTEMCTL: &str = "/usr/bin/systemctl";
/// How often to look whether anyone is signed in.
///
/// ponytail: logind has signals for this, but none for a session that is over
/// and only waits for what it left running. Three small calls will do.
const LOOK: Duration = Duration::from_secs(2);

/// Does the job a special argument asks for and returns the exit code. `None`
/// means this is an ordinary start.
pub fn role() -> Option<i32> {
    if std::env::args().nth(1)? != "--stand-in" {
        return None;
    }
    let _ = log::set_logger(&Journal);
    log::set_max_level(log::LevelFilter::Info);
    let done = tokio::runtime::Runtime::new().map_err(Into::into).and_then(|runtime| {
        let dir = settings_dir().ok_or_else(|| crate::Error::Other("no home directory".into()))?;
        runtime.block_on(mind_sign_in(&dir))
    });
    Some(match done {
        Ok(()) => 0,
        Err(e) => {
            log::error!("Stopped: {e}"); // systemd starts it again
            1
        }
    })
}

// ---- Switching it on and off ----

/// Whether it's on. `None` if this Portal didn't come from a package that
/// brings it.
pub fn switched_on() -> Option<bool> {
    let enabled = || Command::new(SYSTEMCTL).args(["is-enabled", "--quiet", &unit()?]).status();
    Path::new(UNIT).exists().then(|| enabled().is_ok_and(|status| status.success()))
}

/// Turns it on or off, after the system has asked for a password. Blocks until
/// that is answered.
pub fn set_installed(on: bool, dir: &Path) -> io::Result<()> {
    if on && settings_dir().as_deref() != Some(dir) {
        // All that systemd tells it is the home directory.
        return Err(io::Error::other(format!(
            "this needs Portal's settings in ~/.config, not {}",
            dir.display()
        )));
    }
    let verb = if on { "enable" } else { "disable" };
    let status = Command::new("pkexec").args([SYSTEMCTL, verb, "--now", &unit()?]).status()?;
    match status.code() {
        Some(0) => Ok(()),
        Some(126 | 127) => Err(io::Error::other("permission was not given")),
        _ => Err(io::Error::other(format!("systemctl {verb} failed ({status})"))),
    }
}

/// By number, as a name can have characters in it that mean something to
/// systemd.
fn unit() -> io::Result<String> {
    Ok(format!("portal-sign-in@{}.service", std::fs::metadata("/proc/self")?.uid()))
}

fn settings_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join(".config/portal"))
}

// ---- The service ----

#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Logind {
    #[allow(clippy::type_complexity)]
    fn list_sessions(&self) -> zbus::Result<Vec<(String, u32, String, String, OwnedObjectPath)>>;
}

#[proxy(interface = "org.freedesktop.login1.Session", default_service = "org.freedesktop.login1")]
trait Session {
    #[zbus(property)]
    fn class(&self) -> zbus::Result<String>;
    #[zbus(property, name = "Type")]
    fn kind(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<String>;
}

/// Stands in whenever nobody is signed in, for as long as the system is up.
/// After that it's up to Portal, and the two at once would look like one
/// machine at two addresses.
async fn mind_sign_in(dir: &Path) -> Result<(), crate::Error> {
    let bus = |e: zbus::Error| crate::Error::Other(format!("can't tell who is signed in: {e}"));
    let system = Connection::system().await.map_err(bus)?;
    let logind = LogindProxy::new(&system).await.map_err(bus)?;
    loop {
        if signed_in(&logind).await.map_err(bus)? {
            sleep(LOOK).await;
            continue;
        }
        let somebody = async {
            // Not knowing counts as yes: then Portal may be there already.
            while !signed_in(&logind).await.unwrap_or(true) {
                sleep(LOOK).await;
            }
            log::info!("Somebody signed in: the rest is up to Portal");
        };
        match Me::read(dir) {
            Ok(me) => {
                let up = |port| log::info!("Nobody is signed in: standing in for Portal on port {port}");
                let dir = dir.to_path_buf();
                let portal = Box::new(move || portal_port(&dir));
                stand_in(me, Box::new(Injector::native), portal, up, somebody).await?;
            }
            // Nobody is there to change that until they sign in.
            Err(e) => {
                log::warn!("Can't be controlled until somebody signs in: {e}");
                somebody.await;
            }
        }
    }
}

async fn signed_in(logind: &LogindProxy<'_>) -> zbus::Result<bool> {
    for (.., path) in logind.list_sessions().await? {
        let session = SessionProxy::builder(logind.inner().connection())
            .path(path)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        // One that ends between the two calls has nobody in it either.
        let (Ok(class), Ok(kind), Ok(state)) =
            (session.class().await, session.kind().await, session.state().await)
        else {
            continue;
        };
        if has_a_desktop(&class, &kind, &state) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether this is a person at a desktop, where Portal can run: not the sign-in
/// screen itself, not SSH or a text console, and not one that is over but left
/// something running.
fn has_a_desktop(class: &str, kind: &str, state: &str) -> bool {
    class.starts_with("user") && matches!(kind, "x11" | "wayland" | "mir") && state != "closing"
}

/// systemd takes it from there, time included.
struct Journal;

impl log::Log for Journal {
    /// The libraries have plenty to say too.
    fn enabled(&self, about: &log::Metadata) -> bool {
        about.target().starts_with("portal")
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("{}: {}", record.level(), record.args());
        }
    }
    fn flush(&self) {}
}

#[cfg(test)]
#[test]
fn only_a_desktop_counts_as_signed_in() {
    assert!(has_a_desktop("user", "wayland", "active"));
    assert!(has_a_desktop("user", "x11", "online"), "switched away from, but Portal still runs");
    assert!(!has_a_desktop("greeter", "wayland", "active"));
    assert!(!has_a_desktop("user", "tty", "active"));
    assert!(!has_a_desktop("user", "x11", "closing"));
    assert!(!has_a_desktop("manager", "unspecified", "active"));
}
