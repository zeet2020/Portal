//! Everything Portal does that isn't user interface: the wire protocol, the
//! encrypted transports, discovery, and capturing/injecting input.

pub mod awake;
pub mod capture;
pub mod discovery;
mod error;
pub mod inject;
pub mod keymap;
pub mod paste;
pub mod protocol;
pub mod secure;
pub mod session;
#[cfg(windows)]
pub use inject::service;
#[cfg(target_os = "linux")]
#[path = "service_linux.rs"]
pub mod service;
mod sign_in;
pub mod transport;
pub mod xfer;

pub use error::Error;
pub use sign_in::leave_port;
