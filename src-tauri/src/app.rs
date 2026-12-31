//! The application: what the window's buttons do, and what it is told about.

use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use portal_core::Error;
use portal_core::discovery::{Discovery, Peer, Sighting};
#[cfg(windows)]
use portal_core::inject::Injector;
use portal_core::paste::{Copied, Pasteboard, Target};
use portal_core::protocol::PROTOCOL_VERSION;
use portal_core::secure::{Identity, KnownPeers};
use portal_core::service;
use portal_core::session::{Host, Session, State};
use portal_core::transport::{Carrier, Listener, Transfer, Verify, listen};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::async_runtime::{JoinHandle, spawn_blocking};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{Semaphore, oneshot};

use crate::clipboard::{self, Clipboard};
use crate::store::{Machine, Recent, Store};
use crate::transfers::MAX_INCOMING;
use crate::update::{self, Update, VERSION};
use crate::{logs, tray, words};

pub struct App {
    pub handle: AppHandle,
    pub store: Store,
    pub session: Arc<Session>,
    id: String,
    name: String,
    pub fingerprint: String,
    known: Arc<KnownPeers>,
    listener: OnceLock<Listener>,
    discovery: Mutex<Option<Discovery>>,
    /// Machines on the network right now, by instance id.
    machines: Mutex<HashMap<String, Machine>>,
    /// The PIN that last got us into each machine. This run only.
    pins: Mutex<HashMap<String, String>>,
    /// What to do again once the user has typed a PIN.
    retry: Mutex<Option<Attempt>>,

    pub clipboard: Arc<Mutex<Clipboard>>,
    sharing: Mutex<Option<JoinHandle<()>>>,
    pub copied: Mutex<CopiedHere>,
    /// Set up the first time files are copied on another machine.
    pub pasteboard: Mutex<Option<Pasteboard>>,

    /// Incoming files waiting for an answer.
    pub questions: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    pub next_question: AtomicU64,
    pub incoming: Semaphore,

    current: Mutex<(State, String)>,
    pub tray: Mutex<Option<tray::Contents>>,
    quitting: AtomicBool,
}

/// Files copied here, and who to tell, once both are known.
#[derive(Default)]
pub struct CopiedHere {
    pub files: Option<Vec<PathBuf>>,
    pub target: Option<Target>,
}

/// Something refused for want of a PIN.
pub enum Attempt {
    Jump(Machine),
    Send(Machine, Vec<String>),
}

/// The session's way of reaching the app.
struct Hooks(AppHandle);

impl Hooks {
    fn app(&self) -> Arc<App> {
        self.0.state::<Arc<App>>().inner().clone()
    }
}

impl Host for Hooks {
    fn on_state(&self, state: State, peer: &str) {
        let app = self.app();
        // Sharing lasts as long as the session: it travels on its connection.
        let shared = app.sharing.lock().unwrap().take();
        if let Some(sharing) = &shared {
            sharing.abort();
        }
        if state != State::Idle {
            *app.copied.lock().unwrap() = CopiedHere::default();
        } else if shared.is_some() {
            let was = app.current.lock().unwrap().0;
            clipboard::leave(app.clone(), was == State::BeingControlled);
        }
        match state {
            State::Controlling => log::info!("Jumped to {peer} — this keyboard and mouse now drive it"),
            State::BeingControlled => log::warn!("{peer} is now controlling this machine"),
            State::Idle => {} // the session logs why it ended
        }
        if state != State::Idle && app.store.settings().clipboard_sync {
            let task = clipboard::share(app.clone(), state == State::Controlling);
            *app.sharing.lock().unwrap() = Some(task);
        }
        *app.current.lock().unwrap() = (state, peer.into());
        let _ = self.0.emit("state:change", json!({ "state": state.to_string(), "peerName": peer }));
        app.refresh_tray();
    }

    fn on_problem(&self, message: String) {
        self.app().problem(message);
    }

    fn on_clipboard(&self, text: String) {
        clipboard::receive(&self.app(), text);
    }

    fn on_paste_target(&self, target: Target) {
        let app = self.app();
        app.copied.lock().unwrap().target = Some(target);
        if app.current.lock().unwrap().0 == State::Controlling {
            app.send_copied();
        }
    }

    fn on_copied(&self, copied: Copied) {
        clipboard::receive_files(self.app(), copied);
    }

    fn on_transfer(&self, transfer: Transfer) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(self.app().receive(transfer))
    }

    /// The lock screen only for machines that had to prove the PIN. Without
    /// one, anything on the network could answer permission prompts here.
    #[cfg(windows)]
    fn injector(&self) -> std::io::Result<Injector> {
        match self.app().store.settings().required_pin() {
            "" => {
                if service::installed() {
                    log::warn!("Without a PIN, the lock screen and permission prompts are out of reach");
                }
                Injector::native()
            }
            _ => Injector::secure(),
        }
    }
}

impl App {
    /// Starts everything except the window and tray, and hands itself to Tauri.
    pub async fn start(handle: AppHandle, dir: PathBuf, store: Store) -> Result<Arc<App>, Error> {
        let me = store.me().map_err(Error::Other)?;
        let identity = Identity::load_or_create(&dir, &me.name)?;
        let session = Session::new(&me.name, Arc::new(Hooks(handle.clone())));
        let settings = store.settings();
        session.set_pin(settings.required_pin());
        session.set_keep_awake(settings.keep_awake);

        let app = Arc::new(App {
            handle: handle.clone(),
            store,
            session: session.clone(),
            id: me.id,
            name: me.name,
            fingerprint: identity.fingerprint.clone(),
            known: Arc::new(KnownPeers::load(&dir)?),
            listener: OnceLock::new(),
            discovery: Mutex::default(),
            machines: Mutex::default(),
            pins: Mutex::default(),
            retry: Mutex::default(),
            clipboard: Arc::default(),
            sharing: Mutex::default(),
            copied: Mutex::default(),
            pasteboard: Mutex::default(),
            questions: Mutex::default(),
            next_question: AtomicU64::new(1),
            incoming: Semaphore::new(MAX_INCOMING),
            current: Mutex::new((State::Idle, String::new())),
            tray: Mutex::default(),
            quitting: AtomicBool::new(false),
        });
        // Before listening: the first connection may come at once.
        handle.manage(app.clone());

        log::debug!(
            "Portal {VERSION} starting on {}/{} as {:?}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            app.name
        );
        let listener = listen(&identity, move |incoming| session.clone().serve(incoming))?;
        log::debug!(
            "Listening on {}:{} ({}), key {}",
            local_address(),
            listener.port,
            if listener.quic { "WebSocket and QUIC" } else { "WebSocket only" },
            app.fingerprint
        );
        if let Err(e) = portal_core::leave_port(&dir, listener.port) {
            log::warn!("A session started before signing in will not show up here: {e}");
        }
        let _ = app.listener.set(listener);
        log::debug!(
            "Settings: connecting over {}, PIN required {}, discovery {}, clipboard sharing {}, keep awake {}, \
             auto-accept files {}",
            settings.transport,
            !settings.required_pin().is_empty(),
            settings.discovery_enabled,
            settings.clipboard_sync,
            settings.keep_awake,
            settings.auto_accept_files
        );
        if settings.discovery_enabled
            && let Err(e) = app.start_discovery()
        {
            // Connecting by address still works, so carry on.
            log::error!("Could not start discovery: {e}");
        }
        Ok(app)
    }

    /// Lets go of everything that outlives the process if left alone: held
    /// keys, and this machine's entry on other lists.
    pub async fn stop(&self) {
        self.session.shutdown().await;
        drop(self.discovery.lock().unwrap().take());
        drop(self.pasteboard.lock().unwrap().take());
    }

    /// Something the user should see.
    pub fn problem(&self, message: String) {
        log::error!("{message}");
        let _ = self.handle.emit("error", message);
    }

    /// Tells the other machine about the files copied here, if there are any
    /// and it wants to know.
    pub fn send_copied(self: &Arc<Self>) {
        let mut copied = self.copied.lock().unwrap();
        let Some(target) = copied.target.clone() else { return };
        let Some(files) = copied.files.take() else { return };
        let app = self.clone();
        tauri::async_runtime::spawn(async move {
            let who = target.host.parse().map_or_else(|_| target.host.clone(), |ip| app.name_of(ip));
            let carrier = app.store.settings().transport;
            match app.session.offer_files(&target, files, carrier, app.port(), &app.fingerprint).await {
                Ok(files) => log::info!("{files} files copied here can be pasted on {who}"),
                Err(e) => app.problem(format!("The files copied here can't be pasted on {who}: {e}")),
            }
        });
    }

    pub fn quit(&self) {
        self.quitting.store(true, Ordering::Relaxed);
        self.handle.exit(0);
    }

    pub fn quitting(&self) -> bool {
        self.quitting.load(Ordering::Relaxed)
    }

    pub fn port(&self) -> u16 {
        self.listener.get().map_or(0, |l| l.port)
    }

    pub fn download_dir(&self) -> PathBuf {
        let chosen = self.store.settings().download_dir;
        if !chosen.is_empty() {
            return chosen.into();
        }
        let paths = self.handle.path();
        paths
            .download_dir()
            .or_else(|_| paths.home_dir().map(|home| home.join("Downloads")))
            .unwrap_or_else(|_| std::env::temp_dir())
    }

    // ---- Machines ----

    fn start_discovery(self: &Arc<Self>) -> Result<(), String> {
        let app = Arc::downgrade(self);
        let on = move |sighting| {
            if let Some(app) = app.upgrade() {
                app.on_sighting(sighting);
            }
        };
        let discovery = Discovery::start(&self.id, &self.name, self.port(), &self.fingerprint, on)
            .map_err(|e| e.to_string())?;
        *self.discovery.lock().unwrap() = Some(discovery);
        Ok(())
    }

    fn on_sighting(&self, sighting: Sighting) {
        match sighting {
            Sighting::Found(Peer { id, name, os, host, port }) => {
                let machine = Machine { instance_id: id.clone(), name, os, host, port };
                {
                    let mut machines = self.machines.lock().unwrap();
                    // One last sighting can arrive as discovery is turned off.
                    if !self.store.settings().discovery_enabled {
                        return;
                    }
                    if machines.insert(id, machine.clone()).is_none() {
                        log::info!("Found {} ({}) at {}", machine.name, machine.os, machine.address());
                    }
                }
                let _ = self.handle.emit("device:add", machine);
            }
            Sighting::Lost(id) => {
                if let Some(machine) = self.machines.lock().unwrap().remove(&id) {
                    log::info!("Lost contact with {}", machine.name);
                }
                let _ = self.handle.emit("device:remove", id);
            }
        }
        self.refresh_tray();
    }

    /// Looks a machine up by the key the window knows it by. One that's on the
    /// network now wins over a saved entry, whose address may be out of date.
    pub fn find(&self, key: &str) -> Result<Machine, String> {
        let machines = self.machines.lock().unwrap();
        if let Some(machine) = machines.get(key) {
            return Ok(machine.clone());
        }
        let saved = self.store.recent().into_iter().find(|r| r.key == key).ok_or("unknown machine")?.machine;
        Ok(machines.get(&saved.instance_id).cloned().unwrap_or(saved))
    }

    /// What to call whoever is at an address.
    pub fn name_of(&self, ip: IpAddr) -> String {
        let ip = ip.to_canonical();
        let machines = self.machines.lock().unwrap();
        let known = machines.values().find(|m| m.host.parse() == Ok(ip) && !m.name.is_empty());
        known.map_or_else(|| ip.to_string(), |m| m.name.clone())
    }

    /// Checks a machine's key against the remembered one. `None` for a machine
    /// known only by address: the connection is encrypted, but only a PIN says
    /// who is at the other end.
    pub fn verifier(&self, machine: &Machine) -> Option<Box<Verify>> {
        if machine.instance_id.is_empty() {
            return None;
        }
        let (known, id) = (self.known.clone(), machine.instance_id.clone());
        Some(Box::new(move |fingerprint| known.verify(&id, fingerprint)))
    }

    // ---- Jumping ----

    /// Starts controlling a machine. `typed` is a PIN just entered, "" for
    /// none. Failures have been shown by the time this returns.
    pub async fn jump(self: &Arc<Self>, to: Machine, typed: &str) -> Result<(), String> {
        let (who, carrier) = (to.label(), self.store.settings().transport);
        log::info!("Jumping to {who} ({}) over {carrier}…", to.address());
        let pin = self.pin_for(&to, typed);
        let verify = self.verifier(&to);
        let connected = self.session.connect(carrier, &to.host, to.port, verify.as_deref(), &pin).await;
        self.remember_pin(&to, &pin, connected.is_ok());
        match connected {
            Ok(name) => {
                // Machines that announce themselves come back on their own. A
                // typed address is what you'd have to write down.
                if to.instance_id.is_empty() {
                    let name = if name.is_empty() { to.host.clone() } else { name };
                    self.store.remember(Machine { name, ..to });
                    let _ = self.handle.emit("recent:change", "");
                }
                Ok(())
            }
            Err(Error::WrongPin) => Err(self.ask_pin(&who, !pin.is_empty(), Attempt::Jump(to))),
            Err(e) => {
                let friendly = words::jump(&who, carrier, &e);
                log::error!("{friendly}  [{e}]");
                let _ = self.handle.emit("error", &friendly);
                Err(friendly)
            }
        }
    }

    /// The PIN to present: the one just typed, else the one that last worked.
    /// Never this machine's own, which says nothing about the other's.
    pub fn pin_for(&self, machine: &Machine, typed: &str) -> String {
        if !typed.is_empty() {
            return typed.into();
        }
        self.pins.lock().unwrap().get(&machine.key()).cloned().unwrap_or_default()
    }

    /// Forgotten after any failure, so a PIN that was changed or removed over
    /// there doesn't get in the way forever.
    pub fn remember_pin(&self, machine: &Machine, pin: &str, worked: bool) {
        let mut pins = self.pins.lock().unwrap();
        if !worked {
            pins.remove(&machine.key());
        } else if !pin.is_empty() {
            pins.insert(machine.key(), pin.into());
        }
    }

    /// Asks the user for a machine's PIN. Returns the error for the attempt
    /// that needs it.
    pub fn ask_pin(&self, who: &str, tried: bool, attempt: Attempt) -> String {
        log::warn!("{who} asked for its PIN");
        *self.retry.lock().unwrap() = Some(attempt);
        // The attempt may have come from the tray, with the window hidden.
        tray::show_window(&self.handle);
        let _ = self.handle.emit("pin:required", json!({ "name": who, "wrong": tried }));
        format!("{who} needs its PIN")
    }

    // ---- Tray ----

    pub fn tray_contents(&self) -> tray::Contents {
        let (state, peer) = self.current.lock().unwrap().clone();
        let machines = self.machines.lock().unwrap();
        tray::Contents::new(state, &peer, machines.values().cloned())
    }

    fn refresh_tray(&self) {
        self.on_main(|app| tray::refresh(app, false));
    }

    fn on_main(&self, run: impl FnOnce(&App) -> tauri::Result<()> + Send + 'static) {
        let handle = self.handle.clone();
        let _ = self.handle.run_on_main_thread(move || {
            if let Err(e) = run(&handle.state::<Arc<App>>()) {
                log::error!("Tray: {e}");
            }
        });
    }
}

/// The address others on the network reach this machine at. Asks the system
/// which one it would use to go out; nothing is sent.
fn local_address() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|socket| socket.connect("8.8.8.8:80").and_then(|()| socket.local_addr()))
        .map_or(String::new(), |address| address.ip().to_string())
}

// ---- Commands: everything the window can ask for ----

type Shared<'a> = tauri::State<'a, Arc<App>>;
type Done = Result<(), String>;

#[tauri::command]
pub fn about(app: Shared) -> Value {
    json!({ "version": VERSION, "protocol": PROTOCOL_VERSION, "fingerprint": app.fingerprint })
}

#[tauri::command]
pub fn self_info(app: Shared) -> Value {
    json!({ "name": app.name, "host": local_address(), "port": app.port() })
}

/// For a window that opens in the middle of a session.
#[tauri::command]
pub fn session_state(app: Shared) -> Value {
    let (state, peer) = app.current.lock().unwrap().clone();
    json!({ "state": state.to_string(), "peerName": peer })
}

#[tauri::command]
pub fn list_devices(app: Shared) -> Vec<Machine> {
    app.machines.lock().unwrap().values().cloned().collect()
}

#[tauri::command]
pub fn refresh_devices(app: Shared) -> Done {
    match &*app.discovery.lock().unwrap() {
        Some(discovery) => discovery.refresh(),
        None => return Err("discovery is off — turn it on in Settings, or connect by address".into()),
    }
    log::info!("Looking for machines on the network…");
    Ok(())
}

#[tauri::command]
pub fn list_recent(app: Shared) -> Vec<Recent> {
    app.store.recent()
}

/// Also drops the machine's remembered key: the usual reason to forget one is
/// that it was reinstalled, which is when its key has to be learned again.
#[tauri::command]
pub fn forget_recent(app: Shared, key: String) -> Done {
    if let Some(saved) = app.store.recent().into_iter().find(|r| r.key == key)
        && !saved.machine.instance_id.is_empty()
    {
        app.known.forget(&saved.machine.instance_id).map_err(|e| e.to_string())?;
    }
    app.store.forget(&key)?;
    let _ = app.handle.emit("recent:change", "");
    Ok(())
}

#[tauri::command]
pub async fn connect(app: Shared<'_>, key: String) -> Done {
    let machine = app.find(&key)?;
    app.jump(machine, "").await
}

#[tauri::command]
pub async fn connect_manual(app: Shared<'_>, host: String, port: u16) -> Done {
    let host = host.trim().trim_matches(['[', ']']).to_string();
    if host.is_empty() || port == 0 {
        return Err("an address and port are required".into());
    }
    app.jump(Machine { host, port, ..Default::default() }, "").await
}

/// Repeats what was refused for want of a PIN. An empty one cancels it.
#[tauri::command]
pub async fn submit_pin(app: Shared<'_>, pin: String) -> Done {
    let attempt = app.retry.lock().unwrap().take();
    match attempt {
        Some(_) | None if pin.is_empty() => Ok(()),
        Some(Attempt::Jump(to)) => app.jump(to, &pin).await,
        Some(Attempt::Send(to, paths)) => {
            app.send_all(to, paths, &pin).await?;
            // The page's own call ended at the refusal. Tell it this worked.
            let _ = app.handle.emit("files:sent", "");
            Ok(())
        }
        None => Ok(()),
    }
}

#[tauri::command]
pub async fn disconnect(app: Shared<'_>) -> Done {
    app.session.disconnect().await;
    Ok(())
}

#[tauri::command]
pub async fn send_files(app: Shared<'_>, target: String, paths: Vec<String>) -> Done {
    let machine = app.find(&target)?;
    app.send_all(machine, paths, "").await
}

/// Answers a `transfer:offer`. An unknown id is one that has timed out.
#[tauri::command]
pub fn respond_transfer(app: Shared, id: String, accept: bool) {
    if let Some(answer) = app.questions.lock().unwrap().remove(&id) {
        let _ = answer.send(accept);
    }
}

/// Opens the system's picker, for files or for folders. Empty if cancelled.
#[tauri::command]
pub async fn select_files(app: Shared<'_>, folders: bool) -> Result<Vec<String>, String> {
    let (picked, choice) = oneshot::channel();
    let dialog = picker(&app, if folders { "Send folders" } else { "Send files" });
    let done = |paths| drop(picked.send(paths));
    if folders {
        dialog.pick_folders(done)
    } else {
        dialog.pick_files(done)
    }
    let paths = choice.await.ok().flatten().unwrap_or_default();
    Ok(paths.into_iter().map(|path| path.to_string()).collect())
}

/// Returns the folder now in use, unchanged if cancelled.
#[tauri::command]
pub async fn choose_download_dir(app: Shared<'_>) -> Result<String, String> {
    let (picked, choice) = oneshot::channel();
    picker(&app, "Where should received files go?").pick_folder(|path| drop(picked.send(path)));
    if let Some(dir) = choice.await.ok().flatten() {
        let dir = dir.to_string();
        app.store.update(|s| s.download_dir.clone_from(&dir))?;
        log::info!("Received files will be saved to {dir}");
    }
    Ok(app.download_dir().display().to_string())
}

fn picker(app: &App, title: &str) -> tauri_plugin_dialog::FileDialogBuilder<tauri::Wry> {
    let dialog = app.handle.dialog().file().set_title(title);
    match app.handle.get_webview_window("main") {
        Some(window) => dialog.set_parent(&window),
        None => dialog,
    }
}

#[tauri::command]
pub fn get_settings(app: Shared) -> Result<Value, String> {
    let settings = app.store.settings();
    let mut view = serde_json::to_value(&settings).map_err(|e| e.to_string())?;
    view["pinEnabled"] = settings.pin_on().into();
    view["pin"].take(); // the page has no use for it
    view["downloadDir"] = app.download_dir().display().to_string().into();
    // From the system, which may have been changed behind our back.
    view["startOnBoot"] = app.handle.autolaunch().is_enabled().map_err(|e| e.to_string())?.into();
    view["lockScreen"] = service::switched_on().into();
    Ok(view)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Switch {
    StartOnBoot,
    LockScreen,
    DiscoveryEnabled,
    TrayEnabled,
    KeepAwake,
    ClipboardSync,
    AutoAcceptFiles,
    CheckUpdates,
    PinEnabled,
}

/// Flips one of the on/off settings, making it so before saving it.
#[tauri::command]
pub async fn set_switch(app: Shared<'_>, switch: Switch, on: bool) -> Done {
    let word = if on { "on" } else { "off" };
    match switch {
        // Kept by the system, not in our settings, so the two can't disagree.
        Switch::StartOnBoot => {
            let login = app.handle.autolaunch();
            return if on { login.enable() } else { login.disable() }.map_err(|e| e.to_string());
        }
        Switch::LockScreen => return set_lock_screen(&app, on).await,
        Switch::DiscoveryEnabled => {
            app.store.update(|s| s.discovery_enabled = on)?;
            // Off first either way, so asking twice can't start two.
            drop(app.discovery.lock().unwrap().take());
            if on {
                if let Err(e) = app.start_discovery() {
                    let _ = app.store.update(|s| s.discovery_enabled = false);
                    return Err(e);
                }
                log::info!("Discovery on — this machine announces itself and lists others");
            } else {
                let gone = std::mem::take(&mut *app.machines.lock().unwrap());
                for id in gone.into_keys() {
                    let _ = app.handle.emit("device:remove", id);
                }
                app.refresh_tray();
                log::info!("Discovery off — this machine is hidden; connect by address");
            }
            return Ok(());
        }
        Switch::TrayEnabled => {
            app.store.update(|s| s.tray_enabled = on)?;
            app.on_main(move |app| {
                if on {
                    return tray::show(&app.handle);
                }
                tray::hide(&app.handle);
                Ok(())
            });
            log::info!(
                "Tray icon {}",
                if on { "shown" } else { "hidden — Portal is reachable only from its window" }
            );
            return Ok(());
        }
        Switch::KeepAwake => {
            app.session.set_keep_awake(on);
            log::info!("Keep awake {word}");
        }
        Switch::ClipboardSync => {
            if !on {
                if let Some(sharing) = app.sharing.lock().unwrap().take() {
                    sharing.abort();
                }
                app.session.withdraw_files();
            }
            log::info!("Clipboard sharing {word}");
        }
        Switch::AutoAcceptFiles if on => {
            log::warn!("Auto-accept on — files sent to this machine are saved without asking");
        }
        Switch::AutoAcceptFiles => log::info!("Auto-accept off — incoming files must be accepted here"),
        Switch::CheckUpdates => {}
        Switch::PinEnabled => {
            if on && app.store.settings().pin.is_empty() {
                return Err("save a PIN first".into());
            }
            app.store.update(|s| s.pin_enabled = Some(on))?;
            enforce_pin(&app);
            return Ok(());
        }
    }
    app.store.update(|s| match switch {
        Switch::KeepAwake => s.keep_awake = on,
        Switch::ClipboardSync => s.clipboard_sync = on,
        Switch::AutoAcceptFiles => s.auto_accept_files = on,
        Switch::CheckUpdates => s.check_updates = on,
        _ => {}
    })
}

async fn set_lock_screen(app: &App, on: bool) -> Done {
    if on && app.store.settings().required_pin().is_empty() {
        return Err("set a PIN first".into());
    }
    let dir = app.store.dir.clone();
    let done = spawn_blocking(move || service::set_installed(on, &dir)).await.map_err(|e| e.to_string())?;
    done.map_err(|e| e.to_string())?;
    match on {
        true => log::warn!("The sign-in service is on: machines with the PIN can use this one from startup"),
        false => log::info!("The sign-in service is off"),
    }
    Ok(())
}

/// Sets what machines connecting here must know. Clearing it turns protection
/// off as well: "required, but empty" would look safe while letting anyone in.
#[tauri::command]
pub fn set_pin(app: Shared, pin: String) -> Done {
    app.store.update(|s| {
        if pin.is_empty() {
            s.pin_enabled = Some(false);
        }
        s.pin = pin;
    })?;
    enforce_pin(&app);
    Ok(())
}

fn enforce_pin(app: &App) {
    let settings = app.store.settings();
    app.session.set_pin(settings.required_pin());
    match settings.required_pin() {
        "" => log::warn!("PIN protection off — anything on this network can now control this machine"),
        _ => log::info!("PIN protection on — machines connecting here must enter the PIN"),
    }
}

/// How this machine connects to others, from the next connection on. It
/// answers both kinds whatever this says.
#[tauri::command]
pub fn set_transport(app: Shared, transport: Carrier) -> Done {
    app.store.update(|s| s.transport = transport)?;
    log::info!("Connecting to other machines over {transport} from now on");
    Ok(())
}

#[tauri::command]
pub fn get_logs() -> Vec<logs::Entry> {
    logs::entries()
}

#[tauri::command]
pub fn clear_logs() {
    logs::clear();
}

#[tauri::command]
pub fn log_file() -> String {
    logs::file()
}

#[tauri::command]
pub async fn check_update(app: Shared<'_>) -> Result<Update, String> {
    if !app.store.settings().check_updates {
        return Ok(Update::default());
    }
    spawn_blocking(update::check).await.map_err(|e| e.to_string())?
}

/// Opens a page of the project's in the browser, and nothing else: some of
/// these addresses come from a server's reply.
#[tauri::command]
pub fn open_url(url: String) -> Done {
    if !url.starts_with("https://github.com/") {
        return Err("not a page Portal opens".into());
    }
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn quit(app: Shared) {
    app.quit();
}
