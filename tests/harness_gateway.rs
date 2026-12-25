//! The `/v1/harness` mount, proven THROUGH the services gateway (T6).
//!
//! Every request here goes over a real TCP socket to a real `axum::serve` of
//! `typecrate_services::server::app(state)` - the router `src/bin/server.rs` serves on its DEFAULT
//! listener for the unported generic Harness rows. The chat rows and facade are served by
//! `app_for(Some(5182), ..)` on the independent chat listener - so what is under test is the BRIDGE,
//! not a re-run of the harness's own suite:
//!
//!   * the discovered route module (`packages/typecrate/harness/endpoint/harness/harness-route.rs`)
//!     is mounted on the gateway's `/v1/harness` prefix and hands the request to
//!     `typecrate_harness::api` with `AppState::database_root` as the harness runtime root, so the
//!     service document, `health`, the paged collections, the tool catalogue and the config read all
//!     answer exactly as they do on the standalone `typecrate-harness-server`;
//!   * matchit resolves the STATIC `/v1/harness/stream` ahead of the `/v1/harness/{*rest}`
//!     catch-all - the two handlers answer a wrong verb with two different sentences, so a single
//!     status code cannot hide a precedence regression (see
//!     `the_static_stream_route_is_the_one_the_router_picks`);
//!   * the `harness.v1` WebSocket upgrade completes THROUGH the new gateway layer (`from_fn`
//!     middleware plus a `DefaultBodyLimit`), the `welcome` frame arrives, and a `subscribe` on a
//!     session created over REST is answered with `subscription_state` quoting the SAME epoch the
//!     REST responses quote. Any browser Origin is admitted: the stream's retired origin gate is not
//!     replaced by the CORS layer, which decorates rather than refuses;
//!   * the gateway's own additions behave: a CORS preflight is answered with a header-only `204`
//!     before routing (the `@underload/service` policy extended with
//!     `Access-Control-Expose-Headers: *`, the validated `Access-Control-Request-Method`/`Headers`
//!     echo that keeps `authorization` explicit, and `Access-Control-Allow-Private-Network: true`,
//!     never credentials), while a bare `OPTIONS` is still routed;
//!   * body admission is UNLIMITED on this listener: `DefaultBodyLimit::disable()` means a
//!     multi-megabyte extractor body and a >16 MiB submit both reach their handlers, and the
//!     harness's own 1 MiB / 16 MiB refusal caps were retired with the same wave, so neither path
//!     answers a transport 413. Domain refusals (invalid payload, unknown session, unknown harness)
//!     are still the answers, and the body test below pins them exactly.
//!
//! One fixture per test, under the repository-root `Temp/typecrate-harness/gateway/<pid>-<test>/`
//! (AGENTS.md: scratch lives in `Temp/`, never the OS temp), removed in `Drop`. The root is unique
//! per test on purpose: the harness caches one runtime per database root for the life of the
//! process (`packages/typecrate/harness/src/runtime.rs`), so two tests sharing a directory would
//! silently share sessions, revisions and the epoch, and an assertion about a FRESH store (`limit:
//! 0`, `revision: 0`) would depend on test order. The `<pid>` prefix additionally separates
//! concurrent `cargo test` processes.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::SinkExt;
use futures_util::StreamExt;
use reqwest::StatusCode;
use reqwest::header::ACCESS_CONTROL_ALLOW_CREDENTIALS;
use reqwest::header::ACCESS_CONTROL_ALLOW_HEADERS;
use reqwest::header::ACCESS_CONTROL_ALLOW_METHODS;
use reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN;
use reqwest::header::ACCESS_CONTROL_EXPOSE_HEADERS;
use reqwest::header::ACCESS_CONTROL_REQUEST_HEADERS;
use reqwest::header::HeaderMap;
use reqwest::header::HeaderName;
use reqwest::header::ORIGIN;
use serde_json::Value as JsonValue;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use typecrate_harness::runtime::{self, RuntimeRoot};
use typecrate_services::server::{
    AppState, CHAT_SERVICE_PORT, app_for_bound, normalize_lexically,
};

/// How long a frame or a shutdown may take before this test calls it hung. Everything here is
/// in-process and local: sub-millisecond is the real answer, so 5s only catches a hang.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// `contract::HARNESS_EPOCH_HEADER`, restated as a literal: this test is the CLIENT's view, and a
/// client is written against the wire name, not against a Rust constant it also owns.
const EPOCH_HEADER: HeaderName = HeaderName::from_static("x-harness-epoch");

/// The subprotocol both halves of the handshake name. Offered by the client here and echoed by the
/// mount (`stream::upgrade` -> `upgrade.protocols([harness.v1])`); a client that gets no echo has
/// not been accepted into `harness.v1`, whatever the status line says.
const SUBPROTOCOL_HEADER: HeaderName = HeaderName::from_static("sec-websocket-protocol");

/// The header that makes an `OPTIONS` a CORS preflight: `src/server/mod.rs::is_cors_preflight`
/// refuses to short-circuit without it, and this file asserts both directions.
const REQUEST_METHOD_HEADER: HeaderName = HeaderName::from_static("access-control-request-method");

/// Chrome's Private Network Access request header (the pair of the allow header below).
const REQUEST_PRIVATE_NETWORK_HEADER: HeaderName =
    HeaderName::from_static("access-control-request-private-network");

/// The PNA header the gateway publishes (`src/server/mod.rs`), the one Chrome requires on a
/// private-network preflight and the reason the harness playground can talk to this host at all.
const PRIVATE_NETWORK_ALLOW_HEADER: HeaderName =
    HeaderName::from_static("access-control-allow-private-network");

/// `contract::SERVICE_NAME` - the published service name, which is deliberately NOT the crate name.
const SERVICE_NAME: &str = "noobscript-harness";

/// The gateway's RETIRED `DefaultBodyLimit::max` figure: axum's former 1 MiB extractor cap. The
/// size is kept only as the threshold a body must EXCEED to prove the layer is now `disable()`.
const RETIRED_GATEWAY_BODY_CAP: usize = 1024 * 1024;

/// `contract::MAX_SUBMIT_BODY_BYTES` before the unrestricted-admission wave: the 16 MiB cap
/// `POST /v1/harness/sessions/{id}/tasks` used to answer 413 with. A body larger than this proves
/// the cap is retired - the request now reaches the domain (which may still refuse it on its own
/// terms, e.g. an unknown session).
const RETIRED_SUBMIT_BODY_CAP: usize = 16 * 1024 * 1024;

/// The stream mount's own 405 sentence (`src/stream/mod.rs`, `gate::METHOD`). The REST dispatcher
/// would answer the same request with `Use GET for /v1/harness/stream.`, so this literal is what
/// proves the ROUTER picked the stream handler - i.e. the static route beat the catch-all.
const STREAM_METHOD_SENTENCE: &str = "The stream upgrade is a GET.";

/// The harness's non-upgrade 400 (`api.ts:3911`, kept verbatim in `src/stream/mod.rs`).
const STREAM_UPGRADE_SENTENCE: &str = "GET /stream expects a WebSocket upgrade (Sec-WebSocket-Key/Version) for the harness.v1 subprotocol.";

/// The three rows the route file declares, verbatim, in registration order: the scan-root-relative
/// path `packages/typecrate/harness/endpoint/harness/harness-route.rs` sorts before every
/// `packages/typecrate/services/examples/...` route file, so these three are the FIRST rows of
/// `GET /v1/services/routes`. Pinned here as (method, path, summary) - `tests/server_http.rs` pins
/// the same triples inside the whole table (thirty-four rows there, because the `health` sample also
/// declares itself on port 8010, chat declares the same three Harness paths on 5182, and the two
/// facade paths share that listener). The generic group has no port; the chat groups select the
/// child `chat` root.
const HARNESS_ROWS: [(&str, &str, &str); 3] = [
    ("ANY", "/v1/harness", "Underload harness service document"),
    (
        "ANY",
        "/v1/harness/stream",
        "Underload harness realtime stream (harness.v1 WebSocket)",
    ),
    (
        "ANY",
        "/v1/harness/{*rest}",
        "Underload harness API resources",
    ),
];

const CHAT_HARNESS_ROWS: [(&str, &str, &str); 3] = [
    ("ANY", "/v1/harness", "Chat Harness service document on port 5182"),
    (
        "ANY",
        "/v1/harness/stream",
        "Chat Harness realtime stream on port 5182 (harness.v1 WebSocket)",
    ),
    (
        "ANY",
        "/v1/harness/{*rest}",
        "Chat Harness API resources on port 5182",
    ),
];

const CHAT_ASSISTANT_ROWS: [(&str, &str, &str); 2] = [
    (
        "ANY",
        "/v1/chat-assistant",
        "Chat assistant service document on port 5182",
    ),
    (
        "ANY",
        "/v1/chat-assistant/{*rest}",
        "Chat assistant API resources on port 5182",
    ),
];

/// A private, writable data root for one test - the harness runtime creates its own folders below
/// it on the first request, exactly as it does on the standalone listener.
struct HarnessRoot {
    root: PathBuf,
}

impl HarnessRoot {
    /// `<repo>/Temp/typecrate-harness/gateway/<pid>-<test>`, freshly created.
    fn new(test_name: &str) -> Self {
        // <repo>/packages/typecrate/services -> ../../../ == repository root, then the scratch
        // tree this stage owns (AGENTS.md).
        let root = normalize_lexically(&Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../../Temp/typecrate-harness/gateway/{}-{test_name}",
            std::process::id()
        )));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)
            .unwrap_or_else(|err| panic!("could not create `{}`: {err}", root.display()));

        Self { root }
    }

    /// The state handed to `app()`: the harness bridge reads exactly this field and passes it to
    /// `api::handle_request` as the runtime root.
    fn state(&self) -> AppState {
        AppState::new(self.root.clone())
    }

    /// Every folder directly below the data root, sorted: the proof of WHICH root the runtime
    /// mounted through the gateway, since the harness creates its own folder on the first write.
    fn path(&self) -> &Path {
        &self.root
    }

    /// Every folder directly below the data root, sorted: the proof that the gateway mount
    /// really created the store rather than answering from a different root.
    fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.root)
            .unwrap_or_else(|err| panic!("could not read `{}`: {err}", self.root.display()))
            .map(|entry| {
                entry
                    .expect("the data root yields readable entries")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for HarnessRoot {
    fn drop(&mut self) {
        // Best effort: disposable scratch state under the repository-root `Temp/`.
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The library router on an ephemeral loopback port: the same `app()` the binary serves.
struct TestServer {
    base_url: String,
    shutdown: oneshot::Sender<()>,
    handle: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start(state: AppState) -> Self {
        Self::start_for(None, state).await
    }

    /// Starts the same generated router the executable uses, optionally selecting a declared port.
    async fn start_for(port: Option<u16>, state: AppState) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("an ephemeral loopback port is available");
        let local = listener
            .local_addr()
            .expect("the bound listener reports its address");

        let (sender, receiver) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app_for_bound(port, state, local.port()))
                .with_graceful_shutdown(async move {
                    let _ = receiver.await;
                })
                .await
                .expect("serve returns Ok once it has shut down gracefully");
        });

        Self {
            base_url: format!("http://{local}"),
            shutdown: sender,
            handle,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    /// The actual ephemeral socket port, used to pin facade health identity.
    fn port(&self) -> u16 {
        self.base_url
            .rsplit_once(':')
            .expect("the loopback URL has a port")
            .1
            .parse()
            .expect("the bound port is numeric")
    }

    /// The same address as a `ws://` target, for the `harness.v1` handshake. The authority is the
    /// only part that changes scheme: the path is the router's own, so the upgrade is aimed at the
    /// exact mount the REST calls use.
    fn ws_url(&self, path: &str) -> String {
        format!("ws://{}{path}", self.base_url.trim_start_matches("http://"))
    }

    async fn shutdown(self) {
        let Self {
            shutdown: sender,
            handle,
            ..
        } = self;
        let _ = sender.send(());
        tokio::time::timeout(READ_TIMEOUT, handle)
            .await
            .expect("graceful shutdown finishes promptly")
            .expect("the serve task does not panic");
    }
}

/// No pooled connections: each request is its own socket, so a keep-alive can never be mistaken
/// for a live server, and a large upload cannot be reused across assertions.
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .pool_idle_timeout(Duration::ZERO)
        .build()
        .expect("a default client with no TLS backend builds for http://")
}

/// One HTTP answer, fully read: status, the exact header map, the raw body text, and that text
/// parsed as JSON when it IS JSON.
///
/// The parse is deliberately lenient (`Null` for anything that is not JSON), because one answer
/// under test is not JSON by design: the gateway's `204` preflight has no body at all (pinned by
/// the exact empty `text`). Every harness response is additionally pinned through `body`, so a body
/// that stopped being the contract's JSON still fails an assertion - it is just a clearer failure
/// when the raw text is what changed.
struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: JsonValue,
    text: String,
}

impl Reply {
    async fn read(response: reqwest::Response) -> Self {
        let status = response.status();
        let headers = response.headers().clone();
        let text = response.text().await.expect("the body is readable");
        let body = serde_json::from_str(&text).unwrap_or(JsonValue::Null);

        Self {
            status,
            headers,
            body,
            text,
        }
    }

    async fn send(request: reqwest::RequestBuilder) -> Self {
        Self::read(
            request
                .send()
                .await
                .unwrap_or_else(|err| panic!("the request completes: {err}")),
        )
        .await
    }

    fn header(&self, name: &HeaderName) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    }

    /// The epoch this answer quotes; every harness JSON response carries it.
    fn epoch(&self) -> String {
        self.header(&EPOCH_HEADER)
            .expect("X-Harness-Epoch on every harness response")
    }

    /// `/error/message`, which is the single error envelope the contract publishes.
    fn message(&self) -> String {
        self.body
            .pointer("/error/message")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned()
    }
}

/// `GET /v1/harness` and its epoch - the value the stream's 101 and every frame must quote back.
async fn boot(server: &TestServer) -> (Reply, String) {
    let reply = Reply::send(client().get(server.url("/v1/harness"))).await;
    // Read the epoch BEFORE the tuple moves `reply`; every later assertion in these tests quotes
    // this one value, so REST, the 101 and the frames are compared against a single truth.
    let epoch = reply.epoch();

    (reply, epoch)
}

/// `POST /v1/harness/sessions` with the minimum body the contract accepts, and the id it created.
///
/// No `settings` block on purpose: the deployment defaults (`GET /v1/harness/config`) are what make
/// a bare create legal, and passing credentials here would hide a gateway bug behind a mock.
async fn create_session(server: &TestServer) -> String {
    let reply = Reply::send(
        client()
            .post(server.url("/v1/harness/sessions"))
            .json(&json!({ "harness": "instruct" })),
    )
    .await;

    assert_eq!(
        reply.status,
        StatusCode::CREATED,
        "a bare `instruct` session creates through the gateway: {}",
        reply.text
    );

    reply
        .body
        .pointer("/session/id")
        .and_then(JsonValue::as_str)
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| panic!("the created session names its id: {}", reply.text))
        .to_owned()
}

/// One WS client: the socket plus the handshake response, and the frame reader that skips the
/// heartbeats the protocol may interleave at any point.
struct Stream {
    socket: WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    status: StatusCode,
    headers: HeaderMap,
}

impl Stream {
    /// Completes the `harness.v1` handshake against the gateway router.
    ///
    /// `origin` is sent verbatim when `Some`: the retired browser-origin gate is what this argument
    /// exists to disprove, so an arbitrary (or `null`) origin must still produce a 101.
    async fn connect(server: &TestServer, subprotocol: Option<&str>, origin: Option<&str>) -> Self {
        let mut request = server
            .ws_url("/v1/harness/stream")
            .into_client_request()
            .expect("the stream URL is a valid client request");

        match subprotocol {
            Some(protocol) => {
                request.headers_mut().insert(
                    SUBPROTOCOL_HEADER,
                    protocol
                        .parse()
                        .unwrap_or_else(|err| panic!("an ASCII subprotocol: {err}")),
                );
            }
            None => {
                request.headers_mut().remove(SUBPROTOCOL_HEADER);
            }
        }

        match origin {
            Some(origin) => {
                request.headers_mut().insert(
                    reqwest::header::ORIGIN,
                    origin
                        .parse()
                        .unwrap_or_else(|err| panic!("an ASCII origin: {err}")),
                );
            }
            None => {
                request.headers_mut().remove(reqwest::header::ORIGIN);
            }
        }

        let (socket, response) = tokio::time::timeout(READ_TIMEOUT, connect_async(request))
            .await
            .expect("the handshake completes")
            .unwrap_or_else(|err| panic!("the upgrade is accepted: {err:?}"));

        Self {
            socket,
            status: response.status(),
            headers: response.headers().clone(),
        }
    }

    async fn send(&mut self, frame: JsonValue) {
        let text = serde_json::to_string(&frame).expect("a frame serialises");

        tokio::time::timeout(READ_TIMEOUT, self.socket.send(WsMessage::Text(text.into())))
            .await
            .expect("the frame is written")
            .expect("the socket accepts the frame");
    }

    /// The next frame whose `type` is `expected`; only a `heartbeat` may take its slot.
    async fn expect_frame(&mut self, expected: &str) -> JsonValue {
        loop {
            let message = tokio::time::timeout(READ_TIMEOUT, self.socket.next())
                .await
                .expect("a frame arrives")
                .expect("the stream yields a message")
                .expect("the socket is readable");

            match message {
                WsMessage::Text(text) => {
                    let frame: JsonValue = serde_json::from_str(text.as_str())
                        .unwrap_or_else(|err| panic!("a JSON text frame, got `{text}`: {err}"));

                    if frame["type"] == json!(expected) {
                        return frame;
                    }

                    assert_eq!(
                        frame["type"],
                        json!("heartbeat"),
                        "only a `heartbeat` may interleave a `{expected}` frame, got: {frame}"
                    );
                }
                other => panic!("an unexpected websocket frame: {other:?}"),
            }
        }
    }
}

/// The transport's wildcard CORS set, asserted as exact values on any NON-preflight response,
/// because the layer is the transport's promise and no route is allowed to answer without it.
///
/// Five headers, all exact: `Allow-Origin`/`Allow-Methods`/`Allow-Headers`/`Expose-Headers` are the
/// wildcard, and PNA is `true`. `Allow-Credentials` must be ABSENT: a `*` origin and credentialed
/// requests cannot be combined by Fetch, and this host has no authentication to protect. `Origin`
/// is never read, so every value (including a sandboxed document's `null`) gets this same set.
fn assert_wildcard_cors(headers: &HeaderMap) {
    for name in [
        ACCESS_CONTROL_ALLOW_ORIGIN,
        ACCESS_CONTROL_ALLOW_METHODS,
        ACCESS_CONTROL_ALLOW_HEADERS,
    ] {
        assert_eq!(
            headers.get(&name).and_then(|value| value.to_str().ok()),
            Some("*"),
            "{name} must be the wildcard the gateway publishes"
        );
    }
    assert_eq!(
        headers
            .get(ACCESS_CONTROL_EXPOSE_HEADERS)
            .and_then(|value| value.to_str().ok()),
        Some(typecrate_harness::server::HARNESS_EXPOSE_HEADERS)
    );
    assert_eq!(
        headers
            .get(&PRIVATE_NETWORK_ALLOW_HEADER)
            .and_then(|value| value.to_str().ok()),
        Some("true"),
        "a response without the private-network allowance breaks every LAN client"
    );
    assert_eq!(
        headers
            .get(ACCESS_CONTROL_ALLOW_CREDENTIALS)
            .and_then(|value| value.to_str().ok()),
        None,
        "credentials must never be advertised next to a wildcard origin"
    );
}

/// The five members of one harness page body, pinned exactly except for `observed_at` (the server
/// clock) - which is why `revision`/`limit`/`next_cursor`/`items` are still exact here.
fn assert_page(reply: &Reply, items: usize, revision: u64) {
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "a page is a 200: {}",
        reply.text
    );
    assert_eq!(reply.body["items"].as_array().map(Vec::len), Some(items));
    assert_eq!(
        reply.body["limit"],
        json!(items),
        "`limit` echoes the EFFECTIVE page size: {}",
        reply.text
    );
    assert_eq!(reply.body["next_cursor"], JsonValue::Null);
    assert_eq!(reply.body["revision"], json!(revision));
    assert!(reply.body["observed_at"].is_u64(), "a millisecond stamp");
}

// ---------------------------------------------------------------------------
// 1 - the service document
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_service_document_answers_on_the_gateway_router() {
    let root = HarnessRoot::new("service-document");
    let server = TestServer::start(root.state()).await;

    let (reply, epoch) = boot(&server).await;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    // The harness owns this content type (it writes the response itself, not axum's `Json`), so
    // the charset is part of the answer the gateway forwards unchanged.
    assert_eq!(
        reply
            .header(&HeaderName::from_static("content-type"))
            .as_deref(),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(reply.body["service"], json!(SERVICE_NAME));
    assert_eq!(reply.body["api_version"], json!("v1"));
    // The mount the gateway actually answers on, echoed back as the contract's `api_root`: a
    // client boots from this value, so a router that mounted the bridge elsewhere would show here.
    assert_eq!(reply.body["api_root"], json!("/v1/harness"));
    assert_eq!(reply.body["epoch"], json!(epoch));
    assert_eq!(
        reply.body["links"]["stream"],
        json!("/v1/harness/stream"),
        "the advertised stream link is the path this router really serves"
    );
    assert_eq!(
        reply.body["capabilities"]["websocket_stream"],
        json!(true),
        "the stream capability is what the 101 below depends on"
    );
    assert_wildcard_cors(&reply.headers);

    // The root is a BOUNDARY, not a document root: a pure read creates nothing below it (the same
    // policy `src/server/mod.rs` states for `AppState::database_root`, which the harness honours -
    // the folder appears with the first WRITE, asserted in the create test below). A read-only boot
    // therefore cannot be mistaken for one that inherited the standalone server's layout.
    assert_eq!(
        root.entries(),
        Vec::<String>::new(),
        "a read-only boot leaves the configured data root untouched"
    );

    server.shutdown().await;
}

// ---------------------------------------------------------------------------
// 2 - the reads and the one write
// ---------------------------------------------------------------------------

#[tokio::test]
async fn health_the_empty_page_a_created_session_and_the_catalogue_reads_answer_through_the_gateway()
 {
    let root = HarnessRoot::new("reads-and-write");
    let server = TestServer::start(root.state()).await;
    let http = client();

    let (_, epoch) = boot(&server).await;

    // `health` is the smallest whole-body assertion available: three keys, a fresh store, and the
    // same epoch the boot document quoted.
    let health = Reply::send(http.get(server.url("/v1/harness/health"))).await;
    assert_eq!(health.status, StatusCode::OK, "{}", health.text);
    assert_eq!(
        health.body,
        json!({"ok": true, "sessions": 0, "epoch": epoch})
    );

    // A fresh collection is an empty page: `limit` is the EFFECTIVE size (0), the cursor is null
    // and the collection revision has never been bumped.
    let empty = Reply::send(http.get(server.url("/v1/harness/sessions"))).await;
    assert_page(&empty, 0, 0);

    // The write: the shipped `instruct` harness plus nothing else, which the deployment defaults
    // (base_url/model) are enough to create.
    let id = create_session(&server).await;

    let created = Reply::send(http.get(server.url(&format!("/v1/harness/sessions/{id}")))).await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.text);
    assert_eq!(created.body["session"]["id"], json!(id));
    assert_eq!(created.body["session"]["harness"], json!("instruct"));

    // And the page lists it: one item, effective size 1, and the collection counter at 1 because
    // exactly one write has landed.
    let listed = Reply::send(http.get(server.url("/v1/harness/sessions"))).await;
    assert_page(&listed, 1, 1);
    assert_eq!(listed.body["items"][0]["id"], json!(id));

    // The write is also what makes the harness create its own folder BELOW the configured root:
    // `<root>/harness/index.json` (`persistence::HARNESS_DATABASE_DIR` + `HARNESS_INDEX_FILE` -
    // the v2 shard layout writes the index header and the session shards, and never the v1
    // single-file `state.json`), i.e. the data landed on the path the gateway's `AppState`
    // carries, not on the harness package's own root.
    assert_eq!(
        root.entries(),
        vec!["harness".to_owned()],
        "the first writer creates its folder below the root, and nothing else"
    );
    assert!(
        root.path().join("harness").join("index.json").is_file(),
        "the durable document is below the root the state carries"
    );

    // The tool catalogue: the shipped registry's 43 LISTED rows - 48 rows exist in
    // `tools/catalogue.rs` (`catalogue::ENTRIES: [Entry; 48]`), and the five the manifest marks
    // `listed: false` (`catalogue::UNLISTED: [&str; 5]`) are withheld from the server listing, so
    // they must not appear here. The figure is the one the harness crate pins for its OWN listener
    // (`../harness/tests/http_host.rs`, "48 generated rows minus the five `listed: false` rows
    // this table carries"), because this gateway serves that crate's catalogue rather than a copy
    // of it. R9's `userPress` and `userAttach` rows are the two intentional additions from the
    // previous 41-row catalogue; the six browser rows are `screenshot`, `browser`, `userClick`,
    // `userType`, `userPress`, and `userAttach`.
    // The contract's own `timeNow` is among the 43. The DEFAULT page is 25 of those 43
    // (`contract::PAGE_LIMIT_DEFAULT`), which is why this read asks for the maximum page - a
    // gateway bug that dropped the query string would show up here as 25 rows and a cursor.
    let tools = Reply::send(http.get(server.url("/v1/harness/tools?limit=100"))).await;
    assert_eq!(tools.status, StatusCode::OK, "{}", tools.text);
    let names: Vec<&str> = tools.body["items"]
        .as_array()
        .expect("a tool page carries an items array")
        .iter()
        .map(|row| row["name"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        names.len(),
        43,
        "the whole LISTED shipped catalogue is reachable through the gateway"
    );
    assert_eq!(
        tools.body["limit"],
        json!(43),
        "`limit` echoes the EFFECTIVE size"
    );
    assert_eq!(
        tools.body["next_cursor"],
        JsonValue::Null,
        "the maximum page holds the whole registry"
    );
    assert!(
        names.contains(&"timeNow"),
        "`timeNow` is a shipped tool and must be reachable through the gateway: {names:?}"
    );
    // The listing rule (`catalogue::is_listed`): these five exist in the registry for the session
    // toolbox and the execution dispatch, but the server never advertises them.
    for withheld in ["toolCancel", "threadDelete", "threadSend", "threadRead", "threadList"] {
        assert!(
            !names.contains(&withheld),
            "`{withheld}` is `listed: false` and must not be advertised by /tools: {names:?}"
        );
    }

    // The config read: the key-free defaults document, on its untouched revision 0.
    let config = Reply::send(http.get(server.url("/v1/harness/config"))).await;
    assert_eq!(config.status, StatusCode::OK, "{}", config.text);
    assert_eq!(
        config.body["revision"],
        json!(0),
        "a read never bumps the config counter"
    );
    assert!(
        config.body["defaults"].is_object(),
        "the defaults block is what makes the bare create legal: {}",
        config.text
    );

    // A path the mount does not own is still the DISPATCHER's 404, naming the canonical root -
    // i.e. the catch-all hands over, it does not swallow.
    let missing = Reply::send(http.get(server.url("/v1/harness/nothing-here"))).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.text);
    assert_eq!(
        missing.message(),
        "Unknown API route: GET /v1/harness/nothing-here"
    );

    server.shutdown().await;
}

// ---------------------------------------------------------------------------
// 3 - the stream mount
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_harness_v1_upgrade_completes_through_the_gateway_layer() {
    let root = HarnessRoot::new("stream-handshake");
    let server = TestServer::start(root.state()).await;
    let (_, epoch) = boot(&server).await;
    let session_id = create_session(&server).await;

    // An arbitrary browser Origin on the upgrade: the retired origin gate used to refuse this, and
    // the wildcard CORS layer is decoration, not a replacement gate - the 101 below is the proof.
    let mut stream =
        Stream::connect(&server, Some("harness.v1"), Some("http://example.invalid")).await;

    // The 101 survives the `from_fn` layer: the middleware only touches response headers, and the
    // handover travels in the REQUEST's extensions.
    assert_eq!(stream.status, StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(
        stream
            .headers
            .get(SUBPROTOCOL_HEADER)
            .and_then(|value| value.to_str().ok()),
        Some("harness.v1"),
        "the offered subprotocol must be echoed, or the client's socket is not `harness.v1`"
    );
    assert_eq!(
        stream
            .headers
            .get(&EPOCH_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
        Some(epoch.clone()),
        "the 101 quotes the SAME epoch as the REST responses on this root"
    );
    assert_wildcard_cors(&stream.headers);

    // First frame is always `welcome`, and it names the protocol and the epoch.
    let welcome = stream.expect_frame("welcome").await;
    assert_eq!(welcome["type"], json!("welcome"));
    assert_eq!(welcome["protocol"], json!("harness.v1"));
    assert_eq!(welcome["epoch"], json!(epoch));
    // The whole limits block, exactly: the three admission values the unrestricted-admission wave
    // retired publish `UNBOUNDED_LIMIT` (9_007_199_254_740_991, contract.rs:70) rather than a
    // number the server no longer enforces, while every liveness/replay/backpressure number keeps
    // the value it really enforces (contract::ws_stream_limits).
    assert_eq!(
        welcome["limits"],
        json!({
            "subscriptions_per_connection": 9_007_199_254_740_991_u64,
            "ops_per_update_frame": 32,
            "delta_chars_per_append_op": 2_000,
            "events_per_update_frame": 16,
            "ids_per_invalidation_frame": 64,
            "max_client_frame_bytes": 9_007_199_254_740_991_u64,
            "max_server_frame_bytes": 65_536,
            "client_messages_per_second": 9_007_199_254_740_991_u64,
            "heartbeat_interval_ms": 15_000,
            "heartbeat_timeout_intervals": 3,
            "heartbeat_timeout_close_code": 4_408,
            "replay_frames": 512,
            "replay_seconds": 60,
            "send_queue_frames": 256,
            "send_queue_bytes": 1_048_576,
            "sustained_stall_ms": 10_000,
            "ack_timeout_ms": 5_000,
            "revision_records_per_state": 21,
        }),
        "no subscription/frame/message-rate cap is advertised any more: {welcome}"
    );

    // A session scope, subscribed through the gateway, reconciles against the same epoch.
    stream
        .send(json!({
            "type": "subscribe",
            "subscription_id": "gateway-1",
            "scope": "session",
            "session_id": session_id,
        }))
        .await;

    let state = stream.expect_frame("subscription_state").await;
    assert_eq!(state["type"], json!("subscription_state"));
    assert_eq!(state["subscription_id"], json!("gateway-1"));
    assert_eq!(state["scope"], json!("session"));
    assert_eq!(state["epoch"], json!(epoch));
    let publishes: Vec<&str> = state["publishes"]
        .as_array()
        .expect("a subscription states what it publishes")
        .iter()
        .map(|kind| kind.as_str().unwrap_or_default())
        .collect();
    assert!(
        publishes.contains(&"session.updated"),
        "the `session` scope publishes session updates: {publishes:?}"
    );
    assert!(
        state["revisions"].is_array(),
        "the baseline revisions are the reconciliation anchor: {state}"
    );

    server.shutdown().await;
}

/// The stream mount's retired browser-origin gate, proven from the client side: a sandboxed
/// document's opaque `null` origin and an arbitrary web origin both complete the `harness.v1`
/// handshake. A 403 - or any non-101 - here would mean an origin gate came back; the wildcard CORS
/// layer is decoration and never refuses a request on its own (`src/stream/mod.rs` "THE ORIGIN GATE
/// IS GONE").
#[tokio::test]
async fn the_stream_admits_a_null_and_an_arbitrary_browser_origin() {
    let root = HarnessRoot::new("stream-origins");
    let server = TestServer::start(root.state()).await;

    for origin in ["null", "http://example.invalid"] {
        let mut stream = Stream::connect(&server, Some("harness.v1"), Some(origin)).await;

        assert_eq!(
            stream.status,
            StatusCode::SWITCHING_PROTOCOLS,
            "origin `{origin}` must be admitted, never refused by CORS or a gate"
        );
        assert_eq!(
            stream
                .headers
                .get(SUBPROTOCOL_HEADER)
                .and_then(|value| value.to_str().ok()),
            Some("harness.v1"),
            "a non-refused handshake is still a `harness.v1` handshake"
        );
        assert_wildcard_cors(&stream.headers);

        // The connection is a real `harness.v1` socket, not just a status line: the first frame is
        // the protocol's `welcome`.
        let welcome = stream.expect_frame("welcome").await;
        assert_eq!(welcome["type"], json!("welcome"));
        assert_eq!(welcome["protocol"], json!("harness.v1"));
    }

    server.shutdown().await;
}

#[tokio::test]
async fn a_plain_get_on_the_stream_mount_is_the_contracts_400() {
    let root = HarnessRoot::new("stream-plain-get");
    let server = TestServer::start(root.state()).await;

    let reply = Reply::send(client().get(server.url("/v1/harness/stream"))).await;

    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text);
    assert_eq!(reply.message(), STREAM_UPGRADE_SENTENCE);
    assert_wildcard_cors(&reply.headers);

    server.shutdown().await;
}

/// The precedence proof, and the reason it has to be a DIFFERENT SENTENCE rather than a status
/// code: both handlers answer a wrong verb with a 405, but only the stream mount says
/// `The stream upgrade is a GET.`. If matchit ever preferred `/v1/harness/{*rest}` for
/// `/v1/harness/stream`, the REST dispatcher's `Use GET for /v1/harness/stream.` would land here
/// instead - and a WebSocket client would then be talking to the JSON dispatcher.
#[tokio::test]
async fn the_static_stream_route_is_the_one_the_router_picks() {
    let root = HarnessRoot::new("stream-precedence");
    let server = TestServer::start(root.state()).await;

    let reply = Reply::send(client().delete(server.url("/v1/harness/stream"))).await;

    assert_eq!(
        reply.status,
        StatusCode::METHOD_NOT_ALLOWED,
        "{}",
        reply.text
    );
    assert_eq!(reply.message(), STREAM_METHOD_SENTENCE);

    // The same verb two segments down belongs to the CATCH-ALL, and it answers with the REST
    // dispatcher's own sentence: the two mounts are genuinely separate in the table.
    let nested = Reply::send(client().delete(server.url("/v1/harness/stream/anything"))).await;
    assert_eq!(
        nested.status,
        StatusCode::NOT_FOUND,
        "a path below the stream is not a route: {}",
        nested.text
    );
    assert_eq!(
        nested.message(),
        "Unknown API route: DELETE /v1/harness/stream/anything"
    );

    server.shutdown().await;
}

// ---------------------------------------------------------------------------
// 4 - the listing and the gateway's own behaviour
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_listing_reports_generic_and_chat_harness_rows_as_any() {
    let root = HarnessRoot::new("listing-rows");
    let server = TestServer::start(root.state()).await;

    let reply = Reply::send(client().get(server.url("/v1/services/routes"))).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);

    // (method, path, summary) per row, in the listing's own order.
    let listed_rows = reply.body.as_array().expect("the listing is an array");
    let rows: Vec<(&str, &str, &str)> = listed_rows
        .iter()
        .map(|row| {
            (
                row["method"].as_str().unwrap_or_default(),
                row["path"].as_str().unwrap_or_default(),
                row["summary"].as_str().unwrap_or_default(),
            )
        })
        .collect();

    // The three generic rows stay unported; the same three paths are declared again on chat 5182
    // with distinct summaries. Both groups are generated from this one route file.
    let generic_rows: Vec<(&str, &str, &str)> = listed_rows
        .iter()
        .filter(|row| {
            row["path"].as_str().is_some_and(|path| path.starts_with("/v1/harness"))
                && row.get("port").is_none()
        })
        .map(|row| {
            (
                row["method"].as_str().unwrap_or_default(),
                row["path"].as_str().unwrap_or_default(),
                row["summary"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(&generic_rows[..], &HARNESS_ROWS[..]);

    let chat_rows: Vec<(&str, &str, &str)> = listed_rows
        .iter()
        .filter(|row| {
            row.get("port") == Some(&serde_json::json!(5182))
                && row["path"]
                    .as_str()
                    .is_some_and(|path| path.starts_with("/v1/harness"))
        })
        .map(|row| {
            (
                row["method"].as_str().unwrap_or_default(),
                row["path"].as_str().unwrap_or_default(),
                row["summary"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(&chat_rows[..], &CHAT_HARNESS_ROWS[..]);

    let facade_rows: Vec<(&str, &str, &str)> = listed_rows
        .iter()
        .filter(|row| {
            row.get("port") == Some(&serde_json::json!(5182))
                && row["path"]
                    .as_str()
                    .is_some_and(|path| path.starts_with("/v1/chat-assistant"))
        })
        .map(|row| {
            (
                row["method"].as_str().unwrap_or_default(),
                row["path"].as_str().unwrap_or_default(),
                row["summary"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(&facade_rows[..], &CHAT_ASSISTANT_ROWS[..]);

    for row in listed_rows.iter().filter(|row| {
        row["path"]
            .as_str()
            .is_some_and(|path| {
                path.starts_with("/v1/harness") || path.starts_with("/v1/chat-assistant")
            })
    }) {
        assert!(
            row.get("port").is_none() || row.get("port") == Some(&serde_json::json!(5182)),
            "a harness/facade row declares only the generic or chat listener: {row}"
        );
    }
    // No builtin path is claimed by either bridge group.
    for (_, path, _) in &rows[..HARNESS_ROWS.len()
        + CHAT_HARNESS_ROWS.len()
        + CHAT_ASSISTANT_ROWS.len()] {
        assert!(
            ![
                "/",
                "/playground.css",
                "/playground.js",
                "/v1/services/routes"
            ]
            .contains(path),
            "the harness bridge shadows the builtin {path}: {rows:?}"
        );
    }

    // The socket agrees with the listing on the one thing only the gateway decides: `ANY` means
    // every verb reaches the handler. A verb no harness route declares is the DISPATCHER's 405,
    // with the allowed verbs of the route it matched.
    let teapot = Reply::send(client().request(
        reqwest::Method::from_bytes(b"TEAPOT").expect("a usable method token"),
        server.url("/v1/harness/health"),
    ))
    .await;
    assert_eq!(
        teapot.status,
        StatusCode::METHOD_NOT_ALLOWED,
        "an undeclared verb reaches the dispatcher through an ANY mount: {}",
        teapot.text
    );
    assert_eq!(teapot.message(), "Use GET for /v1/harness/health.");

    server.shutdown().await;
}

/// The transport's preflight, exactly: a header-only `204` answered BEFORE routing, with the
/// wildcard half (`Allow-Origin`/`Expose-Headers` = `*`, PNA `true`, never credentials) and the
/// ECHO half (`Allow-Methods` = the validated requested verb, `Allow-Headers` = the validated
/// requested names in order with `authorization` appended, `Vary` naming both request headers).
///
/// The `Origin` value is never read: a sandboxed document's opaque `null` gets the same answer as
/// any host, and a routed request with an arbitrary origin is answered normally - CORS decorates a
/// response, it does not gate a request.
#[tokio::test]
async fn a_cors_preflight_is_answered_before_routing_and_a_bare_options_is_still_routed() {
    let root = HarnessRoot::new("preflight");
    let server = TestServer::start(root.state()).await;
    let http = client();

    // A real Chrome PNA preflight for a bearer POST, from a sandboxed document (`Origin: null`).
    let preflight = Reply::send(
        http.request(reqwest::Method::OPTIONS, server.url("/v1/harness"))
            .header(ORIGIN, "null")
            .header(REQUEST_METHOD_HEADER, "POST")
            .header(
                ACCESS_CONTROL_REQUEST_HEADERS,
                "authorization, content-type, x-probe, x-probe",
            )
            .header(REQUEST_PRIVATE_NETWORK_HEADER, "true"),
    )
    .await;

    assert_eq!(
        preflight.status,
        StatusCode::NO_CONTENT,
        "a preflight is answered by the transport: {}",
        preflight.text
    );
    assert_eq!(preflight.text, "", "a 204 has no body to describe");
    assert_eq!(
        preflight.header(&HeaderName::from_static("content-type")),
        None,
        "a body-less answer must not claim a media type"
    );

    // The wildcard half, exact: every response header is readable (`Expose: *`), PNA is allowed,
    // and credentials are NEVER advertised next to a `*` origin.
    assert_eq!(
        preflight.header(&ACCESS_CONTROL_ALLOW_ORIGIN).as_deref(),
        Some("*")
    );
    assert_eq!(
        preflight.header(&ACCESS_CONTROL_EXPOSE_HEADERS).as_deref(),
        Some(typecrate_harness::server::HARNESS_EXPOSE_HEADERS)
    );
    assert_eq!(
        preflight.header(&PRIVATE_NETWORK_ALLOW_HEADER).as_deref(),
        Some("true")
    );
    assert_eq!(preflight.header(&ACCESS_CONTROL_ALLOW_CREDENTIALS), None);

    // The echo half, exact: the validated method, the requested names de-duplicated in request
    // order, and `authorization` explicit (Fetch's `*` wildcard never authorises it).
    assert_eq!(
        preflight.header(&ACCESS_CONTROL_ALLOW_METHODS).as_deref(),
        Some("POST")
    );
    assert_eq!(
        preflight.header(&ACCESS_CONTROL_ALLOW_HEADERS).as_deref(),
        Some("authorization, content-type, x-probe")
    );
    assert_eq!(
        preflight.header(&reqwest::header::VARY).as_deref(),
        Some("Access-Control-Request-Method, Access-Control-Request-Headers"),
        "the per-request 204 is cache-safe only with both request headers in Vary"
    );

    // The same short-circuit before routing on a path the harness answers through the catch-all and
    // on a builtin path; no requested header list, so `Allow-Headers` keeps the wildcard while the
    // method is still echoed.
    for path in ["/v1/harness/health", "/v1/services/health"] {
        let nested = Reply::send(
            http.request(reqwest::Method::OPTIONS, server.url(path))
                .header(REQUEST_METHOD_HEADER, "GET"),
        )
        .await;
        assert_eq!(
            nested.status,
            StatusCode::NO_CONTENT,
            "{path} answers its preflight before routing: {}",
            nested.text
        );
        assert_eq!(
            nested.header(&ACCESS_CONTROL_ALLOW_ORIGIN).as_deref(),
            Some("*")
        );
        assert_eq!(
            nested.header(&ACCESS_CONTROL_EXPOSE_HEADERS).as_deref(),
            Some(typecrate_harness::server::HARNESS_EXPOSE_HEADERS)
        );
        assert_eq!(
            nested.header(&PRIVATE_NETWORK_ALLOW_HEADER).as_deref(),
            Some("true")
        );
        assert_eq!(nested.header(&ACCESS_CONTROL_ALLOW_CREDENTIALS), None);
        assert_eq!(
            nested.header(&ACCESS_CONTROL_ALLOW_METHODS).as_deref(),
            Some("GET")
        );
        assert_eq!(
            nested.header(&ACCESS_CONTROL_ALLOW_HEADERS).as_deref(),
            Some("*"),
            "a preflight that asks for no headers keeps the wildcard"
        );
    }

    // A routed request from an arbitrary origin is answered, never 403: the CORS layer is not a
    // gate, and the same five wildcard headers decorate the success.
    let routed = Reply::send(
        http.get(server.url("/v1/harness/health"))
            .header(ORIGIN, "http://example.invalid"),
    )
    .await;
    assert_eq!(routed.status, StatusCode::OK, "{}", routed.text);
    assert_wildcard_cors(&routed.headers);

    // A plain `OPTIONS` with no declared method is NOT a preflight: it is routed, and here the
    // harness dispatcher owns the answer (`src/server/mod.rs` documents why hono's condition is
    // the one this port keeps).
    let bare = Reply::send(
        client()
            .request(reqwest::Method::OPTIONS, server.url("/v1/harness"))
            .header(ORIGIN, "null"),
    )
    .await;
    assert_eq!(bare.status, StatusCode::METHOD_NOT_ALLOWED, "{}", bare.text);
    assert_eq!(bare.message(), "Use GET for /v1/harness.");
    assert_wildcard_cors(&bare.headers);

    server.shutdown().await;
}

/// The body-admission contract after the unrestricted-admission wave: NO transport cap and NO
/// harness cap, in either direction.
///
/// `app_for` mounts `DefaultBodyLimit::disable()`, which also turns off axum's own 2 MiB default,
/// so the `Json` extractors on the builtin route accept a multi-megabyte document. The harness reads
/// `Request` and streams the body itself; its retired 1 MiB / 16 MiB caps now answer DOMAIN results.
/// What the harness still refuses it refuses on domain terms, and those exact sentences are pinned
/// here so "no 413" cannot be mistaken for "no validation".
#[tokio::test]
async fn the_gateway_admits_any_body_size_and_the_harness_keeps_its_domain_refusals() {
    let root = HarnessRoot::new("body-limits");
    let server = TestServer::start(root.state()).await;
    let http = client();

    // 1. A > 1 MiB and a > 16 MiB submission both reach the dispatcher: an unknown session is the
    //    DOMAIN 404 (the lookup runs before the body is parsed), never a retired framework 413.
    //    Both bodies are inside the adapter's 32 MiB early-refusal drain grace, so the answer is
    //    flushed rather than a reset connection.
    let over_one_mib = "x".repeat(RETIRED_GATEWAY_BODY_CAP + 500_000);
    let over_submit_cap = "y".repeat(RETIRED_SUBMIT_BODY_CAP + 1);

    for (label, filler) in [
        ("> 1 MiB", over_one_mib.as_str()),
        ("> 16 MiB", over_submit_cap.as_str()),
    ] {
        let submit = Reply::send(
            http.post(server.url("/v1/harness/sessions/does-not-exist/tasks"))
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(format!(r#"{{"input":"{filler}"}}"#)),
        )
        .await;
        assert_eq!(
            submit.status,
            StatusCode::NOT_FOUND,
            "a {label} submit is admitted and refused by the DOMAIN lookup, not the transport: {}",
            submit.text
        );
        assert_eq!(submit.message(), "Unknown session \"does-not-exist\".");
        assert_wildcard_cors(&submit.headers);
    }

    // 2. The extractor path accepts too: a > 1 MiB value round-trips through the builtin
    //    `POST /v1/services/echo` unchanged. Before `disable()`, exactly this body was axum's 413.
    let echo_value = "z".repeat(RETIRED_GATEWAY_BODY_CAP + 500_000);
    let echo = Reply::send(
        client()
            .post(server.url("/v1/services/echo"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(format!(r#"{{"value":"{echo_value}"}}"#)),
    )
    .await;
    assert_eq!(
        echo.status,
        StatusCode::OK,
        "the extractor admits a > 1 MiB body instead of answering 413: {}",
        echo.status
    );
    assert_eq!(
        echo.body["value"].as_str().map(str::len),
        Some(echo_value.len()),
        "the whole value round-trips: no bytes were clipped"
    );
    assert_wildcard_cors(&echo.headers);

    // 3. Domain refusals are still refusals, with the exact sentences: a body that arrives is
    //    validated even though its SIZE never is. `harness` must be a non-empty string...
    let bad_harness = Reply::send(
        http.post(server.url("/v1/harness/sessions"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(r#"{"harness":7}"#),
    )
    .await;
    assert_eq!(
        bad_harness.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_harness.text
    );
    assert_eq!(bad_harness.message(), "A session requires a harness name.");

    // ...an unknown harness is the store's 404 (a well-formed JSON body, still not a success)...
    let unknown = Reply::send(
        http.post(server.url("/v1/harness/sessions"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(r#"{"harness":"nope"}"#),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.text);
    assert_eq!(unknown.message(), "Unknown harness \"nope\".");

    // ...and a submit whose `input` is not a string is the submit route's own 400, after the
    // session lookup. This is the invalid-payload case that keeps "no cap" honest.
    let id = create_session(&server).await;
    let bad_input = Reply::send(
        http.post(server.url(&format!("/v1/harness/sessions/{id}/tasks")))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(r#"{"input":7}"#),
    )
    .await;
    assert_eq!(
        bad_input.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_input.text
    );
    assert_eq!(bad_input.message(), "A task must be a string.");

    server.shutdown().await;
}

/// Early facade health is store-independent and reports the ephemeral socket's actual port. The
/// following preflight and unknown route exercise the same listener's CORS and public 404 envelope.
#[tokio::test]
async fn chat_facade_health_is_early_and_uses_the_actual_bound_port() {
    let root = HarnessRoot::new("chat-facade-early-health");
    let chat = TestServer::start_for(Some(CHAT_SERVICE_PORT), root.state()).await;

    let health = Reply::send(
        client()
            .get(chat.url("/v1/chat-assistant/health"))
            .header(ORIGIN, "null"),
    )
    .await;
    assert_eq!(health.status, StatusCode::OK, "{}", health.text);

    let epoch = typecrate_harness::events::process_epoch();
    assert_eq!(
        health.body,
        json!({
            "ok": true,
            "service": "noobscript-chat-assistant",
            "api_version": "v1",
            "api_root": "/v1/chat-assistant",
            "port": chat.port(),
            "epoch": epoch,
        })
    );
    assert_eq!(health.header(&EPOCH_HEADER).as_deref(), Some(epoch));
    assert_wildcard_cors(&health.headers);
    assert_eq!(
        root.entries(),
        Vec::<String>::new(),
        "early health must not open or create the chat store"
    );

    let preflight = Reply::send(
        client()
            .request(
                reqwest::Method::OPTIONS,
                chat.url("/v1/chat-assistant/health"),
            )
            .header(REQUEST_METHOD_HEADER, "GET")
            .header(ACCESS_CONTROL_REQUEST_HEADERS, "content-type, x-a71"),
    )
    .await;
    assert_eq!(preflight.status, StatusCode::NO_CONTENT);
    assert_eq!(preflight.text, "");
    assert_eq!(
        preflight.header(&ACCESS_CONTROL_ALLOW_ORIGIN).as_deref(),
        Some("*")
    );
    assert_eq!(
        preflight.header(&ACCESS_CONTROL_EXPOSE_HEADERS).as_deref(),
        Some(typecrate_harness::server::HARNESS_EXPOSE_HEADERS)
    );
    assert_eq!(
        preflight.header(&PRIVATE_NETWORK_ALLOW_HEADER).as_deref(),
        Some("true")
    );
    assert_eq!(preflight.header(&ACCESS_CONTROL_ALLOW_CREDENTIALS), None);
    assert_eq!(
        preflight.header(&ACCESS_CONTROL_ALLOW_METHODS).as_deref(),
        Some("GET, HEAD, POST, PATCH, PUT, DELETE, OPTIONS")
    );
    assert_eq!(
        preflight.header(&ACCESS_CONTROL_ALLOW_HEADERS).as_deref(),
        Some("content-type, x-a71")
    );
    assert_eq!(preflight.header(&reqwest::header::VARY), None);
    assert_eq!(root.entries(), Vec::<String>::new());

    let missing = Reply::send(client().get(chat.url("/v1/chat-assistant/nope"))).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.text);
    assert_eq!(
        missing.message(),
        "Unknown chat-assistant route: GET /v1/chat-assistant/nope. This server serves the chat-assistant API at /v1/chat-assistant/conversations (the generic harness is /v1/harness)."
    );
    assert_wildcard_cors(&missing.headers);

    chat.shutdown().await;
}

/// Generic and chat memory roots are independent in one Services process. Session deletion and
/// agent-overlay shutdown stay in memory, and no durable root or agent file is created.
#[tokio::test]
async fn memory_service_roots_are_independent_and_flush_without_agent_files() {
    let root = HarnessRoot::new("memory-service-roots");
    let generic_root = RuntimeRoot::memory_with_hint(root.path().join("generic-memory"));
    let chat_root = RuntimeRoot::memory_with_hint(root.path().join("chat-memory"));
    let state = root
        .state()
        .with_harness_root(generic_root.clone())
        .with_chat_root(chat_root.clone());
    let generic = TestServer::start(state.clone()).await;
    let chat = TestServer::start_for(Some(CHAT_SERVICE_PORT), state).await;

    let generic_id = create_session(&generic).await;
    let chat_id = create_session(&chat).await;
    assert_ne!(generic_id, chat_id);

    let generic_sessions = Reply::send(client().get(generic.url("/v1/harness/sessions"))).await;
    assert_eq!(generic_sessions.status, StatusCode::OK);
    assert_eq!(generic_sessions.body["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(generic_sessions.body["items"][0]["id"], json!(generic_id.clone()));
    let chat_sessions = Reply::send(client().get(chat.url("/v1/harness/sessions"))).await;
    assert_eq!(chat_sessions.status, StatusCode::OK);
    assert_eq!(chat_sessions.body["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(chat_sessions.body["items"][0]["id"], json!(chat_id.clone()));

    // Both overlay writes are memory-only and must not create an agents.json beside the hint.
    for memory_root in [&generic_root, &chat_root] {
        let active = runtime::cached_runtime_root(memory_root)
            .expect("the memory runtime was created by the session request");
        active.save_agents().expect("the memory agent overlay flushes");
        assert!(!memory_root.path().join("harness/agents.json").exists());
    }

    let deleted = Reply::send(
        client().delete(chat.url(&format!("/v1/harness/sessions/{chat_id}"))),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.text);
    let remaining = Reply::send(client().get(chat.url("/v1/harness/sessions"))).await;
    assert_eq!(remaining.body["items"].as_array().map(Vec::len), Some(0));
    let generic_still = Reply::send(client().get(generic.url("/v1/harness/sessions"))).await;
    assert_eq!(generic_still.body["items"][0]["id"], json!(generic_id.clone()));

    generic.shutdown().await;
    chat.shutdown().await;
    typecrate_harness::server::flush_root(&generic_root).expect("generic memory flush");
    typecrate_harness::server::flush_root(&chat_root).expect("chat memory flush");
    runtime::evict_runtime_root(&generic_root);
    runtime::evict_runtime_root(&chat_root);

    assert_eq!(root.entries(), Vec::<String>::new());
    assert!(!generic_root.path().exists());
    assert!(!chat_root.path().exists());
}

/// Port 5182 selects `<root>/chat` for REST and WebSocket while the default listener keeps `<root>`.
#[tokio::test]
async fn chat_listener_uses_the_child_root_and_streams_on_the_same_runtime() {
    let root = HarnessRoot::new("chat-listener-root");
    let generic = TestServer::start(root.state()).await;
    let chat = TestServer::start_for(Some(CHAT_SERVICE_PORT), root.state()).await;

    let generic_id = create_session(&generic).await;
    let chat_id = create_session(&chat).await;

    let generic_sessions = Reply::send(client().get(generic.url("/v1/harness/sessions"))).await;
    assert_eq!(generic_sessions.status, StatusCode::OK, "{}", generic_sessions.text);
    assert_eq!(generic_sessions.body["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(generic_sessions.body["items"][0]["id"], json!(generic_id.clone()));

    let chat_sessions = Reply::send(client().get(chat.url("/v1/harness/sessions"))).await;
    assert_eq!(chat_sessions.status, StatusCode::OK, "{}", chat_sessions.text);
    assert_eq!(chat_sessions.body["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(chat_sessions.body["items"][0]["id"], json!(chat_id.clone()));
    assert_eq!(root.entries(), vec!["chat".to_owned(), "harness".to_owned()]);
    assert!(root.path().join("harness/index.json").is_file());
    assert!(root.path().join("chat/harness/index.json").is_file());

    let (_, chat_epoch) = boot(&chat).await;
    let mut stream = Stream::connect(&chat, Some("harness.v1"), Some("null")).await;
    assert_eq!(stream.status, StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(
        stream
            .headers
            .get(&EPOCH_HEADER)
            .and_then(|value| value.to_str().ok()),
        Some(chat_epoch.as_str())
    );
    assert_wildcard_cors(&stream.headers);
    let welcome = stream.expect_frame("welcome").await;
    assert_eq!(welcome["epoch"], json!(chat_epoch));

    let preflight = Reply::send(
        client()
            .request(reqwest::Method::OPTIONS, chat.url("/v1/harness"))
            .header(REQUEST_METHOD_HEADER, "POST")
            .header(ACCESS_CONTROL_REQUEST_HEADERS, "content-type"),
    )
    .await;
    assert_eq!(preflight.status, StatusCode::NO_CONTENT);
    assert_eq!(
        preflight.header(&ACCESS_CONTROL_EXPOSE_HEADERS).as_deref(),
        Some(typecrate_harness::server::HARNESS_EXPOSE_HEADERS)
    );
    assert_eq!(preflight.header(&ACCESS_CONTROL_ALLOW_ORIGIN).as_deref(), Some("*"));
    assert_eq!(
        preflight.header(&PRIVATE_NETWORK_ALLOW_HEADER).as_deref(),
        Some("true")
    );
    assert_eq!(preflight.header(&ACCESS_CONTROL_ALLOW_CREDENTIALS), None);

    chat.shutdown().await;
    generic.shutdown().await;
}

/// A49: the native manifest is registered only for the chat child root. The generic listener keeps
/// its shipped registry and plugin catalogue while chat selects the composed native cards/plugins.
#[tokio::test]
async fn native_manifest_is_isolated_to_the_services_chat_root() {
    const DEFAULT_A9: &str = include_str!(
        "../../harness/tests/fixtures/deployment/default-a9.json"
    );

    let root = HarnessRoot::new("native-manifest-chat-only");
    let state = root.state();
    let chat_root = state.chat_runtime_root();
    runtime::prepare_chat_deployment_text(&chat_root, DEFAULT_A9)
        .expect("the default A9 manifest registers for chat");

    let generic = TestServer::start(state.clone()).await;
    let chat = TestServer::start_for(Some(CHAT_SERVICE_PORT), state.clone()).await;

    // Startup composition does not open either store, and facade health remains early.
    let health = Reply::send(client().get(chat.url("/v1/chat-assistant/health"))).await;
    assert_eq!(health.status, StatusCode::OK, "{}", health.text);
    assert_eq!(health.body["service"], json!("noobscript-chat-assistant"));
    assert_eq!(health.body["port"], json!(chat.port()));
    assert_eq!(root.entries(), Vec::<String>::new());

    let generic_cards = Reply::send(client().get(generic.url("/v1/harness/harnesses"))).await;
    assert_eq!(generic_cards.status, StatusCode::OK, "{}", generic_cards.text);
    let generic_names: Vec<String> = generic_cards.body["items"]
        .as_array()
        .expect("generic harness items")
        .iter()
        .map(|row| row["name"].as_str().expect("generic card name").to_owned())
        .collect();
    assert_eq!(
        generic_names,
        vec![
            "general".to_owned(),
            "instruct".to_owned(),
            "research".to_owned(),
            "workspace".to_owned(),
            "reviewer".to_owned(),
            "planner".to_owned(),
            "debugger".to_owned(),
            "chat".to_owned(),
        ]
    );

    let chat_cards = Reply::send(client().get(chat.url("/v1/harness/harnesses"))).await;
    assert_eq!(chat_cards.status, StatusCode::OK, "{}", chat_cards.text);
    let chat_names: Vec<String> = chat_cards.body["items"]
        .as_array()
        .expect("chat harness items")
        .iter()
        .map(|row| row["name"].as_str().expect("chat card name").to_owned())
        .collect();
    assert_eq!(
        chat_names,
        vec!["chat".to_owned(), "pure".to_owned(), "extra".to_owned()]
    );

    let generic_plugins = Reply::send(client().get(generic.url("/v1/harness/plugins"))).await;
    assert_eq!(generic_plugins.status, StatusCode::OK, "{}", generic_plugins.text);
    let generic_plugin_names: Vec<String> = generic_plugins.body["items"]
        .as_array()
        .expect("generic plugin items")
        .iter()
        .map(|row| row["name"].as_str().expect("generic plugin name").to_owned())
        .collect();
    assert_eq!(
        generic_plugin_names,
        vec![
            "async-ping".to_owned(),
            "context-compaction".to_owned(),
            "context-trimmer".to_owned(),
            "chat-preload".to_owned(),
        ]
    );

    let chat_plugins = Reply::send(client().get(chat.url("/v1/harness/plugins"))).await;
    assert_eq!(chat_plugins.status, StatusCode::OK, "{}", chat_plugins.text);
    let chat_plugin_names: Vec<String> = chat_plugins.body["items"]
        .as_array()
        .expect("chat plugin items")
        .iter()
        .map(|row| row["name"].as_str().expect("chat plugin name").to_owned())
        .collect();
    assert_eq!(chat_plugin_names, vec!["chat-preload".to_owned()]);

    let generic_custom = Reply::send(
        client()
            .post(generic.url("/v1/harness/sessions"))
            .json(&json!({ "harness": "pure" })),
    )
    .await;
    assert_eq!(generic_custom.status, StatusCode::NOT_FOUND);
    assert_eq!(generic_custom.message(), "Unknown harness \"pure\".");

    let chat_custom = Reply::send(
        client()
            .post(chat.url("/v1/harness/sessions"))
            .json(&json!({ "harness": "pure" })),
    )
    .await;
    assert_eq!(chat_custom.status, StatusCode::CREATED, "{}", chat_custom.text);
    assert_eq!(chat_custom.body["session"]["harness"], json!("pure"));

    // The generic root did not acquire the native card or its plugin selection.
    let generic_still = Reply::send(client().get(generic.url("/v1/harness/harnesses"))).await;
    let still_names: Vec<String> = generic_still.body["items"]
        .as_array()
        .expect("generic harness items remain")
        .iter()
        .map(|row| row["name"].as_str().expect("generic card name").to_owned())
        .collect();
    assert_eq!(still_names, generic_names);

    generic.shutdown().await;
    chat.shutdown().await;
    runtime::evict_runtime_root(&state.harness_runtime_root());
    runtime::evict_runtime_root(&chat_root);
}
