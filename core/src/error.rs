use std::io;

// Reasons for a refusal, as they are sent.
pub(crate) const WRONG_PIN: &str = "wrong or missing PIN";
pub(crate) const TOO_MANY: &str = "Too many wrong PINs";
pub(crate) const VERSION_MISMATCH: &str = "protocol version mismatch";

/// What can go wrong reaching or talking to another machine. The variants are
/// the cases the UI words differently; the rest is `Io` or `Other`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "refusing to connect: this machine's key changed (expected {known}…, got {got}…). \
         Either it was reinstalled, or someone on the network is impersonating it. \
         If the reinstall was you, remove {id:?} from {store} and reconnect"
    )]
    KeyChanged { id: String, known: String, got: String, store: String },
    /// The far end refused us for a missing or wrong PIN: the one failure the
    /// user can fix on the spot by typing it.
    #[error("wrong or missing PIN")]
    WrongPin,
    /// It isn't looking at PINs for a while. Says for how long.
    #[error("{0}")]
    TooManyGuesses(String),
    #[error("the other machine did not prove the PIN: refusing in case it is an impostor")]
    Unproven,
    #[error("not on the local network")]
    NotLocal,
    #[error("timed out")]
    Timeout,
    /// The far end said no, in words meant for a person.
    #[error("the other machine refused: {0}")]
    Refused(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{0}")]
    Other(String),
}

impl Error {
    /// What the other machine meant by its reason.
    pub(crate) fn refused(reason: String) -> Error {
        match reason.as_str() {
            WRONG_PIN => Error::WrongPin,
            _ if reason.starts_with(TOO_MANY) => Error::TooManyGuesses(reason),
            _ => Error::Refused(reason),
        }
    }
}
