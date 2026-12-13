# Milestone 3 Security

**Approved**: 2026-12-13 - user: "Start working on it and follow all the recommended."
**Settled mid-build:** none
**Review:** not sent yet
**Fix pass:** not made yet
**Break the plan:** round 1 - pending - the orchestrator runs it with a fresh agent after this file is committed, and no finding is recorded yet

## Problem

All seven items of ROADMAP Milestone 3 are unchecked. Together they leave the gateway unsafe to put on a network that an attacker can reach.

- The only place for a secret is plain text in the config file (`src/parser.rs:5-8`, `expected_value: String`; `config.json:9-10`). Whoever can read the file, its backup or its repository holds every endpoint secret.
- The secret is compared with `==` on strings (`src/main.rs:934`), which stops at the first byte that differs, so the time of a `401` tells a caller how much of a guess was right.
- Log lines can hold credentials. `gateway.upstream_url` holds the whole upstream URL with the client's query string (`src/main.rs:1082`, `:1155`, `:1171`, `:1195`), and the `502` line prints the `reqwest` error, which holds that URL too (`src/main.rs:1172`). A request to `/users?token=s3cret` writes `s3cret` to the log. `Config` and `AuthConfig` derive `Debug` with the secret inside (`src/parser.rs:3`, `:85`).
- A request with a `.` or `..` segment gets `400` (`src/main.rs:841-846`, `:864`), but `/a/..%2fb` and `/a/..;/b` pass. Nothing bounds the request target below the 65534 bytes of `hyper`, a header section of 500000 bytes reaches the handler, and a request with both `Content-Length` and `Transfer-Encoding`, or with two `Host` headers, is forwarded.
- The only authentication is one static header value. An operator whose clients hold tokens from an identity provider cannot have the gateway check them.
- The listener speaks plain HTTP only (`src/main.rs:637`, `:656`), and `X-Forwarded-Proto` is the constant `http` (`src/main.rs:806`). Every secret, token and body crosses the network readable unless another proxy is put in front.
- The gateway has no notion of CORS. A browser application on another origin can call an endpoint only when the upstream answers the preflight itself, and a preflight never passes `auth` or `methods`.

The evidence is the code itself, the probes recorded in `## External behavior`, and the seven unchecked lines in `ROADMAP.md`; no incident report exists.

When this ships: an operator keeps secrets out of `config.json` by naming an environment variable or a file; a wrong secret takes the same time whatever it holds; no log line at any level holds a secret, a token, a header value or a query string; a request with an oversized target, oversized headers, conflicting framing headers or a hidden dot segment is refused before it reaches an upstream; an endpoint can require a signed JWT instead of a static header; the gateway can serve HTTPS itself and tells the upstream the truth about the scheme; and an endpoint can answer CORS preflights and add the CORS headers for the origins it names. A deployment that uses none of the new settings and sends ordinary requests behaves as it does today.

## Must never

| Must never | Mechanism | Criterion |
| --- | --- | --- |
| A secret value, a JWT, a private key, a request header value other than `x-request-id`, or a query string is written to a log line at any log level | the gateway's own log lines carry no header value and no query string, `gateway.upstream_url` is written without user information and without a query string, the `reqwest` error is written without its URL, and a run of the real binary at `--log-level trace` with marker values proves it, also for what the dependencies write | 10, 11, 12, 47 |
| A secret value appears in a startup error or in the `Debug` form of the config (AD-005) | config errors name a field, a variable name or a path and never a value; every resolved secret is held in one type whose `Debug` is `[redacted]` | 5, 8, 28 |
| The time of a `401` tells a caller how many leading bytes of a guess were right, or how long the secret is | the SHA-256 digest of the presented value is compared with the digest of the secret by `aws_lc_rs::constant_time::verify_slices_are_equal`, in the one function that compares a secret | 7 |
| A token is accepted under an algorithm the operator did not choose: `none`, or `HS256` with the public key as the shared secret | each endpoint names exactly one algorithm, the key is loaded for that algorithm's family at startup, and `jsonwebtoken` is called with that one algorithm | 23, 28 |
| A token that is expired, not yet valid, issued by someone else, meant for another audience, changed after signing or signed with another key reaches an upstream | `exp` is required and checked, `nbf`, `iss` and `aud` are checked by the rules of criteria 24 to 26, and the signature is verified before any claim is read | 24, 25, 26, 30 |
| A request reaches an upstream on an endpoint with `auth` without passing it, because a new check answered first or a new path skipped it | the order of checks of AD-007 is kept; only a CORS preflight, which never reaches an upstream, is answered before `auth` | 22, 32 |
| A CORS answer grants more than the operator wrote: `*` together with credentials, or the upstream's own `Access-Control-Allow-Origin: *` beside the gateway's `Access-Control-Allow-Credentials: true` | the parser refuses `*` with `allow_credentials`, and on an endpoint with `cors` every `Access-Control-*` response header of the upstream is removed before the gateway adds its own | 34, 37 |
| A request leaves the endpoint it matched through an encoded separator or a path parameter, such as `/a/..%2fb` or `/a/..;/b` | the dot segment check decodes `%2e`, `%2f` and `%5c`, splits on `/` and `\`, and cuts each segment at its first `;` | 18 |
| A request with ambiguous framing is forwarded: both `Content-Length` and `Transfer-Encoding`, or more than one `Host` | `proxy_handler` answers `400` before the endpoint match | 17 |
| A request with an oversized target or oversized headers reaches an upstream, an `auth` check or a rate limit bucket | `proxy_handler` answers `414` and `431` as its first two checks | 15, 16 |
| The upstream is told `X-Forwarded-Proto: http` for a request that came over TLS, or `https` for one that did not | the scheme travels with the connection, in the connect information of the listener that accepted it | 43 |
| A client that never finishes its TLS handshake stops other clients from connecting, or keeps its connection for ever | handshakes run beside the accept loop, each under a 10 second limit | 42 |
| A shutdown signal cuts a request in flight on a TLS connection, or the gateway does not exit (AD-006 to AD-009 of Milestone 2A) | TLS connections are served by the same `axum::serve` call and the same drain as plain ones | 45 |
| The private key of the gateway, or a cause that quotes it, is written to a log or an error | the key is read by `rustls` types that are not printed, and TLS startup errors name the setting, the path and the cause only | 41, 47 |
| A config value makes the gateway panic, hang or read without bound at startup: `*` with credentials in `tower-http`, a secret file such as `/dev/zero`, a key that is not a key | every new field is checked in the one validation function (AD-005), and a secret file is read up to 65536 bytes | 5, 28, 37, 41 |
| A deployment that asked for none of this changes its answers for ordinary requests, or stops loading its config | every new config field and setting is optional and off when absent; plain `expected_value` keeps loading; the new refusals are listed in the upgrade note | 3, 21, 36, 44 |
| An answer the gateway itself produces lacks `x-request-id` (AD-001) | every new answer is produced inside `proxy_handler`, inside the request ID layers; what `hyper` refuses before the gateway sees a request is listed as the one exception | 15, 16, 17, 19, 27, 32 |
| A health probe is refused by a new check (AD-006) | `/healthz` and `/readyz` stay routes beside the fallback and pass none of the new checks | 20, 39 |
| An operator learns from a failed start or a new refusal what changed | upgrade note in the README | 9, 21 |

## External behavior

No third-party system is called. The rows below are library behavior the plan relies on. `sandbox` rows come from a throwaway probe crate at `/tmp/claude-1001/s/310945027494/scratchpad/probe`, outside the repository, that copied `Cargo.toml` and `Cargo.lock`, added the dependencies of `## Landing` and ran under `cargo +1.92.0 test` on 2026-12-13 against axum 0.8.9, hyper 1.10.1, hyper-util 0.1.20, h2 0.4.15, reqwest 0.13.4, tower-http 0.7.0, tokio-rustls 0.26.4, rustls 0.23.42, rustls-pki-types 1.15.0, aws-lc-rs 1.17.1 and jsonwebtoken 12.0.0. `doc` rows quote the vendored sources under `~/.cargo/registry/src`. The probe directory may be gone when the build starts; each row says what was run so the builder can run it again.

| Behavior relied on | Verified by | Evidence |
| --- | --- | --- |
| The network can fetch the one crate that is not in `Cargo.lock`: `jsonwebtoken` 12.0.0 with `default-features = false, features = ["aws_lc_rs", "use_pem"]` builds on Rust 1.92.0 and adds 17 packages to the lock (`jsonwebtoken`, `pem`, `simple_asn1`, `signature`, `time`, `time-core`, `time-macros`, `num-bigint`, `num-integer`, `num-traits`, `num-conv`, `deranged`, `powerfmt`, `autocfg`, `untrusted` 0.7.1, `zeroize_derive`, `base64` 0.23.1). `tokio-rustls` 0.26.4, `aws-lc-rs` 1.17.1 and the `cors` feature of `tower-http` 0.7.0 add no package: they are in the lock already | sandbox | 2026-12-13: `cargo +1.92.0 info jsonwebtoken` printed `version: 12.0.0`, `rust-version: 1.88.0`; the probe built; the package list is the difference of the two lock files. The crates are now in `~/.cargo/registry` on this machine, so `cargo +1.92.0 build --offline` works here; elsewhere the builder needs the network once |
| `axum::serve` takes any `axum::serve::Listener`. A listener of our own that accepts TCP, runs each `tokio_rustls::TlsAcceptor::accept` in a `tokio::task::JoinSet` under a timeout, and returns finished `TlsStream`s serves HTTP/1.1 and HTTP/2 (ALPN `h2`, `http/1.1`), and `with_graceful_shutdown` drains it like a `TcpListener` | sandbox | 2026-12-13 probe: `reqwest` with `tls_certs_only` got `HTTP/2.0 200` and, with `http1_only`, `HTTP/1.1 200`, both with `x-request-id`; with a connection that never started its handshake and an idle keep-alive connection open, a request that takes 600 ms was in flight when the shutdown future resolved, got its answer, the serve future ended 453 ms after the signal and the port refused new connections. `axum-0.8.9/src/serve/listener.rs:9-20` is the trait |
| `SocketAddr` implements `Connected` only for `IncomingStream<'_, TcpListener>`, and the orphan rule forbids our own impl for another listener, so the connect information must be a type of this crate, implemented once per listener; it can then say whether the connection is TLS | sandbox | `axum-0.8.9/src/extract/connect_info.rs:90`; the probe's `Peer { addr, tls }` with two `Connected` impls returned `tls=true ip=127.0.0.1` through the TLS listener |
| A plain HTTP request sent to the TLS listener gets no HTTP answer: `rustls` writes a 7 byte TLS alert and the connection closes. A client that does not trust the certificate fails its request | sandbox | 2026-12-13 probe: `GET / HTTP/1.1` to the TLS port read back 7 bytes starting `0x15 0x03 0x03`; a default `reqwest` client got `error sending request` |
| `rustls` loads a PEM certificate chain and a PEM private key through `rustls::pki_types::pem::PemObject`, and `ServerConfig::builder_with_provider(aws_lc_rs::default_provider())...with_single_cert` returns an error, never a panic, for bad input | sandbox | 2026-12-13 probe: right pair `ok`; the key of another pair `InconsistentKeys(KeyMismatch)`; a certificate file as the key `NoItemsFound`; a key file, an empty file or the text `hello` as the certificate `NoCertificatesPresented`; a missing file `Io(NotFound)`. `builder_with_provider` is used because both `ring` and `aws-lc-rs` are in the lock, and the plain `builder()` panics when no process default is installed |
| A certificate made by `openssl req -x509` with `basicConstraints=critical,CA:FALSE`, `subjectAltName=DNS:localhost,IP:127.0.0.1` and `-days 36500` is accepted by a `rustls` client that trusts exactly that certificate | sandbox | 2026-12-13 probe with OpenSSL 3.0.2: the P-256 pair made that way served the requests of the rows above |
| `hyper` refuses these HTTP/1.1 requests itself, before `axum` and the request ID layers, with an empty body and no `x-request-id`: a header value with NUL, a bare CR, `0x01` or DEL `400`; a header name with a space or a non-ASCII byte `400`; a folded header line `400`; two `Content-Length` values that differ, `-1` or `0, 0` `400`; `Transfer-Encoding` that does not end in `chunked` `400`; a raw space or NUL in the request target `400`; a request target above 65534 bytes `414`; more than 100 header fields `431`; a header section of 1000000 bytes `431` | sandbox | 2026-12-13 probe over raw TCP against `axum::serve` with the request ID layers of `app_router`: each case printed the status above and `id=false`. `hyper-1.10.1/src/proto/h1/role.rs:31`, `:34`, `:473-474` hold the limits and the statuses |
| `hyper` hands these to the handler: a header value with bytes `0x80` to `0xff`, UTF-8 included, and with a tab; a request target of 65534 bytes; one header of 500000 bytes; a request with both `Content-Length: 3` and `Transfer-Encoding: chunked`, with both headers still present; a request with two `Host` headers; an HTTP/1.1 request without `Host` | sandbox | 2026-12-13 probe: each case answered `200` with `id=true`; the handler saw `te=Some("chunked") cl=Some("3")` and `hosts=2` |
| Over HTTP/2 `hyper` refuses a header list above 16384 bytes, counted with 32 bytes per field and with the pseudo headers, so with a long path too, with `431` and no `x-request-id`; a much larger one ends the connection with `GOAWAY` | sandbox | 2026-12-13 probe with `http2_prior_knowledge`: a 16000 byte header `200`, 16384 `431 id=false`, 70000 `GoAway(header_list_way_too_large)`; a 20000 byte path `431`. `hyper-1.10.1/src/proto/h2/server.rs:40` |
| On HTTP/2 the request URI the handler sees holds the scheme and the authority, so its length is not the length of the path and the query | sandbox | 2026-12-13 probe: a path of 8192 bytes printed `uri=8214` |
| A `tower_http::cors::CorsLayer` can be applied per call: `layer.layer(tower::service_fn(..)).oneshot(request)`. It answers every `OPTIONS` request itself with `200`, with or without `Origin`, and never calls the inner service; for a listed origin it adds `access-control-allow-origin` with that origin and `vary: origin`, and for another origin it adds no `access-control-allow-origin`; its headers overwrite the inner response's headers of the same name and `vary` is appended; a header of the inner response that the layer does not set, such as `access-control-allow-origin: *` when the origin is not listed, passes through | sandbox | 2026-12-13 probe: three `OPTIONS` requests left the inner call count at `0`; `GET` from another origin kept the inner `access-control-allow-origin: *` beside `access-control-allow-credentials: true`, which is why criterion 34 removes the upstream's headers. `tower-http-0.7.0/src/cors/mod.rs:715`, `:797-801` |
| `CorsLayer` panics when it is applied with `Access-Control-Allow-Origin: *` and credentials | sandbox | 2026-12-13 probe: `Invalid CORS configuration: Cannot combine ...` at `cors/mod.rs:834`; criterion 37 refuses that config first |
| `jsonwebtoken::decode` with `Validation::new(alg)` accepts only a token whose header names exactly `alg` and only with a key of that family; `none` is not an algorithm it knows | sandbox | 2026-12-13 probe: an `HS256` token signed with the RSA public key PEM as the secret, against the RSA key and `RS256`, `InvalidAlgorithm`; `RS256` token against `HS256` or `PS256` validation `InvalidAlgorithm`; `ES256` token with the RSA key `InvalidAlgorithm`; `alg` of `none`, `None`, `NONE`, `nOnE` with an empty signature `Json(unknown variant)`; no `alg` `Json(missing field)`; swapped payload `InvalidSignature`; a changed last signature character `Base64`; `abc`, the empty string and `a.b` `InvalidToken` |
| `Validation` defaults: `leeway` 60, `validate_exp` true, `validate_nbf` false, `validate_aud` true, required claims `exp`. With those: no `exp` or a string `exp` `MissingRequiredClaim("exp")`; `exp` 30 s ago accepted, 90 s ago `ExpiredSignature`; with `validate_nbf` set, `nbf` 30 s ahead accepted and 120 s ahead `ImmatureSignature`; `set_issuer` with `iss` in the required claims: wrong `InvalidIssuer`, missing `MissingRequiredClaim("iss")`; `set_audience`: a string or a list that holds it accepted, another `InvalidAudience`, missing `MissingRequiredClaim("aud")`; a token with `aud` when no audience is set `InvalidAudience` while `validate_aud` is true | sandbox | 2026-12-13 probe, each case printed as written here |
| `DecodingKey::from_rsa_pem` refuses an EC key and garbage with `InvalidKeyFormat` but accepts an RSA private key PEM; `from_ec_pem` refuses an RSA key and an EC private key. `DecodingKey::from_secret` and `EncodingKey::from_secret` return a `Result` in 12.0.0 | sandbox | 2026-12-13 probe; criterion 28 therefore refuses a PEM that holds `PRIVATE KEY` itself |
| `aws_lc_rs::digest::digest(&SHA256, ..)` gives 32 bytes and `aws_lc_rs::constant_time::verify_slices_are_equal` compares two slices of equal length in time that does not depend on their content | doc | `aws-lc-rs-1.17.1/src/constant_time.rs:12-20`: "in constant time with respect to the contents of each, but NOT in constant time with respect to the lengths"; the digests have one length. The probe printed `digest len 32 equal=true differ=true` |
| The `Display` of a `reqwest::Error` holds the request URL with its query string, and `without_url()` removes it. `Url::origin().ascii_serialization()` gives the canonical form of an origin: lower case host, default port left out, no path | sandbox | 2026-12-13 probe: `error sending request for url (http://127.0.0.1:1/p?token=s3cret)` became `error sending request`; `https://App.Example:443` gave `https://app.example` |
| The dependencies write no header value at `trace`: `h2` leaves header fields out of its frame `Debug`, `hyper` logs nothing without its `tracing` feature, `reqwest` and `hyper-util` log hosts and addresses | doc | `h2-0.4.15/src/frame/headers.rs:319` "`fields` and `pseudo` purposefully not included"; `grep -rn "debug!\|trace!"` over `reqwest-0.13.4/src` and `hyper-util-0.1.20/src/client/legacy`. This is a reading of the sources, so criteria 12 and 47 prove it by running the binary |

## Shape

This reuses `proxy_handler` and its order of checks (AD-007), the strict structs and the one validation function of AD-005, the startup settings of AD-004, the startup failure path of AD-003, the one `axum::serve` call with its drain from Milestone 2A, the `CorsLayer` of `tower-http`, which is installed, and `rustls` and `aws-lc-rs`, which `reqwest` already brings in; it adds one crate for JWT, and no hand-written cryptography. Every rule that changes an outcome runs where `cargo test` reaches: config and secret rules in `src/parser.rs` unit tests with a stand-in for the environment and the files; the checks and the answers through `app_router` in `src/main.rs` tests, in process and over real connections; and settings, TLS startup, shutdown and what reaches the logs through the binary with the helpers of `tests/startup.rs`.

The default `stable` toolchain on the development machine is Rust 1.81 and cannot build this edition 2024 crate. Every cargo command in the build is run as `cargo +1.92.0 ...`: `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings`, `cargo +1.92.0 test`.

`src/main.rs` is not split in this milestone: moving 1200 lines of production code under 3300 lines of tests is a review of its own, and nothing here needs it. Code that is new, such as secret sources, the token check and the TLS listener, may live in new modules; where is the builder's choice.

1. process start -> `resolve_settings` (exists) - also reads `--tls-cert` and `--tls-key` with their variables (door 5)
2. `parser::parse_config_from_file` (exists) - reads the secret source fields (door 1), `auth.jwt` (door 3) and `cors` (door 4), asks `secret sources` (new) for the value of every variable and file named, and checks every new field in the one validation function; the config it returns holds resolved secrets in a type that does not print
3. `app_router` (exists) - builds per endpoint the digest of the header secret, the token check with its key and one algorithm (new), and the `CorsLayer` of `tower-http`
4. `run` (exists) - binds the address; with the TLS settings it loads the certificate and the key and wraps the listener in the `TLS listener` (new); it serves either listener with the same `axum::serve` call and the connect information `Peer` (new), which holds the peer address and whether the connection is TLS (door 5)
5. client request -> `hyper` (third party) - refuses what it cannot parse and what is over its own limits with `400`, `414` or `431`, without `x-request-id`
6. request ID layers (exists) -> `proxy_handler` (exists) - request target size `414`, header size `431`, framing headers `400` (door 2), path `400` with the wider dot segment rule, endpoint match `404`
7. `proxy_handler` (exists) - on an endpoint with `cors` the rest of the handler runs inside that endpoint's `CorsLayer`: an `OPTIONS` request is answered `200` here, and every other response gets the CORS headers on its way out (door 4)
8. `proxy_handler` (exists) - method `405`, rate limit `429`, then `auth` `401`: the header form through `secret comparison` (new), or `jwt` through the token check (new) (door 3)
9. `proxy_handler` (exists) - concurrency limits, body size, target selection and the upstream call as today; `set_forwarded_headers` (exists) writes `X-Forwarded-Proto` from `Peer`
10. `proxy_handler` (exists) - every log line that names the upstream URL writes it through `log URL` (new), without user information and query string, and the `502` line writes the error without its URL (door 6)
11. out: the relayed response or the gateway's own answer; nothing is persisted

```mermaid
sequenceDiagram
    participant O as Operator
    participant S as resolve_settings
    participant P as parser::parse_config_from_file
    participant A as app_router
    participant R as run and TLS listener
    participant C as Client
    participant Y as hyper
    participant H as proxy_handler
    participant X as CorsLayer
    participant U as Upstream target
    O->>S: 1. flags and variables, with --tls-cert and --tls-key
    O->>P: 2. config with secret sources, auth.jwt, cors
    P-->>O: config with resolved secrets, or every problem in one error
    O->>A: 3. digest, token check and CorsLayer per endpoint
    O->>R: 4. plain or TLS listener, one axum serve call, Peer
    C->>Y: 5. request
    Y-->>C: 5. 400, 414 or 431 without x-request-id
    Y->>H: 6. request with x-request-id and Peer
    H-->>C: 6. 414, 431, 400 or 404
    H->>X: 7. endpoint with cors
    X-->>C: 7. 200 for OPTIONS
    X->>H: 8. method, rate limit, auth by secret comparison or token check
    H-->>C: 8. 405, 429 or 401
    H->>U: 9. upstream call, set_forwarded_headers writes X-Forwarded-Proto from Peer
    U-->>H: response
    H-->>X: 10. response, log lines through log URL
    X-->>C: 11. response with the CORS headers
```

**Changes underneath**

| Front | What changes |
| --- | --- |
| domain | "`auth`" meant one header compared with one value and now means exactly one of that header form and `jwt` - `proxy_handler` branches on it at `src/main.rs:931`. "The secret of an endpoint" meant the string in the config file and now means a value resolved at startup from the config, a variable or a file. "`gateway.upstream_url`" meant the URL the gateway called and now means that URL without user information and query string. "A `400` from the gateway" meant a dot segment and can now also mean conflicting framing headers. "An `OPTIONS` request" was always proxied and is answered by the gateway on an endpoint with `cors` |
| stored data | nothing to migrate - the gateway stores nothing. Secrets, keys and the certificate are read once at startup and live in memory |
| readers | operators see `gateway.upstream_url` without query string, the `502` line without a URL, `gateway.tls` on the `Gateway listening on` line, `gateway.auth_failure` on a JWT `401`, and three new answers `414`, `431` and `400`; clients on an endpoint with `cors` see CORS headers and a `200` for `OPTIONS`; an operator with an empty `expected_value` or an unusable `header_name` sees a failed start - criteria 6, 9, 14, 21 |
| shared code | `parser::AuthConfig` (`src/parser.rs:5`) stops being two required strings - readers (`grep -n "AuthConfig\|\.auth\b" src`): `src/main.rs:931-949`, `src/parser.rs:22`, `:671`; the tests that write `"auth": { "header_name": .., "expected_value": .. }` (`src/main.rs:1312`, `:1661`, `:2812`, `:3004`, `:3625`, `src/parser.rs:365`, `:505-525`, `tests/startup.rs:191`, `:667`) keep loading unchanged by criterion 3. `parse_config_from_str` and `parse_config_from_file` (`src/parser.rs:286`, `:292`) keep their signatures and read the process environment and the file system; tests reach the same code with a stand-in. `has_dot_segment` (`src/main.rs:841`) gets the wider rule - callers: `proxy_handler` at `:864` and `test_dot_segments_are_detected` at `:1480`, which gains cases. `set_forwarded_headers` (`src/main.rs:784`) takes the scheme - caller `:1002`; the tests at `:1934`, `:1965`, `:1994`, `:2015` assert `http` on plain connections and keep passing. `ConnectInfo<SocketAddr>` becomes `ConnectInfo<Peer>` - sites (`grep -n "ConnectInfo\|into_make_service" src/main.rs`): `:658`, `:909` and the tests at `:1334`, `:1801`, `:2800`, which change the type they name and nothing they assert. The four log sites of `gateway.upstream_url` (`src/main.rs:1082`, `:1155`, `:1171`, `:1195`) write the cleaned URL; the tests that assert the field (`:3152`, `:3821`) use URLs without query and keep passing. `Settings`, `usage` and `resolve_settings` (`src/main.rs:421`, `:433`, `:473`) gain two settings - `test_help_prints_the_settings_and_exits_with_zero` (`tests/startup.rs:573`) gains the two lines, and `spawn_gateway` (`tests/startup.rs:83`) also removes `RAPIG_TLS_CERT` and `RAPIG_TLS_KEY` from the child environment. `test_readme_example_loads_and_uses_every_field` (`src/parser.rs:595`) and `test_readme_lists_every_gateway_answer_in_check_order` (`src/parser.rs:857`) gain fields and rows with criteria 9, 21, 31, 38. `app_router` keeps its signature - its 19 call sites do not change |
| conventions | AD-001 holds for every answer the gateway produces; what `hyper` refuses first has no `x-request-id`, as today, and the README says so. AD-002 holds: `X-Forwarded-Proto` is still set after the filter, now with the true scheme, and no client forwarding header is trusted. AD-003 and AD-004 hold for the TLS settings. AD-005 holds for every new field. AD-006 holds: the health routes pass none of the new checks. AD-007 holds: each new check states its place. AD-009 holds: `max_age_s` names its unit. AD-010 to AD-012 are untouched. Six new decisions are written to `.specs/STATE.md` by criterion 50 |

Data: none - the gateway persists nothing; secrets, keys and the certificate are read at startup and kept in memory only.

States: none - no entity moves through states; a connection is plain or TLS for its whole life, and a secret is resolved once.

## Surface

| Route | In | Out | Status | Who |
| --- | --- | --- | --- | --- |
| `ANY /<any proxied path>` | unchanged; on an endpoint with `auth.jwt`, `Authorization: Bearer <token>` | unchanged; on an endpoint with `cors`, the CORS response headers | adds `414`, `431` and a second cause of `400` before the endpoint match; `401` with `WWW-Authenticate` for a missing or refused token; the rest unchanged | anyone; on an endpoint with `auth`, a caller without the secret or a valid token gets `401` |
| `OPTIONS /<path of an endpoint with cors>` | `Origin`, `Access-Control-Request-Method` | CORS preflight headers, empty body | `200` | anyone |

The startup settings are a consumed contract (AD-004):

| Setting | Flag | Variable | Default |
| --- | --- | --- | --- |
| TLS certificate chain, PEM | `--tls-cert <path>` | `RAPIG_TLS_CERT` | none: plain HTTP |
| TLS private key, PEM | `--tls-key <path>` | `RAPIG_TLS_KEY` | none: plain HTTP |

The config file is a consumed contract too:

| Config field | Where | Type | Default |
| --- | --- | --- | --- |
| `auth.header_name` | endpoint | string, a valid header name; required in the header form | none |
| `auth.expected_value` | endpoint | string, the secret in plain text; exactly one of the three `expected_value` fields in the header form | none |
| `auth.expected_value_env` | endpoint | string, the name of an environment variable that holds the secret | none |
| `auth.expected_value_file` | endpoint | string, the path of a file that holds the secret | none |
| `auth.jwt` | endpoint | object; `auth` holds exactly one of the header form and `jwt` | no JWT check |
| `auth.jwt.algorithm` | endpoint | `HS256`, `RS256` or `ES256`, required inside `jwt` | none |
| `auth.jwt.key_env` | endpoint | string, the name of a variable that holds the key; exactly one of `key_env` and `key_file` | none |
| `auth.jwt.key_file` | endpoint | string, the path of a file that holds the key | none |
| `auth.jwt.issuer` | endpoint | string, not empty | `iss` is not checked |
| `auth.jwt.audience` | endpoint | string, not empty | a token with `aud` is refused |
| `cors` | endpoint | object | no CORS handling |
| `cors.allow_origins` | endpoint | list of one or more origins such as `https://app.example`, or exactly `["*"]`; required inside `cors` | none |
| `cors.allow_methods` | endpoint | list of one or more method names, the values of `methods`; required inside `cors` | none |
| `cors.allow_headers` | endpoint | list of header names | `[]` |
| `cors.expose_headers` | endpoint | list of header names | `[]` |
| `cors.allow_credentials` | endpoint | boolean | `false` |
| `cors.max_age_s` | endpoint | integer `0` to `86400` | header not sent |

## Landing

| One-way door | Literal shape | Alternative rejected |
| --- | --- | --- |
| 1. How a secret names its source: a config contract every later secret follows, and one new direct dependency | `"auth": { "header_name": "x-key", "expected_value_env": "RAPIG_USERS_KEY" }` or `"expected_value_file": "/run/secrets/users-key"`; a field that can hold a secret is `<name>`, `<name>_env`, `<name>_file`, exactly one present; a variable must be set and not empty; a file is read up to 65536 bytes and loses one trailing `\n` or `\r\n`; both are read once at startup. `Cargo.toml`: `aws-lc-rs = "1.17.1"` for SHA-256 and the constant-time comparison | A string or an object in one field, `"expected_value": { "env": .. }` - one field with two types, which AD-010 already turned down for `base`. `${VAR}` replaced anywhere in the file - it changes the meaning of every existing string that holds `${`, and a secret could land in a field that is logged. A `SecretProvider` trait - the roadmap line says no interface until a second kind of source exists, and two `match` arms are not one. `subtle` on the raw bytes - it returns at once when the lengths differ, which tells a caller the length of the secret. Refusing plain `expected_value` - existing configs must keep loading |
| 2. Three new answers and their place in the order of checks (AD-007) | first `request target size`: path plus `?` plus query above 8192 bytes, `414`; then `header size`: the name and value bytes of every header field except `x-request-id` above 16384, `431`; then `framing headers`: both `Content-Length` and `Transfer-Encoding`, or more than one `Host`, `400`; then `path` as today with the wider rule; all with an empty body and `x-request-id` | Config fields for the two sizes - knobs the roadmap line does not name; `max_body_bytes` is the precedent for a field, and a later plan can add them without breaking a file. The limits of `hyper` alone - 65534 bytes of target and about half a megabyte of headers reach `auth` and the upstream, and its refusals carry no `x-request-id`. Our own `hyper` server loop to lower its limits - it would replace `axum::serve` and the drain of Milestone 2A. Refusing header bytes above `0x7f` - RFC 9110 tells a recipient to treat them as opaque, and upstreams that take UTF-8 in headers would break |
| 3. JWT as the second form of `auth`: a config contract, the rules a token must meet, and one new dependency | `"auth": { "jwt": { "algorithm": "RS256", "key_file": "/etc/rapig/issuer-public.pem", "issuer": "https://issuer.example", "audience": "users-api" } }`; `Authorization: Bearer <token>`; one algorithm per endpoint out of `HS256`, `RS256`, `ES256`; `exp` required; `nbf` checked when present; 60 seconds of leeway; `iss` and `aud` by criteria 25 and 26; `401` with `WWW-Authenticate: Bearer` or `Bearer error="invalid_token"`. `Cargo.toml`: `jsonwebtoken = { version = "12.0.0", default-features = false, features = ["aws_lc_rs", "use_pem"] }` | A list of algorithms per endpoint, or the algorithm taken from the token - both are how `HS256` with a public key gets accepted. All twelve algorithms of the crate - each one is a test and a key fixture nobody asked for; a later plan can add names without breaking a file. A JWKS URL - an outbound call at startup and on rotation, a cache, a refresh rule and an answer for "the issuer is down" are a second key source and a feature of their own. A plain `key` field - a new feature has no old config to keep loading. `jsonwebtoken` with `rust_crypto` - it adds `rsa`, `p256`, `p384`, `sha2`, `hmac` and `ed25519-dalek` beside the `aws-lc-rs` that is already linked. A `jwt` object beside `auth` so that both can be asked - nobody asked for two credentials on one request. Leeway `0` - a token is refused whenever the issuer's clock is ahead |
| 4. CORS per endpoint: a config contract and what the gateway answers for a browser | `"cors": { "allow_origins": ["https://app.example"], "allow_methods": ["GET", "POST"], "allow_headers": ["authorization", "content-type"], "expose_headers": ["x-total"], "allow_credentials": true, "max_age_s": 600 }`; every `OPTIONS` request on that endpoint is answered `200` by the gateway after the endpoint match and before `method`, `rate limit` and `auth`; every other response of the endpoint gets the headers; the upstream's `Access-Control-*` response headers are removed. `Cargo.toml`: `tower-http` gains the feature `cors` | A hand-written CORS check that answers only an `OPTIONS` request with `Origin` and `Access-Control-Request-Method` - it re-implements the `Vary`, credential and overwrite rules of a maintained layer that is installed; the cost taken instead is that an endpoint with `cors` cannot proxy `OPTIONS`. One `CorsLayer` around the router - the config is per endpoint and the endpoint is known only inside `proxy_handler`. Answering the preflight after `auth` - a browser sends no credentials with a preflight, so it would always get `401`. `403` for an origin that is not listed - CORS is enforced by the browser, and a caller without a browser sends any `Origin` it likes |
| 5. TLS as startup settings, served by `tokio-rustls` under `axum::serve`: flags scripts bind to, a new direct dependency and a pattern the codebase does not have | `rapig --tls-cert /etc/rapig/tls/cert.pem --tls-key /etc/rapig/tls/key.pem`, or `RAPIG_TLS_CERT` and `RAPIG_TLS_KEY`; both or neither; with both, the one listener speaks only HTTPS, TLS 1.2 and 1.3 with the default suites of `rustls` on the `aws-lc-rs` provider, ALPN `h2` and `http/1.1`. A listener type of this crate implements `axum::serve::Listener`, and the connect information is `Peer { addr, tls }`, implemented for both listeners. `Cargo.toml`: `tokio-rustls = "0.26.4"` | `axum-server` - a second serve loop with its own shutdown handle beside the one Milestone 2A tested, and a new crate when `tokio-rustls` is already in the lock. A `tls` object in `config.json` - the listener is a startup setting like the listen address (AD-004), and a key path is not per endpoint. A process-wide "TLS is on" flag read by `set_forwarded_headers` - the scheme is a fact of the connection, and a second listener later would make the flag lie. A handshake inside `accept` - one slow client would stop every other from connecting |
| 6. What `gateway.upstream_url` and the `502` line hold: fields that operators' queries read | `"gateway.upstream_url":"http://users:8000/api/users/1"` for a call to `http://user:pass@users:8000/api/users/1?token=..`; `"error":"error sending request"` and its causes, without a URL | Masking known parameter names such as `token` or `key` - a list that is always one name short. Keeping the query at `debug` - a level is not a guard, and logs at `debug` are shipped like any other |
| 7. Keys and a certificate checked in for tests: a pattern the repository does not have | `tests/fixtures/` holds `tls-cert.pem` and `tls-key.pem` (P-256, `CN=rapig test only`, `CA:FALSE`, `DNS:localhost`, `IP:127.0.0.1`, 36500 days), `jwt-rs256-private.pem`, `jwt-rs256-public.pem` (RSA 2048), `jwt-es256-private.pem`, `jwt-es256-public.pem` (P-256), and `README.md`, which says in its first line that the keys are public, for tests only and must never protect anything, and gives the `openssl` commands that made them | `rcgen` as a dev-dependency that makes them at test time - a crate to fetch and a key generator in every test run, for files that never change. Keys made by calling `openssl` from a test - the tests would depend on a program outside cargo. Accepted cost: a secret scanner may flag the files, and the README of the directory is the answer |

- Nothing else in this change is hard to reverse

## Criteria

Each slice is built end to end and committed on its own, and at each commit the three cargo commands of criterion 51 pass. Each slice updates the README for what it adds. A time bound in an example is what the test asserts. "Through the binary" means a test in `tests/startup.rs` that starts the real gateway with its helpers; "over a real connection" means a test that serves `app_router` on a local port and writes raw bytes, as the tests of Milestone 2A do; every other example is an in-process test through `app_router` or a unit test. Marker values such as `hunter7` are made up for the tests. A URL or an origin in an example is written between single quotes.

### S1: A secret comes from a variable or a file and is compared in constant time (P1)

An operator takes the secret of an endpoint out of `config.json`, and a wrong guess learns nothing from the clock.

**Acceptance Criteria**

1. WHERE the `auth` of an endpoint holds `expected_value_env`, the gateway SHALL use as the secret the value that environment variable has when the gateway starts
   - through the binary: `"auth": { "header_name": "x-key", "expected_value_env": "RAPIG_TEST_KEY" }` started with `RAPIG_TEST_KEY=open-sesame` → a request with `x-key: open-sesame` is proxied, a request with `x-key: RAPIG_TEST_KEY` gets `401`, and a request without the header gets `401`
   - the variable may have any name; it is not read again after the start
2. WHERE the `auth` of an endpoint holds `expected_value_file`, the gateway SHALL use as the secret the content of that file when the gateway starts, without one trailing `\n` or `\r\n`, reading a relative path from the working directory as `--config` does
   - a file that holds `open-sesame\n` → the secret is `open-sesame`; `open-sesame\r\n` → the same; `open-sesame` → the same
   - through the binary: the file is rewritten to `other` after the `Gateway listening on` line → `x-key: open-sesame` is still proxied and `x-key: other` gets `401`
3. WHERE the `auth` of an endpoint holds `expected_value`, the gateway SHALL use that string as the secret as it does today, so every config that loaded before this change and holds a usable secret loads and answers as before
   - `config.json` in the repository loads; `x-key: open` passes the endpoints of the existing tests
   - every test that exists before this slice passes without a change to what it asserts
4. IF the header form of `auth` holds none or more than one of `expected_value`, `expected_value_env` and `expected_value_file`, or lacks `header_name` THEN the gateway SHALL refuse to start with one error log line that names `endpoints[<index>].auth` and the rule, and exit with code `1`
   - `{ "header_name": "x-key" }` → `endpoints[0].auth must hold exactly one of` the three names; `{ "header_name": "x-key", "expected_value": "a", "expected_value_env": "B" }` on endpoint 1 → `endpoints[1].auth`, and the line does not hold `"a"` as a value; `{ "expected_value": "hunter7" }` → `endpoints[0].auth.header_name` is named and `hunter7` is not in the line
   - `{ "header_name": "x-key", "expected_value": "a", "header": "x" }` → the parser's `unknown field` as today
5. IF a variable named by a secret source is not set, is empty or is not UTF-8, or a file named by one cannot be read, is empty or is larger than 65536 bytes THEN the gateway SHALL refuse to start with one error log line that names the field, such as `endpoints[<index>].auth.expected_value_env`, and the variable name or the path with the cause, never holds any byte of a secret, reports every such problem of the config in that one line, and exit with code `1`
   - `"expected_value_env": "RAPIG_MISSING"` with the variable unset → the line holds `endpoints[0].auth.expected_value_env` and `RAPIG_MISSING`; set to the empty string → the same line (AD-004)
   - `"expected_value_file": "missing.txt"` on endpoint 1 → `endpoints[1].auth.expected_value_file`, `missing.txt` and the cause; an empty file → named as empty; a path that is a directory → named with the cause
   - a file of 65537 bytes → named as too large, and through the binary `"expected_value_file": "/dev/zero"` → the gateway exits with code `1` within 5 s
   - two endpoints with a missing variable each, and a `path` without `/` on a third → one line that names all three
6. IF `auth.header_name` is not a valid HTTP header name, or the resolved secret is empty, starts or ends with a space or a tab, or holds a byte a header value cannot hold THEN the gateway SHALL refuse to start with one error log line that names `endpoints[<index>].auth.header_name` or the field the secret came from, never holds the secret, and exit with code `1`
   - `"header_name": "x key"` and `"header_name": ""` → named; `"expected_value": ""` → `endpoints[0].auth.expected_value` must not be empty
   - a file that holds `hunter7\n\n` → the secret would hold a line feed: the line names `endpoints[0].auth.expected_value_file` and does not hold `hunter7`; a variable that holds ` hunter7` → named, without `hunter7`
7. The gateway SHALL decide the header form of `auth` in one function, the only place where a secret is compared: it takes the bytes of the first value of the header `header_name`, and passes the request only when the SHA-256 digest of those bytes equals the SHA-256 digest of the secret under `aws_lc_rs::constant_time::verify_slices_are_equal`; a request without the header gets `401` as today
   - secret `open-sesame`: `open-sesame` → proxied; `open-sesam`, `open-sesame1`, `Open-sesame`, the empty value → `401`
   - a value that holds the byte `0xff` → `401` without a panic; a secret that holds `p\xc3\xa4ss` taken from a file passes a request whose header holds the same bytes
   - `grep -nE "expected_value ?==|== ?auth\.|== ?secret" src` prints nothing
8. The config the parser returns SHALL hold every resolved secret in one type whose `Debug` output is `[redacted]`, so the `Debug` output of a whole config holds no secret
   - a config with plain `hunter7`, a variable that holds `hunter8` and a file that holds `hunter9` → `format!("{config:?}")` holds none of the three and holds `[redacted]`
9. The README SHALL document `auth.expected_value_env` and `auth.expected_value_file` in the endpoint field table, say that exactly one of the three is given, that a variable or a file is read once at startup, the 65536 byte limit and the trailing line ending, that plain `expected_value` still works and is discouraged, and that the comparison takes the same time for every wrong value; the full example SHALL use `expected_value_env`; and the upgrade note SHALL say that an empty `expected_value`, one with a leading or trailing space, and a `header_name` that is not a header name no longer load
   - `test_readme_example_loads_and_uses_every_field` loads the example with a stand-in for the variables and files it names, and lists `expected_value_env`; the sentence after the field table that lists what a config error never holds also names the content of a variable and of a file

### S2: No log line holds a secret (P1)

An operator can ship the logs at any level without shipping credentials.

**Acceptance Criteria**

10. The gateway SHALL write the log field `gateway.upstream_url` as scheme, host, port and path only: without user information and without the query string, in every line that carries it
    - `base` 'http://user:hunter2@127.0.0.1:<port>/api', request `GET /users/1?token=s3cret` → the final line holds `gateway.upstream_url` with the value 'http://127.0.0.1:<port>/api/users/1', and no captured line of the request holds `hunter2` or `s3cret`; the upstream still receives `/api/users/1?token=s3cret`
    - the same for the `Retrying upstream call` line, the `502` line and the `504` line, each produced with a closing or silent mock of Milestone 2B
11. The gateway SHALL write the `error` field of the `Upstream request failed` line from the `reqwest` error without its URL
    - `base` 'http://user:hunter2@127.0.0.1:1', request `/p?token=s3cret` → `502`, and the line holds `error sending request` and neither `127.0.0.1:1/p`, `hunter2` nor `s3cret`
12. The gateway SHALL write to its logs, at every log level, no value of a request header other than `x-request-id` as `trace_id`, no query string, no secret, no content of a variable or a file a secret came from, and no bearer token
    - through the binary at `--log-level trace`, with one endpoint whose secret comes from a variable, one whose secret comes from a file and one with plain `expected_value`, each secret a different marker, in front of an upstream that answers, and one endpoint whose `base` holds `user:<marker>@` in front of a closed port: requests that pass `auth`, that fail it with another marker as the value, that carry `Authorization: Bearer <marker>`, `Cookie: <marker>` and `?q=<marker>`, and one that gets `502` → the whole output of the gateway, stdout and stderr, holds none of the markers, and holds the `401`, `502` and final lines that show the requests were made
    - the `401` line still holds `gateway.auth_header` with the name of the header, which is not a secret
13. IF the gateway cannot start because of a secret source THEN the one error line SHALL hold no marker
    - through the binary: a secret file that holds `<marker>\n\n` → exit code `1`, one error line, no marker in the output
14. The README SHALL hold a section "Logs and secrets" that says what a log line never holds, as criterion 12 lists it, that `gateway.upstream_url` has no user information and no query string, that `http.path` is written as the client sent it, so a secret must not be put in a path, and the upgrade note SHALL say that `gateway.upstream_url` and the `502` line lost the query string and the URL

### S3: A request that is oversized or malformed is refused (P1)

A request that could confuse the gateway or the upstream about where it goes or where it ends does not reach an endpoint.

**Acceptance Criteria**

15. IF the path of a request plus, when it has a query string, `?` and the query string is longer than 8192 bytes THEN the gateway SHALL answer `414` with an empty body and `x-request-id`, as the first check of `proxy_handler`, contact no upstream, and write one `WARN` log line with the `trace_id`, `"http.status_code":414` and the length as `gateway.target_bytes`, without the path
    - a path of exactly 8192 bytes → the answer of the later checks, such as `404`; 8193 bytes → `414`; a path of 100 bytes with a query that brings the sum to 8193 → `414`
    - over a real connection with HTTP/1.1, and with `reqwest` and HTTP/2 prior knowledge where the URI also holds the authority: a path of 8192 bytes is not `414` on either
    - the check runs before `auth` and the rate limit: on an endpoint with `rate_limit` of one request, two requests with 8193 bytes → `414`, `414`
16. IF the names and values of the header fields of a request, every field except `x-request-id`, are longer than 16384 bytes together THEN the gateway SHALL answer `431` with an empty body and `x-request-id`, as the second check, contact no upstream, and write one `WARN` log line with the `trace_id`, `"http.status_code":431` and the length as `gateway.header_bytes`
    - in process, one header `x-fill` whose name and value bring the sum to exactly 16384 → not `431`; one byte more → `431`; the same with and without a client `x-request-id`
    - a request with both an oversized target and oversized headers → `414`
17. IF a request holds both `Content-Length` and `Transfer-Encoding`, or more than one `Host` header field THEN the gateway SHALL answer `400` with an empty body and `x-request-id`, as the third check, contact no upstream, and write one `WARN` log line with the `trace_id`, `"http.status_code":400` and the message `Request headers are not usable`
    - over a real connection: `POST` with `Content-Length: 3` and `Transfer-Encoding: chunked` → `400` with `x-request-id`, and the mock upstream counted no request; `GET` with `Host: a` and `Host: b` → `400`
    - one `Host` and one of the two framing headers → proxied as today
18. IF the path of a request holds a segment that is `.` or `..` after `%2e`, `%2f` and `%5c` are decoded in any letter case, the path is split on `/` and `\`, and each segment is cut at its first `;` THEN the gateway SHALL answer `400` as it does today for a dot segment
    - holds already and stays: `/a/../b`, `/a/./b`, `/a/%2e%2e/b`, `/a/%2E./b`, `/a/..\b` → `400`
    - new: `/a/..%2fb`, `/a/..%2Fb`, `/a/%2e%2e%5cb`, `/a/..;/b`, `/a/..;x=1/b`, `/a/.;/b`, `/a/%2e%2e;/b` → `400`
    - still proxied: `/a/...`, `/a/..b`, `/a/b..`, `/files/a%2fb`, `/a/b;..`, `/a/b;v=1/c`, and `/a/%252e%252e/b`, which the gateway does not decode twice
    - through the gateway with two endpoints `/public` and `/private` with `auth`: `/public/..%2fprivate/x` → `400`, and the mock upstream counted no request
19. The gateway SHALL keep refusing, through `hyper`, the requests in this list with the status given, over HTTP/1.1: a header value that holds NUL, a bare CR, `0x01` or DEL `400`; a header name that holds a space `400`; a folded header line `400`; `Content-Length: 1` with `Content-Length: 2` `400`; `Transfer-Encoding: gzip` `400`; a raw space in the request target `400`; a request target of 65535 bytes `414`; 101 header fields `431`; and SHALL forward a header value that holds bytes from `0x80` to `0xff` unchanged
    - over a real connection, one request per case → the status above; these answers come from `hyper` and carry no `x-request-id`, which the test does not assert either way
    - a request with `x-name: caf\xc3\xa9` → the echo upstream reports the same five bytes
20. The gateway SHALL answer `/healthz` and `/readyz` without any check of criteria 15 to 18
    - `GET /healthz?<9000 bytes>` → `200`; `GET /healthz` with 20000 bytes of headers → `200`
21. The README SHALL hold a section "Request limits" with the two sizes and how each is counted, the two framing rules, the dot segment rule with the encoded forms and the `;` cut, the list of what `hyper` refuses first with the note that those answers carry no `x-request-id` and no log line, the HTTP/2 header list limit of 16384 bytes as `hyper` counts it, and that non-ASCII header bytes are forwarded; the table of gateway answers SHALL list `request target size` `414`, `header size` `431` and `framing headers` `400` in that order before `path`; the sentence above the table SHALL name the exception to `x-request-id`; and the upgrade note SHALL list the requests that are now refused
    - `test_readme_lists_every_gateway_answer_in_check_order` expects the three new rows first

### S4: An endpoint can require a signed token (P1)

An operator whose clients hold JWTs has the gateway verify them before a request reaches the upstream.

**Acceptance Criteria**

22. WHERE the `auth` of an endpoint holds `jwt`, the gateway SHALL pass a request, at the place of the `auth` check in the order of AD-007, only when it holds exactly one `Authorization` header field of the form `Bearer <token>`, the scheme in any letter case, and the token is a JWT whose signature verifies with the endpoint's key under the endpoint's `algorithm` and whose claims meet criteria 24 to 26; a request that passes is proxied with its `Authorization` header unchanged
    - one endpoint per algorithm, `HS256` with a 32 byte key from a variable, `RS256` and `ES256` with `tests/fixtures/jwt-rs256-public.pem` and `jwt-es256-public.pem` as `key_file`: a token signed with the matching fixture key and `exp` 600 s ahead → `200`, and the echo upstream reports the same `authorization` value
    - `bearer <token>` → `200`
    - the rate limit still runs first: `rate_limit` of one request and two requests without a token → `401`, `429`
23. IF the header of a token names an algorithm other than the endpoint's `algorithm`, `none` in any letter case included, or names none THEN the gateway SHALL answer `401`
    - endpoint `RS256`: a token with `alg` `HS256` signed with the bytes of `jwt-rs256-public.pem` as the HMAC key → `401`; a token with `alg` `PS256` signed with the RSA fixture key → `401`; a token with `alg` `ES256` signed with the EC fixture key → `401`
    - the header `{"alg":"none","typ":"JWT"}`, and `None`, `NONE`, `nOnE`, each with the payload of a valid token and an empty signature → `401`; a header without `alg` → `401`
    - endpoint `HS256` whose key is the text of `jwt-rs256-public.pem`: a valid `RS256` token → `401`
24. The gateway SHALL require the claim `exp` as a number and refuse a token whose `exp` is more than 60 seconds in the past, and SHALL refuse a token whose `nbf`, when it has one, is more than 60 seconds ahead
    - `exp` 600 s ahead → `200`; `exp` 30 s ago → `200`; `exp` 120 s ago → `401`; no `exp` → `401`; `"exp": "tomorrow"` → `401`
    - `nbf` 30 s ahead → `200`; `nbf` 120 s ahead → `401`; no `nbf` → `200`
25. WHERE `jwt.issuer` is present, the gateway SHALL refuse a token whose `iss` claim is absent or is not that string; where it is absent the gateway SHALL NOT check `iss`
    - `issuer` 'https://issuer.example': `iss` equal → `200`; 'https://issuer.example/' → `401`; no `iss` → `401`
    - no `issuer`: any `iss` and no `iss` → `200`
26. WHERE `jwt.audience` is present, the gateway SHALL refuse a token whose `aud` claim is absent or, as a string or as a list, does not hold that string; where it is absent the gateway SHALL refuse a token that carries an `aud` claim
    - `audience` `users-api`: `"aud": "users-api"` → `200`; `"aud": ["other", "users-api"]` → `200`; `"aud": "other"` → `401`; no `aud` → `401`
    - no `audience`: no `aud` → `200`; `"aud": "users-api"` → `401`
27. IF a request fails the check of criterion 22 THEN the gateway SHALL answer `401` with an empty body and `x-request-id`, contact no upstream, set `WWW-Authenticate: Bearer` when the request holds no `Authorization` header, more than one, another scheme or an empty token, and `WWW-Authenticate: Bearer error="invalid_token"` otherwise, and write one `WARN` log line with the `trace_id`, `"http.status_code":401`, `"gateway.auth_status":"failed"` and `gateway.auth_failure` holding one of `missing`, `malformed`, `algorithm`, `signature`, `expired`, `not_yet_valid`, `issuer`, `audience`, `claims`, and never the token or a claim
    - no header → `Bearer`, `missing`; `Authorization: Basic abc` → `Bearer`, `missing`; two `Authorization` fields, the first valid → `Bearer`, `missing`
    - `Bearer abc` → `invalid_token`, `malformed`; `alg` `none` → `invalid_token`, `malformed`, because the token's header does not parse; expired → `expired`; `nbf` ahead → `not_yet_valid`; wrong `iss` → `issuer`; wrong `aud` → `audience`; no `exp` → `claims`; an `HS256` token on the `RS256` endpoint → `algorithm`
    - the log lines of these requests hold no part of a token longer than the word `Bearer`
28. IF `auth` holds both the header form and `jwt`, or `jwt.algorithm` is not `HS256`, `RS256` or `ES256`, or `jwt` holds none or both of `key_env` and `key_file`, or the key cannot be resolved by the rules of criterion 5, or an `HS256` key is shorter than 32 bytes, or an `RS256` or `ES256` key is not a PEM public key of that kind or is a PEM that holds a private key, or `issuer` or `audience` is an empty string THEN the gateway SHALL refuse to start with one error log line that names the field under `endpoints[<index>].auth.jwt` or `endpoints[<index>].auth`, never holds any byte of a key, and exit with code `1`
    - `{ "header_name": "x", "expected_value": "y", "jwt": { .. } }` → `endpoints[0].auth must hold exactly one of the header form and jwt`; `"algorithm": "none"`, `"HS384"` and `"RS512"` → the parser's `unknown variant` or a named problem; `{ "algorithm": "HS256" }` → `endpoints[0].auth.jwt must hold exactly one of key_env and key_file`
    - `HS256` with a 31 byte key → `endpoints[0].auth.jwt.key_env` and at least 32 bytes, without the key; with 32 bytes → loads; an `HS256` key in a file ends with `\n` → the line ending is not part of the key
    - `RS256` with `jwt-es256-public.pem` → named as not an RSA public key; `ES256` with `jwt-rs256-public.pem` → named; `RS256` with `jwt-rs256-private.pem` → named as a private key; `RS256` with a file that holds `hello` → named; `"key": "abc"` → `unknown field`
29. The key of `auth.jwt` SHALL come only through `key_env` or `key_file`, read once at startup by the same rules as criteria 1, 2 and 5, and the same PEM text SHALL work from a variable and from a file
    - the text of `jwt-rs256-public.pem` in a variable → a valid `RS256` token gets `200`
30. IF the signature of a token does not verify with the endpoint's key THEN the gateway SHALL answer `401`
    - a valid token whose payload is replaced by `{"exp":9999999999,"admin":true}` → `401`; a valid `HS256` token signed with another 32 byte key → `401`; a token cut after its second dot → `401`
31. The README SHALL document `auth.jwt` and its five fields in the endpoint field table, use them in the full example, and hold a section "JWT" that says where the token is read, the three algorithms and that an endpoint names exactly one, where the key comes from and its form for each algorithm, that keys are not fetched from a JWKS URL and that a new key needs a restart, the claims rule with the 60 seconds and the `aud` rule of criterion 26, the two `WWW-Authenticate` values, the values of `gateway.auth_failure`, and that the token is forwarded to the upstream; the row `auth` of the table of gateway answers SHALL name both forms
    - `test_readme_example_loads_and_uses_every_field` also lists `jwt`, `algorithm`, `key_file`, `issuer` and `audience`
    - the binary run of criterion 12 gains an endpoint with `jwt`, a valid token and a refused token as markers → neither is in the output

### S5: An endpoint answers for a browser on another origin (P1)

An operator names the origins that may call an endpoint from a browser, and the gateway speaks CORS for it.

**Acceptance Criteria**

32. WHERE an endpoint has `cors`, WHEN an `OPTIONS` request matches that endpoint THEN the gateway SHALL answer `200` with an empty body and `x-request-id` itself, after the endpoint match and before the method, rate limit and `auth` checks, contact no upstream, and set `Access-Control-Allow-Methods` to `allow_methods`, `Access-Control-Allow-Headers` to `allow_headers` when the list is not empty, `Access-Control-Max-Age` to `max_age_s` when it is present, `Access-Control-Allow-Credentials: true` when `allow_credentials` is `true`, a `Vary` that holds `origin`, and `Access-Control-Allow-Origin` holding the request's `Origin` only when that origin is in `allow_origins`
    - `allow_origins` holding only 'https://app.example', `allow_methods` `["GET", "POST"]`, `allow_headers` `["authorization", "content-type"]`, `max_age_s` `600`: `OPTIONS` with 'Origin: https://app.example' and `Access-Control-Request-Method: POST` → `200`, `access-control-allow-origin` holding 'https://app.example', methods `GET,POST`, headers `authorization,content-type`, max age `600`, and the mock upstream counted no request
    - 'Origin: https://evil.example' → `200` without `access-control-allow-origin`; 'Origin: https://app.example.evil.example' and 'Origin: http://app.example' → without it too
    - the endpoint also has `methods` `["GET"]`, `auth` and `rate_limit` of one request: three preflights → `200` each, and a `GET` with the secret afterwards → proxied, not `429`
    - an `OPTIONS` request without `Origin` → `200` from the gateway, no upstream call
    - a path that matches no endpoint → `404` without CORS headers
33. WHERE an endpoint has `cors`, the gateway SHALL add to every other response for that endpoint, the upstream's and its own from the method check on, `Access-Control-Allow-Origin` holding the request's `Origin` when that origin is in `allow_origins`, `Access-Control-Expose-Headers` when `expose_headers` is not empty, `Access-Control-Allow-Credentials: true` when configured, and a `Vary` that holds `origin` beside what the upstream sent; a request from an origin that is not listed, or without `Origin`, SHALL be proxied as any other request and get no `Access-Control-Allow-Origin`
    - `GET` with 'Origin: https://app.example' → the upstream's `200` with `access-control-allow-origin` holding 'https://app.example'; an upstream `vary: accept-encoding` is still there beside `origin`
    - the same origin on a request without the secret → `401` with `access-control-allow-origin`; over the rate limit → `429` with it and with `Retry-After`; a method outside `methods` → `405` with it and with `Allow`; a closed upstream → `502` with it
    - 'Origin: https://evil.example' → the upstream is called and the response has no `access-control-allow-origin`
34. WHERE an endpoint has `cors`, the gateway SHALL remove every response header of the upstream whose name starts with `access-control-` before it adds its own
    - an upstream that answers with `access-control-allow-origin: *` and `access-control-allow-credentials: true`: 'Origin: https://evil.example' → no `access-control-allow-origin` reaches the client, and `access-control-allow-credentials` reaches it only when the endpoint's own `allow_credentials` is `true`; 'Origin: https://app.example' → exactly one `access-control-allow-origin`, holding 'https://app.example'
35. WHERE `cors.allow_origins` is `["*"]`, the gateway SHALL answer a request that holds any `Origin` with `Access-Control-Allow-Origin: *`
    - 'Origin: https://anything.example' on a preflight and on a `GET` → `access-control-allow-origin: *`
36. WHERE an endpoint has no `cors`, the gateway SHALL proxy `OPTIONS` requests and relay the upstream's `Access-Control-*` headers as it does today
    - `OPTIONS` with `Origin` → the mock upstream counted one request; an upstream `access-control-allow-origin: *` reaches the client
37. IF `cors` lacks `allow_origins` or `allow_methods`, or `allow_origins` is empty, holds `*` beside another value, holds `*` while `allow_credentials` is `true`, holds a value twice, or holds a value that is not `*` and not an `http` or `https` origin in its canonical form, or `allow_methods` breaks the rules of `methods`, or `allow_headers` or `expose_headers` holds something that is not a header name or holds a name twice, or `max_age_s` is above `86400` THEN the gateway SHALL refuse to start with one error log line that names the field under `endpoints[<index>].cors`, or the parser's error, and exit with code `1`, without a panic
    - `{ "allow_methods": ["GET"] }` → the parser's `missing field` error for `allow_origins`; `"allow_origins": []` → named; `*` beside 'https://a.example' → named; `["*"]` with `"allow_credentials": true` → `endpoints[0].cors.allow_credentials` and the rule, exit code `1` and no panic text in the output
    - 'https://app.example/', 'https://App.Example', 'https://app.example:443', `app.example`, `null` and 'ftp://a' as an origin → `endpoints[0].cors.allow_origins[<index>]` is not an origin in canonical form; 'https://app.example' and 'http://localhost:5173' → load
    - `"allow_methods": []` and `["FETCH"]` → named; `"allow_headers": ["x y"]` → named; `"max_age_s": 86401` → named, `0` and `86400` load; `"allow_origin": [..]` → `unknown field`
38. The README SHALL document `cors` and its six fields in the endpoint field table, use them in the full example, and hold a section "CORS" that says that every `OPTIONS` request on an endpoint with `cors` is answered by the gateway and never reaches the upstream, that the preflight is answered before `methods`, the rate limit and `auth`, which headers are set when, that origins are compared as exact strings in canonical form, that a request from another origin is still proxied because browsers enforce CORS, that the upstream's `Access-Control-*` headers are replaced, and that `*` cannot be combined with `allow_credentials`; the table of gateway answers SHALL list `cors preflight` `200` after `endpoint match` and before `method`
    - `test_readme_example_loads_and_uses_every_field` also lists `cors`, `allow_origins`, `allow_methods`, `allow_headers`, `expose_headers`, `allow_credentials` and `max_age_s`; `test_readme_lists_every_gateway_answer_in_check_order` expects the row

### S6: The gateway serves HTTPS itself (P1)

An operator gives the gateway a certificate and a key, and clients reach it over TLS without another proxy in front.

**Acceptance Criteria**

39. WHERE `--tls-cert` and `--tls-key` are both set, by flag or by `RAPIG_TLS_CERT` and `RAPIG_TLS_KEY`, the gateway SHALL serve only HTTPS on its listen address, with TLS 1.2 and 1.3, the certificate chain and the key of those two PEM files, and HTTP/1.1 and HTTP/2 chosen by ALPN, and the `Gateway listening on` line SHALL hold `"gateway.tls":true`
    - through the binary with `tests/fixtures/tls-cert.pem` and `tls-key.pem`: a `rustls` client that trusts exactly that certificate and asks for `localhost` gets `200` and `ok` from `/healthz` and from `/readyz`, with `x-request-id`
    - in process through the TLS listener: `reqwest` gets `HTTP/2.0` by default and `HTTP/1.1` with `http1_only`; a client that does not trust the certificate fails
40. The gateway SHALL resolve the two settings as AD-004 says, flag, then variable, then not set, an empty variable counting as not set, list both in `--help`, and IF exactly one of the two is set THEN refuse to start with one error log line that names both settings, and exit with code `1`
    - `--tls-cert a.pem` alone → the line holds `--tls-cert` and `--tls-key`; `RAPIG_TLS_KEY=k.pem` alone → the same; `RAPIG_TLS_CERT=""` with no key → plain HTTP
    - a flag beats its variable: `RAPIG_TLS_CERT=missing.pem` with `--tls-cert tls-cert.pem` and the key → serves
41. IF the certificate file or the key file cannot be read, the certificate file holds no certificate, the key file holds no private key, or the key does not belong to the certificate THEN the gateway SHALL refuse to start with one error log line that holds the path as `gateway.tls_cert` or `gateway.tls_key` and the cause, never any line of the key file, and exit with code `1`
    - a missing certificate file → the cause of the operating system; a certificate file that holds `hello` → no certificate found; the certificate file given as the key → no private key found; `jwt-es256-private.pem` as the key → the key does not match; in each case the output holds no base64 line of `tls-key.pem`
42. WHILE the gateway serves HTTPS, a connection that does not complete its TLS handshake within 10 seconds SHALL be closed, SHALL NOT delay any other connection, and a failed handshake SHALL write no log line above `DEBUG`
    - in process, the listener built with a handshake limit of 300 ms: a TCP connection that sends nothing is closed between 300 ms and 2 s, and a TLS request made while it is open is answered within 1 s
    - `GET / HTTP/1.1` in plain text to the TLS port → the connection is closed without an HTTP status line, and the next TLS request is answered
43. The gateway SHALL send `X-Forwarded-Proto: https` to the upstream for a request that arrived on a TLS connection and `X-Forwarded-Proto: http` for every other, whatever the client wrote in that header
    - in process through the TLS listener in front of the echo upstream: the upstream reports `x-forwarded-proto: https`, also when the client sent `x-forwarded-proto: http`
    - through a plain listener: `http`, also when the client sent `https`, as the existing tests assert
44. WHERE neither setting is set, the gateway SHALL serve plain HTTP as it does today, and the `Gateway listening on` line SHALL hold `"gateway.tls":false`
    - every test that exists before this slice passes; the three tests that name `ConnectInfo<SocketAddr>` name the new connect information instead and assert what they asserted
45. WHILE the gateway serves HTTPS, a shutdown signal SHALL do what it does on plain connections: the listener closes, a request in flight on a TLS connection is answered in full, and the gateway exits with code `0`; the shutdown timeout and a second signal end the drain as they do today
    - through the binary, with the helpers of the shutdown tests and a `rustls` client: a request to an upstream that answers after 1 s is in flight, `SIGTERM` → the client reads `200` and `slow ok`, the gateway exits with code `0` within 5 s, and a new TCP connection is refused
    - an upstream that never answers, `--shutdown-timeout 1`, a request in flight over TLS, `SIGTERM` → `Shutdown timeout passed` and exit code `0` between 1 s and 4 s
    - `SIGTERM` with an idle TLS keep-alive connection open and nothing in flight → exit code `0` within 2 s
46. WHILE the gateway serves HTTPS, every check SHALL behave as on a plain connection, with the peer address of the TLS connection as the rate limit client
    - in process through the TLS listener: an endpoint with `auth` and no secret → `401` with `x-request-id`; `rate_limit` of one request, two requests → `200`, `429`; a target of 8193 bytes → `414`
47. WHILE the gateway serves HTTPS, the logs SHALL hold what criterion 12 allows and nothing of the private key
    - through the binary at `--log-level trace` with TLS: the marker requests of criterion 12 sent with a `rustls` client over HTTP/1.1 and with `reqwest` over HTTP/2 → no marker and no base64 line of `tls-key.pem` in the output
48. The README SHALL list the two settings in the startup settings table and hold a section "TLS" that says both are needed, the PEM forms, the protocol versions and HTTP versions, that the listener then speaks only HTTPS so health probes must use HTTPS, that there is no redirect from HTTP, no client certificate check and no reload of the files without a restart, the 10 second handshake limit, that `X-Forwarded-Proto` follows the connection, and that shutdown works as on plain connections

### S7: The documents and the decisions are current (P2)

A reader of the roadmap and the decisions log finds what the gateway now does.

**Acceptance Criteria**

49. The file `ROADMAP.md` SHALL show every Milestone 3 item ticked, and its Current State list SHALL name secrets from variables and files, the constant-time comparison, the log rule, the request limits with `414`, `431` and `400` and the wider dot segment rule, JWT with its three algorithms, TLS termination with the two settings, and CORS per endpoint; the line about authentication by one static header SHALL name both forms
50. The file `.specs/STATE.md` SHALL hold six new `active` rows dated the day they are written: AD-013, a config field that can hold a secret is `<name>`, `<name>_env` or `<name>_file`, exactly one present, read once at startup with the limits of criteria 2 and 5, held in the one type whose `Debug` is `[redacted]`, compared only by the function of criterion 7, and never written to an error or a log; a field added later for a new secret offers `_env` and `_file` and no plain form. AD-014, no log line at any level holds a request header value other than `x-request-id`, a query string, user information of a URL, a secret or a token; `gateway.upstream_url` is scheme, host, port and path; a `reqwest` error is logged without its URL; and a feature that adds a credential adds its marker to the binary run of criteria 12 and 47. AD-015, the order of checks of AD-007 now starts with `request target size` `414` above 8192 bytes, `header size` `431` above 16384 bytes and `framing headers` `400`, the dot segment rule decodes `%2e`, `%2f`, `%5c` and cuts at `;`, and the answers `hyper` gives before the gateway sees a request are the one exception to AD-001. AD-016, `auth` is exactly one of the header form and `jwt`, at one place in the order of checks; a JWT endpoint names one algorithm out of `HS256`, `RS256`, `ES256` and one key from a variable or a file, never from the network; `exp` is required, the leeway is 60 seconds, `iss` is checked when configured, a token with `aud` is refused unless the configured audience is in it; a refusal is `401` with `WWW-Authenticate`. AD-017, CORS is per endpoint through `tower_http::cors::CorsLayer` applied inside `proxy_handler` after the endpoint match; on such an endpoint the gateway answers every `OPTIONS` request before `method`, `rate limit` and `auth`, replaces the upstream's `Access-Control-*` headers, and never refuses a request for its origin. AD-018, TLS is the startup settings `--tls-cert` and `--tls-key`; one listener, plain or TLS, served by the one `axum::serve` call so shutdown is shared; the scheme and the peer address travel in the connect information `Peer`, which `X-Forwarded-Proto` and the rate limit client read; `rustls` is built with the `aws-lc-rs` provider named in code
51. The commands `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings` and `cargo +1.92.0 test` SHALL pass at every slice commit, `grep -rnE '^\s*//' src tests` SHALL print nothing, and `git diff 0805245 -- Cargo.toml` SHALL show exactly three new dependencies, `aws-lc-rs = "1.17.1"`, `jsonwebtoken = { version = "12.0.0", default-features = false, features = ["aws_lc_rs", "use_pem"] }` and `tokio-rustls = "0.26.4"`, and the feature `cors` on `tower-http`

## Out of scope

| Excluded | Why |
| --- | --- |
| A secret provider interface, a vault, a cloud secret manager | the roadmap line says to add an interface only when a second kind of source is needed; variables and files are what it names |
| Reading a secret, a key or the certificate again without a restart | hot reload is Milestone 5 |
| Refusing or warning about plain `expected_value` | existing configs must keep loading, and a warning at every start changes the output existing deployments and `test_defaults_apply_when_variables_are_unset_or_empty` see; the README marks it as discouraged |
| Wiping secrets from memory after use | the process must hold them to compare; `zeroize` on drop protects nothing while the gateway runs |
| Hiding a secret that a client puts in the path, since `http.path` is logged | the gateway cannot know which path segment is a secret; the README says so |
| Dropping dependency log lines below `WARN` | the sources show no header value in them and criteria 12 and 47 prove it at `trace`; hiding them would take a debugging tool away |
| Config fields for the request target and header limits; lowering the limits of `hyper` itself | knobs the roadmap line does not name; the second needs our own server loop in place of `axum::serve` |
| Refusing header values with bytes above `0x7f`, a request without `Host`, or a path that is double encoded | RFC 9110 keeps such header bytes opaque, `hyper` and `reqwest` set the upstream `Host` themselves, and the gateway never decodes twice |
| A limit on open connections, on pending TLS handshakes, or a header read timeout | connection limits are a feature of their own; the 10 second handshake limit bounds how long one pending handshake lives |
| JWKS over the network, key rotation by `kid`, more than one key per endpoint | see Landing door 3 and Q11: a second key source with its own failure modes |
| `HS384`, `HS512`, `RS384`, `RS512`, `PS*`, `ES384`, `EdDSA` | see Landing door 3 and Q10 |
| Claims passed to the upstream as headers, scopes or roles checked by the gateway, `sub` checks | authorization rules are not in the roadmap line; the upstream gets the token itself |
| A token read from a cookie or a query parameter | a query string is the place criterion 12 keeps out of the logs for a reason |
| Removing the client's secret header or token before the upstream call | the header form forwards it today, and an upstream may need the token's claims |
| A second, plain listener beside the TLS one; a redirect from HTTP to HTTPS; HSTS | a second listener is a new capability with its own settings |
| Client certificates (mTLS), several certificates chosen by SNI, OCSP stapling, settings for TLS versions or cipher suites | the roadmap line says TLS termination; the defaults of `rustls` are the safe set |
| TLS towards the upstream beyond what `reqwest` does today for an `https` `base` | the roadmap line is about incoming connections |
| Refusing a request because of its `Origin`; CSRF protection | CORS is enforced by browsers; see Landing door 4 |
| `*` in `allow_headers`, `allow_methods` or `expose_headers`, origin patterns, private network access headers | lists of exact names are the smallest contract; patterns are where CORS configs go wrong |
| Proxying `OPTIONS` on an endpoint with `cors` | see Landing door 4 and Q14 |
| Splitting `src/main.rs` into modules | see Shape; new code may go into new modules |
| Metrics for refusals, token failures and handshakes | Milestone 4 |

## Assumptions

| Assumption | Chosen default | Rationale | Confirmed? |
| --- | --- | --- | --- |
| How a secret names its source | sibling fields `<name>_env` and `<name>_file` beside the plain field, exactly one present | one type per field as AD-010 chose for `base` and `targets`; no meaning of an existing string changes | y |
| Plain text secrets | keep loading without a warning; the README marks them as discouraged | existing configs keep loading, and no output of an existing deployment changes | y |
| New strictness of the header form | an empty secret, a secret with outer whitespace or a byte a header cannot hold, and an invalid `header_name` stop the start, with an upgrade note | an empty secret lets a request with an empty header through today, and the others can never match | y |
| File and variable rules | read once at startup; a variable must be set and not empty; a file loses one trailing line ending and is read up to 65536 bytes | secret files of Docker and Kubernetes end with a line feed; a bound keeps `/dev/zero` from hanging the start | y |
| Constant-time method | SHA-256 digests of both sides compared with `aws_lc_rs::constant_time::verify_slices_are_equal` | hides the content and the length of the secret; `aws-lc-rs` is already linked through `rustls` | y |
| What leaves the logs | user information and query string of `gateway.upstream_url`, and the URL inside the `502` error text | a query string is where tokens travel, and a mask list is always one name short | y |
| Dependency log lines | kept at `debug` and `trace`, proven clean by a binary run with markers | the sources show no header value, and the test fails when an upgrade changes that | y |
| Size limits | fixed: request target 8192 bytes, header fields 16384 bytes without `x-request-id`; `414` and `431` | the limits of common servers; `hyper` already holds HTTP/2 to 16384; no knob the roadmap does not name | y |
| Invalid header values | what `hyper` refuses, pinned by tests, plus `400` for `Content-Length` with `Transfer-Encoding` and for several `Host`; bytes above `0x7f` are forwarded | the control bytes are refused today; the two framing cases are what `hyper` lets through and what request smuggling uses | y |
| Dot segment rule | also decode `%2f` and `%5c` and cut segments at `;` | upstreams that decode before they normalize, and servlet containers that drop path parameters, would walk out of the endpoint | y |
| JWT algorithms | `HS256`, `RS256`, `ES256`, exactly one per endpoint, fixed in the config | one per family in common use; one algorithm per endpoint is what rules out algorithm confusion | y |
| JWT keys | `key_env` or `key_file`, one key per endpoint, no plain field, no JWKS URL; an `HS256` key has at least 32 bytes | RFC 7518 asks for a key as long as the hash; a network key source is a feature of its own | y |
| JWT claims | `exp` required; `nbf` checked when present; 60 seconds of leeway; `iss` only when `issuer` is set; a token with `aud` refused unless `audience` is set and in it | the defaults of `jsonwebtoken`, and RFC 7519 section 4.1.3 for `aud` | y |
| JWT shape and refusal | `auth.jwt`, exactly one of it and the header form; `Authorization: Bearer`; `401` with `WWW-Authenticate` per RFC 6750 and a reason in the log only | one place in the order of checks; a client learns that the token is refused, an operator learns why | y |
| CORS | `tower_http::cors::CorsLayer` per endpoint, six fields, every `OPTIONS` on such an endpoint answered by the gateway before `method`, `rate limit` and `auth`, upstream `Access-Control-*` headers removed, other origins still proxied | installed and maintained; a preflight carries no credentials; a mixed set of CORS headers from two parties is how credentials leak | y |
| TLS | `--tls-cert` and `--tls-key` as startup settings, one HTTPS-only listener, `tokio-rustls` under `axum::serve`, TLS 1.2 and 1.3 with the defaults of `rustls`, a 10 second handshake limit | AD-004 for the settings; one serve loop keeps the drain of Milestone 2A; no knob the roadmap does not name | y |
| Test keys | checked in under `tests/fixtures/`, marked as test only, with the commands that made them | deterministic, no extra crate, no program outside cargo at test time | y |
| Must never list | the nineteen rows above | drawn from the seven roadmap items, the orchestrating request and AD-001 to AD-012 | y |
| Dependencies and delivery | `aws-lc-rs` 1.17.1, `jsonwebtoken` 12.0.0, `tokio-rustls` 0.26.4, feature `cors` of `tower-http`; `src/main.rs` not split; this branch, `feat/milestone-3-security`, stacked on Milestone 2B; one commit per slice; README updated in each slice; six decisions | maintained crates for every piece of cryptography; the slices share `proxy_handler` and `src/parser.rs`; AD-005 ties a field to its README entry | y |

**Open questions:** none - all resolved or logged above.

## Answers

The user was not available for questions during planning. Their standing instruction is quoted on each line, and each question records the recommended option, which that instruction selects.

- Q1 how a secret names its source. Options: A, sibling fields `expected_value_env` and `expected_value_file` beside `expected_value`, exactly one present, read once at startup (recommended); B, `expected_value` takes a string or an object; C, `${VAR}` replaced anywhere in the file. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 1, 2, 4, 5 / Assumptions / AD-013
- Q2 what happens to plain text secrets. Options: A, they keep loading without a warning and the README marks them as discouraged (recommended); B, a warning at every start; C, they stop loading, with an upgrade note. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 3, 9 / Assumptions / Out of scope
- Q3 whether the header form gets stricter. Options: A, an empty or unusable secret and an invalid `header_name` stop the start, with an upgrade note (recommended); B, leave them as they are. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 6, 9 / Assumptions
- Q4 how the comparison is made constant time. Options: A, SHA-256 digests compared with `aws-lc-rs`, which hides the length too (recommended); B, `subtle` on the raw bytes, which shows whether the length is right. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 7, 8 / Assumptions / AD-013
- Q5 what the logs lose. Options: A, `gateway.upstream_url` without user information and query string, and the `502` error without its URL (recommended); B, mask a list of known parameter names. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 10, 11, 12, 13, 14 / Assumptions / AD-014
- Q6 what happens to the log lines of dependencies at `debug` and `trace`. Options: A, keep them and prove with a binary run at `trace` that they hold no marker (recommended); B, drop every dependency line below `WARN`. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 12, 47 / Assumptions / Out of scope
- Q7 how large a request target and the headers may be. Options: A, fixed limits of 8192 and 16384 bytes with `414` and `431` (recommended); B, two config fields; C, the limits of `hyper` only. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 15, 16, 20, 21 / Assumptions / AD-015
- Q8 what an invalid header value is. Options: A, what `hyper` refuses today, pinned by tests, plus `400` for `Content-Length` with `Transfer-Encoding` and for several `Host` headers, while bytes above `0x7f` are forwarded (recommended); B, also refuse every byte above `0x7f`. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 17, 19 / Assumptions / Out of scope
- Q9 whether the dot segment rule grows. Options: A, also decode `%2f` and `%5c` and cut segments at `;` (recommended); B, leave the rule of Milestone 0. Reply: "Start working on it and follow all the recommended." - option A taken - criterion 18 / Assumptions
- Q10 which JWT algorithms. Options: A, `HS256`, `RS256` and `ES256`, exactly one per endpoint (recommended); B, all twelve of the crate; C, a list per endpoint. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 22, 23, 28 / Assumptions / Out of scope / AD-016
- Q11 where JWT keys come from. Options: A, `key_env` or `key_file`, one key per endpoint, no JWKS over the network (recommended); B, a JWKS URL with a cache. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 28, 29 / Assumptions / Out of scope / AD-016
- Q12 which claims are checked. Options: A, `exp` required, `nbf` when present, 60 seconds of leeway, `iss` when configured, and a token with `aud` refused unless the configured audience is in it (recommended); B, the same with no leeway; C, the same but `aud` ignored when no audience is configured. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 24, 25, 26 / Assumptions / AD-016
- Q13 how JWT sits in the config and what a refusal looks like. Options: A, `auth.jwt` as the second form of `auth`, exactly one form per endpoint, the token in `Authorization: Bearer`, `401` with `WWW-Authenticate` and the reason only in the log (recommended); B, a `jwt` object beside `auth` so both can be required. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 22, 27, 30, 31 / Assumptions / AD-016
- Q14 how CORS is done. Options: A, the `CorsLayer` of `tower-http` per endpoint with six fields, every `OPTIONS` request on such an endpoint answered by the gateway before `method`, `rate limit` and `auth`, the upstream's `Access-Control-*` headers removed, other origins still proxied (recommended); B, a hand-written check that answers only a true preflight and lets other `OPTIONS` requests through. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 32, 33, 34, 35, 36, 37, 38 / Assumptions / Out of scope / AD-017
- Q15 how TLS is configured and served. Options: A, `--tls-cert` and `--tls-key` as startup settings, one HTTPS-only listener on `tokio-rustls` under `axum::serve`, TLS 1.2 and 1.3, a 10 second handshake limit, no client certificates, no redirect, no reload (recommended); B, the `axum-server` crate; C, a `tls` object in `config.json`. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 39, 40, 41, 42, 43, 44, 45, 46, 48 / Assumptions / Out of scope / AD-018
- Q16 where test keys and the test certificate come from. Options: A, checked in under `tests/fixtures/` and marked as test only (recommended); B, made at test time with `rcgen` as a dev-dependency. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 22, 39 / Assumptions
- Q17 what must never happen, with the nineteen rows of Must never as the recommended list. Reply: "Start working on it and follow all the recommended." - that list taken - criteria 3, 5, 7, 8, 9, 10, 11, 12, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 30, 32, 34, 36, 37, 39, 41, 42, 43, 44, 45, 47 / Assumptions
- Q18 housekeeping. Options: A, three new dependencies and one feature, `src/main.rs` not split, this branch, one commit per slice, README updated in each slice, six decisions written to `.specs/STATE.md` (recommended). Reply: "Start working on it and follow all the recommended." - option A taken - criteria 49, 50, 51 / Assumptions

## Differences from the source

None - the product matches the source

## Sources

- `ROADMAP.md`, section "Milestone 3: Security", all seven items - binding - what this plan delivers
- `AGENTS.md` - binding - no code comments, Plain English, branch naming
- `.specs/STATE.md` AD-001 to AD-012 - binding - request ID layers, header order, startup failure shape, settings precedence, strict config, gateway routes, order of checks, the rate limit client, the shapes of `503` and `504`, targets, breaker and retries
- `.specs/features/milestone-2b-upstream-resilience/plan.md`, Out of scope row "Hiding a credential inside a target URL from the request log field `gateway.upstream_url`" - binding - this milestone owns secrets in logs
- The orchestrating request for this plan - binding - smallest design per roadmap line, no knob the roadmap does not name, maintained crates for JWT, TLS and constant-time comparison, existing plain-text configs keep loading, shutdown keeps working on TLS, `X-Forwarded-Proto` tells the truth, library behavior verified against real versions, `cargo +1.92.0` for every cargo command
- RFC 9110 sections 5.5 and 15.5, RFC 9112 sections 3.2 and 6.3, RFC 6585 section 5 - binding - field values, `414`, several `Host` headers, `Content-Length` with `Transfer-Encoding`, `431`
- RFC 7519 section 4.1, RFC 7518 section 3.2, RFC 8725, RFC 6750 section 3 - binding - the registered claims, the `HS256` key length, algorithm pinning, `WWW-Authenticate: Bearer`
- The Fetch standard, CORS protocol - binding - what a preflight is and which headers answer it
