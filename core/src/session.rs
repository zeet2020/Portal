//! The one session this machine can be in at a time: controlling another
//! machine, or being controlled by one.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::mem::{Discriminant, discriminant};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::time::{sleep, timeout};

use crate::Error;
use crate::awake;
use crate::capture::{self, Capture};
use crate::error::{TOO_MANY, VERSION_MISMATCH, WRONG_PIN};
use crate::inject::{self, Injector};
use crate::paste::{self, Copied, Shelf};
use crate::protocol::{Control, Event, MAX_CLIPBOARD_BYTES, PROTOCOL_VERSION};
use crate::secure::{self, Binding};
use crate::transport::{Carrier, Conn, Frame, Incoming, Reader, Transfer, Verify, respond};

/// Budget for reaching a machine and getting its answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long an incoming connection may hold the session slot without
/// introducing itself. Otherwise anyone could lock everyone else out.
const HELLO_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
/// How many wrong PINs are just typos, how long the wait is after the last of
/// them, and what it can double up to. That's under 300 tries a day.
const FREE_GUESSES: u32 = 3;
const FIRST_WAIT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(300);
/// How long after a session files copied during it may still start arriving.
/// The machine that was controlled only sends them once it's over.
const TICKET_LIFE: Duration = Duration::from_secs(120);
/// How long the controlling machine has to let go once asked.
const RELEASE_GRACE: Duration = Duration::from_secs(2);
/// The answer to a caller while there is a session already.
pub(crate) const BUSY: &str = "busy";
const INJECT_ERROR_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Controlling,
    BeingControlled,
}

impl fmt::Display for State {
    /// The names the UI knows them by.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            State::Idle => "idle",
            State::Controlling => "controlling",
            State::BeingControlled => "being_controlled",
        })
    }
}

/// What a session needs from the application around it. Called from async
/// tasks, so none of these may block.
pub trait Host: Send + Sync + 'static {
    /// `peer` is the other machine's name, "" when idle.
    fn on_state(&self, state: State, peer: &str);
    /// Something the user should see. The session copes on its own.
    fn on_problem(&self, message: String);
    fn on_clipboard(&self, text: String);
    /// The other machine takes files copied here, until the next session.
    fn on_paste_target(&self, target: paste::Target);
    /// Files copied on the other machine, to be pasted here.
    fn on_copied(&self, copied: Copied);
    /// A file whose sender has already passed the PIN check.
    fn on_transfer(&self, transfer: Transfer) -> Pin<Box<dyn Future<Output = ()> + Send>>;
    /// Resolves once somebody else on this machine should have the session
    /// `master` started, with a connection to them. Only a stand-in has such.
    fn successor<'a>(&'a self, _master: &'a str) -> Successor<'a> {
        Box::pin(std::future::pending())
    }

    // The hardware. Overridden in tests, which must not grab a real keyboard.
    fn grab(&self) -> Result<Capture, Error> {
        capture::grab()
    }
    fn injector(&self) -> std::io::Result<Injector> {
        Injector::native()
    }
}

pub type Successor<'a> = Pin<Box<dyn Future<Output = (Arc<Conn>, Reader)> + Send + 'a>>;

pub struct Session {
    name: String,
    host: Arc<dyn Host>,
    inner: Mutex<Inner>,
    guesses: Mutex<Guesses>,
    /// Files copied here that another machine may read. Outlasts the session:
    /// they are pasted whenever that person gets round to it.
    shelf: Mutex<Option<Arc<Shelf>>>,
}

/// Wrong PINs since the last right one, and when the next try is allowed.
/// `None` is everyone who never had it right, together: another address isn't
/// a way around the wait. Machines that did are counted by themselves, so
/// somebody guessing can't keep them out.
#[derive(Default)]
struct Guesses(HashMap<Option<IpAddr>, (u32, Instant)>);

impl Guesses {
    /// Takes one guess. Only what this returns may leave this machine: during
    /// a wait that doesn't say whether the PIN was right.
    fn judge(&mut self, from: IpAddr, right: bool, now: Instant) -> Result<(), String> {
        let who = Some(from).filter(|ip| self.0.contains_key(&Some(*ip)));
        let (wrong, next) = self.0.entry(who).or_insert((0, now));
        let wait = next.saturating_duration_since(now);
        if !wait.is_zero() {
            let wait = match wait.as_secs() + 1 {
                seconds @ ..60 => format!("{} seconds", seconds.max(2)),
                seconds => format!("{} minutes", seconds.div_ceil(60)),
            };
            return Err(format!("{TOO_MANY} were tried there. Try again in {wait}."));
        }
        if right {
            *wrong = 0;
            self.0.insert(Some(from), (0, now));
            return Ok(());
        }
        *wrong += 1;
        if let Some(doublings) = wrong.checked_sub(FREE_GUESSES) {
            *next = now + (FIRST_WAIT * (1 << doublings.min(10))).min(LONGEST_WAIT);
        }
        Err(WRONG_PIN.into())
    }
}

struct Inner {
    state: State,
    conn: Option<Arc<Conn>>,
    /// Whether the host was told about the current state. The slot is claimed
    /// quietly during a handshake, and a failed one has nothing to report.
    announced: bool,
    pin: String,
    keep_awake: bool,
    /// What lets the other machine send files copied there.
    ticket: String,
    ended: Instant,
}

/// The claimed session slot. Dropping it returns to idle, whatever happened.
struct Slot(Arc<Session>);

impl Slot {
    fn announce(&self, state: State, peer: &str) {
        {
            let mut inner = self.0.inner.lock().unwrap();
            inner.announced = true;
            inner.ticket.clear(); // the last session's
        }
        self.0.host.on_state(state, peer);
    }

    /// Makes the connection reachable from `disconnect`.
    fn publish(&self, conn: &Arc<Conn>) {
        self.0.inner.lock().unwrap().conn = Some(conn.clone());
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut inner = self.0.inner.lock().unwrap();
        inner.state = State::Idle;
        inner.conn = None;
        if std::mem::take(&mut inner.announced) {
            inner.ended = Instant::now();
            drop(inner);
            self.0.host.on_state(State::Idle, "");
        }
    }
}

impl Session {
    pub fn new(name: impl Into<String>, host: Arc<dyn Host>) -> Arc<Session> {
        let inner = Inner {
            state: State::Idle,
            conn: None,
            announced: false,
            pin: String::new(),
            keep_awake: true,
            ticket: String::new(),
            ended: Instant::now(),
        };
        Arc::new(Session {
            name: name.into(),
            host,
            inner: Mutex::new(inner),
            guesses: Default::default(),
            shelf: Default::default(),
        })
    }

    /// What incoming connections must prove, "" for nothing. Outgoing ones
    /// present the target's PIN instead.
    pub fn set_pin(&self, pin: impl Into<String>) {
        self.inner.lock().unwrap().pin = pin.into();
        *self.guesses.lock().unwrap() = Guesses::default();
    }

    /// Takes effect on the next session.
    pub fn set_keep_awake(&self, on: bool) {
        self.inner.lock().unwrap().keep_awake = on;
    }

    pub fn state(&self) -> State {
        self.inner.lock().unwrap().state
    }

    fn pin(&self) -> String {
        self.inner.lock().unwrap().pin.clone()
    }

    fn claim(self: &Arc<Self>, state: State) -> Result<Slot, State> {
        let mut inner = self.inner.lock().unwrap();
        if inner.state != State::Idle {
            return Err(inner.state);
        }
        inner.state = state;
        Ok(Slot(self.clone()))
    }

    /// Ends whatever session is active.
    pub async fn disconnect(&self) {
        let (state, conn) = {
            let inner = self.inner.lock().unwrap();
            (inner.state, inner.conn.clone())
        };
        let Some(conn) = conn else { return };
        conn.set_reason("Disconnect pressed on this machine");
        if state == State::BeingControlled {
            // The other machine holds its own keyboard grabbed and has to be
            // told to let go. Hang up on it if it won't.
            if conn.send_control(&Control::ControlRelease).await.is_ok() {
                tokio::spawn(async move {
                    sleep(RELEASE_GRACE).await;
                    conn.close().await;
                });
                return;
            }
        }
        conn.close().await;
    }

    /// Ends the session and waits briefly for it to unwind, so quitting can't
    /// leave a key held down.
    pub async fn shutdown(&self) {
        self.disconnect().await;
        let idle = async {
            while self.state() != State::Idle {
                sleep(Duration::from_millis(20)).await;
            }
        };
        // Longer than `disconnect` gives the other side before hanging up on it.
        let _ = timeout(RELEASE_GRACE + Duration::from_millis(500), idle).await;
    }

    /// Sends this machine's clipboard to the other one. Nothing when idle.
    pub async fn send_clipboard(&self, text: String) -> Result<(), String> {
        let conn = {
            let inner = self.inner.lock().unwrap();
            inner.conn.clone().filter(|_| inner.announced)
        };
        match conn {
            Some(conn) if text.len() <= MAX_CLIPBOARD_BYTES => {
                conn.send_control(&Control::Clipboard { text }).await
            }
            _ => Ok(()),
        }
    }

    /// Lets the other machine say what files were copied there, to `port`
    /// here, where `key` answers. Nothing when idle. That takes neither the PIN
    /// nor anyone's approval: whoever this reaches was let into the session.
    pub async fn invite_files(&self, port: u16, key: String) -> Result<(), String> {
        let ticket = secure::random_id();
        let conn = {
            let mut inner = self.inner.lock().unwrap();
            let Some(conn) = inner.conn.clone().filter(|_| inner.announced) else { return Ok(()) };
            inner.ticket.clone_from(&ticket);
            conn
        };
        conn.send_control(&Control::PasteHere { port, key, ticket }).await
    }

    /// Tells the machine at `to` about files copied here, and lets it read
    /// them until others are copied. `port` and `key` are this machine's.
    /// Returns how many there are.
    pub async fn offer_files(
        &self,
        to: &paste::Target,
        files: Vec<PathBuf>,
        carrier: Carrier,
        port: u16,
        key: &str,
    ) -> Result<usize, Error> {
        let shelf = tokio::task::spawn_blocking(move || Shelf::new(&files)).await;
        let shelf = Arc::new(shelf.map_err(std::io::Error::other)??);
        *self.shelf.lock().unwrap() = Some(shelf.clone());
        shelf.announce(to, carrier, port, key).await?;
        Ok(shelf.files())
    }

    /// Stops others from reading files copied here.
    pub fn withdraw_files(&self) {
        *self.shelf.lock().unwrap() = None;
    }

    fn admits(&self, ticket: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        let current = inner.announced || inner.ended.elapsed() < TICKET_LIFE;
        current && !inner.ticket.is_empty() && inner.ticket == ticket
    }

    /// What either side may say at any point in a session.
    fn hear(&self, from: SocketAddr, message: Control) {
        match message {
            Control::Clipboard { text } if text.len() <= MAX_CLIPBOARD_BYTES => self.host.on_clipboard(text),
            Control::PasteHere { port, key, ticket } => {
                // Never an address it names: only the one it is talking from.
                let host = from.ip().to_canonical().to_string();
                self.host.on_paste_target(paste::Target { host, port, key, ticket });
            }
            _ => {}
        }
    }

    /// Has a caller prove it knows the PIN. `opening` is its `secure::open`;
    /// `ask` sends it our answer and returns its proof. Returns our own proof,
    /// "" without a PIN, or the reason to refuse it.
    async fn check_pin(
        &self,
        from: SocketAddr,
        binding: &Binding,
        opening: &str,
        ask: impl AsyncFnOnce(String) -> Result<String, String>,
    ) -> Result<String, String> {
        let pin = self.pin();
        if pin.is_empty() {
            return Ok(String::new());
        }
        if opening.is_empty() {
            return Err(WRONG_PIN.into()); // hasn't been told it needs one: no guess
        }
        let (proofs, answer) = secure::answer(&pin, binding, opening).ok_or(VERSION_MISMATCH)?;
        let right = ask(answer).await? == proofs.caller;
        self.guesses.lock().unwrap().judge(from.ip().to_canonical(), right, Instant::now())?;
        Ok(proofs.answerer)
    }

    /// Keeps the machine awake until dropped. Never finishes. Runs beside the
    /// session instead of before it, so a slow desktop can't hold up input.
    async fn stay_awake(&self, why: String) -> String {
        let keep_awake = self.inner.lock().unwrap().keep_awake;
        let _awake = match keep_awake {
            true => awake::inhibit(&why)
                .await
                .inspect_err(|e| self.host.on_problem(format!("Could not keep this machine awake: {e}")))
                .ok(),
            false => None,
        };
        std::future::pending().await
    }

    /// Handles everything the listener hands out.
    pub async fn serve(self: Arc<Self>, incoming: Incoming) {
        match incoming {
            Incoming::Session(conn, reader) => self.be_controlled(conn, reader).await,
            // Files run beside sessions and never touch the slot, but the
            // same PIN guards both.
            Incoming::Read(mut link, ticket) => {
                let shelf = self.shelf.lock().unwrap().clone().filter(|shelf| shelf.ticket == ticket);
                let peer = link.peer;
                let done = match shelf {
                    Some(shelf) => shelf.serve(link).await,
                    None => respond(&mut link.io, "403 Forbidden", "").await,
                };
                if let Err(e) = done {
                    log::debug!("Reading of copied files by {peer} broke off: {e}");
                }
            }
            Incoming::Transfer(mut transfer) if transfer.to_paste => {
                if !self.admits(&transfer.auth) {
                    log::warn!("Refused copied files from {}: no longer expected", transfer.peer);
                    return transfer.finish(Err("that machine no longer expects copied files")).await;
                }
                match Copied::receive(&mut transfer).await {
                    Ok(copied) => {
                        self.host.on_copied(copied);
                        transfer.finish(Ok(())).await;
                    }
                    Err(e) => {
                        log::error!("Could not take copied files from {}: {e}", transfer.peer);
                        transfer.finish(Err(&e.to_string())).await;
                    }
                }
            }
            Incoming::Transfer(mut transfer) => {
                let (peer, binding, auth) = (transfer.peer, transfer.binding, transfer.auth.clone());
                let ask = async |answer: String| transfer.ask_proof(&answer).await.map_err(|e| e.to_string());
                let proof = match self.check_pin(peer, &binding, &auth, ask).await {
                    Ok(proof) => proof,
                    Err(why) => {
                        log::warn!("Refused a file from {}: {why}", peer.ip().to_canonical());
                        // Shown to whoever sent it, as it is.
                        let why = match why.as_str() {
                            VERSION_MISMATCH => {
                                "the PIN is checked in a new way — update Portal on both machines"
                            }
                            why => why,
                        };
                        return transfer.finish(Err(why)).await;
                    }
                };
                if !proof.is_empty() && transfer.prove(&proof).await.is_err() {
                    return;
                }
                self.host.on_transfer(transfer).await;
            }
        }
    }

    // ---- Being controlled ----

    async fn be_controlled(self: Arc<Self>, conn: Arc<Conn>, mut reader: Reader) {
        let refuse = async |reason: &str| {
            let _ = conn.send_control(&Control::Error { reason: reason.into() }).await;
            conn.set_reason(reason);
            conn.close().await;
        };
        // Claimed before the handshake, so a local jump can't start in the
        // middle of it and leave this machine capturing and injecting at once.
        let slot = match self.claim(State::BeingControlled) {
            Ok(slot) => slot,
            Err(state) => {
                log::warn!("Refused {}: this machine is already {state}", conn.peer);
                return refuse(BUSY).await;
            }
        };
        slot.publish(&conn);

        let greeted = timeout(HELLO_TIMEOUT, async {
            let (version, master, auth) = loop {
                if let Some(Control::Hello { version, master_name, auth }) = next_control(&mut reader).await?
                {
                    break (version, master_name, auth);
                }
            };
            if version != PROTOCOL_VERSION {
                log::error!(
                    "Refused {master:?} at {}: it speaks protocol v{version}, this machine \
                     v{PROTOCOL_VERSION} — update Portal on the older one",
                    conn.peer
                );
                refuse(VERSION_MISMATCH).await;
                return Err(VERSION_MISMATCH.into());
            }
            let ask = async |answer: String| {
                conn.send_control(&Control::PinAnswer { auth: answer }).await?;
                loop {
                    if let Some(Control::PinProof { auth }) = next_control(&mut reader).await? {
                        return Ok(auth);
                    }
                }
            };
            match self.check_pin(conn.peer, &conn.binding, &auth, ask).await {
                Ok(proof) => Ok::<_, String>((master, proof)),
                Err(why) => {
                    if why == WRONG_PIN && !auth.is_empty() {
                        self.host.on_problem(format!("Rejected {master:?} at {}: {why}", conn.peer));
                    }
                    refuse(&why).await;
                    Err(why)
                }
            }
        })
        .await;
        let (master, auth) = match greeted {
            Ok(Ok(greeted)) => greeted,
            failed => {
                let why = match failed {
                    Ok(Err(why)) => why,
                    _ => format!("no handshake within {HELLO_TIMEOUT:?}"),
                };
                log::warn!("Connection with {} closed before the session started: {why}", conn.peer);
                return;
            }
        };

        // Only now: a stranger must not be able to make devices appear.
        let mut injector = match self.host.injector() {
            Ok(injector) => Some(injector),
            Err(e) => {
                self.host.on_problem(format!("Could not create virtual input devices: {e}"));
                return refuse("injector unavailable").await;
            }
        };
        if let Some(warning) = inject::warnings() {
            self.host.on_problem(warning.into());
        }
        let ack = Control::HelloAck { version: PROTOCOL_VERSION, child_name: self.name.clone(), auth };
        if conn.send_control(&ack).await.is_err() {
            return;
        }
        let started = Instant::now();
        slot.announce(State::BeingControlled, &master);

        let mut reported: HashMap<Discriminant<Event>, Instant> = HashMap::new();
        let successor = OnceLock::<Arc<Conn>>::new();
        let replay = async {
            loop {
                let frame = reader.next().await;
                if let (Some(successor), Ok(frame)) = (successor.get(), &frame) {
                    injector = None; // releases what is held
                    // Not where to send copied files: they'd take it to be on
                    // this machine, as that is where they hear it from.
                    let paste = matches!(frame, Frame::Text(text)
                        if matches!(serde_json::from_str(text), Ok(Control::PasteHere { .. })));
                    if !paste && let Err(why) = successor.pass_on(frame.clone()).await {
                        return why;
                    }
                    continue;
                }
                match frame {
                    Ok(Frame::Binary(frame)) => {
                        let (Some(event), Some(injector)) = (Event::decode(&frame), &mut injector) else {
                            continue;
                        };
                        if let Err(e) = injector.apply(event) {
                            // Input arrives by the thousand; say so once in a while.
                            let last = reported.get(&discriminant(&event));
                            if last.is_none_or(|t| t.elapsed() > INJECT_ERROR_INTERVAL) {
                                reported.insert(discriminant(&event), Instant::now());
                                self.host
                                    .on_problem(format!("Could not apply {} from remote: {e}", kind(event)));
                            }
                        }
                    }
                    Ok(Frame::Text(text)) => {
                        if let Ok(message) = serde_json::from_str(&text) {
                            self.hear(conn.peer, message);
                        }
                    }
                    Err(why) => return why,
                }
            }
        };
        let hand_over = async {
            let (to, mut replies) = self.host.successor(&master).await;
            let _ = successor.set(to);
            loop {
                match replies.next().await {
                    Ok(frame) => {
                        if let Err(why) = conn.pass_on(frame).await {
                            return why;
                        }
                    }
                    Err(why) => return why,
                }
            }
        };
        let why = tokio::select! {
            why = replay => why,
            why = hand_over => why,
            why = self.stay_awake(format!("being controlled by {master}")) => why,
        };
        drop(injector); // releases anything still held, before anything else
        if let Some(successor) = successor.get() {
            tokio::join!(successor.close(), conn.close());
        }
        log_end(&master, &conn, started, &why);
    }

    // ---- Controlling ----

    /// Takes control of a machine. Returns its name once the session is up,
    /// or why it isn't; the session then runs until either side ends it, the connection dies,
    /// or the release hotkey is pressed.
    ///
    /// `pin` is the target's, "" if it hasn't asked for one. With a PIN, the
    /// target must prove it back before it gets a single keystroke.
    pub async fn connect(
        self: &Arc<Self>,
        carrier: Carrier,
        host: &str,
        port: u16,
        verify: Option<&Verify>,
        pin: &str,
    ) -> Result<String, Error> {
        let slot = self
            .claim(State::Controlling)
            .map_err(|state| Error::Other(format!("cannot connect while {state}")))?;
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        let start = Instant::now();

        let dialled = tokio::time::timeout_at(deadline, Conn::dial(carrier, host, port, verify)).await;
        let (conn, mut reader) = dialled.map_err(|_| Error::Timeout)??;
        log::debug!("Connected to {} over {carrier} in {:?}", conn.peer, start.elapsed());
        slot.publish(&conn);

        let greeting = tokio::time::timeout_at(deadline, greet(&self.name, &conn, &mut reader, pin)).await;
        let ready = greeting.unwrap_or(Err(Error::Timeout)).and_then(|child| Ok((child, self.host.grab()?)));
        let (child, capture) = match ready {
            Ok(ready) => ready,
            Err(e) => {
                conn.close().await;
                return Err(e);
            }
        };

        slot.announce(State::Controlling, &child);
        tokio::spawn(self.clone().control(slot, conn, reader, capture, child.clone()));
        Ok(child)
    }

    async fn control(
        self: Arc<Self>,
        slot: Slot,
        conn: Arc<Conn>,
        mut reader: Reader,
        capture: Capture,
        child: String,
    ) {
        let started = Instant::now();
        let forward = async {
            loop {
                if let Err(e) = conn.send_input(capture.next().await).await {
                    return format!("could not send input: {e}");
                }
            }
        };
        let listen = async {
            loop {
                match next_control(&mut reader).await {
                    Ok(Some(Control::ControlRelease)) => {
                        return "Disconnect pressed on the other machine".into();
                    }
                    Ok(Some(message)) => self.hear(conn.peer, message),
                    Ok(None) => {}
                    Err(why) => return why,
                }
            }
        };
        let why: String = tokio::select! {
            biased;
            _ = capture.escaped() => "release hotkey pressed".into(),
            why = listen => why,
            why = forward => why,
            why = self.stay_awake(format!("controlling {child}")) => why,
        };
        // The keyboard first: nothing may stand between a dead session and
        // the user getting it back.
        drop(capture);
        drop(slot);
        conn.set_reason(why);
        log_end(&child, &conn, started, &conn.end_reason());
        conn.close().await;
    }
}

/// Introduces this machine as `name`; returns the other one's name.
pub(crate) async fn greet(name: &str, conn: &Conn, reader: &mut Reader, pin: &str) -> Result<String, Error> {
    let (mut opening, auth) = match pin {
        "" => (None, String::new()),
        pin => secure::open(pin, &conn.binding).map(|(opening, auth)| (Some(opening), auth))?,
    };
    let mut expected = None;
    let hello = Control::Hello { version: PROTOCOL_VERSION, master_name: name.into(), auth };
    conn.send_control(&hello).await.map_err(Error::Other)?;
    loop {
        match next_control(reader).await.map_err(Error::Other)? {
            Some(Control::PinAnswer { auth }) => {
                let proofs = opening.take().and_then(|o| o.finish(&auth)).ok_or(Error::Unproven)?;
                let proof = Control::PinProof { auth: proofs.caller };
                conn.send_control(&proof).await.map_err(Error::Other)?;
                expected = Some(proofs.answerer);
            }
            Some(Control::HelloAck { child_name, auth, .. }) => {
                if !pin.is_empty() && expected != Some(auth) {
                    return Err(Error::Unproven);
                }
                return Ok(child_name);
            }
            // It never got to the PIN, so it doesn't know this way of proving it.
            Some(Control::Error { reason }) if reason == WRONG_PIN && opening.is_some() => {
                return Err(Error::Refused(VERSION_MISMATCH.into()));
            }
            Some(Control::Error { reason }) => return Err(Error::refused(reason)),
            _ => {}
        }
    }
}

/// The next frame, if it's a control message this version knows.
async fn next_control(reader: &mut Reader) -> Result<Option<Control>, String> {
    Ok(match reader.next().await? {
        Frame::Text(text) => serde_json::from_str(&text).ok(),
        Frame::Binary(_) => None,
    })
}

/// The one line anyone looking into a dropped session goes looking for.
fn log_end(peer: &str, conn: &Conn, started: Instant, why: &str) {
    let lasted = Duration::from_secs(started.elapsed().as_secs());
    log::info!("Session with {peer} ({}) ended after {lasted:?}: {why}", conn.peer);
}

fn kind(event: Event) -> &'static str {
    match event {
        Event::Move { .. } => "mouse movement",
        Event::Button { .. } => "a mouse button",
        Event::Scroll { .. } => "scrolling",
        Event::Key { .. } => "a key",
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
