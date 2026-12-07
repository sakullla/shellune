//! TLS as a transport for the protocol clients: a rustls stream whose trust
//! decision is the user's.
//!
//! Both RDP and VNC wrap their socket with this. The platform trust store decides
//! whether a certificate is already trusted; only an untrusted or changed one
//! becomes a question, and a question that is not answered in time is a refusal.
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{self, Read, Write};
use std::sync::Arc;
use x509_parser::prelude::{FromDer, X509Certificate};

/// A decoded TLS stream over S; reads and writes go through the connection.
pub(crate) type SecureStream<S> = StreamOwned<ClientConnection, S>;

/// During a live session, yield to keyboard and pointer input between socket
/// reads even when a TLS record arrives continuously in small fragments.
pub(crate) fn read_update<S: Read + Write>(
    stream: &mut SecureStream<S>,
    buffer: &mut [u8],
) -> io::Result<usize> {
    match stream.conn.reader().read(buffer) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            stream.conn.complete_io(&mut stream.sock)?;
            stream.conn.reader().read(buffer)
        }
        result => result,
    }
}

/// The verifier reports a refusal with this text, so a session can tell a rejected
/// certificate from a broken handshake.
pub(crate) const CERTIFICATE_REJECTED: &str = "certificate rejected";

/// Asks the host whether to trust a certificate: subject, issuer, fingerprint.
pub(crate) type Ask = dyn Fn(String, String, String) -> bool + Send + Sync;

struct Trust {
    pin: Option<String>,
    platform: rustls_platform_verifier::Verifier,
    ask: Arc<Ask>,
}

impl fmt::Debug for Trust {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Shellune certificate verifier")
    }
}

impl ServerCertVerifier for Trust {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verified = self
            .platform
            .verify_server_cert(end_entity, intermediates, name, ocsp, now);
        match &verified {
            Ok(_) if self.pin.is_none() => return verified,
            Ok(_) | Err(rustls::Error::InvalidCertificate(_)) => {}
            _ => return verified,
        }
        let (_, certificate) = X509Certificate::from_der(end_entity.as_ref()).map_err(|_| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)
        })?;
        let fingerprint = Sha256::digest(end_entity.as_ref())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":");
        if self.pin.as_deref() == Some(&fingerprint)
            || (self.ask)(
                certificate.subject().to_string(),
                certificate.issuer().to_string(),
                fingerprint,
            )
        {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(CERTIFICATE_REJECTED.into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.platform
            .verify_tls12_signature(message, cert, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.platform
            .verify_tls13_signature(message, cert, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.platform.supported_verify_schemes()
    }
}

/// Wraps the socket in TLS and completes the handshake before returning. The
/// server name is the one the user configured, which is also what the certificate
/// is checked against.
pub(crate) fn tls<S: Read + Write>(
    socket: S,
    host: &str,
    pin: Option<String>,
    ask: Arc<Ask>,
) -> io::Result<SecureStream<S>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let trust = Trust {
        pin,
        platform: rustls_platform_verifier::Verifier::new(provider.clone())
            .map_err(io::Error::other)?,
        ask,
    };
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?;
    let config = builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(trust))
        .with_no_client_auth();
    let name = ServerName::try_from(host.to_owned())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid TLS server name"))?;
    let mut stream = StreamOwned::new(
        ClientConnection::new(Arc::new(config), name).map_err(io::Error::other)?,
        socket,
    );
    while stream.conn.is_handshaking() {
        stream.conn.complete_io(&mut stream.sock)?;
    }
    Ok(stream)
}

/// A TLS server for scripted loopback peers in tests.
#[cfg(test)]
pub(crate) mod fixture {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use rustls::{ServerConfig, ServerConnection};
    use std::net::TcpStream;
    use std::sync::Arc;

    /// A self-signed certificate no trust store knows, so a client always asks.
    const CERTIFICATE: &str = "-----BEGIN CERTIFICATE-----
MIIBljCCAT2gAwIBAgIUN7+8Vy2GgEjt5CRef/Btn9gOi0IwCgYIKoZIzj0EAwIw
IDEeMBwGA1UEAwwVU2hlbGx1bmUgdGVzdCBmaXh0dXJlMCAXDTI2MTIwNzE0MDIy
M1oYDzIxMjYxMTEzMTQwMjIzWjAgMR4wHAYDVQQDDBVTaGVsbHVuZSB0ZXN0IGZp
eHR1cmUwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASrlMIaA6eYU4hDD3mTC+Uf
aPyzfKdxKyBkauIHUoGmF2/S/NKv4bSs/fy5mIEjRHlFukOpmG7acWzbSaVHDFCh
o1MwUTAdBgNVHQ4EFgQUFKkG6TFXwzFDou/FsuJ3c9isenwwHwYDVR0jBBgwFoAU
FKkG6TFXwzFDou/FsuJ3c9isenwwDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQD
AgNHADBEAiBauocUHW+LDEFYs8dkZmeFzBeHXY9ug0Vrg4Rp01oJCgIgYLkcGhhM
1x/XWgoSF2NkPscVgcG3lTrbFS+t9C3Ah5c=
-----END CERTIFICATE-----
";
    /// The key of that certificate; it protects nothing outside these tests.
    const KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgBpjo71bDJ89+UiO0
0l53TkXoSFc7f1QM+8hPPRoBwf6hRANCAASrlMIaA6eYU4hDD3mTC+UfaPyzfKdx
KyBkauIHUoGmF2/S/NKv4bSs/fy5mIEjRHlFukOpmG7acWzbSaVHDFCh
-----END PRIVATE KEY-----
";

    /// Runs the server side of a handshake on `socket` until the client finishes
    /// or abandons it, and returns the server name the client sent (SNI).
    pub(crate) fn serve(mut socket: TcpStream) -> Option<String> {
        let certificate = CertificateDer::from_pem_slice(CERTIFICATE.as_bytes()).unwrap();
        let key = PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .unwrap();
        let mut connection = ServerConnection::new(Arc::new(config)).unwrap();
        let mut name = None;
        while connection.is_handshaking() {
            let progress = connection.complete_io(&mut socket);
            if name.is_none() {
                name = connection.server_name().map(str::to_owned);
            }
            if progress.is_err() {
                break;
            }
        }
        name
    }
}
