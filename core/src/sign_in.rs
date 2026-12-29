//! Standing in for Portal while nobody is signed in, when it can't run: the
//! same machine to everyone on the network, for input only.

use std::fs::File;
use std::future::Future;
use std::io::{self, Read};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::Error;
use crate::discovery::Discovery;
use crate::inject::Injector;
use crate::paste::{Copied, Target};
use crate::secure::Identity;
use crate::session::{Host, Session, State};
use crate::transport::{self, Transfer};

/// More than any of Portal's own files comes to.
const MAX_FILE: u64 = 64 << 10;

/// What it takes to be this machine.
#[derive(Serialize, Deserialize)]
pub struct Me {
    id: String,
    name: String,
    pin: String,
    discovery: bool,
    cert: String,
    key: String,
}

impl Me {
    /// From Portal's own folder, each time, so it can't be out of date. An
    /// error if no PIN is required: then it's for whoever is signed in only.
    pub fn read(dir: &Path) -> io::Result<Me> {
        #[derive(Deserialize)]
        struct Identity {
            id: String,
            name: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Settings {
            #[serde(default)]
            pin: String,
            pin_enabled: Option<bool>,
            discovery_enabled: Option<bool>,
        }

        let settings: Settings = json(&dir.join("settings.json"))?;
        if settings.pin.is_empty() || settings.pin_enabled == Some(false) {
            return Err(io::Error::other("no PIN is required to control this machine"));
        }
        let Identity { id, name } = json(&dir.join("identity.json"))?;
        Ok(Me {
            id,
            name,
            pin: settings.pin,
            discovery: settings.discovery_enabled.unwrap_or(true),
            cert: text(&dir.join("cert.pem"))?,
            key: text(&dir.join("key.pem"))?,
        })
    }
}

fn text(path: &Path) -> io::Result<String> {
    let mut text = String::new();
    File::open(path)?.take(MAX_FILE).read_to_string(&mut text)?;
    Ok(text)
}

fn json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    Ok(serde_json::from_str(&text(path)?)?)
}

type Input = Box<dyn Fn() -> io::Result<Injector> + Send + Sync>;

/// Can be found and controlled until `over`. A session under way then goes on
/// until it ends by itself: whoever typed the password is still using it.
///
/// `up` is told the port.
pub async fn stand_in(
    me: Me,
    input: Input,
    up: impl FnOnce(u16),
    over: impl Future<Output = ()>,
) -> Result<(), Error> {
    if me.pin.is_empty() {
        return Err(Error::WrongPin);
    }
    let identity = Identity::from_pem(me.cert.as_bytes(), me.key.as_bytes())?;
    let session = Session::new(&me.name, Arc::new(Hands(input)));
    session.set_pin(me.pin);

    let serving = session.clone();
    let listener = transport::listen(&identity, move |incoming| serving.clone().serve(incoming))?;
    let discovery = match me.discovery {
        true => Some(Discovery::start(&me.id, &me.name, listener.port, &identity.fingerprint, |_| {})?),
        false => None,
    };
    up(listener.port);

    over.await;
    drop((discovery, listener));
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await; // for the goodbyes to get out
        if session.state() == State::Idle {
            return Ok(());
        }
    }
}

struct Hands(Input);

impl Host for Hands {
    fn on_state(&self, state: State, peer: &str) {
        if state != State::Idle {
            log::info!("{peer:?} is controlling this machine");
        }
    }
    fn on_problem(&self, message: String) {
        log::warn!("{message}");
    }
    fn on_clipboard(&self, _: String) {}
    fn on_paste_target(&self, _: Target) {}
    fn on_copied(&self, _: Copied) {}
    fn on_transfer(&self, transfer: Transfer) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(transfer.finish(Err("nobody is signed in on the other machine")))
    }
    fn injector(&self) -> io::Result<Injector> {
        (self.0)()
    }
}
