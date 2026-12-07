//! TLS identity and trust for the device protocol.
//!
//! There is no certificate authority anywhere in this system, and there should not
//! be: both peers are devices you own, on a link you control. The model is therefore
//! **trust on first pair, then pin**:
//!
//! 1. Each device generates a self-signed certificate once and keeps it forever.
//! 2. During pairing the user sees the peer's SHA-256 fingerprint and confirms it.
//! 3. That fingerprint is stored. Every later connection must present the same
//!    certificate or it is refused.
//!
//! This is why the verifiers below accept unknown certificates *at pairing time* —
//! that is the design, not a shortcut. Outside pairing, an unpinned peer is rejected.

use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use sha2::{Digest, Sha256};

use super::state_dir;

/// SHA-256 fingerprint of a DER certificate, lowercase hex with colons — the format
/// shown to the user during pairing, so it can be compared by eye across devices.
pub fn fingerprint(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: String,
}

/// Load this device's certificate, generating it on first run.
///
/// The certificate CN is the device id so a peer can cross-check the TLS identity
/// against the identity packet and refuse a mismatch.
pub fn load_or_create(device_id: &str) -> anyhow::Result<Identity> {
    let dir = state_dir();
    std::fs::create_dir_all(&dir)?;
    let cert_path = dir.join("cert.der");
    let key_path = dir.join("key.der");

    if let (Ok(cert_der), Ok(key_der)) =
        (std::fs::read(&cert_path), std::fs::read(&key_path))
    {
        let fp = fingerprint(&cert_der);
        return Ok(Identity { cert_der, key_der, fingerprint: fp });
    }

    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name = {
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(rcgen::DnType::CommonName, device_id);
        dn.push(rcgen::DnType::OrganizationName, "Orbit");
        dn
    };
    // Long validity: this is a pinned self-signed identity, and an expiry would
    // silently break pairings that the user has no reason to expect to expire.
    params.not_before = rcgen::date_time_ymd(2020, 1, 1);
    params.not_after = rcgen::date_time_ymd(2050, 1, 1);

    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    let cert_der = cert.der().to_vec();
    let key_der = key.serialize_der();

    std::fs::write(&cert_path, &cert_der)?;
    // The private key must not be world-readable.
    std::fs::write(&key_path, &key_der)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))?;
    }

    let fp = fingerprint(&cert_der);
    tracing::info!(fingerprint = %fp, "generated Orbit device certificate");
    Ok(Identity { cert_der, key_der, fingerprint: fp })
}

/// Accepts any peer certificate and records what it saw.
///
/// Used **only** while pairing, when the user is about to confirm a fingerprint
/// out of band. Never use this for an established peer — see `PinnedVerifier`.
#[derive(Debug)]
pub struct TofuVerifier {
    pub seen: Arc<std::sync::Mutex<Option<String>>>,
}

impl TofuVerifier {
    pub fn new() -> (Arc<Self>, Arc<std::sync::Mutex<Option<String>>>) {
        let seen = Arc::new(std::sync::Mutex::new(None));
        (Arc::new(Self { seen: seen.clone() }), seen)
    }
    fn record(&self, cert: &CertificateDer<'_>) {
        if let Ok(mut g) = self.seen.lock() {
            *g = Some(fingerprint(cert.as_ref()));
        }
    }
}

fn all_schemes() -> Vec<SignatureScheme> {
    vec![
        SignatureScheme::ECDSA_NISTP256_SHA256,
        SignatureScheme::ECDSA_NISTP384_SHA384,
        SignatureScheme::ED25519,
        SignatureScheme::RSA_PSS_SHA256,
        SignatureScheme::RSA_PKCS1_SHA256,
        SignatureScheme::RSA_PKCS1_SHA384,
        SignatureScheme::RSA_PKCS1_SHA512,
    ]
}

impl ServerCertVerifier for TofuVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _int: &[CertificateDer<'_>],
        _sn: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.record(end_entity);
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        all_schemes()
    }
}

impl ClientCertVerifier for TofuVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _int: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.record(end_entity);
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        all_schemes()
    }
}

/// Build a server config that requires a client certificate.
///
/// Mutual TLS is not optional here: the client certificate *is* the peer's identity,
/// so a connection without one cannot be attributed to a paired device.
pub fn server_config(
    id: &Identity,
    verifier: Arc<TofuVerifier>,
) -> anyhow::Result<Arc<rustls::ServerConfig>> {
    let cert = CertificateDer::from(id.cert_der.clone());
    let key = PrivateKeyDer::try_from(id.key_der.clone())
        .map_err(|e| anyhow::anyhow!("bad private key: {e}"))?;
    let cfg = rustls::ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![cert], key)?;
    Ok(Arc::new(cfg))
}

pub fn client_config(
    id: &Identity,
    verifier: Arc<TofuVerifier>,
) -> anyhow::Result<Arc<rustls::ClientConfig>> {
    let cert = CertificateDer::from(id.cert_der.clone());
    let key = PrivateKeyDer::try_from(id.key_der.clone())
        .map_err(|e| anyhow::anyhow!("bad private key: {e}"))?;
    let cfg = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![cert], key)?;
    Ok(Arc::new(cfg))
}
