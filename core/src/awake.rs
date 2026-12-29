//! Keeping the machine awake and unlocked during a session.
//!
//! Matters most on the controlling side: its keyboard and mouse are grabbed,
//! so its own desktop thinks nobody is there and would lock and suspend a
//! machine in active use. Best effort: failing is worth a line in the log,
//! never a reason to refuse a session.

pub use platform::{Awake, inhibit};

#[cfg(target_os = "linux")]
mod platform {
    use zbus::OwnedFd;
    use zbus::{Connection, proxy};

    #[proxy(
        interface = "org.freedesktop.ScreenSaver",
        default_service = "org.freedesktop.ScreenSaver",
        default_path = "/org/freedesktop/ScreenSaver"
    )]
    trait ScreenSaver {
        fn inhibit(&self, application: &str, reason: &str) -> zbus::Result<u32>;
        fn un_inhibit(&self, cookie: u32) -> zbus::Result<()>;
    }

    #[proxy(
        interface = "org.freedesktop.login1.Manager",
        default_service = "org.freedesktop.login1",
        default_path = "/org/freedesktop/login1"
    )]
    trait Login1 {
        fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> zbus::Result<OwnedFd>;
    }

    /// Lets go when dropped.
    pub struct Awake {
        /// Blocks blanking and locking.
        screen: Option<(ScreenSaverProxy<'static>, u32)>,
        /// Blocks suspend, for as long as the descriptor stays open.
        _sleep: Option<OwnedFd>,
    }

    pub async fn inhibit(reason: &str) -> Result<Awake, String> {
        // The two cover different things and either may be missing.
        let screen = async {
            let proxy = ScreenSaverProxy::new(&Connection::session().await?).await?;
            let cookie = proxy.inhibit("Portal", reason).await?;
            zbus::Result::Ok((proxy, cookie))
        };
        let sleep = async {
            let proxy = Login1Proxy::new(&Connection::system().await?).await?;
            proxy.inhibit("sleep:idle", "Portal", reason, "block").await
        };
        match tokio::join!(screen, sleep) {
            (Err(screen), Err(sleep)) => Err(format!("{screen}; {sleep}")),
            (screen, sleep) => Ok(Awake { screen: screen.ok(), _sleep: sleep.ok() }),
        }
    }

    impl Drop for Awake {
        fn drop(&mut self) {
            if let (Some((proxy, cookie)), Ok(runtime)) =
                (self.screen.take(), tokio::runtime::Handle::try_current())
            {
                runtime.spawn(async move { proxy.un_inhibit(cookie).await });
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::sync::mpsc;

    use windows::Win32::System::Power::*;

    /// Lets go when dropped: the thread holding the flag ends.
    pub struct Awake(#[allow(dead_code)] mpsc::SyncSender<()>);

    pub async fn inhibit(_: &str) -> Result<Awake, String> {
        let (hold, released) = mpsc::sync_channel::<()>(0);
        let (ready, started) = tokio::sync::oneshot::channel();
        // The state belongs to the thread that set it, so it gets its own.
        std::thread::spawn(move || {
            // SAFETY: takes flags only.
            let set = |flags| unsafe { SetThreadExecutionState(flags) };
            let previous = set(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
            let _ = ready.send(previous.0 != 0);
            let _ = released.recv();
            set(ES_CONTINUOUS);
        });
        match started.await {
            Ok(true) => Ok(Awake(hold)),
            _ => Err("Windows refused to stay awake".into()),
        }
    }
}
