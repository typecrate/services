//! Real-TLS handshake tests for the optional `--tls-cert`/`--tls-key` listener.
//!
//! The plain-HTTP suites never touch this path. Here a real `TlsListener` wraps
//! an ephemeral `tokio::net::TcpListener`, `axum::serve` drives the real
//! `app_for` router over it, and a real `reqwest` HTTPS client completes the
//! handshake (the fixture certificate is self-signed, so the test client accepts
//! invalid certificates on purpose). That is the closest unit-level proof that
//! the executable's TLS branch serves the same routes as its HTTP branch.
//!
//! Fixtures live in `tests/fixtures/tls/` and are test-only: the private key is
//! a throwaway generated for this repository, never a deployment secret.

use std::path::PathBuf;
use std::time::Duration;

use reqwest::StatusCode;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use typecrate_services::server::tls::{self, TlsListener, TlsSettings};
use typecrate_services::server::{AppState, app_for};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("tls")
        .join(name)
}

async fn tls_server() -> (String, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let settings = TlsSettings::new(fixture("server-cert.pem"), fixture("server-key.pem"));
    let acceptor = tls::acceptor(&settings).expect("the fixture cert/key load");

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("an ephemeral loopback port is available");
    let local = listener
        .local_addr()
        .expect("the bound listener reports its address");
    let router = tls::with_https_scheme(app_for(
        None,
        AppState::new(
            // The TLS suite never writes data; a scratch root is enough.
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Temp/opencode/services-tls"),
        ),
    ));

    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        axum::serve(TlsListener::new(listener, acceptor), router)
            .with_graceful_shutdown(async move {
                let _ = stopped.await;
            })
            .await
            .expect("the TLS listener stops cleanly");
    });

    (format!("https://{local}"), stop, task)
}

#[tokio::test]
async fn https_listener_completes_a_handshake_and_serves_the_router() {
    let (base, stop, task) = tls_server().await;
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("an HTTPS test client builds");

    let response = client
        .get(format!("{base}/v1/services/health"))
        .send()
        .await
        .expect("the TLS handshake and request complete");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("application/json")
    );

    // The listener stamps the client-facing scheme for the request log and the
    // Comfy redirect tier; a plain HTTP request to this port must not be served
    // as if it were HTTP.
    let plain_url = base.replacen("https://", "http://", 1);
    let plain = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("a plain client builds")
        .get(format!("{plain_url}/v1/services/health"))
        .send()
        .await;
    assert!(
        plain.is_err(),
        "a plain-HTTP request completed against the TLS port"
    );

    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the TLS listener drains promptly")
        .expect("the serve task does not panic");
}

#[test]
fn a_missing_or_wrong_certificate_pair_fails_at_startup() {
    let missing = TlsSettings::new(fixture("does-not-exist.pem"), fixture("server-key.pem"));
    assert!(tls::acceptor(&missing).is_err());

    let swapped = TlsSettings::new(fixture("server-key.pem"), fixture("server-cert.pem"));
    assert!(tls::acceptor(&swapped).is_err());
}
