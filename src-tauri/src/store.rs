//! What Portal keeps on disk: its identity, the settings, and the machines
//! reached by address. Same folder and formats as the Go version, so an
//! existing install carries over with its pairings intact.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use portal_core::secure::write_private;
use portal_core::transport::Carrier;
use serde::{Deserialize, Serialize};

/// Past a screenful the list of saved machines is clutter, not convenience.
const MAX_RECENT: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub discovery_enabled: bool,
    pub tray_enabled: bool,
    pub keep_awake: bool,
    pub clipboard_sync: bool,
    /// Off unless asked for: it lets the network write to disk with nobody
    /// watching.
    pub auto_accept_files: bool,
    /// The only thing Portal ever sends off the local network.
    pub check_updates: bool,
    /// "" for the system's Downloads folder.
    pub download_dir: String,
    /// How this machine connects to others. It always listens for both.
    pub transport: Carrier,
    pub pin: String,
    /// Absent in files from before the switch existed, when a saved PIN was
    /// always enforced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_enabled: Option<bool>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            discovery_enabled: true,
            tray_enabled: true,
            keep_awake: true,
            clipboard_sync: true,
            auto_accept_files: false,
            check_updates: true,
            download_dir: String::new(),
            transport: Carrier::default(),
            pin: String::new(),
            pin_enabled: None,
        }
    }
}

impl Settings {
    pub fn pin_on(&self) -> bool {
        self.pin_enabled.unwrap_or(!self.pin.is_empty())
    }

    /// What incoming connections must prove, "" for nothing.
    pub fn required_pin(&self) -> &str {
        if self.pin_on() { &self.pin } else { "" }
    }
}

/// A machine on the network, found or typed in.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Machine {
    /// "" for one known only by its address, which has no key to check.
    pub instance_id: String,
    pub name: String,
    pub os: String,
    pub host: String,
    pub port: u16,
}

impl Machine {
    pub fn address(&self) -> String {
        match self.host.contains(':') {
            true => format!("[{}]:{}", self.host, self.port),
            false => format!("{}:{}", self.host, self.port),
        }
    }

    /// Its identity when known, so it's recognised after changing address.
    pub fn key(&self) -> String {
        if self.instance_id.is_empty() { self.address() } else { self.instance_id.clone() }
    }

    pub fn label(&self) -> String {
        if self.name.is_empty() { self.address() } else { self.name.clone() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recent {
    pub key: String,
    #[serde(flatten)]
    pub machine: Machine,
    #[serde(default)]
    pub last_connected: String,
}

#[derive(Serialize, Deserialize)]
pub struct Me {
    pub id: String,
    pub name: String,
}

pub struct Store {
    pub dir: PathBuf,
    settings: Mutex<Settings>,
    recent: Mutex<Vec<Recent>>,
}

/// Portal's folder under the user's config directory. Moves the one from when
/// this was called "HID Portal": starting fresh would mean a new key, which
/// every paired machine would refuse as an impersonator.
pub fn config_dir(base: &Path) -> PathBuf {
    let (old, new) = (base.join("hidportal"), base.join("portal"));
    if old.exists() && !new.exists() {
        let _ = fs::rename(&old, &new);
    }
    new
}

impl Store {
    /// The second value is a warning for the user, if there is one.
    pub fn open(dir: PathBuf) -> (Store, Option<String>) {
        let path = dir.join("settings.json");
        let (settings, warning) = match read(&path) {
            Ok(settings) => (settings.unwrap_or_default(), None),
            Err(e) => {
                // The PIN lived in there. Say so: quietly dropping it would
                // leave the machine open while its owner thinks otherwise.
                let kept = path.with_extension("json.damaged");
                let _ = fs::rename(&path, &kept);
                let warning = format!(
                    "Portal's settings could not be read, so the defaults are in use and no PIN is \
                     required to control this machine. Set it again in Settings → Security.\n\n\
                     The unreadable file was kept as {}.\n\n({e})",
                    kept.display()
                );
                (Settings::default(), Some(warning))
            }
        };
        let recent = read(&dir.join("recent.json")).ok().flatten().unwrap_or_default();
        (Store { dir, settings: Mutex::new(settings), recent: Mutex::new(recent) }, warning)
    }

    pub fn me(&self) -> Result<Me, String> {
        let path = self.dir.join("identity.json");
        if let Ok(Some(me)) = read::<Me>(&path)
            && !me.id.is_empty()
        {
            return Ok(me);
        }
        let name = sysname().unwrap_or_else(|| "portal".into());
        let me = Me { id: portal_core::secure::random_id(), name };
        write(&path, &me)?;
        Ok(me)
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    /// Changes the settings, on disk first: a change that can't be saved is an
    /// error, not something that quietly reverts at the next start.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
        let mut settings = self.settings.lock().unwrap();
        let mut changed = settings.clone();
        change(&mut changed);
        write(&self.dir.join("settings.json"), &changed)?;
        *settings = changed;
        Ok(())
    }

    /// Newest first.
    pub fn recent(&self) -> Vec<Recent> {
        self.recent.lock().unwrap().clone()
    }

    pub fn remember(&self, machine: Machine) {
        let mut recent = self.recent.lock().unwrap();
        let key = machine.key();
        recent.retain(|r| r.key != key);
        recent.insert(0, Recent { key, machine, last_connected: crate::logs::now() });
        recent.truncate(MAX_RECENT);
        if let Err(e) = write(&self.dir.join("recent.json"), &*recent) {
            log::warn!("Could not save the list of machines: {e}");
        }
    }

    pub fn forget(&self, key: &str) -> Result<(), String> {
        let mut recent = self.recent.lock().unwrap();
        recent.retain(|r| r.key != key);
        write(&self.dir.join("recent.json"), &*recent)
    }
}

/// `Ok(None)` when there is no such file.
fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data).map(Some).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn write(path: &Path, value: &(impl Serialize + ?Sized)) -> Result<(), String> {
    // To a temporary name first, so a crash or full disk half-way can't leave
    // a damaged file: the settings hold the PIN.
    let temporary = path.with_extension("json.tmp");
    let data = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    write_private(&temporary, &data)
        .and_then(|()| fs::rename(&temporary, path))
        .map_err(|e| format!("could not save {}: {e}", path.display()))
}

fn sysname() -> Option<String> {
    gethostname::gethostname().into_string().ok().filter(|n| !n.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_settings_load_and_missing_fields_take_defaults() {
        let s: Settings = serde_json::from_str(r#"{"trayEnabled":false,"pin":"1234"}"#).unwrap();
        assert!(!s.tray_enabled && s.discovery_enabled && s.check_updates && !s.auto_accept_files);
        assert_eq!((s.transport, s.required_pin()), (Carrier::WebSocket, "1234"));
        let off: Settings = serde_json::from_str(r#"{"pin":"1234","pinEnabled":false}"#).unwrap();
        assert_eq!(off.required_pin(), "");
    }

    #[test]
    fn everything_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Store::open(dir.path().into());
        let (store, warning) = open();
        assert!(warning.is_none());
        let id = store.me().unwrap().id;
        store.update(|s| (s.transport, s.pin) = (Carrier::Quic, "1234".into())).unwrap();
        let typed = Machine { host: "10.0.0.5".into(), port: 4000, ..Default::default() };
        store.remember(typed.clone());
        store.remember(Machine { host: "fe80::1".into(), port: 1, ..Default::default() });
        store.remember(typed);

        let (store, _) = open();
        assert_eq!(store.me().unwrap().id, id);
        assert_eq!((store.settings().transport, store.settings().required_pin()), (Carrier::Quic, "1234"));
        let keys: Vec<_> = store.recent().into_iter().map(|r| r.key).collect();
        assert_eq!(keys, ["10.0.0.5:4000", "[fe80::1]:1"]);
        store.forget("10.0.0.5:4000").unwrap();
        assert_eq!(open().0.recent().len(), 1);
    }

    #[test]
    fn damaged_settings_are_reported_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("settings.json"), r#"{"pin":"1234""#).unwrap();
        let (_, warning) = Store::open(dir.path().into());
        assert!(warning.unwrap().contains("no PIN"));
        assert!(dir.path().join("settings.json.damaged").exists());
    }

    #[test]
    fn the_old_folder_moves_only_when_there_is_no_new_one() {
        let base = tempfile::tempdir().unwrap();
        fs::create_dir(base.path().join("hidportal")).unwrap();
        fs::write(base.path().join("hidportal/key.pem"), "k").unwrap();
        assert!(config_dir(base.path()).join("key.pem").exists());
        fs::create_dir(base.path().join("hidportal")).unwrap();
        assert!(config_dir(base.path()).join("key.pem").exists());
    }
}
