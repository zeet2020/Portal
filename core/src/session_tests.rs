//! Whole sessions and file sends between two machines on loopback, over both
//! carriers. The network and encryption are real; the hardware is not.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use super::*;
use crate::capture::Shared;
use crate::protocol::Button;
use crate::secure::{Identity, KnownPeers};
use crate::transport::{self, Listener, Offer};
use crate::xfer::{self, Folder};

const BOTH: [Carrier; 2] = [Carrier::WebSocket, Carrier::Quic];
const A_DOWN: Event = Event::Key { hid: 4, down: true };
const A_UP: Event = Event::Key { hid: 4, down: false };

/// (name, contents)
type File = (String, Vec<u8>);

#[derive(Default)]
struct Fake {
    states: Mutex<Vec<(State, String)>>,
    clipboard: Mutex<Vec<String>>,
    paste_target: Mutex<Option<paste::Target>>,
    copied: Mutex<Option<Copied>>,
    injected: Arc<Mutex<Vec<Event>>>,
    /// The fake keyboard: what the current grab reads from.
    keyboard: Mutex<Arc<Shared>>,
    grabbed: Arc<AtomicBool>,
    files: Arc<Mutex<Vec<File>>>,
    refuse: AtomicBool,
}

struct Ungrab(Arc<AtomicBool>);
impl Drop for Ungrab {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

struct Recorder(Arc<Mutex<Vec<Event>>>);
impl inject::Device for Recorder {
    fn emit(&mut self, event: Event) -> std::io::Result<()> {
        self.0.lock().unwrap().push(event);
        Ok(())
    }
}

impl Host for Fake {
    fn on_state(&self, state: State, peer: &str) {
        self.states.lock().unwrap().push((state, peer.into()));
    }
    fn on_problem(&self, _: String) {}
    fn on_clipboard(&self, text: String) {
        self.clipboard.lock().unwrap().push(text);
    }
    fn on_paste_target(&self, target: paste::Target) {
        *self.paste_target.lock().unwrap() = Some(target);
    }
    fn on_copied(&self, copied: Copied) {
        *self.copied.lock().unwrap() = Some(copied);
    }
    fn on_transfer(&self, mut transfer: Transfer) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let (refuse, files) = (self.refuse.load(SeqCst), self.files.clone());
        Box::pin(async move {
            if refuse {
                return transfer.finish(Err("declined on the other machine")).await;
            }
            let mut data = Vec::new();
            let read = transfer.accept().await.unwrap().read_to_end(&mut data).await;
            if read.is_ok() {
                files.lock().unwrap().push((transfer.name.clone(), data));
            }
            transfer.finish(read.map(drop).map_err(|_| "cut short")).await;
        })
    }
    fn grab(&self) -> Result<Capture, Error> {
        let shared = Arc::<Shared>::default();
        *self.keyboard.lock().unwrap() = shared.clone();
        self.grabbed.store(true, SeqCst);
        Ok(Capture::new(shared, Ungrab(self.grabbed.clone())))
    }
    fn injector(&self) -> std::io::Result<Injector> {
        Ok(Injector::new(Box::new(Recorder(self.injected.clone()))))
    }
}

struct Machine {
    session: Arc<Session>,
    fake: Arc<Fake>,
    listener: Listener,
    _dir: tempfile::TempDir,
}

fn machine(name: &str) -> Machine {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::load_or_create(dir.path(), name).unwrap();
    let fake = Arc::new(Fake::default());
    let session = Session::new(name, fake.clone());
    session.set_keep_awake(false);
    let serving = session.clone();
    let listener = transport::listen(&identity, move |incoming| serving.clone().serve(incoming)).unwrap();
    assert!(listener.quic);
    Machine { session, fake, listener, _dir: dir }
}

impl Machine {
    async fn jump(&self, carrier: Carrier, port: u16, pin: &str) -> Result<String, Error> {
        self.session.connect(carrier, "127.0.0.1", port, None, pin).await
    }
    fn key(&self) -> String {
        Identity::load_or_create(self._dir.path(), "").unwrap().fingerprint
    }
    async fn invite(&self, other: &Machine) -> paste::Target {
        self.session.invite_files(self.listener.port, self.key()).await.unwrap();
        eventually("invited", 3, || other.fake.paste_target.lock().unwrap().is_some()).await;
        other.fake.paste_target.lock().unwrap().take().unwrap()
    }
    async fn offer(&self, carrier: Carrier, to: &paste::Target, files: Vec<PathBuf>) -> Result<usize, Error> {
        self.session.offer_files(to, files, carrier, self.listener.port, &self.key()).await
    }
    fn press(&self, event: Event) {
        self.fake.keyboard.lock().unwrap().push(event);
    }
    fn grabbed(&self) -> bool {
        self.fake.grabbed.load(SeqCst)
    }
    fn injected(&self) -> Vec<Event> {
        self.fake.injected.lock().unwrap().clone()
    }
}

async fn eventually(what: &str, within: u64, check: impl Fn() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < Duration::from_secs(within), "never happened: {what}");
        sleep(Duration::from_millis(10)).await;
    }
}

async fn both_idle(a: &Machine, b: &Machine, within: u64) {
    eventually("both idle", within, || a.session.state() == State::Idle && b.session.state() == State::Idle)
        .await;
    assert!(!a.grabbed(), "keyboard still grabbed after the session");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_cleanly_every_way_it_can_and_starts_again() {
    for carrier in BOTH {
        let (master, child) = (machine("master"), machine("child"));
        for way in ["master", "child", "hotkey"] {
            child.fake.injected.lock().unwrap().clear();
            master.jump(carrier, child.listener.port, "").await.unwrap();
            assert!(master.grabbed());

            let sent = [
                Event::Move { dx: 5, dy: -3 },
                Event::Button { button: Button::Left, down: true },
                Event::Button { button: Button::Left, down: false },
                A_DOWN, // left held on purpose
            ];
            sent.iter().for_each(|&e| master.press(e));
            eventually("input arrives", 3, || child.injected() == sent).await;

            master.session.send_clipboard("from master".into()).await.unwrap();
            child.session.send_clipboard("from child".into()).await.unwrap();
            eventually("clipboards cross", 3, || {
                child.fake.clipboard.lock().unwrap().contains(&"from master".into())
                    && master.fake.clipboard.lock().unwrap().contains(&"from child".into())
            })
            .await;

            match way {
                "master" => master.session.disconnect().await,
                "child" => child.session.disconnect().await,
                _ => {
                    for down in [true, false, true, false] {
                        master.press(Event::Key { hid: crate::keymap::RIGHT_CTRL, down });
                    }
                }
            }
            both_idle(&master, &child, 3).await;
            // Not always last: the hotkey's own Ctrl may be let go after it.
            assert!(child.injected().contains(&A_UP), "{carrier}, ended by {way}: key stuck down");
        }
        let thrice =
            |state, name: &str| vec![[(state, name.to_string()), (State::Idle, String::new())]; 3].concat();
        assert_eq!(*master.fake.states.lock().unwrap(), thrice(State::Controlling, "child"));
        assert_eq!(*child.fake.states.lock().unwrap(), thrice(State::BeingControlled, "master"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pin_decides_who_gets_in() {
    for carrier in BOTH {
        let (master, child) = (machine("master"), machine("child"));
        child.session.set_pin("1234");
        for wrong in ["", "4321"] {
            let refused = master.jump(carrier, child.listener.port, wrong).await;
            assert!(matches!(refused, Err(Error::WrongPin)), "{carrier} {wrong:?}: {refused:?}");
        }
        both_idle(&master, &child, 3).await;
        assert!(child.fake.states.lock().unwrap().is_empty(), "a refused caller was announced");

        master.jump(carrier, child.listener.port, "1234").await.unwrap();
        master.session.disconnect().await;
        both_idle(&master, &child, 3).await;

        // Something that accepts anyone, but can't prove the PIN back.
        child.session.set_pin("");
        let unproven = master.jump(carrier, child.listener.port, "1234").await;
        assert!(matches!(unproven, Err(Error::Unproven)), "{unproven:?}");
        assert!(!master.grabbed());
        assert!(child.injected().is_empty());
        both_idle(&master, &child, 3).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn guessing_side_by_side_gains_nothing() {
    let (master, child) = (machine("master"), machine("child"));
    let port = child.listener.port;
    child.session.set_pin("1234");
    let send = move |pin: &'static str| async move {
        let offer = Offer { name: "f", size: 1, folder: None, ticket: "" };
        transport::send(Carrier::WebSocket, "127.0.0.1", port, None, pin, offer, &b"x"[..]).await
    };
    for _ in 0..10 {
        assert!(matches!(send("").await, Err(Error::WrongPin)), "not knowing it needs one is no guess");
    }
    let guesses: Vec<_> = (0..30).map(|_| tokio::spawn(send("0000"))).collect();
    let mut looked_at = 0;
    for guess in guesses {
        match guess.await.unwrap() {
            Err(Error::WrongPin) => looked_at += 1,
            Err(Error::TooManyGuesses(_)) => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(looked_at, FREE_GUESSES);
    // Nor does it say that this one is right, either way it is asked.
    assert!(matches!(send("1234").await, Err(Error::TooManyGuesses(_))));
    let refused = master.jump(Carrier::WebSocket, port, "1234").await;
    assert!(matches!(&refused, Err(Error::TooManyGuesses(why)) if why.contains("seconds")), "{refused:?}");
    assert!(child.fake.files.lock().unwrap().is_empty());

    child.session.set_pin("5678"); // whoever sits there can start over
    master.jump(Carrier::WebSocket, port, "5678").await.unwrap();
}

#[test]
fn waits_grow_for_strangers_but_not_for_machines_that_knew_the_pin() {
    let mut now = Instant::now();
    let mut guesses = Guesses::default();
    let ip = |last: u8| IpAddr::from([192, 168, 1, last]);
    guesses.judge(ip(1), true, now).unwrap();

    let mut waits = Vec::new();
    for n in 0..40u8 {
        // A new address every time.
        assert_eq!(guesses.judge(ip(100 + n), false, now).unwrap_err(), WRONG_PIN);
        let start = now;
        while guesses.0[&None].1 > now {
            let refused = guesses.judge(ip(200), true, now).unwrap_err();
            assert!(refused.starts_with(TOO_MANY), "{refused}");
            now += Duration::from_secs(5);
        }
        waits.push((now - start).as_secs());
    }
    assert_eq!(waits[..10], [0, 0, 5, 10, 20, 40, 80, 160, 300, 300]);
    assert_eq!(waits[39], 300);

    guesses.judge(ip(150), false, now).unwrap_err();
    guesses.judge(ip(1), true, now).expect("a stranger locked out a machine in use");
    for _ in 0..FREE_GUESSES {
        assert_eq!(guesses.judge(ip(1), false, now).unwrap_err(), WRONG_PIN);
    }
    assert!(guesses.judge(ip(1), true, now).unwrap_err().ends_with("Try again in 6 seconds."));
    assert_eq!(guesses.0.len(), 2, "strangers take up memory");
}

/// 0.2.1 as first released, and older, proved the PIN another way. Neither
/// side may take that for a wrong PIN, and ask for it over and over.
#[tokio::test(flavor = "multi_thread")]
async fn versions_that_prove_the_pin_the_old_way_are_told_to_update() {
    let child = machine("child");
    child.session.set_pin("1234");
    let (conn, mut reader) =
        Conn::dial(Carrier::WebSocket, "127.0.0.1", child.listener.port, None).await.unwrap();
    let hello = Control::Hello { version: 3, master_name: "old".into(), auth: "ab".repeat(32) };
    conn.send_control(&hello).await.unwrap();
    let answer = next_control(&mut reader).await.unwrap();
    assert_eq!(answer, Some(Control::Error { reason: VERSION_MISMATCH.into() }));

    let dir = tempfile::tempdir().unwrap();
    let old = transport::listen(&Identity::load_or_create(dir.path(), "old").unwrap(), |incoming| async {
        match incoming {
            Incoming::Session(conn, mut reader) => {
                next_control(&mut reader).await.unwrap();
                conn.send_control(&Control::Error { reason: WRONG_PIN.into() }).await.unwrap();
                conn.close().await;
            }
            Incoming::Transfer(transfer) => transfer.finish(Err(WRONG_PIN)).await,
            Incoming::Read(..) => unreachable!(),
        }
    })
    .unwrap();
    let master = machine("master");
    let refused = master.jump(Carrier::WebSocket, old.port, "1234").await;
    assert!(matches!(&refused, Err(Error::Refused(why)) if why == VERSION_MISMATCH), "{refused:?}");
    let offer = Offer { name: "f", size: 1, folder: None, ticket: "" };
    let refused =
        transport::send(Carrier::WebSocket, "127.0.0.1", old.port, None, "1234", offer, &b"x"[..]).await;
    assert!(matches!(&refused, Err(Error::Refused(why)) if why.contains("too old")), "{refused:?}");
    // It does need one, so without any it's still worth asking for.
    assert!(matches!(master.jump(Carrier::WebSocket, old.port, "").await, Err(Error::WrongPin)));
}

#[tokio::test(flavor = "multi_thread")]
async fn one_session_at_a_time() {
    for carrier in BOTH {
        let (master, child, other) = (machine("master"), machine("child"), machine("other"));
        master.jump(carrier, child.listener.port, "").await.unwrap();
        let refused = other.jump(carrier, child.listener.port, "").await;
        assert!(matches!(&refused, Err(Error::Refused(why)) if why == "busy"), "{refused:?}");
        // Nor may the machine being driven jump on somewhere itself.
        assert!(child.jump(carrier, other.listener.port, "").await.is_err());
        assert_eq!(master.session.state(), State::Controlling);
        master.session.disconnect().await;
        both_idle(&master, &child, 3).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caller_without_the_pin_cannot_keep_others_out() {
    for carrier in BOTH {
        let (master, child, other) = (machine("master"), machine("child"), machine("other"));
        child.session.set_pin("1234");
        // One says nothing, the other stops when it has to prove the PIN.
        let dial = || Conn::dial(carrier, "127.0.0.1", child.listener.port, None);
        let (_silent, mut unanswered) = dial().await.unwrap();
        let (conn, mut reader) = dial().await.unwrap();
        let (_, auth) = secure::open("1234", &conn.binding).unwrap();
        let hello = Control::Hello { version: PROTOCOL_VERSION, master_name: "stranger".into(), auth };
        conn.send_control(&hello).await.unwrap();
        let answer = next_control(&mut reader).await.unwrap();
        assert!(matches!(answer, Some(Control::PinAnswer { .. })), "{answer:?}");
        assert_eq!(child.session.state(), State::Idle);

        // Nobody is held up by those two, in either direction.
        child.jump(carrier, other.listener.port, "").await.unwrap();
        child.session.disconnect().await;
        both_idle(&child, &other, 1).await;
        master.jump(carrier, child.listener.port, "1234").await.unwrap();

        // They are hung up on in the end, and the session doesn't notice.
        for reader in [&mut unanswered, &mut reader] {
            timeout(Duration::from_secs(5), reader.next()).await.expect("still connected").err().unwrap();
        }
        assert_eq!(child.session.state(), State::BeingControlled);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_key_is_refused_before_anything_is_sent() {
    for carrier in BOTH {
        let (master, real, impostor) = (machine("master"), machine("child"), machine("child"));
        let dir = tempfile::tempdir().unwrap();
        let known = Arc::new(KnownPeers::load(dir.path()).unwrap());
        let verify = move |key: &str| known.verify("child-id", key);
        let connect = |port| master.session.connect(carrier, "127.0.0.1", port, Some(&verify), "1234");
        real.session.set_pin("1234");
        impostor.session.set_pin("1234");
        connect(real.listener.port).await.unwrap();
        master.session.disconnect().await;
        both_idle(&master, &real, 3).await;
        let refused = connect(impostor.listener.port).await;
        assert!(matches!(refused, Err(Error::KeyChanged { .. })), "{refused:?}");
        assert!(impostor.fake.states.lock().unwrap().is_empty());
        connect(real.listener.port).await.unwrap();
    }
}

/// Relays to `port` until `dead` is set, then swallows everything while
/// keeping its sockets open: a pulled cable, as both ends see it.
async fn cable(carrier: Carrier, port: u16) -> (u16, Arc<AtomicBool>) {
    let dead = Arc::new(AtomicBool::new(false));
    let cut = dead.clone();
    let target = SocketAddr::from(([127, 0, 0, 1], port));
    if carrier == Carrier::Quic {
        let near = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let far = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = near.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut a, mut b, mut client) = ([0; 2048], [0; 2048], target);
            loop {
                tokio::select! {
                    Ok((n, from)) = near.recv_from(&mut a) => {
                        client = from;
                        if !cut.load(SeqCst) { let _ = far.send_to(&a[..n], target).await; }
                    }
                    Ok((n, _)) = far.recv_from(&mut b) => {
                        if !cut.load(SeqCst) { let _ = near.send_to(&b[..n], client).await; }
                    }
                }
            }
        });
        return (port, dead);
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (near, _) = listener.accept().await.unwrap();
        let far = TcpStream::connect(target).await.unwrap();
        let ((a, b), (c, d)) = (near.into_split(), far.into_split());
        for (mut from, mut to) in [(a, d), (c, b)] {
            let cut = cut.clone();
            tokio::spawn(async move {
                let mut buf = [0; 4096];
                while let Ok(n @ 1..) = from.read(&mut buf).await {
                    if cut.load(SeqCst) {
                        std::future::pending::<()>().await;
                    }
                    let _ = to.write_all(&buf[..n]).await;
                }
            });
        }
    });
    (port, dead)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pulled_cable_frees_both_ends() {
    for carrier in BOTH {
        let (master, child) = (machine("master"), machine("child"));
        let (port, dead) = cable(carrier, child.listener.port).await;
        master.jump(carrier, port, "").await.unwrap();
        master.press(A_DOWN);
        eventually("key arrives", 3, || child.injected() == [A_DOWN]).await;
        dead.store(true, SeqCst);
        both_idle(&master, &child, 8).await;
        assert_eq!(child.injected(), [A_DOWN, A_UP]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hotkey_works_on_a_stalled_link() {
    for carrier in BOTH {
        let (master, child) = (machine("master"), machine("child"));
        let (port, dead) = cable(carrier, child.listener.port).await;
        master.jump(carrier, port, "").await.unwrap();
        dead.store(true, SeqCst);
        for i in 0..200_000 {
            master.press(Event::Key { hid: 4, down: i % 2 == 0 });
        }
        sleep(Duration::from_millis(200)).await;
        for (hid, down) in [(0xE0, true), (0xE2, true), (0x29, true)] {
            master.press(Event::Key { hid, down });
        }
        let start = Instant::now();
        eventually("keyboard back", 1, || !master.grabbed()).await;
        assert!(start.elapsed() < Duration::from_millis(500), "took {:?}", start.elapsed());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_arrive_whole_or_not_at_all() {
    for carrier in BOTH {
        let child = machine("child");
        let port = child.listener.port;
        let send = |pin: &'static str, name: &'static str, size: usize, data: Vec<u8>| async move {
            let offer = Offer { name, size: size as u64, folder: None, ticket: "" };
            transport::send(carrier, "127.0.0.1", port, None, pin, offer, &data[..]).await
        };
        let files = || std::mem::take(&mut *child.fake.files.lock().unwrap());
        let big: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();

        send("", "big.bin", big.len(), big.clone()).await.unwrap();
        send("", "empty\r\nX-Evil: 1", 0, vec![]).await.unwrap();
        assert_eq!(files(), [("big.bin".into(), big.clone()), ("empty__X-Evil: 1".into(), vec![])]);

        let short = send("", "short", big.len() + 1, big.clone()).await;
        assert!(short.is_err());
        assert!(files().is_empty(), "a truncated file passed for a whole one");

        child.fake.refuse.store(true, SeqCst);
        let refused = send("", "no", big.len(), big.clone()).await;
        assert!(
            matches!(&refused, Err(Error::Refused(why)) if why == "declined on the other machine"),
            "{refused:?}"
        );
        child.fake.refuse.store(false, SeqCst);

        // We expect a PIN and the receiver can't prove it: nothing is sent.
        let unproven = send("1234", "secret", 3, b"abc".to_vec()).await;
        assert!(matches!(unproven, Err(Error::Unproven)), "{unproven:?}");
        child.session.set_pin("1234");
        assert!(matches!(send("", "a", 3, b"abc".to_vec()).await, Err(Error::WrongPin)));
        assert!(matches!(send("9", "a", 3, b"abc".to_vec()).await, Err(Error::WrongPin)));
        assert!(files().is_empty());
        send("1234", "a", 3, b"abc".to_vec()).await.unwrap();
        assert_eq!(files(), [("a".into(), b"abc".to_vec())]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_goes_across_in_one_piece() {
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::create_dir(from.path().join("sub")).unwrap();
    for i in 0..200 {
        std::fs::write(from.path().join(format!("sub/{i}")), i.to_string().repeat(i)).unwrap();
    }
    let folder = Folder::scan(from.path()).unwrap();
    let mut packed = Vec::new();
    folder.pack(&mut packed).await.unwrap();
    for carrier in BOTH {
        let child = machine("child");
        let offer = Offer { name: "stuff", size: folder.size, folder: Some(200), ticket: "" };
        transport::send(carrier, "127.0.0.1", child.listener.port, None, "", offer, &packed[..])
            .await
            .unwrap();
        let (name, received) = child.fake.files.lock().unwrap().pop().unwrap();
        let landed = xfer::land_folder(to.path(), &name, &received[..], xfer::MAX_BYTES).await.unwrap();
        for i in 0..200 {
            let text = std::fs::read_to_string(landed.join(format!("sub/{i}"))).unwrap();
            assert_eq!(text, i.to_string().repeat(i));
        }
    }
}

/// Copy there, come back, paste here. Neither machine knows the other's PIN
/// for this direction, and nobody is asked.
#[tokio::test(flavor = "multi_thread")]
async fn word_of_copied_files_follows_a_session_and_only_that_one() {
    let files = tempfile::tempdir().unwrap();
    std::fs::write(files.path().join("a.txt"), "abc").unwrap();
    let copied = || vec![files.path().join("a.txt")];
    for carrier in BOTH {
        let (master, child) = (machine("master"), machine("child"));
        master.session.set_pin("9999");
        master.jump(carrier, child.listener.port, "").await.unwrap();
        eventually("both up", 3, || child.fake.states.lock().unwrap().len() == 1).await;
        let there = child.invite(&master).await;
        let back = master.invite(&child).await;
        assert_eq!(master.offer(carrier, &there, copied()).await.unwrap(), 1);
        assert_eq!(child.fake.copied.lock().unwrap().take().unwrap().files, 1);

        master.session.disconnect().await;
        both_idle(&master, &child, 3).await;
        child.offer(carrier, &back, copied()).await.unwrap();
        assert!(master.fake.copied.lock().unwrap().take().is_some());

        let made_up = paste::Target { ticket: secure::random_id(), ..back.clone() };
        assert!(matches!(child.offer(carrier, &made_up, copied()).await, Err(Error::Refused(_))));
        let impostor = paste::Target { key: "someone else".into(), ..back.clone() };
        assert!(child.offer(carrier, &impostor, copied()).await.is_err());
        // The next session, which nobody was invited in, ends this one's.
        master.jump(carrier, child.listener.port, "").await.unwrap();
        assert!(matches!(child.offer(carrier, &back, copied()).await, Err(Error::Refused(_))));
        assert!(master.fake.copied.lock().unwrap().is_none());
    }
}

/// The whole way, to a program that knows nothing about any of this.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn pasting_reads_from_the_other_machine() {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::FileExt;

    let (from, at) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let board = match paste::Pasteboard::new(&at.path().join("paste"), tokio::runtime::Handle::current()) {
        Ok(board) => board,
        Err(e) => return eprintln!("skipped: {e}"),
    };
    let there = |name: &str| from.path().join(name);
    std::fs::create_dir_all(there("trip/deep/empty")).unwrap();
    std::fs::write(there("trip/deep/x.txt"), "deep").unwrap();
    std::fs::write(there("trip/nothing"), "").unwrap();
    for i in 0..500 {
        std::fs::write(there(&format!("trip/{i}")), i.to_string()).unwrap();
    }
    let big: Vec<u8> = (0..20_000_003u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(there("caf\u{e9} #1.bin"), &big).unwrap();
    let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    std::fs::File::options().write(true).open(there("caf\u{e9} #1.bin")).unwrap().set_modified(old).unwrap();

    let mut open = None;
    for carrier in BOTH {
        let (master, child) = (machine("master"), machine("child"));
        master.jump(carrier, child.listener.port, "").await.unwrap();
        eventually("both up", 3, || child.fake.states.lock().unwrap().len() == 1).await;
        let back = master.invite(&child).await;
        master.session.disconnect().await;
        both_idle(&master, &child, 3).await;
        let copied = vec![there("caf\u{e9} #1.bin"), there("trip")];
        assert_eq!(child.offer(carrier, &back, copied).await.unwrap(), 503);
        let paths = board.add(master.fake.copied.lock().unwrap().take().unwrap(), carrier);
        let (big, old) = (big.clone(), old);
        let dir = from.path().to_path_buf();
        let read = move || {
            let [file, trip] = &paths[..] else { panic!("{paths:?}") };
            assert_eq!(file.file_name().unwrap(), "caf\u{e9} #1.bin");
            let info = file.metadata().unwrap();
            assert_eq!((info.len(), info.modified().unwrap()), (big.len() as u64, old));
            assert!(std::fs::read(file).unwrap() == big, "contents differ");

            // Not in order, and past the end.
            let mut open = std::fs::File::open(file).unwrap();
            let mut some = [0; 1000];
            for at in [19_000_000, 5, 12_345_678] {
                open.read_exact_at(&mut some, at as u64).unwrap();
                assert_eq!(some, big[at..at + 1000]);
            }
            open.seek(SeekFrom::End(-3)).unwrap();
            assert_eq!(open.read_to_end(&mut Vec::new()).unwrap(), 3);

            let same = std::process::Command::new("diff").arg("-r").arg(trip).arg(dir.join("trip")).status();
            assert!(same.unwrap().success());
            assert!(std::fs::write(trip.join("new"), "").is_err(), "it can be written to");
        };
        tokio::task::spawn_blocking(read).await.unwrap();

        // Everything below is read for the first time: the system remembers
        // what it has read before.
        let read = |path: PathBuf| tokio::task::spawn_blocking(move || std::fs::read(path));
        let again = async |names: &[&str]| {
            names.iter().for_each(|name| std::fs::write(there(name), "as copied").unwrap());
            child.offer(carrier, &back, names.iter().map(|name| there(name)).collect()).await.unwrap();
            board.add(master.fake.copied.lock().unwrap().take().unwrap(), carrier)
        };
        let paths = again(&["one", "two"]).await;
        std::fs::write(there("one"), "since then").unwrap();
        assert!(read(paths[0].clone()).await.unwrap().is_err(), "passed for what was copied");
        assert_eq!(read(paths[1].clone()).await.unwrap().unwrap(), b"as copied");

        let paths = again(&["one"]).await;
        child.session.withdraw_files();
        assert!(read(paths[0].clone()).await.unwrap().is_err(), "read without leave");

        let paths = again(&["one"]).await;
        drop(child.listener);
        let start = Instant::now();
        assert!(read(paths[0].clone()).await.unwrap().is_err());
        assert!(start.elapsed() < Duration::from_secs(8), "took {:?}", start.elapsed());
        open = Some(std::fs::File::open(&paths[0]).unwrap());
    }
    // Quitting doesn't wait for a program that is in the middle of something.
    let start = Instant::now();
    tokio::task::spawn_blocking(move || drop(board)).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
    drop(open);
}

/// The same through the clipboard, as the file manager would do it. Replaces
/// what is on it, so only where that has been asked for.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn pasting_reads_from_the_other_machine() {
    if std::env::var_os("PORTAL_CLIPBOARD_TEST").is_none() {
        return eprintln!("skipped: set PORTAL_CLIPBOARD_TEST to let it use the clipboard");
    }
    let from = tempfile::tempdir().unwrap();
    std::fs::create_dir(from.path().join("trip")).unwrap();
    let big: Vec<u8> = (0..9_000_001u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(from.path().join("trip/big.bin"), &big).unwrap();
    std::fs::write(from.path().join("a.txt"), "abc").unwrap();
    let board = paste::Pasteboard::new(tokio::runtime::Handle::current()).unwrap();
    for carrier in BOTH {
        let (master, child) = (machine("master"), machine("child"));
        master.jump(carrier, child.listener.port, "").await.unwrap();
        eventually("both up", 3, || child.fake.states.lock().unwrap().len() == 1).await;
        let back = master.invite(&child).await;
        let copied = vec![from.path().join("a.txt"), from.path().join("trip")];
        child.offer(carrier, &back, copied).await.unwrap();
        let copied = master.fake.copied.lock().unwrap().take().unwrap();
        board.offer(copied, carrier).unwrap();
        let expected = [
            ("a.txt".into(), Some(b"abc".to_vec())),
            ("trip".into(), None),
            (r"trip\big.bin".into(), Some(big.clone())),
        ];
        let pasted = tokio::task::spawn_blocking(|| std::thread::spawn(paste::paste_all).join().unwrap());
        assert!(pasted.await.unwrap() == expected, "{carrier}: something else was pasted");
    }
}

/// Someone types the password at the sign-in screen from afar: the session
/// has to outlast the stand-in's welcome, and nothing new may get in.
#[tokio::test(flavor = "multi_thread")]
async fn a_stand_in_makes_way_without_dropping_its_session() {
    use crate::sign_in::{Me, stand_in};

    let dir = tempfile::tempdir().unwrap();
    let real = Identity::load_or_create(dir.path(), "child").unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    write("identity.json", r#"{"id":"abc","name":"child"}"#);
    for open in [r#"{}"#, r#"{"pin":""}"#, r#"{"pin":"1234","pinEnabled":false}"#] {
        write("settings.json", open);
        assert!(Me::read(dir.path()).is_err(), "would stand in without a PIN: {open}");
    }
    write("settings.json", r#"{"pin":"1234","discoveryEnabled":false,"transport":"quic"}"#);
    let me = Me::read(dir.path()).unwrap();

    let typed = Arc::new(Mutex::new(Vec::new()));
    let input = typed.clone();
    let (up, port) = tokio::sync::oneshot::channel();
    let (sign_in, signed_in) = tokio::sync::oneshot::channel::<()>();
    let input = move || Ok(Injector::new(Box::new(Recorder(input.clone()))));
    let up = |port| up.send(port).unwrap();
    let over = async { drop(signed_in.await) };
    let standing_in = tokio::spawn(stand_in(me, Box::new(input), Box::new(|| None), up, over));
    let port = port.await.unwrap();

    let master = machine("master");
    let refused = master.jump(Carrier::WebSocket, port, "4321").await;
    assert!(matches!(refused, Err(Error::WrongPin)), "{refused:?}");
    let same_machine = move |key: &str| {
        assert_eq!(key, real.fingerprint);
        Ok(())
    };
    let jump = master.session.connect(Carrier::WebSocket, "127.0.0.1", port, Some(&same_machine), "1234");
    assert_eq!(jump.await.unwrap(), "child");

    sign_in.send(()).unwrap();
    eventually("it stops listening", 3, || std::net::TcpStream::connect(("127.0.0.1", port)).is_err()).await;
    master.press(A_DOWN);
    eventually("input still arrives", 3, || *typed.lock().unwrap() == [A_DOWN]).await;
    assert!(!standing_in.is_finished());

    master.session.disconnect().await;
    timeout(Duration::from_secs(3), standing_in).await.expect("still there").unwrap().unwrap();
    assert_eq!(*typed.lock().unwrap(), [A_DOWN, A_UP], "key stuck down");
}

/// Portal starts after the sign-in, and its window is where that session can
/// be seen and ended. Nor may it jump on to a third machine during it.
#[tokio::test(flavor = "multi_thread")]
async fn portal_takes_over_the_session_of_its_stand_in() {
    use crate::sign_in::{Me, leave_port, portal_port, stand_in};

    for ended_here in [true, false] {
        let (master, portal, third) = (machine("master"), machine("child"), machine("third"));
        let dir = portal._dir.path().to_path_buf();
        std::fs::write(dir.join("identity.json"), r#"{"id":"abc","name":"child"}"#).unwrap();
        std::fs::write(dir.join("settings.json"), r#"{"pin":"1234","discoveryEnabled":false}"#).unwrap();
        portal.session.set_pin("1234");
        leave_port(&dir, 1).unwrap(); // from before a restart: nothing is there

        let typed = Arc::new(Mutex::new(Vec::new()));
        let input = typed.clone();
        let input = Box::new(move || Ok(Injector::new(Box::new(Recorder(input.clone())))));
        let (up, port) = tokio::sync::oneshot::channel();
        let (sign_in, signed_in) = tokio::sync::oneshot::channel::<()>();
        let (me, look) = (Me::read(&dir).unwrap(), dir.clone());
        let standing_in = tokio::spawn(stand_in(
            me,
            input,
            Box::new(move || portal_port(&look)),
            |port| up.send(port).unwrap(),
            async { drop(signed_in.await) },
        ));
        master.jump(Carrier::WebSocket, port.await.unwrap(), "1234").await.unwrap();
        master.press(A_DOWN);
        eventually("typed the password", 3, || *typed.lock().unwrap() == [A_DOWN]).await;

        sign_in.send(()).unwrap();
        leave_port(&dir, portal.listener.port).unwrap();
        eventually("Portal has it", 3, || {
            *portal.fake.states.lock().unwrap() == [(State::BeingControlled, "master".into())]
        })
        .await;
        assert!(portal.jump(Carrier::WebSocket, third.listener.port, "").await.is_err(), "jumped on");

        let click = Event::Button { button: Button::Left, down: true };
        master.press(click);
        eventually("input goes to Portal", 3, || portal.injected() == [click]).await;
        assert_eq!(*typed.lock().unwrap(), [A_DOWN, A_UP], "typed twice, or left a key stuck");
        master.session.send_clipboard("there".into()).await.unwrap();
        portal.session.send_clipboard("back".into()).await.unwrap();
        eventually("clipboards cross", 3, || {
            *portal.fake.clipboard.lock().unwrap() == ["there"]
                && *master.fake.clipboard.lock().unwrap() == ["back"]
        })
        .await;
        // What it could not reach: this would point Portal at its own machine.
        master.session.invite_files(master.listener.port, master.key()).await.unwrap();
        portal.invite(&master).await;
        assert!(portal.fake.paste_target.lock().unwrap().is_none());

        if ended_here { &portal } else { &master }.session.disconnect().await;
        both_idle(&master, &portal, 3).await;
        timeout(Duration::from_secs(5), standing_in).await.expect("still there").unwrap().unwrap();
    }
}

/// Whatever a session or a failed one starts has to end with it. SOAK=1000
/// makes this a proper soak test, to be watched from outside.
#[tokio::test(flavor = "multi_thread")]
async fn sessions_leave_nothing_running() {
    let rounds = std::env::var("SOAK").ok().and_then(|n| n.parse().ok()).unwrap_or(20);
    let (master, child) = (machine("master"), machine("child"));
    let tasks = || tokio::runtime::Handle::current().metrics().num_alive_tasks();
    let before = tasks();
    for round in 0..rounds {
        for carrier in BOTH {
            if round % 100 == 0 {
                child.session.set_pin("1234");
                assert!(master.jump(carrier, child.listener.port, "").await.is_err());
                child.session.set_pin("");
                both_idle(&master, &child, 5).await;
            }
            master.jump(carrier, child.listener.port, "").await.unwrap();
            for _ in 0..100 {
                master.press(Event::Move { dx: 1, dy: 1 });
                master.press(A_DOWN);
                master.press(A_UP);
            }
            eventually("input arrives", 5, || child.injected().iter().filter(|&&e| e == A_UP).count() == 100)
                .await;
            master.session.disconnect().await;
            both_idle(&master, &child, 5).await;
            child.fake.injected.lock().unwrap().clear();
        }
        if round % 100 == 99 {
            println!("round {}: {} tasks", round + 1, tasks());
        }
    }
    eventually("everything a session started ends", 15, || tasks() <= before).await;
}

/// Wrong PINs are checked one a second, so without a limit whoever sends them
/// faster decides how much memory this takes.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_can_pile_up_connections() {
    let (master, child) = (machine("master"), machine("child"));
    let tasks = || tokio::runtime::Handle::current().metrics().num_alive_tasks();
    let before = tasks();
    let mut open = Vec::new();
    for _ in 0..300 {
        open.push(TcpStream::connect(("127.0.0.1", child.listener.port)).await.unwrap());
    }
    sleep(Duration::from_millis(200)).await;
    let extra = tasks() - before;
    assert!((1..=64).contains(&extra), "{extra} at once");
    drop(open);
    eventually("room again", 5, || tasks() <= before).await;
    master.jump(Carrier::WebSocket, child.listener.port, "").await.unwrap();
}
