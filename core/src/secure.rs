//! Keys, certificates and PIN proofs.
//!
//! Every install holds one long-lived self-signed certificate. Peers remember
//! its fingerprint on first contact and refuse a different one afterwards
//! (trust on first use, like SSH). That gives confidentiality and stops
//! impersonation of known machines; the optional PIN is what authorizes.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pake_cpace::{CPace, SharedKeys, Step1Out};
use sha2::{Digest, Sha256};
use tokio_rustls::rustls::{
    self, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
    version::TLS13,
};

use crate::Error;

/// Keying material exported from one TLS session (RFC 5705). The two legs of
/// a relayed connection have different sessions and so different bindings,
/// which makes a proof captured on one leg worthless on the other.
pub type Binding = [u8; 32];
pub(crate) const BINDING_LABEL: &[u8] = b"EXPORTER-portal-auth";

// ---- PIN proofs ----
//
// CPace, a password-authenticated key exchange: each side sends one message,
// and both end up with the same keys only if they used the same PIN. Neither
// message says anything about the PIN, so an impostor learns nothing to work
// on at home. It gets to try one PIN each time someone connects to it.

/// Shown to the other side, the caller's first. Good for one connection only,
/// so how long comparing them takes gives nothing away.
pub struct Proofs {
    pub caller: String,
    pub answerer: String,
}

impl From<SharedKeys> for Proofs {
    fn from(keys: SharedKeys) -> Self {
        Proofs { caller: hex::encode(keys.k1), answerer: hex::encode(keys.k2) }
    }
}

/// The caller's side of an exchange, waiting for the answer.
pub struct Opening(Step1Out);

/// Starts proving `pin`. Returns what to send as well.
pub fn open(pin: &str, binding: &Binding) -> Result<(Opening, String), Error> {
    let step = CPace::step1(pin, "caller", "answerer", Some(binding))
        .map_err(|e| Error::Other(format!("could not prove the PIN: {e}")))?;
    let packet = hex::encode(step.packet());
    Ok((Opening(step), packet))
}

/// Answers an opening. Returns what to send as well. `None` if that wasn't
/// one; up to the first 0.2.1, Portal sent something else.
pub fn answer(pin: &str, binding: &Binding, opening: &str) -> Option<(Proofs, String)> {
    let opening = hex::decode(opening).ok()?.try_into().ok()?;
    let step = CPace::step2(&opening, pin, "caller", "answerer", Some(binding)).ok()?;
    Some((step.shared_keys().into(), hex::encode(step.packet())))
}

impl Opening {
    /// Uses the opening up: answering it twice would be trying two PINs.
    pub fn finish(self, answer: &str) -> Option<Proofs> {
        let answer = hex::decode(answer).ok()?.try_into().ok()?;
        Some(self.0.step3(&answer).ok()?.into())
    }
}

// ---- This install's certificate ----

pub struct Identity {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    pub fingerprint: String,
}

impl Identity {
    /// Loads `cert.pem`/`key.pem` from `dir`, creating them on first run.
    /// Same files the Go version writes, so an existing install keeps its
    /// identity and its pairings.
    pub fn load_or_create(dir: &Path, name: &str) -> Result<Identity, Error> {
        let (cert_path, key_path) = (dir.join("cert.pem"), dir.join("key.pem"));
        if cert_path.exists() && key_path.exists() {
            // Never replaced when merely unreadable: a new key looks like an
            // impersonation attempt to every machine that pinned the old one.
            let broken = |e: &dyn std::fmt::Display| {
                Error::Other(format!("cannot use this machine's key in {}: {e}", dir.display()))
            };
            let cert = fs::read(&cert_path).map_err(|e| broken(&e))?;
            let key = fs::read(&key_path).map_err(|e| broken(&e))?;
            return Identity::from_pem(&cert, &key).map_err(|e| broken(&e));
        }

        let (cert, key) = generate(name).map_err(|e| Error::Other(format!("generate certificate: {e}")))?;
        fs::create_dir_all(dir)?;
        write_private(&key_path, key.serialize_pem().as_bytes())?;
        fs::write(&cert_path, cert.pem())?;
        let der = PrivateKeyDer::try_from(key.serialize_der()).map_err(|e| Error::Other(e.into()))?;
        Ok(Identity::new(cert.der().clone(), der))
    }

    pub(crate) fn from_pem(cert: &[u8], key: &[u8]) -> Result<Identity, Error> {
        let broken = |e: &dyn std::fmt::Display| Error::Other(e.to_string());
        let cert = CertificateDer::from_pem_slice(cert).map_err(|e| broken(&e))?;
        let key = PrivateKeyDer::from_pem_slice(key).map_err(|e| broken(&e))?;
        let identity = Identity::new(cert, key);
        identity.server_config().map_err(|e| broken(&e))?;
        Ok(identity)
    }

    fn new(cert: CertificateDer<'static>, key: PrivateKeyDer<'static>) -> Identity {
        Identity { fingerprint: fingerprint(&cert), cert, key }
    }

    /// TLS 1.3 only: a downgrade path would be a way to weaken the channel.
    pub(crate) fn server_config(&self) -> Result<rustls::ServerConfig, rustls::Error> {
        rustls::ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&TLS13])?
            .with_no_client_auth()
            .with_single_cert(vec![self.cert.clone()], self.key.clone_key())
    }
}

fn generate(name: &str) -> Result<(rcgen::Certificate, rcgen::KeyPair), rcgen::Error> {
    use rcgen::{DnType, ExtendedKeyUsagePurpose, KeyUsagePurpose};
    // Long-lived on purpose: an expiry would look exactly like a key
    // substitution to every peer that had pinned it.
    const YEARS: i32 = 10;

    let key = rcgen::KeyPair::generate()?;
    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, name);
    params.distinguished_name.push(DnType::OrganizationName, "Portal");
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let now = std::time::SystemTime::now();
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    params.not_before = (now - day).into(); // tolerate clock skew
    params.not_after = (now + day * 365 * YEARS as u32).into();
    Ok((params.self_signed(&key)?, key))
}

/// SHA-256 of the certificate's DER, lowercase hex: a machine's identity.
pub fn fingerprint(cert: &CertificateDer<'_>) -> String {
    hex::encode(Sha256::digest(cert))
}

/// A new instance id: 128 random bits, hex.
pub fn random_id() -> String {
    let mut id = [0; 16];
    provider().secure_random.fill(&mut id).expect("the system has no randomness");
    hex::encode(id)
}

/// Writes a file only this user can read.
///
/// To a temporary name first, so a crash or full disk half-way can't leave a
/// damaged file: these hold the PIN and whom to trust.
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let temporary = path.with_added_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)
}

// ---- TLS client side ----

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// Accepts any certificate whose private key the peer proves it holds. Who
/// that peer *is* gets decided by fingerprint right after the handshake, in
/// `transport::dial`, before a single application byte is sent. CA chains and
/// hostnames mean nothing for a self-signed key on a DHCP address.
#[derive(Debug)]
struct AnyKey(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyKey {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 only".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

pub(crate) fn client_config() -> Result<rustls::ClientConfig, rustls::Error> {
    let provider = provider();
    let mut config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyKey(provider)))
        .with_no_client_auth();
    config.enable_sni = false;
    Ok(config)
}

// ---- Remembered keys ----

/// The pinned fingerprint of every machine reached so far, by instance id.
pub struct KnownPeers {
    path: PathBuf,
    peers: Mutex<BTreeMap<String, String>>,
}

impl KnownPeers {
    pub fn load(dir: &Path) -> Result<KnownPeers, Error> {
        let path = dir.join("known_peers.json");
        let peers = match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_else(|e| {
                log::error!("{} is damaged ({e}): every machine's key will be learned again", path.display());
                BTreeMap::new()
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(KnownPeers { path, peers: Mutex::new(peers) })
    }

    /// Trusts and remembers a machine's key the first time; refuses a
    /// different one ever after.
    pub fn verify(&self, id: &str, fingerprint: &str) -> Result<(), Error> {
        let mut peers = self.peers.lock().unwrap();
        match peers.get(id) {
            Some(known) if known == fingerprint => Ok(()),
            Some(known) => {
                let short = |s: &str| s.chars().take(12).collect();
                Err(Error::KeyChanged {
                    id: id.into(),
                    known: short(known),
                    got: short(fingerprint),
                    store: self.path.display().to_string(),
                })
            }
            None => {
                peers.insert(id.into(), fingerprint.into());
                // Failing to save only means asking again next run.
                if let Err(e) = self.save(&peers) {
                    log::warn!("Could not remember that machine's key: {e}");
                }
                Ok(())
            }
        }
    }

    pub fn forget(&self, id: &str) -> io::Result<()> {
        let mut peers = self.peers.lock().unwrap();
        peers.remove(id);
        self.save(&peers)
    }

    fn save(&self, peers: &BTreeMap<String, String>) -> io::Result<()> {
        write_private(&self.path, &serde_json::to_vec_pretty(peers)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_survives_a_reload_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let first = Identity::load_or_create(dir.path(), "a").unwrap();
        let again = Identity::load_or_create(dir.path(), "a").unwrap();
        assert_eq!(first.fingerprint, again.fingerprint);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join("key.pem")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_failed_save_leaves_the_old_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let known = KnownPeers::load(dir.path()).unwrap();
        known.verify("id", "aaaa").unwrap();
        // Something in the way of the new file, as a full disk would be.
        fs::create_dir(dir.path().join("known_peers.json.tmp")).unwrap();
        assert!(known.forget("id").is_err());
        let after = KnownPeers::load(dir.path()).unwrap();
        assert!(matches!(after.verify("id", "bbbb"), Err(Error::KeyChanged { .. })), "forgot whom it trusts");
    }

    #[test]
    fn a_damaged_key_is_an_error_not_a_new_identity() {
        let dir = tempfile::tempdir().unwrap();
        Identity::load_or_create(dir.path(), "a").unwrap();
        fs::write(dir.path().join("key.pem"), "garbage").unwrap();
        assert!(Identity::load_or_create(dir.path(), "a").is_err());
        assert_eq!(fs::read(dir.path().join("key.pem")).unwrap(), b"garbage");
    }

    #[test]
    fn proofs_depend_on_pin_session_and_side() {
        let (a, b) = ([1u8; 32], [2u8; 32]);
        let run = |pin: &str, binding: &Binding| {
            let (opening, sent) = open("1234", &a).unwrap();
            let (theirs, reply) = answer(pin, binding, &sent).unwrap();
            (opening.finish(&reply).unwrap(), theirs)
        };
        let (ours, theirs) = run("1234", &a);
        assert_eq!((&ours.caller, &ours.answerer), (&theirs.caller, &theirs.answerer));
        assert_ne!(ours.caller, ours.answerer, "an echoed proof would do");
        assert_ne!(ours.caller, run("1234", &a).0.caller, "a proof works twice");
        for (pin, binding) in [("1235", &a), ("", &a), ("1234", &b)] {
            let (ours, theirs) = run(pin, binding);
            assert!(ours.caller != theirs.caller && ours.answerer != theirs.answerer, "{pin:?} passed");
        }
        // What older versions send, junk, and a point that would fix the keys.
        for junk in [&"ab".repeat(32), "", "zz", &"00".repeat(48)] {
            assert!(answer("1234", &a, junk).is_none(), "{junk}");
        }
        assert!(open("1234", &a).unwrap().0.finish(&"00".repeat(32)).is_none());
    }

    #[test]
    fn known_peers_pin_then_refuse_then_forget() {
        let dir = tempfile::tempdir().unwrap();
        KnownPeers::load(dir.path()).unwrap().verify("id", "aaaa").unwrap();
        let reloaded = KnownPeers::load(dir.path()).unwrap();
        reloaded.verify("id", "aaaa").unwrap();
        assert!(matches!(reloaded.verify("id", "bbbb"), Err(Error::KeyChanged { .. })));
        reloaded.forget("id").unwrap();
        reloaded.verify("id", "bbbb").unwrap();
    }
}
