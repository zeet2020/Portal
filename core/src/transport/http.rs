//! The sliver of HTTP/1.1 a connection opens with. Written out by hand
//! because file sends carry the PIN proof in a `103 Early Hints` response,
//! which HTTP server libraries can't send.

use std::io;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{Conn, Incoming, Io, Link, Transfer};
use crate::Error;

pub(super) const SESSION_PATH: &str = "/ws";
pub(super) const FILE_PATH: &str = "/xfer";
/// A path of its own, so a version that only knows files answers "not found"
/// instead of saving a packed folder as one meaningless file.
pub(super) const FOLDER_PATH: &str = "/folder";

/// For reading files copied here, by whoever is pasting them. See `paste`.
pub(crate) const READ_PATH: &str = "/read";

/// Header for what gets files copied and pasted in, instead of a PIN.
pub(super) const TICKET: &str = "X-Portal-Ticket";

/// Longest request or response head accepted.
const MAX_HEAD: u64 = 16 * 1024;
const MAX_HEADERS: usize = 64;

pub(super) fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// Reads up to and including the blank line that ends a head.
pub(super) async fn read_head(io: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut io = io.take(MAX_HEAD);
    while !head.ends_with(b"\r\n\r\n") {
        if io.read_until(b'\n', &mut head).await? == 0 {
            return Err(match io.limit() {
                0 => bad("head too long"),
                _ => io::ErrorKind::UnexpectedEof.into(),
            });
        }
    }
    Ok(head)
}

pub(super) struct Head {
    /// Request line parts, or the status for a response.
    pub method: String,
    pub path: String,
    pub status: u16,
    headers: Vec<(String, String)>,
}

impl Head {
    pub fn request(raw: &[u8]) -> io::Result<Head> {
        let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut request = httparse::Request::new(&mut headers);
        request.parse(raw).map_err(|e| bad(e.to_string()))?;
        Ok(Head {
            method: request.method.unwrap_or_default().into(),
            path: request.path.unwrap_or_default().into(),
            status: 0,
            headers: own(request.headers),
        })
    }

    pub fn response(raw: &[u8]) -> io::Result<Head> {
        let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut response = httparse::Response::new(&mut headers);
        response.parse(raw).map_err(|e| bad(e.to_string()))?;
        Ok(Head {
            method: String::new(),
            path: String::new(),
            status: response.code.unwrap_or_default(),
            headers: own(response.headers),
        })
    }

    /// "" when absent.
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v)
    }
}

fn own(headers: &[httparse::Header<'_>]) -> Vec<(String, String)> {
    headers.iter().map(|h| (h.name.into(), String::from_utf8_lossy(h.value).trim().into())).collect()
}

pub(crate) async fn respond(io: &mut (impl AsyncWrite + Unpin), status: &str, body: &str) -> io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    io.write_all(response.as_bytes()).await?;
    io.flush().await
}

/// Asks for `path` with a ticket. The connection is then for whatever that is.
pub(crate) async fn ask(link: Link, path: &str, ticket: &str) -> Result<Io, Error> {
    let mut io = link.io;
    let request = format!("POST {path} HTTP/1.1\r\nHost: portal\r\n{TICKET}: {ticket}\r\n\r\n");
    io.write_all(request.as_bytes()).await?;
    io.flush().await?;
    let head = Head::response(&read_head(&mut io).await?)?;
    match head.status {
        200 => Ok(io),
        403 => Err(Error::Refused("those files are no longer on offer there. Copy them again".into())),
        status => Err(Error::Refused(format!("unexpected answer (status {status})"))),
    }
}

/// Works out what a new connection is for. `None` when it was turned away.
pub(super) async fn route(mut link: Link) -> Result<Option<Incoming>, Error> {
    let head = Head::request(&read_head(&mut link.io).await?)?;
    match (head.method.as_str(), head.path.as_str()) {
        // Only browsers send Origin, and no web page has business here.
        ("GET", SESSION_PATH) if !head.header("origin").is_empty() => {
            respond(&mut link.io, "403 Forbidden", "").await?;
        }
        ("GET", SESSION_PATH) if !head.header("sec-websocket-key").is_empty() => {
            let key = tokio_tungstenite::tungstenite::handshake::derive_accept_key(
                head.header("sec-websocket-key").as_bytes(),
            );
            let upgrade = format!(
                "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {key}\r\n\r\n"
            );
            link.io.write_all(upgrade.as_bytes()).await?;
            link.io.flush().await?;
            let (conn, reader) = Conn::accept(link).await;
            return Ok(Some(Incoming::Session(conn, reader)));
        }
        ("POST", READ_PATH) => return Ok(Some(Incoming::Read(link, head.header(TICKET).into()))),
        ("POST", FILE_PATH | FOLDER_PATH) => return Ok(Some(Incoming::Transfer(Transfer::new(link, &head)))),
        _ => respond(&mut link.io, "404 Not Found", "").await?,
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn heads_end_at_the_blank_line_and_are_bounded() {
        let mut io = &b"POST /xfer HTTP/1.1\r\nX-Portal-Name: caf\xc3\xa9.txt\r\n\r\nbody"[..];
        let head = Head::request(&read_head(&mut io).await.unwrap()).unwrap();
        assert_eq!((head.method.as_str(), head.path.as_str()), ("POST", "/xfer"));
        assert_eq!(head.header("x-portal-name"), "café.txt");
        assert_eq!(io, b"body");

        let endless = vec![b'a'; 2 * MAX_HEAD as usize];
        assert!(read_head(&mut &endless[..]).await.is_err());
        assert!(read_head(&mut &b"GET / HTTP/1.1\r\n"[..]).await.is_err());
    }
}
