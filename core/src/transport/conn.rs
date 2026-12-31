//! One control session's connection: a WebSocket over a `Link`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt, stream::SplitSink, stream::SplitStream};
use tokio::select;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Error as WsError, Message, Utf8Bytes};
use tokio_util::sync::CancellationToken;

use super::{Carrier, Io, Link, Verify, dial, http::SESSION_PATH};
use crate::Error;
use crate::protocol::{Control, Event};
use crate::secure::Binding;

const PING_INTERVAL: Duration = Duration::from_secs(1);
/// How long one ping may go unanswered before the peer is declared dead. Rides
/// out a stalled link; the escape hotkey never waits for it.
const PONG_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
/// A round trip worth writing down. A wired LAN answers in about 1 ms.
const SLOW_PONG: Duration = Duration::from_millis(250);
/// How long a goodbye may take.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

type Ws = WebSocketStream<Io>;

/// The sending half, shared by everyone with something to say.
pub struct Conn {
    pub peer: std::net::SocketAddr,
    pub binding: Binding,
    sink: tokio::sync::Mutex<SplitSink<Ws, Message>>,
    /// Cancelled once the connection is over, whichever side ended it.
    done: CancellationToken,
    closing: AtomicBool,
    pongs: watch::Sender<u64>,
    reason: Mutex<Option<String>>,
}

/// The receiving half. Dropping it ends the connection.
pub struct Reader {
    conn: Arc<Conn>,
    stream: Option<SplitStream<Ws>>,
}

#[derive(Clone)]
pub enum Frame {
    Text(Utf8Bytes),
    Binary(Bytes),
}

fn config() -> Option<WebSocketConfig> {
    // Has to clear the largest clipboard message once JSON-escaped; input
    // frames are a handful of bytes.
    const LIMIT: Option<usize> = Some(1024 * 1024);
    Some(WebSocketConfig::default().max_message_size(LIMIT).max_frame_size(LIMIT))
}

impl Conn {
    pub async fn dial(
        carrier: Carrier,
        host: &str,
        port: u16,
        verify: Option<&Verify>,
    ) -> Result<(Arc<Conn>, Reader), Error> {
        let Link { io, binding, peer } = dial(carrier, host, port, verify).await?;
        // The URL only fills in the request; the link is already encrypted.
        let url = format!("ws://portal{SESSION_PATH}");
        let (ws, _) =
            tokio_tungstenite::client_async_with_config(url, io, config()).await.map_err(|e| match e {
                WsError::Io(e) => Error::Io(e),
                e => Error::Other(e.to_string()),
            })?;
        Ok(Conn::start(ws, binding, peer))
    }

    pub(super) async fn accept(link: Link) -> (Arc<Conn>, Reader) {
        let ws = WebSocketStream::from_raw_socket(link.io, Role::Server, config()).await;
        Conn::start(ws, link.binding, link.peer)
    }

    fn start(ws: Ws, binding: Binding, peer: std::net::SocketAddr) -> (Arc<Conn>, Reader) {
        let (sink, stream) = ws.split();
        let conn = Arc::new(Conn {
            peer,
            binding,
            sink: tokio::sync::Mutex::new(sink),
            done: CancellationToken::new(),
            closing: AtomicBool::new(false),
            pongs: watch::Sender::new(0),
            reason: Mutex::new(None),
        });
        tokio::spawn(keepalive(conn.clone()));
        (conn.clone(), Reader { conn, stream: Some(stream) })
    }

    /// Records why this connection is ending. The first reason wins: whatever
    /// started the teardown is the cause, not the cleanup that followed.
    pub fn set_reason(&self, why: impl Into<String>) {
        self.reason.lock().unwrap().get_or_insert(why.into());
    }

    pub fn end_reason(&self) -> String {
        self.reason.lock().unwrap().clone().unwrap_or_else(|| "connection closed".into())
    }

    pub async fn send_control(&self, message: &Control) -> Result<(), String> {
        let json = serde_json::to_string(message).map_err(|e| e.to_string())?;
        self.send(Message::text(json)).await
    }

    pub async fn send_input(&self, event: Event) -> Result<(), String> {
        self.send(Message::binary(event.encode())).await
    }

    /// Sends on what came in on another connection.
    pub async fn pass_on(&self, frame: Frame) -> Result<(), String> {
        self.send(match frame {
            Frame::Text(text) => Message::Text(text),
            Frame::Binary(data) => Message::Binary(data),
        })
        .await
    }

    async fn send(&self, message: Message) -> Result<(), String> {
        select! {
            biased;
            _ = self.done.cancelled() => Err(self.end_reason()),
            sent = async { self.sink.lock().await.send(message).await } => sent.map_err(|e| e.to_string()),
        }
    }

    /// Says goodbye and ends the connection. The reader stops at once; the
    /// goodbye gets a moment to go out behind it.
    pub async fn close(&self) {
        if self.closing.swap(true, Ordering::Relaxed) {
            return;
        }
        self.done.cancel();
        let bye = Message::Close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() }));
        let _ = timeout(CLOSE_GRACE, async { self.sink.lock().await.send(bye).await }).await;
    }
}

impl Reader {
    /// The next frame, or why there won't be one. Cancel-safe.
    pub async fn next(&mut self) -> Result<Frame, String> {
        let conn = &self.conn;
        let stream = self.stream.as_mut().expect("only taken on drop");
        let why = loop {
            let message = select! {
                biased;
                _ = conn.done.cancelled() => return Err(conn.end_reason()),
                message = stream.next() => message,
            };
            match message {
                Some(Ok(Message::Text(text))) => return Ok(Frame::Text(text)),
                Some(Ok(Message::Binary(data))) => return Ok(Frame::Binary(data)),
                Some(Ok(Message::Pong(n))) => {
                    if let Ok(n) = <[u8; 8]>::try_from(&n[..]) {
                        conn.pongs.send_replace(u64::from_be_bytes(n));
                    }
                }
                Some(Ok(Message::Close(frame))) => {
                    conn.closing.store(true, Ordering::Relaxed); // answered while draining
                    break match frame {
                        Some(f) if f.code != CloseCode::Normal && f.code != CloseCode::Away => {
                            format!("the other machine closed the connection (status {})", f.code)
                        }
                        _ => "the other machine closed the connection".into(),
                    };
                }
                Some(Ok(_)) => {} // pings are answered by the library
                Some(Err(e)) => break format!("connection lost: {e}"),
                None => break "connection lost".into(),
            }
        };
        conn.set_reason(why);
        conn.done.cancel();
        Err(conn.end_reason())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.conn.done.cancel();
        // On an orderly close, keep reading until the peer hangs up. Closing
        // a socket with unread data resets it, which can destroy the last
        // thing we sent ("wrong PIN") before the peer has read it.
        let stream = self.stream.take();
        if let (true, Some(mut stream), Ok(runtime)) =
            (self.conn.closing.load(Ordering::Relaxed), stream, tokio::runtime::Handle::try_current())
        {
            runtime
                .spawn(timeout(CLOSE_GRACE, async move { while let Some(Ok(_)) = stream.next().await {} }));
        }
    }
}

/// Pings the peer so a silent death (cable pulled, power lost) ends the
/// session in seconds. TCP alone would take many minutes to notice, with the
/// keyboard grabbed the whole time.
async fn keepalive(conn: Arc<Conn>) {
    let mut pongs = conn.pongs.subscribe();
    for n in 1u64.. {
        select! {
            _ = conn.done.cancelled() => return,
            _ = sleep(PING_INTERVAL) => {}
        }
        let start = Instant::now();
        let round = async {
            conn.send(Message::Ping(n.to_be_bytes().to_vec().into())).await?;
            pongs.wait_for(|seen| *seen >= n).await.map(drop).map_err(|e| e.to_string())
        };
        let answered = select! {
            _ = conn.done.cancelled() => return,
            answered = timeout(PONG_TIMEOUT, round) => answered,
        };
        match answered {
            Ok(Ok(())) if start.elapsed() > SLOW_PONG => log::debug!(
                "Slow reply from {}: {:?} round trip (normal on a LAN is ~1ms)",
                conn.peer,
                start.elapsed()
            ),
            Ok(Ok(())) => {}
            // The write failed: the reader sees the same thing and says why.
            Ok(Err(_)) => return,
            Err(_) => {
                let why = format!("no reply from {} for {PONG_TIMEOUT:?}", conn.peer);
                log::warn!("{why}");
                conn.set_reason(why);
                conn.done.cancel();
                return;
            }
        }
    }
}
