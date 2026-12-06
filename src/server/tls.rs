//! Optional TLS termination for the native server's listeners.
//!
//! The TypeScript origin has no TLS listener (`start.ts` builds `node:http`
//! servers), and neither did this crate's first native cut: the README's
//! security section says plain HTTP in the clear. That is still the default,
//! because a LAN tool must be able to start with no certificate at all. This
//! module adds the opt-in transport the `HTTPS` page needs: with a certificate
//! and key on the CLI (`--tls-cert`/`--tls-key`) every listener keeps its
//! port but speaks HTTPS instead of HTTP.
//!
//! Three pieces, one job each:
//!
//! * [`acceptor`] loads a PEM certificate chain + private key into a rustls
//!   [`TlsAcceptor`](tokio_rustls::TlsAcceptor). Both files are read once at
//!   startup, so a bad/missing/expired certificate is a startup error rather
//!   than a stream of failed handshakes after the banner claimed success.
//! * [`TlsListener`] wraps a bound `tokio::net::TcpListener` and implements
//!   axum's [`Listener`] trait, so `axum::serve` sees an ordinary listener whose
//!   `Io` type is `TlsStream<TcpStream>`. A failed handshake drops that one
//!   connection and keeps accepting; it is never allowed to stop the process.
//! * [`with_https_scheme`] stamps `X-Forwarded-Proto: https` on every request.
//!   TLS is terminated here, so an origin-form request has no scheme in its URI;
//!   the request log and the Comfy 307 tier would otherwise rebuild an
//!   `http://` URL and downgrade the hop. Stamping the same header a reverse
//!   proxy would send keeps one rule for both deployments (see
//!   `typecrate_comfy::transport::forwarded_scheme`).
//!
//! # Certificates
//!
//! A public CA cannot issue for a private address such as `192.168.50.109`, so
//! an operator serves this on the LAN with a locally trusted certificate
//! (`mkcert 192.168.50.109` writes both files and installs the root CA) or
//! terminates TLS at a reverse proxy/tunnel with a public name. Either way the
//! browser must trust the certificate before the dashboard's HTTPS page can
//! call the listener; that trust store is a machine/network deployment decision,
//! not something this process can install.
//!
//! `X-Forwarded-Proto` is stamped unconditionally on a TLS listener (overwriting
//! any client-supplied value), because the connection itself is the authority
//! there. A plain listener keeps any header the front proxy sent.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::serve::Listener;
use rustls::ServerConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

/// The certificate-chain and private-key paths supplied to the executable.
///
/// Both are required together (the binary rejects one without the other before
/// binding); this type only carries the pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsSettings {
    /// PEM file holding the leaf certificate first, then any intermediates.
    pub certificate: PathBuf,
    /// PEM file holding one private key (PKCS#8, PKCS#1 or SEC1).
    pub private_key: PathBuf,
}

impl TlsSettings {
    /// A certificate/key pair to serve.
    pub fn new(certificate: impl Into<PathBuf>, private_key: impl Into<PathBuf>) -> Self {
        Self {
            certificate: certificate.into(),
            private_key: private_key.into(),
        }
    }
}

/// Load a PEM certificate chain + private key into a rustls acceptor.
///
/// Startup-time by design: every failure names the file it came from, so an
/// operator with a typo, an encrypted key or a missing intermediate sees one
/// actionable line instead of a listener that accepts TCP and then drops every
/// handshake.
pub fn acceptor(settings: &TlsSettings) -> io::Result<TlsAcceptor> {
    // This crate builds rustls with the `ring` provider. Installing it explicitly
    // keeps `ServerConfig::builder()` deterministic if a future dependency also
    // enables another provider feature (rustls' process-default resolution panics
    // when both are compiled in and no provider was installed).
    let _ = rustls::crypto::ring::default_provider().install_default();

    let certificates = CertificateDer::pem_file_iter(&settings.certificate)
        .map_err(|error| pem_error("certificate", &settings.certificate, error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| pem_error("certificate", &settings.certificate, error))?;
    if certificates.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "TLS certificate {} contains no certificates",
                settings.certificate.display()
            ),
        ));
    }

    let private_key = PrivateKeyDer::from_pem_file(&settings.private_key)
        .map_err(|error| pem_error("private key", &settings.private_key, error))?;

    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certificates, private_key)
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "TLS certificate {} / key {} are not a usable pair: {error}",
                    settings.certificate.display(),
                    settings.private_key.display()
                ),
            )
        })?;

    Ok(TlsAcceptor::from(Arc::new(config)))
}

fn pem_error(kind: &str, path: &std::path::Path, error: rustls_pki_types::pem::Error) -> io::Error {
    let message = format!("could not read the TLS {kind} {}: {error}", path.display());
    // `pem::Error::Io` already carries the OS kind; everything else is a bad
    // document and is reported as InvalidData.
    match error {
        rustls_pki_types::pem::Error::Io(error) => {
            io::Error::new(error.kind(), format!("{message} ({error})"))
        }
        _ => io::Error::new(io::ErrorKind::InvalidData, message),
    }
}

/// A bound TCP listener whose accepted streams have completed a TLS handshake.
///
/// The `Listener` impl is the whole hand-off to `axum::serve`: a connection
/// that fails the handshake is dropped and the accept loop continues, so a
/// scanner or a client that speaks plain HTTP to the TLS port cannot take the
/// server down. `local_addr` reports the TCP address, exactly like the plain
/// listener, which is what the banner and tests read.
pub struct TlsListener {
    listener: TcpListener,
    acceptor: TlsAcceptor,
}

impl TlsListener {
    /// Wrap an already-bound listener. Binding is the caller's job so the
    /// process can resolve ephemeral ports and fail before any router exists,
    /// exactly as it does for HTTP.
    pub fn new(listener: TcpListener, acceptor: TlsAcceptor) -> Self {
        Self { listener, acceptor }
    }

    /// The underlying TCP listener, for diagnostics/tests.
    pub fn tcp_listener(&self) -> &TcpListener {
        &self.listener
    }
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, address) = match self.listener.accept().await {
                Ok(accepted) => accepted,
                // The plain `TcpListener` impl retries accept errors; mirror
                // that (a transient EMFILE/ECONNABORTED must not stop serving).
                Err(_) => continue,
            };
            match self.acceptor.accept(stream).await {
                Ok(stream) => return (stream, address),
                Err(error) => {
                    tracing::debug!(%address, %error, "TLS handshake failed");
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// Stamp `X-Forwarded-Proto: https` on every request reaching `router`.
///
/// This is the in-process equivalent of the header an external TLS proxy sends.
/// It overwrites a client-supplied value because a direct TLS listener is the
/// authority for its own connections. Must be the OUTERMOST layer so the header
/// is present for the request-log layer and for every handler (the Comfy bridge
/// forwards it to `typecrate_comfy::service::dispatch`, whose own extension
/// clearing does not touch headers).
pub fn with_https_scheme(router: Router) -> Router {
    router.layer(middleware::from_fn(stamp_https_scheme))
}

async fn stamp_https_scheme(mut request: Request, next: Next) -> Response {
    request.headers_mut().insert(
        header::HeaderName::from_static("x-forwarded-proto"),
        HeaderValue::from_static("https"),
    );
    next.run(request).await
}
