# @typecrate/services

Rust-first, native-only service core for the `typecrate` scope. The crate in this
directory is the implementation; build / check / test / lint / run are all `cargo`
(the npm scripts add the route-discovery pre-step through the root-hoisted
`vite-node`, and the two verbs that **boot** the server chain one more pre-step that
re-syncs the endpoint configuration it reads — see [Scripts](#scripts)). There is no
wasm target and no JS entry point: the package is private and `package.json` exists
so yarn/WebStorm can drive those scripts.

Current phase: the service **framework** is in place — a runnable native HTTP
executable, build-time route discovery, shared state, and a sample endpoint set of
**fifteen routes**: `health`, `echo`, and two REST samples, `locations` and `pets` (see
[Endpoints as they behave on the wire](#endpoints-as-they-behave-on-the-wire)). The
server also owns four **framework builtins** on the same origin: the interactive
playground at `GET /` (plus its embedded `GET /playground.css` / `GET /playground.js`)
and the JSON endpoint listing at `GET /v1/services/routes` (see
[Where the server answers](#where-the-server-answers)).
The existing TypeScript service endpoints are **not ported
yet**; see [Scope and parity gaps](#scope-and-parity-gaps).

## Layout

```
packages/typecrate/services/
  package.json              # npm identity + cargo-driven scripts (hand-authored)
  Cargo.toml                # STANDALONE Cargo workspace + the `typecrate-services` crate
  Cargo.lock                # committed: this workspace has its own lock (root lock is separate)
  build.rs                  # build-time scan of `*-route.rs` files -> $OUT_DIR/service_routes.rs
  build_support/            # the scanner + generator rules (shared with tests/discovery.rs)
  src/lib.rs                # Rust core + the generated route table
  src/server/mod.rs         # AppState (shared state) + the axum `Router` factory + the embedded browser surface
  src/server/metadata.rs    # `EndpointMeta` + the `crate::service_routes!` macro (one entry -> route AND listing)
  src/server/playground.*   # the page/css/js `include_str!`d into the binary (served at `/`, `/playground.css`, `/playground.js`)
  src/server/request_log.rs # the gateway's per-request line (`Incoming request: [GET] http://host/path`)
  src/logging.rs            # the `tracing` subscriber the binary installs: levels, targets, one line per event
  src/bin/server.rs         # the `typecrate-services-server` executable (CLI, bind, banner, subscriber, shutdown)
  examples/endpoints/**     # the sample endpoint trees: one lightweight `<resource>-route.rs`
                            # plus one `<resource>-core.rs` implementation file per resource
  tests/api.rs              # native-consumption test (links the rlib like a downstream crate)
  tests/discovery.rs        # scanner/generator rules against real fixture trees
  tests/logging.rs          # the per-request line over a real socket: every listener, preflight, 404, upgrade
  tests/server_process.rs   # the executable as a process: the request line on ITS stdout, and RUST_LOG
  tests/server_http.rs      # real-TCP HTTP tests of the exact library router
  scripts/discover-services.ts # pre-step: tree-shape snapshot -> Temp/ watched file
  scripts/sync-provider-vault.ts # pre-step: re-export the vault artifacts (provider + comfy spawner registry + harness Exa key)
  scripts/check-playground.ts  # optional happy-dom check of the embedded browser surface
```

The one artifact outside the package is the discovery snapshot,
`<repo>/Temp/typecrate-services/route-discovery.json`: git-ignored scratch that
`build.rs` watches so a new endpoint folder is picked up by the next `npm` run (see
[Rebuild tracking](#rebuild-tracking-what-re-runs-the-scan-and-what-needs-a-re-scan)).

Three discovered **route trees live outside this package**: the repository-root scan finds
`packages/typecrate/comfy/endpoint/comfy/comfy-route.rs`, the `/v1/comfy` bridge, which calls
into the sibling `typecrate-comfy` crate; `packages/typecrate/harness/endpoint/harness/harness-route.rs`,
the `/v1/harness` bridge, which calls into the sibling `typecrate-harness` crate; and
`packages/typecrate/provider/endpoint/provider/provider-route.rs`, the `/providers/private/v1`
bridge, which calls into the sibling `typecrate-provider` crate (all native path dependencies).
That is what makes the scan root the repository rather than this folder — see
[Harness gateway](#harness-gateway-v1harness).

`Cargo.toml` declares its own `[workspace]` on purpose: the package lives where the
npm package lives (`packages/typecrate/services`), while the root workspace only
globs `rust/crates/*`. The explicit boundary is what stops cargo from erroring
`current package believes it's in a workspace when it's not` — the same shape
`packages/underload/nexus` uses. Toolchain and cargo config still come from the
repo root by directory walk-up: `rust-toolchain.toml` pins the **1.99.1**
toolchain, and `.cargo/config.toml` sets `target-dir = .rust/target`
plus `TMP/TEMP/TMPDIR = Temp/rust`.

Naming: crate `typecrate-services` == npm `@typecrate/services` with `@` dropped
and `/` replaced by `-` (rust/README.md naming rule); in Rust code it is
`use typecrate_services::...`. Version `1.0.2` is the single line for both —
`tests::version_matches_the_npm_line` fails if they drift.

## Native service

```bash
yarn workspace @typecrate/services run-native    # discovery snapshot + vault artifact, then cargo run --bin typecrate-services-server --locked --
yarn workspace @typecrate/services build         # discovery snapshot, then cargo build --release --locked -> the same executable
```

`run-native` (alias: `start`) chains both pre-steps first — the discovery snapshot and
the vault re-sync ([Scripts](#scripts)) — and ends in a bare `--`. npm appends the
forwarded flags after the **whole** script string, so neither pre-step can receive
them and anything after npm's own `--` separator reaches the executable:

```bash
npm start -- --port 4321 --database-root D:\data         # LAN-reachable on :4321
npm start -- --addr 127.0.0.1                            # the loopback opt-in
cargo run --bin typecrate-services-server --locked -- --help   # the same, without npm
npm start -- --tls-cert cert.pem --tls-key key.pem        # every listener HTTPS, same ports
```

| Setting | Flag | Environment | Default |
| --- | --- | --- | --- |
| Bind address | `-a, --addr <ip[:port]>`, `--port <port>` | `TYPECRATE_SERVICES_ADDR` | `0.0.0.0:8000` |
| Writable data root | `--database-root <dir>` | `TYPECRATE_SERVICES_DATABASE_ROOT` | `<repo-parent>/temporary/dump` |
| TLS certificate chain | `--tls-cert <file.pem>` | `TYPECRATE_SERVICES_TLS_CERT` | — (plain HTTP) |
| TLS private key | `--tls-key <file.pem>` | `TYPECRATE_SERVICES_TLS_KEY` | — (plain HTTP) |
| Request body cap | — (constant) | — | **none** — every listener mounts axum's `DefaultBodyLimit::disable()` (`server::app_for`) |
| Log verbosity | — (no flag) | `RUST_LOG` | `info` — `off|none|error|warn|info|debug|trace`, optionally `target=level` scoped ([What a running server prints](#what-a-running-server-prints)) |

Precedence per setting: **flag, then environment, then built-in default**. A bare
`--addr` keeps the already-selected port, `--port` keeps the already-selected host,
and an IPv6 address is written `[::1]:7007`.

Security posture, deliberately:

- **reachable from the LAN by default** — `0.0.0.0:8000` binds every interface, the
  same surface the TS gateway publishes, so a phone or a second machine can open the
  playground without configuration. `--addr 127.0.0.1` (or
  `TYPECRATE_SERVICES_ADDR=127.0.0.1:8000`) is the opt-in for a machine that must
  stay loopback-only.
- **which URL to use** — `http://127.0.0.1:8000/` on the machine that runs the
  server (`0.0.0.0` is a bind answer, not a URL), `http://<this machine's LAN
  ip>:8000/` from anything else. The startup banner prints the loopback URLs plus the
  LAN address it detects, and the explicit `--addr <ip>` form pins the answer when
  the host has several interfaces (VPN, dock, second NIC).
- **binding is only half of reachability** — Windows Firewall, the network profile
  and the routing decide whether an inbound connection is accepted, so the first
  start may need a firewall permission prompt accepted. The server changes no
  firewall rule and no global network setting itself, and it cannot guarantee that
  another device gets through: that is a machine/network property, asserted by the
  banner wording rather than by a test.
- **trusted networks only** — requests are unauthenticated and CORS is wide open (every
  origin, method and header is allowed, with no credentials), so this server belongs on a
  trusted LAN, not on the public internet (no reverse proxy or tunnel in front of it yet).
- **plain HTTP by default, optional TLS** — without `--tls-cert`/`--tls-key` the
  listener answers HTTP/1.1 in the clear, so a browser shows its usual "Not secure"
  warning at `http://<LAN ip>:8000/` and an HTTPS-only page cannot call it. Passing
  both files makes EVERY listener HTTPS on its usual port. The certificate must be
  trusted by the browser (a private IP needs a local CA, e.g. `mkcert 192.168.50.109`);
  an HTTPS page still needs the browser's local-network permission before it may call
  a private address. TLS is terminated by the listener itself (no proxy required), and
  `X-Forwarded-Proto: https` is stamped in-process so the request log and the Comfy 307
  tier keep the scheme. Neither half of the pair is accepted alone.
- **no request-body cap, on any listener** — every router (the default one and each
  declared port, including the embedded Comfy/provider/harness bridges) mounts axum's
  `DefaultBodyLimit::disable()`, so the transport never answers `413 Failed to buffer the
  request body` before an endpoint reads it. A handler still validates its own contract:
  the JSON extractors reject malformed/invalid documents, and the harness bridge (which
  reads `Request` itself and applies the harness's own admission policy) is outside this
  layer by construction.
- **no filesystem path in any response** — `AppState.database_root` is server-side
  configuration; the sample endpoints answer with their own JSON fields only
  (`service`/`version` for `health`, `value` for `echo`, the pet/location record for the
  REST samples). The one path-like value a response carries is the `location` header of a
  `201`, and that is a URL path on this same origin, not a directory below the root.
- **nothing is ever killed** — a start fails with exit 1 only when **that address and
  port** are already bound (`cannot bind 0.0.0.0:8000 - address already in use`), never
  by killing somebody. "That address" matters on Windows: a bind to a *specific*
  interface can still succeed while another process holds the wildcard on the same port,
  e.g. a second instance started with `--addr 127.0.0.1 --port 8000` next to a running
  `0.0.0.0:8000`. Both are then listening, and the more specific socket wins the
  connections for its interface, so the new instance silently takes loopback while the
  older one keeps the LAN address. That is a valid setup only when it is the one you
  meant: **run parallel instances on distinct `--port` values** (the banner always prints
  the address and interface count this process actually got).

What a default start prints (`src/bin/server.rs`; the four address-facing lines are
asserted line-by-line in its unit tests, while the LAN line is whatever the interface
probe found and stays a placeholder when the host has no routable address):

```text
typecrate-services-server listening on 0.0.0.0:8000 - every interface
  database root:    <repo-parent>/temporary/dump
  max request body: unlimited
  routes:           generated at build time (Ctrl+C to stop)
  playground:       http://127.0.0.1:8000/
  endpoint list:    http://127.0.0.1:8000/v1/services/routes
  other devices:    http://192.168.1.20:8000/
  note:             unauthenticated - trusted LAN only, never the public internet; Windows Firewall may prompt on first start
  listener 8010:    http://127.0.0.1:8010 - GET /v1/services/health
  listener 8800:    http://127.0.0.1:8800 - ANY /providers/private/v1/chat/completions, ANY /providers/private/v1/responses, ANY /providers/private/v1/models, ANY /providers/private/v1/stats
```

The last two lines are the extra listeners the compiled-in route table declares (the `health`
sample writes its second `, port: 8010` group, and the four `/providers/private/v1` groups of the
foreign route file `packages/typecrate/provider/endpoint/provider/provider-route.rs` each declare
`port: 8800`), and there is exactly one such line per distinct declared port —
`server::declared_ports()` is where the bin reads them, ascending, so the
banner cannot advertise a listener the routes did not ask for, and a build with no declared
port prints no listener line at all (byte-identical to the single-listener banner). The paths
named on those lines are the ones mounted there: the four builtins are default-listener only,
and so are every group that declares no port.

A `--addr 127.0.0.1` start replaces the `other devices:`/`note:` pair with
`other devices: none - bound to 127.0.0.1 (loopback only)` and a
`next: --addr 0.0.0.0 (the default) publishes :8000 on every interface` hint; the
`listener 8010:` and `listener 8800:` lines still follow, because extra listeners are bound on the same
address the default listener was given. A declared port that equals the port this process
binds is a startup refusal with exit `1` naming both sides — two listeners cannot share one
socket, and the fix is `--port` or the route file, never a silent choice by the server.

Exit codes: `0` clean shutdown (Ctrl+C, SIGTERM on unix, after draining in-flight
requests), `1` could not serve, `2` bad usage (`--help` prints usage and exits `0`).
`--help` documents the same posture offline (`WHERE IT ANSWERS` / `SECURITY` /
`WHAT IT PRINTS`).

### What a running server prints

After the banner, one line per request that reaches a matched route — written *before* the
route runs, so a handler that hangs, panics or answers `404` has produced the line already —
on **stdout**, untagged and untimestamped: the line `@underload/service` prints as the first
statement of every endpoint handler
(`packages/underload/service/src/server/start.ts:801-803`), and the line this server used not
to print at all:

```text
Incoming request: [GET] http://127.0.0.1:8000/v1/services/health
Incoming request: [GET] http://127.0.0.1:8010/v1/services/health
Incoming request: [POST] http://127.0.0.1:8800/providers/private/v1/chat/completions
```

The authority is the one the client dialed (`Host`), so a declared listener prints its own
port, and the query is kept exactly as it arrived. The rules — pinned by `tests/logging.rs`
against a real socket, by `tests/server_process.rs` against the real executable's own stdout,
and stated in `--help` — are the TypeScript's, except the upgrade row, which is a Rust-side
decision (that row says why):

| Request | Line? | Why |
| --- | --- | --- |
| a path this listener mounts, answered by its route | one | the route matched, and the TypeScript's log statement is inside that handler |
| the same path, wrong verb (`405` + `allow`) | one | the path is mounted; `MethodRouter` wraps its verb fallback too, so the request did reach the matched route |
| a `404` the handler itself chose to answer | one | a route matched — the handler's first statement still ran on the TypeScript side |
| a CORS preflight (`OPTIONS` + `Access-Control-Request-Method`) | none | the gateway answers `204` before routing, so no route was ever matched |
| a path this listener does not mount (the router's own `404`) | none | same decision as the TypeScript: no matched handler, nothing to log |
| a `harness.v1` WebSocket upgrade | one | **not parity — a deliberate Rust-side decision**: on this server the upgrade is a single request through the router (the frames after it never re-enter it), while the TypeScript prints NOTHING for one, because it takes upgrades on the raw `http.Server` `upgrade` event, where "no Hono handler, no middleware" run (`packages/underload/service/src/server/start.ts:955-958`, `968-989`) |

The four framework builtins (`/`, `/playground.css`, `/playground.js`, `/v1/services/routes`)
are matched routes of the default listener too, so they are logged like any endpoint — one
volume difference follows: opening the playground in a browser prints **four** lines here,
where the TypeScript gateway prints none, because a page load reaches no endpoint handler and
no upgrade on either side. The four are exactly what that page load asks for: the document
(`GET /`), its two embedded assets (`GET /playground.css` and `GET /playground.js`, which the
document references by path at `src/server/playground.html:23,156`), and the listing
`GET /v1/services/routes` — `src/server/playground.js:1183` calls `loadEndpoints()` as soon as
the script parses; that fetch of `ROUTE_METADATA_URL` (`playground.js:36`, issued at `:355`) is
the only request the page makes without a click. There is no fifth line: the favicon is a data
URI (`src/server/playground.html:22`), so it costs no request. The behaviour is kept on purpose
(a request that reached a route is reported, whoever wrote the route), and
`RUST_LOG=typecrate_services::request=off` is the switch that drops exactly those lines while
`info` keeps the rest.

Everything else the process reports is a `tracing` event (`src/logging.rs`), rendered as
`<LEVEL padded to 5> <target>: <message> [<name>=<value> ...]` — the level is fixed-width so
the targets line up (`INFO `, `WARN `, and five characters for `ERROR`/`DEBUG`/`TRACE`), and
the trailing `name=value` pairs are the fields the event carried. The compiled-in provider
surface now talks on this machine — its per
completion token line, `[failover] … -> …`, `[retry] HTTP 429 rate limited — waiting 3000ms
before retrying`, a `WARN  typecrate_provider::serve: provider route refused: …` while the
vault is down, and `ERROR … request error in …` — where before this release every one of
those lines was dropped by `tracing`'s default `NoSubscriber`.

One knob, `RUST_LOG`, decides all of it (default `info`): `off|none|error|warn|info|debug|
trace`, optionally scoped to a target prefix. A spec is a **comma-separated list** of such
items, and the parser is deliberately tolerant about the list: whitespace around an item is
trimmed and an empty item (`info,,debug`) is skipped, a bare level sets the process-wide level
and the **last bare level in the list wins**, `=<level>` with no prefix is that same
process-wide level rather than a prefix matching every target, and a prefixed item caps only
the events whose target *starts with* it (module paths, so `typecrate_provider` covers
`typecrate_provider::serve`), and when two prefixes both match one target the **longest** one
wins (`src/logging.rs:154-170`) — `RUST_LOG=trace,typecrate_provider=warn,`
`typecrate_provider::serve=error` caps `typecrate_provider::serve` at `error`, keeps `warn` for
the rest of `typecrate_provider`, and leaves every other target at `trace`. `RUST_LOG=debug` or
`RUST_LOG=typecrate_provider=trace`
is how a provider conversation is watched; `RUST_LOG=warn` or `RUST_LOG=off` is the quiet
start, because the per-request line is an info-severity event like any other. To keep `info`
and drop only the request line: `RUST_LOG=typecrate_services::request=off`. A directive the
parser cannot read is named on stderr and ignored — as is a value that is not valid text —
never a panic, and never a silent change
of verbosity — and a log line can never stop the server: a write failure (a closed stdout)
is dropped rather than raised, which under `panic = "abort"` would otherwise take the process
down over a log line.


**Two different roots, on purpose.** The *scanner* root (where `*-route.rs` files
live, see below) and the *data* root (where endpoints create their own
folders) are separate directories: the tree being scanned never becomes a dump
directory. The data root matches the TypeScript gateway's boundary
(`packages/underload/service/server.ts:16`, `ROOT/../temporary/dump`) and is never
created eagerly — whoever writes first creates its own folder below it. The first
endpoints that actually write are the two REST samples, `pets` and `locations`, and their
exact files are documented in
[Endpoints as they behave on the wire](#endpoints-as-they-behave-on-the-wire).

### Where the server answers

Four paths belong to the **framework**, not to an endpoint file: `server::app`
registers them itself, and an endpoint must not take any of them (they are reserved
paths — the router is built in one `app()` call, so a discovered route that claims one
of them panics at startup instead of shadowing it; the exact responses are covered by
the package's HTTP tests, `tests/server_http.rs`).

| Method | Path | What it is |
| --- | --- | --- |
| `GET` | `/` | the interactive playground: one embedded HTML page, served from **this** origin with **no external assets** (no CDN, no separate static mount), which then calls the endpoints on the same origin |
| `GET` | `/playground.css` | the page's stylesheet, `include_str!`d into the executable (the document carries no inline `<style>`, which is what keeps the strict CSP honest) |
| `GET` | `/playground.js` | the page's script, `include_str!`d into the executable (no inline `<script>`, and the DOM is built with `textContent`, never `innerHTML`) |
| `GET` | `/v1/services/routes` | JSON listing of the compiled-in endpoints — one entry per mounted `(method, path, port)`, each carrying `method`, `path` and `summary` plus `port` only for a group that declared one, i.e. exactly what the playground offers. The table is **not** filtered by port, so it describes every listener this process compiles in; it is itself served only on the default listener, because the builtins are not mounted on a declared one |

```bash
curl -i http://127.0.0.1:8000/                     # playground HTML (same origin)
curl -i http://127.0.0.1:8000/playground.css       # the embedded stylesheet
curl -i http://127.0.0.1:8000/playground.js        # the embedded script
curl -s http://127.0.0.1:8000/v1/services/routes   # the endpoint listing
```

Every one of those four responses carries `Cache-Control: no-store` (they are compiled
into the binary, so a cached copy is a different version of the tool),
`X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer` and a
`Content-Security-Policy` of `default-src 'self'` with **no `'unsafe-inline'`** and no
second origin — the playground therefore works on a LAN with no internet, and a
response body full of markup is displayed as text rather than executed.

The listing is the compiled-in set only, so today it is twenty-three rows: the three `ANY`
rows of the [harness gateway](#harness-gateway-v1harness), the four `ANY` rows of the provider
bridge (`packages/typecrate/provider/endpoint/provider/provider-route.rs`, whose contract lives in
`packages/typecrate/provider`) — which come SECOND because that route file sorts between the harness
and this package — plus this package's fifteen sample routes: the two `echo` ones, `health`, and the
six routes each REST sample compiles in (`locations` and `pets`, one row per
`GET`/`POST`/`GET`/`PUT`/`PATCH`/`DELETE`) — plus the rows that declare a port, which is five of the
twenty-three: all four provider rows carry `, port: 8800`, and `health` is written twice in its route
file, once for the default listener and once with `, port: 8010`. The listing is **not filtered by
port**, so one row per mounted `(method, path, port)` means that `health` path legitimately appears
twice. Every other
`@underload/service` endpoint is still only on the TS gateway. Its rows are
**generated**, not hand-maintained: each route file declares its endpoints once through
`crate::service_routes!`, which emits both the `register` fn and that module's
`ENDPOINTS` slice from the same tokens (see
[Routes are compiled in at build time](#routes-are-compiled-in-at-build-time)), and the
generated `route_metadata()` concatenates those slices in registration order. A row is
`method`/`path`/`summary`, plus `port` only when its group declared one — no module
identifier, no scan root, no `#[path]` — so the listing is safe to serve on the LAN. The four
builtins above are deliberately not part of it: the listing answers "what endpoints does this
build compile in", not "what does the socket accept".

That answer in full, in registration order. On the wire it is one compact array; it is
split here one row per line so the whole set is readable, and every summary is verbatim
the text its route file declares:

```json
[{"method":"ANY","path":"/v1/harness","summary":"Underload harness service document"},
{"method":"ANY","path":"/v1/harness/stream","summary":"Underload harness realtime stream (harness.v1 WebSocket)"},
{"method":"ANY","path":"/v1/harness/{*rest}","summary":"Underload harness API resources"},
{"method":"ANY","path":"/providers/private/v1/chat/completions","summary":"OpenAI-compatible chat completions relay","port":8800},
{"method":"ANY","path":"/providers/private/v1/responses","summary":"OpenAI-compatible responses relay","port":8800},
{"method":"ANY","path":"/providers/private/v1/models","summary":"List the served model catalog","port":8800},
{"method":"ANY","path":"/providers/private/v1/stats","summary":"Report provider token stats, or reset one model's stats","port":8800},
{"method":"POST","path":"/v1/services/echo","summary":"Echoes the posted `value` unchanged"},
{"method":"GET","path":"/v1/services/echo/{value}","summary":"Echoes `{value}`, with `?prefix=` applied"},
{"method":"GET","path":"/v1/services/health","summary":"Reports the service name and version"},
{"method":"GET","path":"/v1/services/health","summary":"Reports the service name and version on the isolated 8010 listener","port":8010},
{"method":"GET","path":"/v1/services/locations","summary":"Lists every stored location, `?city=` narrows by exact city"},
{"method":"POST","path":"/v1/services/locations","summary":"Creates a location and answers 201 with it"},
{"method":"GET","path":"/v1/services/locations/{id}","summary":"Returns one location by id, or 404 when the id is unknown"},
{"method":"PUT","path":"/v1/services/locations/{id}","summary":"Replaces one location by id, or 404 when the id is unknown"},
{"method":"PATCH","path":"/v1/services/locations/{id}","summary":"Updates only the sent fields of one location, or 404 when the id is unknown"},
{"method":"DELETE","path":"/v1/services/locations/{id}","summary":"Removes one location by id and answers 204, or 404 when the id is unknown"},
{"method":"GET","path":"/v1/services/pets","summary":"Lists every stored pet"},
{"method":"POST","path":"/v1/services/pets","summary":"Creates a pet and answers 201 with it"},
{"method":"GET","path":"/v1/services/pets/{id}","summary":"Returns one pet by id, or 404 when the id is unknown"},
{"method":"PUT","path":"/v1/services/pets/{id}","summary":"Replaces one pet by id, or 404 when the id is unknown"},
{"method":"PATCH","path":"/v1/services/pets/{id}","summary":"Updates only the sent fields of one pet, or 404 when the id is unknown"},
{"method":"DELETE","path":"/v1/services/pets/{id}","summary":"Removes one pet by id and answers 204, or 404 when the id is unknown"}]
```

The order is the scanner's byte-wise order of the route files, so
`packages/typecrate/harness/endpoint/harness/harness-route.rs` comes first (T6), then the second
foreign tree `packages/typecrate/provider/endpoint/provider/provider-route.rs`, then
`endpoints/echo/echo-route.rs`, `health-route.rs`, `locations-route.rs` and `pets-route.rs` — the
`*-core.rs` files sitting next to them are never scanned, so they cannot change this order; inside
one route file it is the order of the `crate::service_routes!` groups, and inside a group the order
of its verbs — which is why the two `health` rows sit next to each other, the unported one first.
The `port` key appears on five rows (the four provider rows and the second `health` one), always
last, and never as `"port": null`: a group that declares
no port simply omits the key (`EndpointMeta`'s last field carries
`skip_serializing_if = "Option::is_none"`, so no pre-port row changed shape). And the set is not
only prose: `scripts/check-playground.ts` pins it row-by-row in rail order (`LISTING_JSON`), so
`npm run check:ui -- --base <origin>` fails the moment a running server lists a different
method, path, summary or port.

**There is no OpenAPI document, and that is the answer for a path on two listeners.** This crate
generates no OpenAPI surface at all — no `utoipa`/`async-openapi` dependency, no `#[endpoint]`
attribute, no `OpenApi` value anywhere in `src/` — so the listing above *is* the machine-readable
description a build publishes, and a consumer that wants one reads `GET /v1/services/routes`.
Why that matters for the duplicated path: an OpenAPI **path item is keyed by path alone**, so the
two `GET /v1/services/health` declarations would have collapsed into one entry with one surviving
summary, and which summary survived would be an accident of the generator. The listing has no such
key. It is an ordered array with no merge and no last-write-wins, so both declarations are
published verbatim, in declaration order, and what tells them apart is the `port` key plus their
deliberately different summaries. The listing is also **not scoped to a listener** — it describes
every listener the process compiles in, while being mounted only on the default one — so "what
runs on 8010" or "what runs on 8800" is a filter on the `port` key, not a per-port document. Per-port `servers` entries
were considered and rejected: they would mean inventing an OpenAPI document this service does not
have, rather than describing the one it does. `tests/server_http.rs` pins the settlement exactly:
both rows as full tuples in declaration order, and no
`openapi`/`paths`/`servers`/`components` key anywhere in the published bytes
(`a_path_declared_on_two_ports_is_described_twice_and_never_merged`).

From another device the same URLs are
`http://<this machine's LAN ip>:8000/` and
`http://<this machine's LAN ip>:8000/v1/services/routes` — see the bind/firewall notes
above for what makes that reachable in practice. All four builtins are part of the
native router.

### The playground

What `GET /` actually does (`src/server/playground.js`, no framework, no build step):

- **One automatic request.** At load the page fetches `GET /v1/services/routes` and turns
  every row into a searchable rail (`method`, `path`, `summary`); the search box filters
  all three fields. Nothing else is sent until you press Send, so opening the tool cannot
  call a write endpoint by accident. The first listed entry is loaded into the composer so
  the tool is usable without a click. A path published on two listeners is listed twice and
  shown twice, and the rail names the listener each row belongs to: a row whose group declared
  a port renders that port as its own marker and carries it in its accessible name, while a row
  with no declared port renders no marker at all — the absence is what says "default listener".
  Selecting a ported row also states, in the composer's state line, that **Send is dispatched on
  this origin and never on that port**: the page is served only by the default listener and fetches
  `mode: "same-origin"`, so its marker names the listener the route was declared for, not the one
  that answers — the marker and that sentence are pinned as exact text
  (`scripts/check-playground.ts`). Cross-origin fetching is deliberately not implemented, so the
  honest option was wording, not a second origin in the CSP.
  Selection is keyed on the row's index in the listing rather than on `method` + `path`, so a
  duplicated path can have exactly one current row, one per listener
  (`scripts/check-playground.ts` pins the marker text and that count). If that one request fails, the reason stays on
  screen — it survives filter keystrokes — together with a **Try again** button that
  re-runs the request in place, so a restart of the server needs no reload of the page.
- **Method badges are class-coloured, never styled from text.** `get`/`head` read as
  reads, `post` as a write, `put`/`patch` as replacements, `delete` as a removal, and every
  other verb (`options`, `trace`, `connect`, or anything a future route adds) keeps the
  documented neutral badge. The method name only ever becomes a `data-method` attribute,
  so no style value is derived from server text.
- **The composer is derived from the template, never guessed.** Method and path are
  read-only (they always come from the listing), every `{param}` in a path becomes one
  required input, and a body editor appears only for `POST`/`PUT`/`PATCH` — with a starter
  body for this package's own `POST /v1/services/echo` and `{}` for any other
  body-accepting method, so a new endpoint needs no change here. The body is sent with any
  surrounding whitespace trimmed (JSON does not read it, and a pasted newline is otherwise
  invisible). Query parameters and headers are key/value rows: repeated keys survive,
  blank rows are dropped.
- **Invalid input is reported, not sent.** An empty path parameter, an unsupported
  placeholder, a body that is not valid JSON, an illegal header name, a browser-forbidden
  header (`host`, `origin`, `cookie`, …) or a repeated header stops the request and names
  the problem in the composer. A path value is percent-encoded including `/`, `?` and `#`
  (so it cannot change which route is hit — the router decodes it back), and query values
  go through `URLSearchParams`, so a value cannot invent `&`, `#` or another origin.
  Header names that collide with `Object.prototype` members (`constructor`, `toString`,
  `__proto__`) are ordinary headers here: the lookup tables have null prototypes, so
  nothing is refused or called a duplicate because of an inherited property.
- **Requests cannot leave this origin.** `mode: "same-origin"` plus `redirect: "error"`
  (also on the metadata request), `credentials: "same-origin"`, `cache: "no-store"`, and a
  30-second client-side watchdog. **Ctrl+Enter** sends while the composer is idle; while a
  request is in flight Send is locked (requests are not queued) and **Esc** or **Cancel**
  aborts it.
- **Whatever came back is shown.** Status pill, tone-driven from the class stylesheet:
  `ok` for `2xx`, `error` for `4xx`/`5xx`, and `redirect`/`info` for `3xx`/`1xx` — the
  last two are styled and implemented but cannot appear today, because the page fetches
  with `redirect: "error"` (a `3xx` becomes a failed request) and the fetch API never
  exposes a `1xx`. Then the exact URL the page built, the response headers sorted, the
  body pretty-printed when it is JSON and shown verbatim otherwise, plus the wire size and
  the elapsed time. A `4xx`/`5xx` still renders the service's own text, and the three
  no-response states are explicit: cancelled, timeout, and "the request never produced a
  response".
- **Untrusted text stays text.** Every server-supplied string goes in through
  `textContent`/`createElement`, so an echo of `<img src=x onerror=alert(1)>` displays
  those characters; there is no `innerHTML`, no `eval`, no inline script or style, and the
  CSP therefore grants no `'unsafe-inline'` and no second origin.

Drive it without a browser: `npm run check:ui` (hermetic) or
`npm run check:ui -- --base http://127.0.0.1:8000` against a running server — see
[Scripts](#scripts).

### Endpoints as they behave on the wire

The sample routes under `examples/endpoints/**` — each mounted by its
`<resource>-route.rs` and implemented in the `<resource>-core.rs` beside it (see
[How an example endpoint is laid out](#how-an-example-endpoint-is-laid-out)), answered
exactly as listed here:

| Method | Path | Response |
| --- | --- | --- |
| `GET` | `/v1/services/health` | `200 {"service":"typecrate-services","version":"1.0.2"}` |
| `GET` | `/v1/services/echo/{value}` | `200 {"value":"<value>"}` |
| `GET` | `/v1/services/echo/{value}?prefix=pre-` | `200 {"value":"pre-<value>"}` |
| `POST` | `/v1/services/echo` with `{"value":"x"}` | `200 {"value":"x"}` |
| `POST` | `/v1/services/echo` with a truncated JSON body | `400 Failed to parse the request body as JSON: ...` |
| `POST` | `/v1/services/echo` with `{"value":{"a":1}}` or a missing `value` | `422 Failed to deserialize the JSON body ...` |
| `GET` | `/v1/services/locations` | `200 [...]`, every stored location in ascending id order, `200 []` when nothing is stored |
| `GET` | `/v1/services/locations?city=Berlin` | `200 [...]` narrowed to an **exact** `city` match; an absent or empty `city` means no filter, and an unknown query key is tolerated |
| `POST` | `/v1/services/locations` with `{"name":"Flagship store","city":"Berlin","country":"DE"}` | `201 {"id":1,"name":"Flagship store","city":"Berlin","country":"DE"}` plus `location: /v1/services/locations/1` |
| `GET` | `/v1/services/locations/{id}` | `200` the record; `404 {"error":"no location with id 7"}` for an unknown id; `400` when `{id}` is not a number |
| `PUT` | `/v1/services/locations/{id}` with the **whole** record | `200` the replacement; `404` for an unknown id, because `PUT` never creates |
| `PATCH` | `/v1/services/locations/{id}` with `{"city":"Munich"}` or `{}` | `200` the record with only the sent fields changed (`{}` changes nothing, an absent or `null` field keeps its value); `404` for an unknown id |
| `DELETE` | `/v1/services/locations/{id}` | `204` with **no body**; `404` for an unknown id |
| `GET` | `/v1/services/pets` | `200 [...]`, every stored pet in ascending id order, `200 []` when nothing is stored (no query filter) |
| `POST` | `/v1/services/pets` with `{"name":"Rex","species":"dog","age":3}` | `201 {"id":1,"name":"Rex","species":"dog","age":3}` plus `location: /v1/services/pets/1` |
| `GET` | `/v1/services/pets/{id}` | `200` the record; `404 {"error":"no pet with id 7"}` for an unknown id; `400` when `{id}` is not a number |
| `PUT` | `/v1/services/pets/{id}` with the **whole** record | `200` the replacement; `404` for an unknown id, because `PUT` never creates |
| `PATCH` | `/v1/services/pets/{id}` with `{"age":4}` or `{}` | `200` the record with only the sent fields changed (`{}` changes nothing, an absent or `null` field keeps its value); `404` for an unknown id |
| `DELETE` | `/v1/services/pets/{id}` | `204` with **no body**; `404` for an unknown id |
| `HEAD` | any path registered as `GET` (e.g. `/v1/services/health`) | the `GET`'s status and headers with **no body** — axum answers `HEAD` for every `GET` route, which is why a wrong method there reports `405 allow: GET,HEAD`. The listing and the playground still report only the declared `GET` |
| any | a registered path, unsupported method (e.g. `DELETE /v1/services/health`, `OPTIONS` preflight) | `405` |
| any | an unregistered path (also `..%2F` tricks) | `404` |

The two REST samples are the crate's first **writing** endpoints, and they follow one
contract each: `pets` and `locations` behave identically apart from their record fields and
the locations-only `?city=` filter.

- `POST` answers `201` with the created record and a `location` header that points at
  `GET /v1/services/<resource>/{id}` on this same origin. Every field is required —
  `name`/`species`/`age` for a pet, `name`/`city`/`country` for a location.
- A collection `GET` answers the whole array in ascending id order, and `[]` rather than a
  `404` when nothing is stored.
- `PUT` replaces an existing record completely and **never creates** one: an unknown id is
  `404`, not an insert. `PATCH` writes only the fields it is sent, so an absent field or an
  explicit `null` keeps the stored value and `{}` is a valid no-op.
- `DELETE` removes the record and answers `204` with an empty body; an unknown id is `404`.
- Ids are per resource, and the next `POST` always answers `max(stored id) + 1` — an empty
  store therefore starts at `1`. A freed id comes back exactly when the deleted record held the
  **highest** id: after `DELETE /v1/services/pets/1` on a store that only held `1`, the next
  `POST` answers `1` again, while with `1` and `2` stored that same delete leaves `2` highest, so
  the next `POST` answers `3` and the hole at `1` stays (nothing renumbers the survivors).
- `{id}` has to be a number: `/v1/services/pets/abc` is a `400` from the path extractor and
  never reaches the store.

The JSON body rules are the framework's own, shared with `echo`: a request without
`Content-Type: application/json` is a `415` whose body is the axum rejection naming the
media type, a truncated body is a `400 Failed to parse the request body as JSON: ...`, and a
body that does not fit the record — a missing `age`, or `"age":"three"` — is a
`422 Failed to deserialize the JSON body ...`. None of those three ever touches the store.
There is no transport-level size refusal: a valid body of any size reaches the extractor
(`DefaultBodyLimit::disable()`), and the extractor's own schema decides validity.

```bash
curl -i http://127.0.0.1:8000/v1/services/health
curl -i "http://127.0.0.1:8000/v1/services/echo/there?prefix=pre-"   # {"value":"pre-there"}
curl -i -X POST -H 'Content-Type: application/json' \
     --data '{"value":"round-trip"}' http://127.0.0.1:8000/v1/services/echo
```

A multi-byte path segment survives routing and serialisation
(`GET /v1/services/echo/%F0%9F%98%80` → `{"value":"😀"}`), and `%2F` inside a path
parameter is decoded (`/v1/services/echo/a%2Fb` → `{"value":"a/b"}`).

The `pets` sample end to end, i.e. the walkthrough the statuses above describe:

```bash
curl -i -X POST -H 'Content-Type: application/json' \
     --data '{"name":"Rex","species":"dog","age":3}' http://127.0.0.1:8000/v1/services/pets
#   201 Created
#   location: /v1/services/pets/1
#   {"id":1,"name":"Rex","species":"dog","age":3}

curl -s http://127.0.0.1:8000/v1/services/pets/1   # 200 {"id":1,"name":"Rex","species":"dog","age":3}
curl -s http://127.0.0.1:8000/v1/services/pets     # 200 [{"id":1,"name":"Rex","species":"dog","age":3}]
curl -s http://127.0.0.1:8000/v1/services/pets/7   # 404 {"error":"no pet with id 7"}

# PATCH writes only what it is sent: name and species stay exactly as they were.
curl -i -X PATCH -H 'Content-Type: application/json' \
     --data '{"age":4}' http://127.0.0.1:8000/v1/services/pets/1
#   200 {"id":1,"name":"Rex","species":"dog","age":4}

# PUT replaces the record with what it is sent, and it does not create.
curl -i -X PUT -H 'Content-Type: application/json' \
     --data '{"name":"Rex","species":"dog","age":5}' http://127.0.0.1:8000/v1/services/pets/1
#   200 {"id":1,"name":"Rex","species":"dog","age":5}
curl -i -X PUT -H 'Content-Type: application/json' \
     --data '{"name":"Max","species":"cat","age":1}' http://127.0.0.1:8000/v1/services/pets/7
#   404 {"error":"no pet with id 7"}

curl -i -X DELETE http://127.0.0.1:8000/v1/services/pets/1
#   204 No Content, empty body

curl -s http://127.0.0.1:8000/v1/services/pets     # 200 []
curl -i -X POST -H 'Content-Type: application/json' \
     --data '{"name":"Rex","species":"dog","age":3}' http://127.0.0.1:8000/v1/services/pets
#   201 {"id":1,...} - the store is empty again, so `max(stored id) + 1` is 1: the deleted
#   highest id is handed straight back (see the id rule above)
```

The `locations` sample, where the list filter is the part worth pinning:

```bash
curl -i -X POST -H 'Content-Type: application/json' \
     --data '{"name":"Flagship store","city":"Berlin","country":"DE"}' \
     http://127.0.0.1:8000/v1/services/locations
#   201 Created
#   location: /v1/services/locations/1
#   {"id":1,"name":"Flagship store","city":"Berlin","country":"DE"}

curl -i -X POST -H 'Content-Type: application/json' \
     --data '{"name":"Warehouse","city":"Hamburg","country":"DE"}' \
     http://127.0.0.1:8000/v1/services/locations
#   201 Created
#   location: /v1/services/locations/2
#   {"id":2,"name":"Warehouse","city":"Hamburg","country":"DE"}

curl -s "http://127.0.0.1:8000/v1/services/locations"
#   200 [{"id":1,"name":"Flagship store","city":"Berlin","country":"DE"},
#        {"id":2,"name":"Warehouse","city":"Hamburg","country":"DE"}]

curl -s "http://127.0.0.1:8000/v1/services/locations?city=Berlin"
#   200 [{"id":1,"name":"Flagship store","city":"Berlin","country":"DE"}]

# The match is exact, so case matters; an unknown key is tolerated, not an error.
curl -s "http://127.0.0.1:8000/v1/services/locations?city=berlin&lang=en"
#   200 []

curl -s "http://127.0.0.1:8000/v1/services/locations?city="
#   200 the whole list again - an empty value is no filter

curl -i -X PATCH -H 'Content-Type: application/json' \
     --data '{"country":"DEU"}' http://127.0.0.1:8000/v1/services/locations/2
#   200 {"id":2,"name":"Warehouse","city":"Hamburg","country":"DEU"}
```

**Where those records live.** `pets` and `locations` write one plain JSON array each, below
the *data* root and never below the scan root: `<database-root>/pets/pets.json` and
`<database-root>/locations/locations.json`. The root is the one already configured by
`--database-root <dir>` / `TYPECRATE_SERVICES_DATABASE_ROOT` (see the settings table above),
so nothing new is introduced here — only two more folders below it, on the same
"whoever writes first creates its own folder" rule. A folder or file that does not exist yet
reads as the empty store, the first write creates it, and the record set survives a restart
because the file **is** the store: there is no database and no cache to invalidate, and id
numbering after a restart is still `max(stored id) + 1` of the records actually in the file, so
a restart cannot re-number what survived — and an id whose record was deleted is available
again once it was the highest one.

Embedding instead of launching: `typecrate_services::server::app(state)` returns the
exact router the executable serves, so a host can mount it on its own listener —
which is how `tests/server_http.rs` runs every HTTP assertion against a real socket
without duplicating the route table.

```rust
use typecrate_services::server::{AppState, app};
let router = app(AppState::new("D:\\data"));   // axum::Router, ready for axum::serve
```

## Harness gateway (`/v1/harness`)

`@typecrate/harness` (`packages/typecrate/harness` — its own workspace, crate `typecrate-harness`)
owns the ported `/v1/harness` control plane: the REST resources, the `harness.v1` WebSocket
stream, and the store below the database root. That crate has no dependency on this one, and this
one implements none of it — the bridge between them is **one discovered route file that lives in
the harness package**:

```text
packages/typecrate/harness/endpoint/harness/harness-route.rs
```

The repository-root scan compiles it into this crate like any other route file (the `-route.rs`
suffix inside an `endpoint` directory is the whole rule — see
[Routes are compiled in at build time](#routes-are-compiled-in-at-build-time)), and what it
contains is three handler wrappers plus one `crate::service_routes!` block: read
`AppState::database_root`, hand the whole `axum::Request` to
`typecrate_harness::api::handle_request` / `handle_stream`, return the `Response`. The harness
resolves its own package root (`package_root.rs`, baked from its own `CARGO_MANIFEST_DIR`) and its
own runtime per database root, so this gateway answers exactly what
`cargo run --bin typecrate-harness-server` answers on the same directory.

| Verb | Path | Handler | What it is |
| --- | --- | --- | --- |
| `ANY` | `/v1/harness` | `harness_root` | the boot document: `service`, `api_root`, `epoch`, `links`, capabilities, limits |
| `ANY` | `/v1/harness/stream` | `harness_stream` | the `harness.v1` WebSocket mount |
| `ANY` | `/v1/harness/{*rest}` | `harness_api` | every other mount-relative resource, including the harness's own `404`/`405`/`413`/`415` sentences |

**`ANY` is a listing token, not a wire verb.** axum 0.8 has no `MethodFilter::Any` constant, so
`crate::service_routes!` resolves the verb `ANY` to `axum::routing::any(handler)` and prints the
literal `"ANY"` in `GET /v1/services/routes` (`src/server/metadata.rs`, "The `ANY` verb"). A mount
registered that way asks no verb test at the router, which is exactly what the harness needs: its
`405` names the allowed verbs of the route *it* matched, and the stream mount answers a `GET`
without upgrade headers with its own contract `400`. `tests/server_http.rs` dispatches the literal
`ANY` verb against all three rows, and `tests/harness_gateway.rs` proves the real verbs, the
upgrade, and that the STATIC `/v1/harness/stream` wins over the `{*rest}` catch-all (the two
handlers answer a wrong verb with two different sentences, so a precedence regression cannot hide
behind a status code).

The dependency is a **path dependency**, next to axum/tokio/serde:

```toml
[dependencies]
typecrate-harness = { path = "../harness" }
```

The edge points one way only: `typecrate-harness` declares no path dependencies, so there is no
cycle. axum's `ws` feature is enabled here for the same reason — the discovered module and the
harness library compile axum as one build unit, and `/v1/harness/stream` upgrades.

```bash
curl -s  http://127.0.0.1:8000/v1/harness            # the boot document
curl -s  http://127.0.0.1:8000/v1/harness/health     # {"ok":true,"sessions":N,"epoch":"…"}
curl -s  http://127.0.0.1:8000/v1/harness/sessions   # the paged collection (`items`/`limit`/…)
curl -s  http://127.0.0.1:8000/v1/harness/tools      # the tool catalogue (`timeNow` is one row)
curl -s -X POST -H 'content-type: application/json' \
     -d '{"harness":"instruct"}' \
     http://127.0.0.1:8000/v1/harness/sessions       # 201 + {"session":{…}}
curl -s  http://127.0.0.1:8000/v1/services/routes    # the three `ANY` rows come FIRST
```

and the stream, on the same listener as everything else — the subprotocol has to be offered, the
`101` echoes it and carries `X-Harness-Epoch`:

```bash
websocat -H 'Sec-WebSocket-Protocol: harness.v1' ws://127.0.0.1:8000/v1/harness/stream
# → {"type":"welcome","protocol":"harness.v1","epoch":"…","limits":{…}}
# → {"type":"subscribe","subscription_id":"s1","scope":"session","session_id":"<id>"}
# → {"type":"subscription_state","subscription_id":"s1","epoch":"…",…}
```

A plain `GET /v1/harness/stream` with no upgrade headers is the contract's
`400 GET /stream expects a WebSocket upgrade (Sec-WebSocket-Key/Version) for the harness.v1
subprotocol.`, and any path under the mount that is not a resource is the harness's own
`404 Unknown API route: …` — the catch-all hands over, it does not swallow.

Because the harness tree is a **brand-new `endpoint` folder** outside every previously watched
tree, adding it needed one explicit re-scan: `npm run discover` (the snapshot step every npm script
already runs), or by hand `TYPECRATE_SERVICES_RESCAN=<anything> cargo build`. See
[Rebuild tracking](#rebuild-tracking-what-re-runs-the-scan-and-what-needs-a-re-scan).
`scripts/check-playground.ts` pins the playground rail row by row (`LISTING_JSON`), so it has to
carry these three rows too; that script is not part of the Rust gate.

### Gateway headers, preflights and body limits

`server::app` wraps the whole router in one outermost layer (`src/server/mod.rs::gateway`) that
reproduces the middleware stack of the TS host
(`packages/underload/service/src/server/start.ts:415-444`):

- every non-preflight response carries `Access-Control-Allow-Origin: *`,
  `Access-Control-Allow-Methods: *`, `Access-Control-Allow-Headers: *`,
  `Access-Control-Expose-Headers: *` and `Access-Control-Allow-Private-Network: true`. Chrome
  requires the last one on any preflight that targets a private/LAN address, and hono's `cors()`
  does not emit it, which is why the TS host sets it in its own middleware. The expose wildcard
  is what makes every non-credentialed response header browser-readable (a `location`, `allow`
  or Comfy/provider custom header would otherwise be hidden).
  `Access-Control-Allow-Credentials` is never sent: a `*` origin and credentials cannot be
  combined, and this host has no auth to protect;
- a CORS **preflight** — an `OPTIONS` that carries `Access-Control-Request-Method` — is answered
  with a header-only `204` before routing, exactly as hono's `cors()` does. The answer now
  validates and echoes the requested method (`Access-Control-Allow-Methods`) and the requested
  header names (`Access-Control-Allow-Headers`, legal names only, de-duplicated, in request
  order), with `authorization` always named explicitly because Fetch's wildcard never authorises
  that header; if no method/header is declared, the transport's `*` stays in place. The
  `Origin` is never parsed or rejected, so every origin — including the literal `null` — is
  accepted. A bare `OPTIONS` without `Access-Control-Request-Method` is still routed, so
  `OPTIONS /v1/services/pets` keeps the documented `405` + `allow` and `OPTIONS /v1/harness`
  keeps the harness's own `Use GET for /v1/harness.`;
- there is **no request-body cap** on any listener: `app_for` mounts
  `DefaultBodyLimit::disable()`, which also turns off axum's own 2 MiB default, so no route can
  be refused by the transport before it reads the body. The harness bridge is outside that layer
  by construction (it reads `Request` and applies the harness's own admission policy, also
  unlimited today), so nothing in a services process refuses a body on size
  (`axum-core-0.5.6/src/extract/default_body_limit.rs` explains why a `DefaultBodyLimit` never
  governed the bridge). The transport behaviour is pinned by `tests/server_http.rs`
  (`post_echo_accepts_a_body_over_one_mib`,
  `rest_post_accepts_a_body_over_one_mib_on_the_json_extractor`, and the Comfy listener test).

The two TS behaviours that are **not** reproduced are the gateway's `307` worker-redirect tier
and the per-group **process forking** behind it: the TS host forks one worker process per
endpoint group and answers a request that belongs to another group with a `307` to that group's
port. This crate has the ports but neither the redirect nor the fork — every listener lives in
**one process**, on one tokio runtime, and a request reaches its group only by being sent to that
group's port in the first place. Nothing here forwards, proxies or redirects, so a client that
dials the default listener gets the default listener's paths and a `404` for the rest. Bind
addresses are unchanged (`0.0.0.0:8000` unless `--addr`/`--port`/`TYPECRATE_SERVICES_ADDR` says
otherwise), and the extra listeners are **derived from the route table** through
`server::declared_ports()` rather than configured: the bin binds exactly the ports the compiled-in
groups declare, no more and no less.

## Routes are compiled in at build time

There is **no runtime route registry**. `build.rs` scans the tree for `*-route.rs` files
before the crate compiles, writes `$OUT_DIR/service_routes.rs`, and `src/lib.rs` includes
it at crate scope; the generated `register_routes(router, port)` chains every discovered route
file into the `Router` being built — the `port` argument is the listener that router serves, so
each route file mounts only the groups that declare it — and the generated `route_metadata`
concatenates the same modules' `ENDPOINTS` into the endpoint listing, unfiltered by port. A
route that does not type-check is a normal
`rustc` error pointing at that route file — or at the `*-core.rs` file holding its
handler — never a failed import at request time.

Discovery rules (`build_support/`):

- Scan root: the **repository root** by default (this package's directory, three
  levels up). Override with the compile-time variable
  `TYPECRATE_SERVICES_ROUTE_ROOT` — a relative value resolves against this package,
  so `.` means "this package" and `../../..` means the default. An empty value means
  "use the default".
- A route file is **`*-route.rs`**: a non-empty stem followed by the exact lowercase
  `-route` suffix and `.rs` (`pets-route.rs`, `locations-route.rs` — the convention is an
  all-lowercase file name), **inside an `endpoint` or `endpoints` directory** — the same
  directory rule the TypeScript scanner uses, so `src/pets-route.rs` stays a plain module.
  The suffix match is exact, so `pets-Route.rs` and `pets-route.RS` are not route files
  either.
- **Anything that is not `*-route.rs` is ignored** — silently, by name, with no
  diagnostic. That is what keeps the implementation files (`*-core.rs`, see
  [How an example endpoint is laid out](#how-an-example-endpoint-is-laid-out)), `mod.rs`,
  `*.test.rs` / `*.spec.rs` and `*-route.ts` out of the generated table. A file below an
  endpoint tree is compiled only when a route file pulls it in with `#[path]`, never
  because the scanner walked past it.
- The walk is gitignore-aware (`.gitignore`, `.ignore`, `.git/info/exclude` inside
  the tree), skips hidden trees, never follows symlinks, and prunes
  `node_modules`/`target`/`dist`/`pkg`/`.rust`/`.turbo`/`temp`/`tmp`/… by name even
  where no ignore rule exists. Ignore files *above* the scan root and the user's
  global gitignore are **not** consulted, so the generated table does not change
  between machines.
- Registration order is the scanner's deterministic order (byte-wise comparison of
  the scan-root-relative path), and the generated file is rewritten only when its
  bytes change — re-scanning an unchanged tree never triggers a recompile.

**Naming migration: the rule changed from a prefix to a suffix.** The scanner used to
pick up a `service-route*` **prefix** (`service-route.rs`, `service-route-echo.rs` and
any `-suffix` variant). It now picks up only a `-route.rs` **suffix**, and the old
spellings are **silently ignored**: nothing errors and nothing warns, a file that does not
match just drops out of the build, so its routes leave both the router and
`GET /v1/services/routes`. Renaming a route file *away* from a matching name is therefore
the step that removes a route. The one old name that still matches the new rule is the
bare `service-route.rs`, whose stem is `service`: it keeps compiling, and it should still
be renamed to `<resource>-route.rs`, because the stem is the part that says which resource
the file mounts.

### How an example endpoint is laid out

Every example follows one two-file template: a **route file** that describes the route and
nothing else, and a **core file** that holds the implementation.

```text
examples/endpoints/<resource>/
    <resource>-route.rs   # lightweight: module docs + one #[path] mod pulling the core file
                          # + a use of the handler fns + the single crate::service_routes! block
                          # (routes + summaries only; no DTOs, no storage, no handler bodies)
    <resource>-core.rs    # the implementation: DTOs, storage helpers, handler fns.
                          # Compiled only because the route file pulls it in via
                          # #[path = "<resource>-core.rs"] mod handlers;
                          # ignored by the scanner because its name is not *-route.rs.
```

The concrete set today is exactly that shape, one pair per sample resource:

```text
examples/endpoints/echo/echo-route.rs             examples/endpoints/echo/echo-core.rs
examples/endpoints/health/health-route.rs         examples/endpoints/health/health-core.rs
examples/endpoints/locations/locations-route.rs   examples/endpoints/locations/locations-core.rs
examples/endpoints/pets/pets-route.rs             examples/endpoints/pets/pets-core.rs
```

**Why the route file stays that small.** A route file is the unit the framework consumes:
the scanner finds it by name, the generated table names its module, and its single
`crate::service_routes!` block is the one place that produces **both** the mounted router
and the `GET /v1/services/routes` row (see
[Routes are compiled in at build time](#routes-are-compiled-in-at-build-time)). Everything
that pairing needs is a path literal, the verbs that path answers with their handler names and
one summary per verb, plus an optional `, port:` naming a listener — a handful of lines — while
DTOs, storage helpers and handler bodies sit one `#[path]` away instead of bloating the
file the build reads.

**How the core file gets compiled: never by name.** The route file declares
`#[path = "<resource>-core.rs"] mod handlers;`, so `rustc` reads the core file as a module
nested **inside** the route module, and the route file pulls the handler fns into scope
with `use handlers::<fn>;` before the macro block names them. The scanner ignores the core
file because its name is not `*-route.rs`, so one resource is discovered exactly once, with
one generated identifier, no matter how many implementation files lie next to it.

**The rule that keeps this intact: an implementation file must not be named
`*-route.rs`.** A `pets-route-impl.rs` would be discovered as a route module of its own,
and the generated table asks every discovered module for `register` **and** `ENDPOINTS` —
so a plain implementation file fails to compile, and one that did expose them would mount
and list the same resource a second time. Implementation files are `*-core.rs`, and only
the route file carries the macro.

**Adding an endpoint the same way (the two-file workflow).**

1. Create `examples/endpoints/<resource>/<resource>-route.rs` **and**
   `<resource>-core.rs` inside an `endpoint` or `endpoints` directory — the pair, because
   only the route file is ever discovered.
2. Put the DTOs, the storage helpers and the handler fns in the core file as `pub` items,
   and put the `#[path = "<resource>-core.rs"] mod handlers;` plus the `use` lines in the
   route file.
3. Declare every route once in the route file's single `crate::service_routes!` block, **path
   first**: a path literal, `=>`, then a `{ ... }` group whose entries are
   `VERB: handler, "summary";` — one per verb that path answers — closed by `;`. Add
   `, port: N` between the closing brace and that `;` when the group belongs to a listener of
   its own instead of the default one. A summary belongs to one verb entry — not to the file
   name, not to the path and not to the group as a whole — so renaming a file never changes a
   listing row. Two groups that share a path must summarise differently: the listing has no
   other way to say which listener a row belongs to.
4. Rebuild: see [Rebuild tracking](#rebuild-tracking-what-re-runs-the-scan-and-what-needs-a-re-scan)
   for what re-runs the scan. The new row then appears in `GET /v1/services/routes` and in
   the playground rail with nothing else touched.

**What the split does not change is the wire surface.** The `*-route.rs` rename and the
two-file layout are purely internal file organisation: the twenty-three listing rows documented in
[Where the server answers](#where-the-server-answers), the listing endpoint itself, every
method, path, status and summary, and every REST rule documented in
[Endpoints as they behave on the wire](#endpoints-as-they-behave-on-the-wire) are identical
before and after. A client cannot tell that `pets` is now two files, and not one `curl`
example in this README changes.

### Rebuild tracking (what re-runs the scan, and what needs a re-scan)

Cargo's only directory watch is **recursive**, and it applies none of the scanner's
prune rules, so watching the scan root would watch the build's own output
(`.rust/target`, set by the repository-root `.cargo/config.toml`) and re-run the scan
on *every* cargo invocation, which recompiles the crate every time (a build-script
re-run recompiles even when the generated bytes are identical). `build.rs` therefore
reports the narrowest set that still covers the changes that matter, and never an
ancestor of `$OUT_DIR`:

| Change | Re-runs the scan | Why |
| --- | --- | --- |
| add / edit / remove a route file inside a discovered `endpoint`/`endpoints` tree | **automatic** | that tree is a watched directory (recursive) and each route file is watched directly |
| add / remove a whole route **subdirectory** inside such a tree | **automatic** | same directory watch |
| create / edit / delete an ignore file **inside** such a tree | **automatic** | same directory watch |
| edit an ignore file that **already existed** above such a tree (including the scan root's own `.gitignore`) | **automatic** | watched as an individual file (non-recursive) |
| delete a discovered endpoint tree | **automatic** | the watched path goes missing, which cargo counts as a change |
| **a brand-new `endpoint`/`endpoints` tree** outside the watched trees | **explicit re-scan** | nothing watched covers the new location, and cargo has no shallow directory watch |
| an ignore file **newly created** above a watched tree | explicit re-scan | only existing paths can be watched |
| a route file's content edit on its own | no re-scan needed | `rustc`'s dep-info for the `#[path]` module recompiles it |
| add / edit / remove a `*-core.rs` implementation file inside such a tree | **automatic**, and it changes nothing | the recursive directory watch sees the file, but a core file is not a route file, so the regenerated table is byte-identical; only `rustc`'s dep-info for the nested `#[path]` module recompiles |

Regenerating the table is the only step: the next `cargo build`/`run-native` compiles
a new route in, and deleting a **route** file takes it back out (deleting only a core
file is a compile error on the route file, never a silent removal). Two ways to trigger
the explicit re-scan, neither of them a `cargo clean` and neither a daemon:

- **npm scripts (automatic):** `build`, `start`, `run-native`, `check` and `test` all
  start with `vite-node scripts/discover-services.ts` (`npm run discover` on its own) -
  no dependencies, ~50 ms. It walks the tree with the scanner's prune rules and
  rewrites one file, `<repo>/Temp/typecrate-services/route-discovery.json`, which
  `build.rs` watches as an individual path. Its revision hashes **paths only**, so an
  unchanged tree writes nothing and cargo stays `Fresh`; a new endpoint folder (or a
  new ignore file) changes the bytes and the next cargo invocation re-runs the scan.
  The walk is a deliberate superset (gitignore rules are not re-implemented in JS), so
  an extra path can at worst cost one harmless re-scan, never a missed one. `Temp/` is
  disposable: after it is cleared, `build.rs` seeds the file again and the pre-step
  repopulates it, which costs one extra re-scan.
- **bare cargo (manual):** set `TYPECRATE_SERVICES_RESCAN` to any new value
  (`TYPECRATE_SERVICES_RESCAN=<timestamp> cargo check`); cargo tracks that variable,
  and repeating the same value re-runs nothing. `npm run discover -- --force` rewrites
  the snapshot file for the same effect without an environment variable.

This section tracks the **route table** only. The two verbs that boot the server,
`start` and `run-native`, chain one more pre-step after this one,
`vite-node scripts/sync-provider-vault.ts`, which keeps the endpoint
**configuration** current instead: it re-exports the provider vault and the
embedded Comfy spawner registry, is unrelated to the scan, touches none of the
watches above, and re-runs nothing here (see [Scripts](#scripts)).

The caveat that comes with a recursive directory watch: keep generated output out of
`endpoint`/`endpoints` trees. The scanner prunes `node_modules`/`dist`/`target`/… from
*discovery*, but cargo does not know those rules when it watches a tree, so an artifact
written inside a watched tree does re-run the scan - this repository's
`runtime/endpoint/` is such a tree, since it carries its own `node_modules/`. That is a
one-off re-scan, not a loop: nothing a cargo build writes lives inside an endpoint tree,
which is why two consecutive `cargo check` and `cargo build --release` invocations are
both `Fresh` (0.4 s and 0.3 s after the first build).

The route-file contract — one `crate::service_routes!` invocation, ordinary axum
handlers, ordinary extractors. **The grammar is path-first**: a path literal, then a
method-keyed group of handlers, then an optional `, port:` naming the listener that group
belongs to. That is the structure of the TypeScript route contract (`{ route, handler: asServiceHandler({ GET, POST }), port? }`,
`packages/underload/service/src/server/{start.ts,handler.ts}`) restated in the notation this
crate can type-check at compile time — the `{ ... }` group IS the `handler:` slot, its keys are
the verbs, and `, port:` is the optional `port?` slot. Both files of the `health` sample, in
full for what the build cares about:

```rust
// examples/endpoints/health/health-route.rs — the lightweight half: nothing but the pull and the routes.
#[path = "health-core.rs"]
mod handlers;

use handlers::health;

// One group per mounted (path, listener) pair, each group ending in `;`; the verbs that path
// answers live inside the group, one line each. No `, port:` means the DEFAULT listener.
crate::service_routes! {
    "/v1/services/health" => {
        GET: health, "Reports the service name and version";
    };

    // The same API path again, on a listener of its own. Neither group overrides the other:
    // each one mounts into a different router.
    "/v1/services/health" => {
        GET: health, "Reports the service name and version on the isolated 8010 listener";
    }, port: 8010;
}
```

```rust
// examples/endpoints/health/health-core.rs — the implementation half, never discovered by name.
use axum::Json;
use axum::extract::State;

#[derive(serde::Serialize)]
pub struct HealthResponse { /* ... */ }

pub async fn health(State(_state): State<crate::server::AppState>) -> Json<HealthResponse> { /* ... */ }
```

That macro (`src/server/metadata.rs`) is the whole contract, and it is what makes the
listing honest: from one group it emits **both** items the generated table refers to —
expanded **in the route module**, where the `use handlers::health;` line has already put
the core file's fn in scope, so the emitted body needs no path of its own —

```rust
// Abbreviated: the real expansion routes the verb through `__service_route_method_router!`
// and the listener test through `__service_route_declared_port!`, which is what lets `ANY`
// resolve to `axum::routing::any` while every other verb stays `MethodFilter::<VERB>`.
pub fn register(
    router: axum::Router<crate::server::AppState>,
    port: Option<u16>,
) -> axum::Router<crate::server::AppState> {
    // `port` is the listener being built: `None` is the default listener, `Some(N)` is the
    // listener for N. One `.merge()` per written group, in the order written; a group whose
    // declared port does not match merges an EMPTY router, so it contributes no path node at
    // all and the path 404s on that listener instead of answering 405.
    router
        .merge(if port == None {
            axum::Router::new()
                .route("/v1/services/health", axum::routing::on(axum::routing::MethodFilter::GET, health))
        } else {
            axum::Router::new()
        })
        .merge(if port == Some(8010) {
            axum::Router::new()
                .route("/v1/services/health", axum::routing::on(axum::routing::MethodFilter::GET, health))
        } else {
            axum::Router::new()
        })
}

// Every endpoint this file registers, on every listener, groups first and verbs second.
pub const ENDPOINTS: &[crate::server::EndpointMeta] = &[
    crate::server::EndpointMeta {
        method: "GET", // `stringify!` of the verb above, never a re-typed string
        path: "/v1/services/health",
        summary: "Reports the service name and version",
        port: None, // `Some(N)` for a group that wrote `, port: N`
    },
    crate::server::EndpointMeta {
        method: "GET",
        path: "/v1/services/health",
        summary: "Reports the service name and version on the isolated 8010 listener",
        port: Some(8010),
    },
];
```

so a verb or a path cannot be renamed in one view and missed in the other: the method is
`stringify!` of the very identifier handed to `MethodFilter` (an unknown verb is a
compile error on the route file), the path literal is the same token in `.route(..)` and in
`EndpointMeta::path`, and the `port` of a listing row is the very value `register` compares
against. Nothing in `build_support/` reads a route
file's *contents*, so the listing is not a parse of the source.

**A port is a listener, never part of the URL.** The crate-scope `register_routes(router,
port)` emitted by `build.rs` hands the listener it is building to every module's `register`,
and `server::app_for(port, state)` is who asks for it: `app(state)` is `app_for(None, state)`
— the default listener, every unported group, plus the four builtins — while
`app_for(Some(N), state)` holds only that port's groups and no builtins. `src/bin/server.rs`
binds one listener per distinct declared port (`server::declared_ports()`), in the same
process. The endpoint listing is deliberately **not** filtered by port: `route_metadata()`
answers one row per mounted `(method, path, port)`, which is how `GET /v1/services/routes`
can show the same API path twice.

**`ANY` is the one entry that does not name a `MethodFilter`.** axum 0.8 has no
`MethodFilter::Any` constant — its verb-agnostic mount is the free function
`axum::routing::any` — so the macro resolves the verb through the crate-root helper
`__service_route_method_router!`: `ANY` emits `axum::routing::any(handler)`, every other verb
keeps `axum::routing::on(MethodFilter::<VERB>, handler)` byte-for-byte as before, and a file may
mix the two. `stringify!(ANY)` is `"ANY"`, so the listing token still comes from the same entry;
it means "every verb reaches this handler and the endpoint decides which ones it answers", which
is what the [`/v1/harness` bridge](#harness-gateway-v1harness) needs (its `405` names the verbs of
the route it matched, and the stream mount answers a verb-less upgrade itself).

The macro has to be used from **inside this crate** (which is what every discovered route
file is; the core file is only a submodule of it, so the macro never moves there), because
the generated signature names `$crate::server::AppState`; it is `#[macro_export]`ed, so a
route file reaches it as `crate::service_routes!` with no `use` statement. A **route** file
that writes `register` by hand instead is still legal, but then it must also expose
`pub const ENDPOINTS: &[crate::server::EndpointMeta]` with the same entries in the same
order: the generated `route_metadata()` names `<module>::ENDPOINTS` for **every**
discovered module, so a missing const is an ordinary rustc error pointing at the generated
function rather than a listing that quietly omits an endpoint.

A path repeated with a *different* verb — a second verb inside the same group, or a whole group
of its own — is supported (axum merges the two `MethodRouter`s for that path, and the listing
keeps one row per `(method, path, port)`); the same method *and* path *and* port twice is an axum
panic while the router is being built, never a silent override — a **deliberate divergence** from
`@underload/service`, whose duplicate registration of the same route is last-write-wins. The
reason is the listing: a Rust mount that quietly lost to a later one would also drop its row, so
the published description would stop matching the socket, and a startup panic is cheaper to find
than a listing that lies. The same method and path on
**different** ports is not a duplicate at all: for a given listener only the matching group ever
reaches `Router::route`, which is exactly what lets one API path be published on two ports at once
(`tests/server_http.rs::the_same_api_path_is_served_on_both_listeners_at_the_same_time`). A group
with no verbs contributes no mount and no row, and an empty invocation is legal too: `register`
becomes the identity and `ENDPOINTS` the empty slice, which is what a placeholder route file
compiles to.

Each discovered **route file** becomes `#[path = "<absolute path>"] mod <identifier>;`,
where `<identifier>` is the scan-root-relative path with every non-`[A-Za-z0-9_]`
character replaced by `_` — so `endpoints/echo/echo-route.rs` maps to
`..._endpoints_echo_echo_route` while the **files on disk keep their hyphens**. Only route
files get an identifier: the core file is the `handlers` module nested inside that route
module (`<identifier>::handlers`), so it never shows up in the generated table on its own.
Identifiers are generated; nothing should hardcode them, only the generated
`register_routes` and `route_metadata` refer to them (`<identifier>::register` and
`<identifier>::ENDPOINTS`).
Collisions (`a-b/` vs `a_b/`) get deterministic `_2`/`_3` suffixes. A digit-leading
or capitalised segment (`endpoints/2024/`, `endpoints/Unicode/`) sanitises into an
identifier that is a valid name but not snake case, so the generator emits
`#[allow(non_snake_case)]` in front of exactly those declarations (rustc rejects a
capital or a doubled separator, measured on 1.99.1): the generated file is `include!`d
into the crate, so `npm run lint:strict` lints it like hand-written code, and the
attribute is per-declaration to keep the full lint over every clean route file.

Any extra crate a route file needs (an extractor, a template engine, a client) — or the
core file it pulls in needs — is a **dependency of this package's `Cargo.toml`**: route
files compile into this crate.

## Scripts

| Script | Command | Gate |
| --- | --- | --- |
| `discover` | `vite-node scripts/discover-services.ts` | native: rewrites the watched discovery snapshot (`--force`, `--print`) || `build` | `vite-node scripts/discover-services.ts && cargo build --release --locked` | native: rlib + the server executable |
| `start`, `run-native` | `vite-node scripts/discover-services.ts && vite-node scripts/sync-provider-vault.ts && cargo run --bin typecrate-services-server --locked --` | native: re-syncs the vault artifacts, then boots; forwards everything after `npm … --` |
| `check` | `vite-node scripts/discover-services.ts && cargo check --workspace --all-targets --locked` | native |
| `check:ui` | `vite-node scripts/check-playground.ts` | **optional**, JS: drives the embedded page in happy-dom (the workspace root's copy; `--base <origin>` runs the same suite against a live server). Not part of `verify`, which stays JS-free |
| `test` | `vite-node scripts/discover-services.ts && cargo test --workspace --locked` | native: unit + discovery + real-socket HTTP |
| `test:scripts` | `vitest run scripts` | **JS**: the colocated scripts suite (`scripts/*.test.ts`, the vault pre-step's decision logic). `test` stays cargo — what turbo and CI reach — so this verb is the only way these tests run; like `check:ui`, it sits outside `verify` |
| `lint` | `cargo clippy --workspace --all-targets --locked` | what root `turbo run test` executes; must not deny warnings |
| `lint:strict` | the same with `-D warnings` | CI/verify gate (it lints the generated module too) |
| `fmt`, `fmt:check` | `cargo fmt -p typecrate-services [-- --check]` | native |
| `verify` | `fmt:check` + `lint:strict` + `test` + `build` | **native gate** |

Every cargo script runs `--locked` against the committed `Cargo.lock` (this
workspace has its own lock; the root workspace keeps a separate one), so a build
never re-resolves dependencies. If the lock is
missing or predates a manifest change, cargo stops and you regenerate on purpose
with `cargo generate-lockfile`.

`start` and `run-native` run one pre-step beyond discovery, `scripts/sync-provider-vault.ts`,
and it is the one the stale-endpoint report came from: this server's endpoint
configuration is **derived output, not a source**. The pre-step exports three scopes:
`agentic-provider` for the compiled-in provider, `comfy-dashboard` for the
embedded `/v1/comfy` bridge's spawner registry, and `services-exa` for the harness
bridge's Exa/search key — which `packages/typecrate/harness` sources solely from
`config/vault/generated/services-exa.json`, never env. The provider never reads
`config/vault/src/**` — it loads
`config/vault/generated/agentic-provider.json`, the git-ignored artifact
`config/vault/scripts/export-vault.ts` writes, exactly once per process
(`packages/typecrate/provider/src/serve.rs:192-195` `DEFAULT_VAULT_ARTIFACT`,
`serve.rs:415-436` `OnceLock`). Nothing used to run that export automatically, so a
fresh start served the endpoint pool of the **last** export however much the vault had
changed since — a stale derived artifact, not a cache. The Comfy bridge has the same
lifecycle with `config/vault/generated/comfy-dashboard.json`
(`packages/typecrate/comfy/src/config.rs:64-67`), which used to be refreshed only by
`@typecrate/comfy start`; a services start now refreshes all three. The pre-step regenerates
them before cargo runs, with the commands the two Rust refusals print
(`serve.rs:200-201` `REGENERATION_COMMAND`, `--consumer agentic-provider`;
`packages/typecrate/comfy/src/config.rs:55-56`, `--consumer comfy-dashboard`) and the same
exporter verb for `services-exa` (`config/vault/src/vault/consumers.ts:72-73`), with
two flags left out on purpose: no `--check` (a fresh clone has no `generated/`, where
`--check` reports `missing` and exits 1 — the plain export creates the file instead),
no `--public-only` (it strips every secret slot into the same path). The exporter is
pure and write-if-changed (`config/vault/scripts/export-vault.ts:445-450`), so a
current tree costs three child processes and leaves each artifact's mtime untouched.

The exit codes are the point: **0** when `config/vault/package.json` is absent —
a standalone/cargo-only checkout of this package ships no vault toolchain at all, so
the step prints one line and cargo proceeds — and **1** when the vault **is** present
and either export fails, which stops the `&&` chain before cargo can bind a port on a
known-stale artifact: a fresh `start` can therefore never boot on endpoint
configuration the vault has changed under it. `build`, `check`, `test`, `verify` and
`check:ui` deliberately do not run it, because none of them boots a server that reads
any of the artifacts. How the vault itself works — scopes, consumers, the artifact shape — is
`config/vault/knowledge.md`'s territory, not this README's.

## Scope and parity gaps

This milestone is the framework, not the migration:

- **Three TypeScript surfaces are ported**: Comfy, harness and provider. Their Rust ports live in
  `packages/typecrate/comfy`, `packages/typecrate/harness` and `packages/typecrate/provider`, and
  each reaches the wire through a discovered bridge (`endpoint/**/*-route.rs`) that calls into its
  sibling crate. The Comfy bridge mounts the same 9000/9300/9350 routers the standalone executable
  serves (the 9xxx series avoids 6000, which browsers refuse as an X11 port); the harness bridge
  serves `/v1/harness`; and the provider bridge reproduces the `/providers/private/v1` contract. The rest of the `@underload/service` catalogue (database,
  preferences, …) still runs on the TS gateway, which stays untouched. The package's own
  `examples/endpoints/**` routes are framework samples, not ports of anything.
- **Several listeners, one process, no redirect.** A route group may name its own listener with
  the trailing `, port:` slot, and the bin binds one listener per distinct declared port beside
  its default one (`server::declared_ports()` → `server::app_for`), each serving only the groups
  that declared it. So the same API path can legitimately be served twice — once by the default
  listener, once by a declared one — with neither declaration overriding the other. What is still
  **not** here is the TS gateway's `307` redirect tier and its per-group process forking: every
  listener is in this one process, nothing forwards or redirects, and the client picks the port.
  Each listener is its own origin, and only the default one mounts the four builtins. There is
  still no static-file mount or web root (the playground page at `/` is embedded in the binary,
  not read from disk) and no media/range serving. The one streaming surface is the `harness.v1`
  WebSocket mount (`axum`'s `ws` feature is enabled for it); there is no SSE and no chunked
  handler of this package's own.
- **No security middleware yet**: no bearer/API-key auth, no Origin **gate** (the request's
  `Origin` is never validated, and no endpoint is refused because of it), no rate limiting. The
  transport does publish a completely permissive CORS answer on every response —
  `Access-Control-Allow-{Origin,Methods,Headers}: *`, `Access-Control-Expose-Headers: *` plus
  `Access-Control-Allow-Private-Network: true` (and never `Allow-Credentials`); a preflight keeps
  the `*` origin/expose answer but echoes the requested method/header names — and it answers a
  real preflight (`OPTIONS` + `Access-Control-Request-Method`) with a header-only `204` that
  echoes the requested method/headers and explicitly names `authorization`; a bare `OPTIONS` is
  still routed and is a plain `405` on a registered path. Because the default bind is `0.0.0.0`,
  "anything on the LAN can call this server with any body" is the honest description of the
  current posture: the unlimited body admission and the no-filesystem-path rule
  are what the code enforces, while *trusted network* is an operating assumption the
  operator keeps — `--addr 127.0.0.1` narrows it to this machine when that
  assumption is not acceptable. Neither is a substitute for a proxy with auth.
- **Routes are build-time.** A new route file needs a rebuild; nothing is registered
  on a hot reload. The automatic watch set is deliberately narrow - the endpoint trees
  that produced routes, their route files, and the ignore files above them - because
  cargo's only directory watch is recursive (see
  [Rebuild tracking](#rebuild-tracking-what-re-runs-the-scan-and-what-needs-a-re-scan)).
  A **brand-new endpoint folder** therefore needs one explicit re-scan: automatic for
  the npm scripts (discovery snapshot), manual for bare cargo
  (`TYPECRATE_SERVICES_RESCAN`). This is a bounded trade-off, not full repository-wide
  directory tracking, and it is what keeps consecutive `cargo check`/`build`
  invocations `Fresh` instead of rebuilding on every call.
- **Unlimited request bodies for the sample endpoints, JSON only.** No multipart or streaming
  handlers of this package's own (the axum features enabled here are `json`, `query` and `ws`, the
  last one for the harness mount), no compression layer, and HTTP/1.1 only — axum's default serve
  stack. Every listener mounts `DefaultBodyLimit::disable()`, so the transport never refuses a
  body on size; the harness route applies the harness's own admission policy (see
  [Gateway headers, preflights and body limits](#gateway-headers-preflights-and-body-limits)).

## Notes

- `Cargo.lock` belongs to this standalone workspace and is committed; the root
  workspace keeps its own. Every cargo script passes
  `--locked`, so the graph only
  changes when someone runs `cargo generate-lockfile` on purpose.
- Turbo (root `turbo.json`) caches `build` outputs as `dist/**`; this package's
  outputs are `.rust/target`, so turbo runs the scripts but does not
  cache the Rust artifacts (cargo does that). The same is true of
  `packages/underload/nexus`.
- The old TypeScript/Vite scaffold (`index.ts`, `vite.config.ts`, `tsconfig*.json`,
  `dist/`) was removed in favour of the Rust crate; nothing outside this package
  imported it. The TypeScript service implementation this crate is meant to reach
  parity with lives in `packages/underload/service`.
