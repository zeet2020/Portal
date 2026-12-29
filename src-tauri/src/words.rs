//! Turning failures into something a person can act on. The raw error always
//! goes to the log beside these; this is what goes on screen.

use std::io::ErrorKind;

use portal_core::Error;
use portal_core::transport::Carrier;

pub fn jump(who: &str, carrier: Carrier, err: &Error) -> String {
    match err {
        Error::Refused(why) if why == "busy" => {
            format!("{who} is already being controlled by another machine.")
        }
        Error::Refused(why) if why == "protocol version mismatch" => {
            format!("{who} is running a different version of Portal. Both machines need the same version.")
        }
        Error::Refused(why) if why == "injector unavailable" => {
            format!("{who} can't accept control: it has no permission to create virtual input devices.")
        }
        // Unrecognised: plain and honest beats a wrong guess.
        _ => peer(who, carrier, err).unwrap_or_else(|| format!("Couldn't jump to {who}: {err}")),
    }
}

pub fn send(who: &str, file: &str, carrier: Carrier, err: &Error) -> String {
    match err {
        // Written for a person by the receiving machine.
        Error::Refused(why) => why.clone(),
        _ => peer(who, carrier, err).unwrap_or_else(|| format!("Couldn't send {file} to {who}.")),
    }
}

/// What looks the same whether jumping to a machine or sending it a file.
fn peer(who: &str, carrier: Carrier, err: &Error) -> Option<String> {
    let kind = match err {
        // A security event, and it already says what to do.
        Error::KeyChanged { .. } => return Some(err.to_string()),
        Error::Unproven => {
            return Some(format!(
                "{who} didn't prove it knows the PIN, so nothing was sent to it. If its PIN was just \
                 turned off, try again; otherwise it may not be the machine you think it is."
            ));
        }
        Error::WrongPin => {
            return Some(format!(
                "{who} refused this machine: wrong or missing PIN. Enter the PIN set on {who} when asked."
            ));
        }
        Error::TooManyGuesses(why) => return Some(format!("{who}: {why}")),
        Error::NotLocal => {
            return Some(format!("{who} isn't on your local network. Portal only connects within it."));
        }
        Error::Timeout => ErrorKind::TimedOut,
        Error::Io(e) if e.to_string().contains("failed to lookup address") => {
            return Some(format!("“{who}” isn't a name this machine can resolve."));
        }
        Error::Io(e) => e.kind(),
        _ => return None,
    };
    Some(match kind {
        // Over UDP, a machine that isn't listening just looks silent.
        ErrorKind::TimedOut if carrier == Carrier::Quic => format!(
            "{who} didn't respond over QUIC. It may be asleep, on a different network, blocking UDP, or \
             running a Portal without QUIC. Settings → General can switch back to WebSocket."
        ),
        ErrorKind::TimedOut => {
            format!("{who} didn't respond in time. It may be asleep, or on a different network.")
        }
        ErrorKind::ConnectionRefused => {
            format!("{who} isn't accepting connections. Check Portal is running there.")
        }
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => {
            format!("{who} can't be reached from this network.")
        }
        // The far side drops callers from off its network without a word.
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe
        | ErrorKind::UnexpectedEof => {
            format!("{who} closed the connection. It may be on another network, or it refused this machine.")
        }
        ErrorKind::InvalidData => format!(
            "Couldn't establish a secure connection to {who}. It may be running an older version of Portal."
        ),
        _ => return None,
    })
}

pub fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let (mut size, mut unit) = (bytes as f64 / 1024.0, 0);
    while size >= 1024.0 && unit < 4 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}B", ["K", "M", "G", "T", "P"][unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_say_what_to_do() {
        let io = |kind: ErrorKind| Error::Io(kind.into());
        let ws = Carrier::WebSocket;
        assert!(jump("desk", ws, &io(ErrorKind::ConnectionRefused)).contains("Check Portal is running"));
        assert!(jump("desk", ws, &Error::Refused("busy".into())).contains("already being controlled"));
        assert!(!jump("desk", ws, &Error::Timeout).contains("QUIC"));
        assert!(jump("desk", Carrier::Quic, &Error::Timeout).contains("switch back to WebSocket"));
        assert_eq!(send("desk", "a.txt", ws, &Error::Refused("declined".into())), "declined");
        assert_eq!(send("desk", "a.txt", ws, &Error::Other("??".into())), "Couldn't send a.txt to desk.");
    }

    #[test]
    fn sizes() {
        assert_eq!(
            (size(1023), size(1536), size(64 << 30)),
            ("1023 B".into(), "1.5 KB".into(), "64.0 GB".into())
        );
    }
}
