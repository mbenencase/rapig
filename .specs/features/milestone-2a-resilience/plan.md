# Milestone 2A Core Resilience

**Approved**: 2026-12-13 - user: "Start working on it and follow all the recommended."
**Settled mid-build:** none
**Review:** sent at a710810 - reviewed: the work does what the plan asks; 1 finding, low: `--shutdown-timeout 0` can write `Shutdown timeout passed` with nothing in flight (1 of 6 probe runs); notes include a port race in the `free_addr` test helper that failed 1 of 3 runs under CPU load - see `review.md`
**Fix pass:** done - F1: the `Shutdown timeout passed` WARN is written only when a proxied request is still in flight, counted from the start of `proxy_handler` until its response body ends, so a zero shutdown timeout with nothing in flight exits quietly (new test holds a half-sent request head open); note: `free_addr` in `tests/startup.rs` hands out distinct ports below the ephemeral range, so a test port no longer races outbound sockets or other tests
**Break the plan:** round 1 - critical: 0, high: 2 - H1 a total timeout after the headers is invisible to an HTTP/1.0 client, which reads `200`, data and a clean end of stream, so a front proxy that speaks HTTP/1.0 relays a cut body as complete: criterion 5, Landing door 2 and the Assumptions row now promise a detectable cut only to an HTTP/1.1 client or a response with `Content-Length`, and criterion 8 makes the README and its upgrade note say a front proxy must speak HTTP/1.1. H2 the default `response_ms` of 30 s cuts an upload that takes longer, because the request body is sent inside the upstream call and the upstream answers only after it: criterion 3 names the upload time, and criterion 8 makes the upgrade note say an endpoint that takes uploads longer than 30 s must raise `response_ms` and `total_ms`. Checked and held: a stalled reader returns its concurrency slot at the timeout, the arithmetic of criteria 21, 22 and 25, the `/healthz/` example

## Problem

The first five items of ROADMAP Milestone 2 are unchecked, and each one leaves the gateway unsafe to put in front of real traffic.

- The upstream client has no timeout (`src/main.rs:210`, `reqwest::Client::new()`). An upstream that accepts a connection and never answers holds the client request, its memory and its socket for as long as the client waits.
- The gateway has no signal handling (`src/main.rs:189`). `SIGTERM` ends the process at once, so every deploy or restart cuts every request that is in flight.
- Nothing bounds the number of requests in flight (`src/main.rs:213`). A traffic peak or a stalled upstream grows memory and sockets until the process fails for every endpoint at once.
- Nothing bounds how often one client calls an endpoint. One client can take the whole capacity of an upstream, and can guess an `auth.expected_value` as often as it likes.
- The gateway has no route of its own (`src/main.rs:214`, every path goes to `proxy_handler`). An orchestrator cannot ask whether the gateway is alive without calling through to an upstream.

The evidence is the code itself and `ROADMAP.md`, which says "The upstream client has no timeout today"; no incident report exists.

When this ships: an upstream that does not connect or answer in time gets the client a `504` instead of an open wait; `SIGTERM` or `SIGINT` lets in-flight requests finish, up to a deadline, before the gateway exits; a gateway or endpoint at its concurrency limit answers `503` at once; a client over an endpoint's rate limit gets `429` with `Retry-After`; and `GET /healthz` and `GET /readyz` answer `200` from the gateway itself.

## Must never

| Must never | Mechanism | Criterion |
| --- | --- | --- |
| A request waits on an upstream without a bound | every endpoint has a connect, a response and a total timeout, with defaults when the config names none | 1, 3, 5 |
| A deployment that did not ask for limits starts to answer `503` or `429` | both concurrency limits and `rate_limit` are absent by default, and absent means no limit | 18, 24 |
| A health probe fails because the gateway is busy, rate limited or behind an endpoint's `auth`, so an orchestrator restarts a gateway that works | `/healthz` and `/readyz` are routes of their own that never enter `proxy_handler` | 30 |
| A client picks its own rate limit bucket by sending a header | the client is the peer address of the connection; no forwarding header is read (AD-002) | 24 |
| The rate limiter's memory grows with every new client address | a cap on tracked clients per endpoint, and refilled buckets are dropped | 25 |
| A shutdown never ends because one request never ends | the drain has a deadline, and a second signal ends it at once | 12, 13 |
| A shutdown cuts a request that would have finished inside the deadline | axum graceful shutdown lets each open connection finish its request | 11 |
| A concurrency slot is never returned, so the gateway sheds every request from then on | the slot lives inside the response body and is returned when the body ends or is dropped, on every path | 17 |
| A config value makes the gateway panic at startup or on a request | every new number has a checked range in the one validation function (AD-005) | 7, 10, 19, 26 |
| An upstream route at `/healthz` or `/readyz` is hidden without anyone being told | an endpoint with that exact `path` stops the gateway at startup, and the README carries an upgrade note | 31, 32 |
| A `429`, `503` or `504` leaves the gateway without `x-request-id` (AD-001) | the new answers are produced inside `proxy_handler`, inside the request ID layers | 2, 15, 22 |
| An operator learns about the new default timeouts or the reserved paths only from failed requests | upgrade note in the README | 8, 32 |

## External behavior

No third-party system is called. The rows below are library behavior the plan relies on, each checked against the versions in `Cargo.lock` (axum 0.8.9, reqwest 0.13.4, tokio 1.52.4, hyper 1.10.1) with a throwaway probe crate that copied `Cargo.toml` and `Cargo.lock` and ran under `cargo +1.92.0 test --offline` on 2026-12-13, and against the vendored sources under `~/.cargo/registry/src`.

| Behavior relied on | Verified by | Evidence |
| --- | --- | --- |
| `axum::serve(..).with_graceful_shutdown(signal)` with `into_make_service_with_connect_info`: when `signal` resolves it stops accepting and drops the listener, an idle keep-alive connection is closed, a request in flight finishes and its response carries `connection: close`, and the serve future resolves when the last connection ends | sandbox | 2026-12-13 probe: a new connection after the signal got `ConnectionRefused`, the idle connection read end of stream, the request in flight got its full `200`, the serve future resolved. Source: `axum-0.8.9/src/serve/mod.rs:284-303` and `:397-410` |
| The same serve future never resolves while one handler never returns, so the deadline must come from the gateway | sandbox | 2026-12-13 probe: with a handler that never returns, the serve future was still pending 1 s after the signal |
| `reqwest::RequestBuilder::timeout(d)` covers the exchange from the start of connecting to the end of the response body, also when the body is read with `bytes_stream()`. Before the headers, `send()` fails with `is_timeout() == true` and `is_connect() == false`. After the headers, the body stream yields an error with `is_timeout() == true` | sandbox | 2026-12-13 probe: upstream that never answers, timeout 300 ms, `send()` failed after 356 ms; upstream that sent headers and one chunk, the next `chunk()` failed after 371 ms. Source: `reqwest-0.13.4/src/async_impl/request.rs:289-299`, `body.rs:278-352` |
| When that body error passes through `axum::body::Body::from_stream`, hyper closes the client connection without the final chunk, and `http_body_util::BodyExt::map_err` on the body sees the error first. The `reqwest::Error` is wrapped inside `axum::Error`, and one `source()` call does not reach it | sandbox | 2026-12-13 probe: the client read `HTTP/1.1 200 OK`, the chunk `5\r\nhello\r\n` and end of stream with no `0\r\n\r\n`; the `map_err` closure ran; a one-level `source()` downcast returned nothing. The build decides that a body error is the total timeout by the clock or by walking the whole source chain |
| `reqwest::ClientBuilder::connect_timeout(d)` exists only on the client, not on a request. A connect that hangs fails with `is_connect() == true` and `is_timeout() == true`; a refused connection fails with `is_connect() == true` and `is_timeout() == false` | sandbox | 2026-12-13 probe: connect timeout 300 ms against a full accept queue failed after 302 ms with both flags true; `http://127.0.0.1:1` gave `is_timeout() == false`. Source: `reqwest-0.13.4/src/async_impl/client.rs:1469` |
| On Linux a connect hangs when the listener was made with `tokio::net::TcpSocket::listen(1)` and two connections are held open without `accept`. This is how a test makes a connect time out without leaving the machine | sandbox | 2026-12-13 probe on Linux 6.8: filler connections 0 and 1 connected, fillers 2 and 3 hung, and the client under test timed out. Each filler connect needs its own timeout in the test |
| `Router::new().route("/healthz", get(h)).fallback(proxy).layer(..)`: the exact path goes to `h` for `GET` and `HEAD`, a query string does not change that, any other method gets `405` with `allow: GET,HEAD`, `/healthz/` and `/healthzz` go to the fallback, and the layers wrap both | sandbox | 2026-12-13 probe: the seven requests gave those answers, each with an `x-request-id` from the request ID layers |
| `tokio::time::timeout`, `tokio::time::sleep` and both reqwest timeouts accept `Duration::from_millis(u64::MAX)` without a panic | sandbox | 2026-12-13 probe: a request with all three set to that value returned `200`. Source: `tokio-1.52.4/src/time/timeout.rs:92-95`, `sleep.rs:126-128` |
| `tokio::sync::Semaphore::try_acquire_owned` fails at once when no permit is free, the permit is returned when it is dropped, and a permit moved into a `map_err` closure on a body is returned when the body is dropped. `Semaphore::new` panics above `MAX_PERMITS` | sandbox | 2026-12-13 probe: with one permit held inside a body, a second `try_acquire_owned` failed, and worked after the body was dropped; `MAX_PERMITS` printed `2305843009213693951`. Source: `tokio-1.52.4/src/sync/semaphore.rs:450`, `:538`, `:882` |
| Dropping a tokio runtime waits for blocking tasks that still run, such as a DNS lookup that reqwest started; `Runtime::shutdown_background` does not wait | doc | `tokio-1.52.4/src/runtime/runtime.rs:455-465`: "Normally, dropping a runtime will block indefinitely for spawned blocking tasks to complete". The exit after the drain deadline must not go through a plain runtime drop |
| `tokio::signal::unix::signal(SignalKind::terminate())` and `SignalKind::interrupt()` return a stream that yields once per delivered signal, and installing one replaces the default action for the rest of the process, so a second signal does nothing unless the gateway listens for it | doc | `tokio-1.52.4/src/signal/unix.rs:332-345`, section "Caveats": "an OS signal-handler is installed which replaces the default platform behavior when that signal is received, **for the duration of the entire process**". Criteria 11 to 13 exercise it against the built binary |

## Shape

This reuses the request ID layers and `proxy_handler`, the one validation function and strict structs of AD-005, the settings resolution of AD-004, the startup failure path of AD-003, the per-request and per-client timeouts that `reqwest` already has, `axum::serve` graceful shutdown, `tokio::sync::Semaphore` and `tokio::signal`, instead of a timeout layer, a limit crate, a rate limit crate or a second listener; no new dependency is added. Every rule that changes an outcome runs where `cargo test` reaches: config rules in `src/parser.rs` unit tests, the token bucket as a function of an explicit point in time in unit tests that do not sleep, the timeout, limit, rate and health answers through `app_router` against in-process mock upstreams in `src/main.rs` tests, and the shutdown and its setting in `tests/startup.rs` against the built binary with `kill -TERM` and `kill -INT`.

The default `stable` toolchain on the development machine is Rust 1.81 and cannot build this edition 2024 crate. Every cargo command in the build is run as `cargo +1.92.0 ...`: `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings`, `cargo +1.92.0 test`.

1. process start -> `main` (exists) - resolves the shutdown timeout with the other settings, as flag, then variable, then default (door 4); a bad value is a startup failure
2. `parser::parse_config_from_file` (exists) - reads the new fields of door 1, `timeouts`, `max_concurrent_requests` and `rate_limit`, checks their ranges, and rejects an endpoint whose `path` is a health path (door 3)
3. `main` (exists) - installs the `SIGTERM` and `SIGINT` handlers before it binds, then serves with axum graceful shutdown; a handler that cannot be installed is a startup failure in the AD-003 shape
4. `app_router` (exists) - builds one upstream client per endpoint with that endpoint's connect timeout, the global and per-endpoint `concurrency limits` (new), one `rate limiter` (new) per endpoint that has `rate_limit`, and registers the `health handler` (new) at `/healthz` and `/readyz` beside the fallback, inside the request ID layers (AD-001); a client that cannot be built is a startup failure
5. client `GET /healthz` or `GET /readyz` -> `health handler` (new) - answers `200` with `ok`; it never reaches `proxy_handler`, so no limit, rate, auth or upstream applies
6. client request -> `proxy_handler` (exists) - dot segment `400`, endpoint match `404` and method `405` as today; then the `rate limiter` (new) takes one token for the client or answers `429` with `Retry-After`; then auth `401` as today; then the `concurrency limits` (new) take the global slot and the endpoint slot or answer `503`; then the body size `413` as today
7. `proxy_handler` (exists) - calls the upstream under the response timeout and the total timeout; a timeout before the headers answers `504`; otherwise it relays the response, the slots travel with the response body and are returned when it ends, and a total timeout after the headers cuts the body
8. signal -> `main` (exists) - stops accepting, lets in-flight requests finish, and exits `0` when they end, when the shutdown timeout passes or when a second signal arrives
9. out: the response to the client; nothing is persisted

```mermaid
sequenceDiagram
    participant O as Operator
    participant M as main
    participant P as parser::parse_config_from_file
    participant A as app_router
    participant C as Client
    participant G as health handler
    participant H as proxy_handler
    participant R as rate limiter
    participant L as concurrency limits
    participant U as Upstream
    O->>M: 1. flags, RAPIG_* variables, defaults, shutdown timeout
    M->>P: 2. read, reject unknown fields, validate the new fields
    P-->>M: config, or every problem in one error
    M->>M: 3. install SIGTERM and SIGINT handlers, bind, serve
    M->>A: 4. clients, limits, limiters, health routes
    C->>G: 5. GET /healthz or /readyz
    G-->>C: 200 ok
    C->>H: 6. request, 400 or 404 or 405 as today
    H->>R: 6. one token for this client on this endpoint
    R-->>C: 429 with Retry-After when the bucket is empty
    H->>H: 6. auth, 401 as today
    H->>L: 6. global slot, then endpoint slot
    L-->>C: 503 when a limit is full
    H->>U: 7. upstream call under the response and total timeouts
    U-->>H: response, or nothing in time
    H-->>C: 7. 504 on a timeout before the headers, else the relayed response
    O->>M: 8. SIGTERM or SIGINT
    M-->>O: 8. drain, then exit 0
```

**Changes underneath**

| Front | What changes |
| --- | --- |
| domain | "an upstream failure" splits: a timeout answers `504`, every other failure still answers `502`. "A request the gateway accepts" narrows: it can now be answered `429` or `503` before the upstream is called. The paths `/healthz` and `/readyz` stop being proxied paths |
| stored data | nothing to migrate - the gateway stores nothing. Rate limit buckets and concurrency counts live in memory and start empty at every start |
| readers | clients see `429`, `503` and `504`; operators see new log lines and the new exit path on a signal; a deployment with no new field gets the default timeouts, which is the one behavior change nobody asked for in their config - criteria 1 and 8 |
| shared code | `app_router` in `src/main.rs` can now fail, because it builds clients - callers (`grep -nF "app_router(" src`): `src/main.rs:173` in `main`, and the test call sites `src/main.rs:576` (`gateway_to`, used by 21 tests), `:886`, `:921`, `:1054`, `:1281`. `AppState.http_client` becomes one client per endpoint - reader: `proxy_handler` at `src/main.rs:447`. `Settings`, `resolve_settings` and `usage` gain the shutdown timeout - readers: `main`, and `test_help_prints_the_settings_and_exits_with_zero` in `tests/startup.rs:420`, which lists the settings. `parser::Endpoint` and `parser::Config` gain fields - readers: `proxy_handler`, `app_router`, and `test_readme_example_loads_and_uses_every_field` in `src/parser.rs:419`, which lists the fields. `tests/startup.rs::gateway` removes the `RAPIG_*` variables before each run and must remove the new one too - callers: every startup test. `main` stops being a plain `#[tokio::main]` return if the build needs `shutdown_background` to exit on time |
| conventions | AD-001 holds: no layer is added, and every new answer is produced inside the request ID layers. AD-002 holds: the rate limiter reads no forwarding header. AD-003, AD-004 and AD-005 hold for the new setting and the new fields. Four new decisions are written to `.specs/STATE.md` by criterion 35 |

Data: none - the gateway persists nothing; buckets and counts are in memory only.

```mermaid
stateDiagram-v2
    [*] --> Starting
    Starting --> Stopped : startup failure, exit 1
    Starting --> Serving : config loaded, handlers installed, address bound
    Serving --> Draining : SIGTERM or SIGINT
    Draining --> Stopped : last in-flight request ended, exit 0
    Draining --> Stopped : shutdown timeout passed, exit 0
    Draining --> Stopped : second SIGTERM or SIGINT, exit 0
    Stopped --> [*]
```

## Surface

| Route | In | Out | Status | Who |
| --- | --- | --- | --- | --- |
| `GET /healthz`, `HEAD /healthz` | nothing | `ok` as `text/plain` | `200`; `405` with `Allow: GET,HEAD` for another method | anyone |
| `GET /readyz`, `HEAD /readyz` | nothing | `ok` as `text/plain` | `200`; `405` with `Allow: GET,HEAD` for another method | anyone |
| `ANY /<any other path>` | unchanged | `Retry-After` header on `429` | adds `429`, `503` and `504`; the rest unchanged | anyone |

The command line and the config file are consumed contracts too:

| Setting | Flag | Variable | Default |
| --- | --- | --- | --- |
| shutdown timeout | `--shutdown-timeout <seconds>` | `RAPIG_SHUTDOWN_TIMEOUT` | `25` |

| Config field | Where | Type | Default |
| --- | --- | --- | --- |
| `max_concurrent_requests` | top level | integer `1` to `1000000` | no limit |
| `max_concurrent_requests` | endpoint | integer `1` to `1000000` | no limit |
| `timeouts.connect_ms` | endpoint | integer, at least `1` | `5000` |
| `timeouts.response_ms` | endpoint | integer, at least `1` | `30000` |
| `timeouts.total_ms` | endpoint | integer, at least `1` | `60000` |
| `rate_limit.requests` | endpoint | integer `1` to `1000000`, required inside `rate_limit` | no rate limit |
| `rate_limit.per_seconds` | endpoint | integer `1` to `86400`, required inside `rate_limit` | no rate limit |

## Landing

| One-way door | Literal shape | Alternative rejected |
| --- | --- | --- |
| 1. New config fields that operators' files bind to, under the strict config of AD-005 | `{ "max_concurrent_requests": 1000, "endpoints": [ { "base": "http://users:8000", "path": "/users", "timeouts": { "connect_ms": 2000, "response_ms": 10000, "total_ms": 30000 }, "max_concurrent_requests": 100, "rate_limit": { "requests": 100, "per_seconds": 60 } } ] }` | flat fields such as `connect_timeout_ms` on the endpoint - three more top-level endpoint fields now and no place for plan 2B to add a per-attempt value. A top-level default `timeouts` object - a knob the roadmap line does not name. Durations as strings such as `"5s"` - needs a parser and a second way to write every value. Accepted cost, as in AD-005: an older binary does not load a config that uses these fields |
| 2. Status codes and the default timeouts that clients and dashboards bind to | timeout before the response headers: `504`, empty body; total timeout after the headers: the connection is closed mid-body, which an HTTP/1.1 client or a response with `Content-Length` shows as an incomplete body and an HTTP/1.0 client of a response without a length cannot see; limit full: `503`, empty body; bucket empty: `429`, empty body, `Retry-After: <whole seconds>`; defaults `5000`, `30000` and `60000` ms | `502` for a timeout - an operator cannot tell a dead upstream from one that is late. No default timeouts - the problem the roadmap names stays in every config that does not opt in. `Retry-After` on `503` - the gateway cannot know when a slot frees |
| 3. Paths the gateway keeps for itself on the listen address | `GET /healthz` and `GET /readyz` answer `200` with `ok`; an endpoint with `"path": "/healthz"` or `"path": "/readyz"` does not load | a second listener for health - a new startup setting and a second port to expose for two routes. A prefix such as `/_rapig/health` - no orchestrator default points there, and it still takes paths from the proxied space. Configurable paths - a knob nobody asked for |
| 4. A startup setting that deployment scripts bind to (AD-004) | `rapig --shutdown-timeout 25`, or `RAPIG_SHUTDOWN_TIMEOUT=25`; whole seconds from `0` to `3600`; a flag beats its variable; an empty variable counts as not set | a config file field - the drain belongs to the process and its orchestrator, like the listen address, and a config reload in Milestone 5 must not change it mid-drain. Milliseconds - orchestrators state their grace period in seconds |
| 5. Who "a client" is for the rate limiter | the peer address of the TCP connection: an IPv4-mapped IPv6 address counts as its IPv4 address, an IPv6 address counts by its first 64 bits, and no header is read | `X-Forwarded-For` - a client writes it, so a client would pick its own bucket (AD-002). The auth header value - endpoints without `auth` would have no client, and a wrong secret would get a fresh bucket each time |

- Nothing else in this change is hard to reverse

## Criteria

Each slice is built end to end and committed on its own, and at each commit the three cargo commands of criterion 36 pass. A time bound in an example, such as "between 300 ms and 2 s", is what the test asserts; the lower bound proves the wait happened and the upper bound proves it ended.

### S1: An upstream that is late gets the client a 504 (P1)

A request never waits on an upstream longer than the endpoint's timeouts.

**Acceptance Criteria**

1. WHERE an endpoint has no `timeouts`, or `timeouts` leaves a field out, the gateway SHALL use `5000` for `connect_ms`, `30000` for `response_ms` and `60000` for `total_ms`
   - an endpoint without `timeouts` → the loaded endpoint holds `5000`, `30000`, `60000`; `"timeouts": {}` → the same; `"timeouts": { "total_ms": 100 }` → `5000`, `30000`, `100`
2. IF the connection to the upstream is not established within the endpoint's `connect_ms` THEN the gateway SHALL answer `504` with an empty body and `x-request-id`, and write one `ERROR` log line with the `trace_id`, `"http.status_code":504` and `"gateway.timeout":"connect"`
   - `connect_ms` `300` and an upstream whose accept queue is full (a `TcpSocket::listen(1)` listener with two held connections, Linux) → `504` between 300 ms and 2 s
   - two endpoints with `connect_ms` `300` and `5000` to that same upstream → the first answers `504` within 2 s while the second is still waiting after 2 s, so the value is per endpoint
3. IF the upstream has not sent its response headers within the endpoint's `response_ms`, counted from the start of the upstream call THEN the gateway SHALL answer `504` with an empty body and `x-request-id`, stop the upstream call, and write one `ERROR` log line with the `trace_id`, `"http.status_code":504` and `"gateway.timeout":"response"`
   - `response_ms` `300`, `total_ms` `5000`, an upstream that accepts and never answers → `504` between 300 ms and 2 s; an upstream that answers after 100 ms → `200`
   - the time the client takes to send its request body counts, because the body is sent inside the upstream call and the upstream answers only after it: a client that sends `Content-Length: 10` and one byte, with `response_ms` `300` and `total_ms` `5000` → `504` within 2 s, and the log line says `response`
4. IF the endpoint's `total_ms` passes, counted from the start of the upstream call, before the response headers reach the gateway THEN the gateway SHALL answer `504` with an empty body and `x-request-id`, and write one `ERROR` log line with the `trace_id`, `"http.status_code":504` and `"gateway.timeout":"total"`
   - `response_ms` `5000`, `total_ms` `300`, an upstream that never answers → `504` between 300 ms and 2 s, and the log line says `total`
   - the time the client takes to send its request body counts: a client that sends `Content-Length: 10` and one byte, with `total_ms` `300` and `response_ms` `5000` → `504` within 2 s
5. IF the endpoint's `total_ms` passes after the response headers were sent to the client THEN the gateway SHALL close the client connection without completing the body, so that an HTTP/1.1 client, or any client of a response with `Content-Length`, can tell the body is incomplete, and write one `ERROR` log line with the `trace_id` and `"gateway.timeout":"total"`
   - `total_ms` `300`, an upstream that sends its headers, the chunk `hello` and then nothing → a raw client reads `HTTP/1.1 200`, `hello` and end of stream within 2 s, and never reads the final `0\r\n\r\n`
   - `total_ms` `2000` and an upstream that sends its whole body in 100 ms → the full body, and no `gateway.timeout` log line
   - an HTTP/1.0 client of a response without `Content-Length` reads `200`, `hello` and a clean end of stream, and cannot tell the cut from a complete body; this is the known limit that criterion 8 documents, not a behavior to change
6. IF the upstream call fails for a reason that is not a timeout THEN the gateway SHALL answer as it does today
   - a refused connection, such as an upstream on port `1` of `127.0.0.1` → `502`, not `504`; a request body over `max_body_bytes` → `413`, also when a timeout is configured
7. IF `connect_ms`, `response_ms` or `total_ms` is `0` THEN the gateway SHALL refuse to start with one error log line that names `endpoints[<index>].timeouts.<field>` and exit with code `1`
   - `"connect_ms": 0` on endpoint 1 → the line holds `endpoints[1].timeouts.connect_ms`; `-1`, `1.5` and `"5s"` → the parser error with line and column and without the value, as AD-005; `"timeouts": { "connect": 5 }` → `unknown field`; `"total_ms": 18446744073709551615` → loads, and a request through that endpoint gets `200`
8. The README SHALL document `timeouts`, `timeouts.connect_ms`, `timeouts.response_ms` and `timeouts.total_ms` in the endpoint field table, use them in the full example, say that a timeout answers `504` and that a total timeout after the headers closes the connection, say that the time a client takes to upload its request body counts against `response_ms` and `total_ms`, say that an HTTP/1.0 client of a response without `Content-Length` cannot detect that cut, so a proxy in front of the gateway must speak HTTP/1.1 to it (for nginx, `proxy_http_version 1.1`), and hold an upgrade note that says every endpoint now has the default timeouts `5000`, `30000` and `60000` ms, that an endpoint that streams for longer than a minute must raise `total_ms`, that an endpoint that takes uploads longer than 30 s must raise both `response_ms` and `total_ms`, and that a front proxy must speak HTTP/1.1
   - `test_readme_example_loads_and_uses_every_field` also lists `timeouts`, `connect_ms`, `response_ms` and `total_ms`

### S2: A signal drains the gateway before it exits (P1)

A deploy or a restart does not cut the requests that are in flight.

**Acceptance Criteria**

9. WHEN the gateway starts THEN it SHALL resolve the shutdown timeout from `--shutdown-timeout <seconds>`, then `RAPIG_SHUTDOWN_TIMEOUT`, then the default `25`, with the rules of AD-004, and `--help` SHALL list the flag with its variable and default
   - `RAPIG_SHUTDOWN_TIMEOUT=30` with `--shutdown-timeout 1` → `1`; `RAPIG_SHUTDOWN_TIMEOUT=` → `25`; `--shutdown-timeout=1` → `1`; the `--help` output holds `--shutdown-timeout`, `RAPIG_SHUTDOWN_TIMEOUT` and `25`
10. IF the shutdown timeout is not a whole number from `0` to `3600` THEN the gateway SHALL write one error log line that names the value and exit with code `1`
    - `abc`, `-1`, `1.5` and `3601` → one `ERROR` line holding the value, exit `1`, no `panicked at`; `0` and `3600` → the gateway starts
11. WHEN `SIGTERM` or `SIGINT` arrives after the `Gateway listening on` log line THEN the gateway SHALL write one `INFO` log line `Shutdown signal received` that names the signal, stop accepting connections, let every request in flight finish, and exit with code `0` when the last one ends
    - an upstream that answers after 500 ms, a request sent, `SIGTERM` 100 ms later → the client reads the full `200` response, a connection attempt made 100 ms after the signal is refused, and the process exits `0` within 2 s of the response
    - the same with `SIGINT` → the same
    - no request in flight, `SIGTERM` → exit `0` within 2 s, and the output holds no `ERROR` and no `panicked at`
12. IF a request is still in flight when the shutdown timeout has passed since the signal THEN the gateway SHALL write one `WARN` log line `Shutdown timeout passed` and exit with code `0`
    - an upstream that never answers, an endpoint with `response_ms` and `total_ms` `60000`, `--shutdown-timeout 1`, a request sent, `SIGTERM` → exit `0` between 1 s and 4 s after the signal, with the `WARN` line
    - `--shutdown-timeout 0` and the same request → exit `0` within 2 s
13. WHILE the gateway is draining, WHEN a second `SIGTERM` or `SIGINT` arrives THEN the gateway SHALL exit with code `0` without waiting for the shutdown timeout
    - an upstream that never answers, `--shutdown-timeout 30`, a request sent, `SIGTERM`, then `SIGTERM` again 300 ms later → exit `0` within 2 s of the second signal
14. The README SHALL list the shutdown timeout in the settings table and describe the drain: what a signal does, what the timeout does, what a second signal does, and that probes are refused while draining because the listener is closed

### S3: A full gateway or endpoint sheds with 503 (P1)

A peak or a stalled upstream cannot grow the number of requests in flight past the limit.

**Acceptance Criteria**

15. WHERE the config has a top-level `max_concurrent_requests`, WHILE that many proxied requests are in flight, WHEN another request passes the path, method, rate limit and auth checks THEN the gateway SHALL answer `503` with an empty body and `x-request-id`, SHALL NOT contact the upstream, and SHALL write one `WARN` log line with the `trace_id`, `"http.status_code":503` and `"gateway.limit":"global"`
    - limit `2` and an upstream that holds each response until the test releases it: two requests in flight, a third → `503` at once, and the upstream has seen two requests; after one is released, a fourth → `200`
    - the limit counts across endpoints: limit `2`, one request in flight on `/a` and one on `/b`, a third on either → `503`
16. WHERE an endpoint has `max_concurrent_requests`, WHILE that many requests to that endpoint are in flight, WHEN another request to it passes the same checks THEN the gateway SHALL answer `503` in the same shape with `"gateway.limit":"endpoint"`
    - `/a` with limit `1` and `/b` with none, one request in flight on `/a` → a second on `/a` gets `503`, and a request on `/b` gets `200`
    - the global slot is checked first and a shed request keeps no slot: global limit `2`, `/a` with limit `1`, one request in flight on `/a`, a second on `/a` → `503` with `endpoint`, then a request on `/b` → `200`; with both limits full → `503` with `global`
17. The gateway SHALL count a request as in flight from the moment it passes the checks until its response body is fully sent to the client or the client goes away, whatever the answer
    - limit `1`, an upstream that sends its headers and half of its body and then holds: a second request → `503` while the first body is open, and `200` once the upstream has finished
    - limit `1`, a client that closes its connection in the middle of that response → a new request gets `200` within 2 s
    - limit `1`, a request to a refused upstream → `502`, then a second request → `502`, not `503`; the same after a `504` and after a `413`
18. WHERE neither limit is set THEN the gateway SHALL NOT shed
    - no `max_concurrent_requests` anywhere, 50 requests in flight at once → every one gets `200`
19. IF a `max_concurrent_requests` is not an integer from `1` to `1000000` THEN the gateway SHALL refuse to start with one error log line that names `max_concurrent_requests` or `endpoints[<index>].max_concurrent_requests` and exit with code `1`
    - top-level `0` → the line holds `max_concurrent_requests`; `1000001` on endpoint 2 → the line holds `endpoints[2].max_concurrent_requests`; `1` and `1000000` → loads
20. The README SHALL document both `max_concurrent_requests` fields in their tables, use both in the full example, and say that a full limit answers `503` at once with no queue, and when a request counts as in flight
    - `test_readme_example_loads_and_uses_every_field` also lists `max_concurrent_requests` and checks the top-level value and the endpoint value it loaded

### S4: A client over the rate limit gets 429 with Retry-After (P1)

One client cannot take more than its share of an endpoint.

**Acceptance Criteria**

21. WHERE an endpoint has `rate_limit` with `requests` R and `per_seconds` S, the gateway SHALL keep one token bucket per client for that endpoint that starts with R tokens, never holds more than R, and gains R tokens every S seconds at an even rate, and each request that passes the path and method checks SHALL take one token
    - R `2`, S `10`: two requests at the same instant pass; one more passes 5 s later; a client idle for one hour then sends three requests at once → two pass
    - buckets are per endpoint: a client with an empty bucket on `/a` still gets `200` on `/b`, which has its own `rate_limit`
22. IF the client's bucket holds less than one token THEN the gateway SHALL answer `429` with an empty body, `x-request-id` and a `Retry-After` header that holds the whole number of seconds, rounded up and at least `1`, until the bucket holds one token, SHALL take no token, SHALL NOT contact the upstream, and SHALL write one `WARN` log line with the `trace_id` and `"http.status_code":429`
    - R `2`, S `10`: the third request at the same instant → `429`, `Retry-After: 5`; the same request 4.5 s later → `429`, `Retry-After: 1`
    - R `1`, S `60`: a second request 30.5 s after the first → `429`, `Retry-After: 30`
    - a rejected request does not push the recovery back: R `2`, S `10`, 100 rejected requests in the first second, then one request at 5 s → passes
23. The rate limit check SHALL run after the method check and before the auth check, and before the concurrency limits
    - an endpoint with `auth` and R `2`: two requests with a wrong secret → `401`, `401`; a third with the right secret → `429`, so wrong guesses take tokens
    - a request with a method the endpoint does not list → `405`, and it takes no token
    - a request answered `503` by a concurrency limit has taken a token
24. The gateway SHALL identify the client by the peer address of the connection, counting an IPv4-mapped IPv6 address as its IPv4 address and an IPv6 address by its first 64 bits, SHALL NOT read `X-Forwarded-For`, `Forwarded` or `X-Real-IP` for it, and SHALL NOT answer `429` on an endpoint without `rate_limit`
    - `192.0.2.7` and `::ffff:192.0.2.7` → one bucket; `192.0.2.7` and `192.0.2.8` → two buckets; `2001:db8:1:2::1` and `2001:db8:1:2:ffff::9` → one bucket; `2001:db8:1:3::1` → another bucket
    - a client with an empty bucket that adds `X-Forwarded-For: 203.0.113.9` → still `429`
    - requests with no known peer address, as in a test that calls the router without a connection, share one bucket
    - an endpoint without `rate_limit`, 1000 requests from one client → no `429`
25. The gateway SHALL track at most 100000 clients per endpoint: WHEN a new client arrives while that many are tracked THEN it SHALL drop every client whose bucket is full again, at most once per second, and a client that still does not fit SHALL be forwarded without being counted
    - a limiter built with a cap of `3`, R `1`, S `10`: clients A, B and C each take their token; client D sends five requests at once → all five pass and D is not tracked; 10 s later D sends two requests → A, B and C are dropped, D's first passes and D's second is rejected
26. IF `rate_limit.requests` is not an integer from `1` to `1000000`, or `rate_limit.per_seconds` is not an integer from `1` to `86400`, or either is missing THEN the gateway SHALL refuse to start with one error log line that names `endpoints[<index>].rate_limit.requests` or `endpoints[<index>].rate_limit.per_seconds`, or the parser's `missing field` error, and exit with code `1`
    - `"requests": 0` → named; `"per_seconds": 86401` → named; `"rate_limit": { "requests": 5 }` → ``missing field `per_seconds` `` with line and column; `"rate_limit": { "requests": 5, "per_seconds": 1, "burst": 9 }` → `unknown field`
27. The README SHALL document `rate_limit`, `rate_limit.requests` and `rate_limit.per_seconds` in the endpoint field table, use them in the full example, and say how the bucket works, what `Retry-After` holds, that the check runs before `auth`, that the client is the peer address, and that clients behind one proxy or one NAT address share a bucket
    - `test_readme_example_loads_and_uses_every_field` also lists `rate_limit`, `requests` and `per_seconds`

### S5: The gateway answers for its own health (P1)

An orchestrator can ask the gateway whether it is alive and ready without reaching an upstream.

**Acceptance Criteria**

28. WHEN a `GET` or `HEAD` request for `/healthz` or `/readyz` arrives THEN the gateway SHALL answer `200` with `content-type: text/plain; charset=utf-8`, the body `ok` (no body for `HEAD`) and `x-request-id`, SHALL NOT contact an upstream, and SHALL NOT write a log line for it
    - `GET /healthz` → `200`, `ok`; `GET /readyz?probe=1` → `200`, `ok`; `HEAD /readyz` → `200`, empty body; a request with `x-request-id: probe-1` → the response holds `probe-1`, and the captured logs hold no line with that `trace_id`
    - an empty `endpoints` list → both still `200`
29. IF a request for `/healthz` or `/readyz` uses another method THEN the gateway SHALL answer `405` with `Allow: GET,HEAD`
    - `POST /healthz` → `405`; `DELETE /readyz` → `405`
30. The health routes SHALL answer whatever the proxy path would do with that request
    - top-level `max_concurrent_requests` `1` with one request in flight → `GET /healthz` gets `200`, and a proxied request gets `503`
    - an endpoint `/` with `auth` and `rate_limit` R `1` → 20 `GET /readyz` requests without the auth header all get `200`, and the client's bucket for `/` is still full afterwards
    - `/healthz/` and `/healthz/x` are not health routes: with no matching endpoint they get `404`, and with an endpoint `/` they are proxied
31. IF an endpoint's `path` is exactly `/healthz` or `/readyz` THEN the gateway SHALL refuse to start with one error log line that names `endpoints[<index>].path` and says the path is kept for the gateway, and exit with code `1`
    - `"path": "/readyz"` on endpoint 0 → the line holds `endpoints[0].path`; `"path": "/healthz/"` and `"path": "/health"` → loads
32. The README SHALL document `/healthz` as the liveness probe and `/readyz` as the readiness probe, say that both answer `200` while the gateway serves and that a later version may make `/readyz` fail while `/healthz` still passes, and hold an upgrade note that says the gateway now answers these two paths itself, so an upstream route at `/healthz` or `/readyz` behind an endpoint such as `/` is no longer reachable through the gateway

### S6: The documents and the decisions are current (P2)

A reader of the README, the roadmap and the decisions log finds what the gateway now does.

**Acceptance Criteria**

33. The README SHALL hold one full example config that uses every field, the new ones included, that `test_readme_example_loads_and_uses_every_field` loads, and one table of the gateway's own answers that lists `400`, `401`, `404`, `405`, `413`, `429`, `502`, `503` and `504` with the cause of each and the order the checks run in: path, endpoint match, method, rate limit, auth, concurrency limits, body size, upstream
34. The file `ROADMAP.md` SHALL show the first five Milestone 2 items ticked and the last three unticked, and its Current State list SHALL name the timeouts with their `504`, the graceful shutdown with its timeout setting, the concurrency limits with their `503`, the rate limiter with its `429` and `Retry-After`, and the two health routes
35. The file `.specs/STATE.md` SHALL hold four new `active` rows dated the day they are written: AD-006, `/healthz` and `/readyz` belong to the gateway, are answered outside `proxy_handler`, auth, limits and rate limits, cannot be an endpoint `path`, and a gateway route added later follows the same rule; AD-007, the order of the checks in `proxy_handler` is path `400`, endpoint match `404`, method `405`, rate limit `429`, auth `401`, concurrency limits `503`, body size `413`, upstream, and a check added later states its place; AD-008, the rate limiter's client is the peer address, IPv4-mapped as IPv4 and IPv6 by its first 64 bits, until a trusted proxy list exists; AD-009, a timeout answers `504`, a full limit `503` and an empty bucket `429` with `Retry-After`, each endpoint has its own upstream client, and a config duration names its unit in the field name
36. The commands `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings` and `cargo +1.92.0 test` SHALL pass at every slice commit, `grep -rnE '^\s*//' src tests` SHALL print nothing, and `git diff development -- Cargo.toml` SHALL show no new dependency

## Out of scope

| Excluded | Why |
| --- | --- |
| Retries, circuit breaker, multiple targets per endpoint, passive health checks | plan 2B. This plan leaves room for them: one upstream client per endpoint, `total_ms` as the budget for the whole request so a retry can spend what is left of it, `response_ms` as a per-call wait, and `timeouts`, `rate_limit` as objects that can gain fields |
| A top-level default for `timeouts` or `rate_limit` | the roadmap says "configurable per endpoint"; the built-in defaults cover an endpoint that names none |
| Turning a timeout off | no stated need; an endpoint that must wait long sets a large value |
| A timeout between two chunks of a response body (idle timeout) | the roadmap names connect, response and total; `total_ms` bounds a body that stalls |
| A timeout on reading the client's request headers, or on an idle client connection | a server-side concern the roadmap line does not name; `total_ms` bounds the body upload once the upstream call starts |
| A queue in front of a full limit | the roadmap says `503` when full |
| `Retry-After` on `503` | the gateway cannot know when a slot frees, and the roadmap names the header for `429` only |
| A trusted proxy list, so the rate limiter can use `X-Forwarded-For` behind a load balancer | AD-002 keeps forwarding headers untrusted until that list exists; until then clients behind one proxy share a bucket, which the README says |
| A rate limit shared by all clients of an endpoint, or one limit per client across all endpoints | the endpoint concurrency limit already bounds an endpoint as a whole; see Q7 |
| Rate limit state shared between gateway processes, or kept across a restart | needs a store; each process limits on its own |
| `RateLimit-*` response headers | a draft standard the roadmap does not name |
| A delay between the signal and closing the listener, during which `/readyz` answers `503` | a new knob; the listener closes at once, so probes are refused, which fails them all the same |
| Readiness that reflects upstream health | plan 2B owns passive health checks; `/readyz` is the route that can change then |
| Health routes on a separate port, or with configurable paths | see Landing door 3 |
| `SIGTERM` on Windows | `tokio::signal::unix` is Unix only; elsewhere the gateway handles Ctrl-C alone, and CI runs on Linux |
| `SIGHUP` and config reload | Milestone 5 |
| Metrics for sheds, rate limits and timeouts | Milestone 4; the log lines carry `gateway.limit` and `gateway.timeout` until then |
| HTTP/2 specifics of the drain beyond what axum does | axum sends `GOAWAY` and finishes open streams; the tests use HTTP/1.1 |

## Assumptions

| Assumption | Chosen default | Rationale | Confirmed? |
| --- | --- | --- | --- |
| Timeout fields and meaning | a `timeouts` object per endpoint with `connect_ms`, `response_ms` (until the response headers) and `total_ms` (until the last body byte), each counted from the start of the upstream call; a timeout answers `504` | the three names of the roadmap line, one unit, and `504` tells a late upstream from a dead one | y |
| Default timeouts | `5000`, `30000` and `60000` ms on every endpoint, with an upgrade note | the roadmap names the missing timeout as the defect, so a config that opts into nothing must still be bounded | y |
| Total timeout after the headers | the client connection is closed mid-body and one `ERROR` line is written | the status is already sent; a cut body is the only signal left. An HTTP/1.1 client, or a client of a response with `Content-Length`, sees it as an incomplete response; an HTTP/1.0 client of a response without a length does not, so the README tells operators to put only HTTP/1.1 proxies in front | y |
| Shutdown timeout setting | a startup setting, `--shutdown-timeout` / `RAPIG_SHUTDOWN_TIMEOUT`, whole seconds, default `25`, range `0` to `3600` | it belongs to the process like the listen address (AD-004); `25` ends the drain before the usual 30 s grace period of an orchestrator | y |
| Exit code after a drain | `0` when the drain finishes, when the timeout passes and on a second signal; the timeout writes a `WARN` line | the process did what the signal asked; a non-zero code would mark a routine deploy as failed | y |
| Concurrency limits | `max_concurrent_requests` at the top level and per endpoint, absent means no limit, a full limit answers `503` at once, the global slot is taken first, and a request holds its slots until its response body ends | the roadmap line; no default limit so no deployment changes behavior | y |
| Rate limit model | one `rate_limit` per endpoint, counted per client, as a token bucket with `requests` and `per_seconds`; no limit by default | "per client and per endpoint" read as one bucket per pair; two knobs; the bucket allows a burst up to `requests` and no more | y |
| Client identity | the peer address, IPv4-mapped as IPv4, IPv6 by its first 64 bits, no header | AD-002; one IPv6 subscriber holds a whole /64 and could change address per request | y |
| Tracked clients | at most 100000 per endpoint, refilled buckets dropped, an overflow client is forwarded uncounted | bounds memory; a new client starts with a full bucket anyway, so forwarding it uncounted loses little | y |
| Order of checks | path, endpoint match, method, rate limit, auth, concurrency limits, body size | the rate limit before auth slows secret guessing; the concurrency limit after auth keeps unauthenticated traffic from taking slots | y |
| Health routes | `/healthz` (liveness) and `/readyz` (readiness) on the listen address, `GET` and `HEAD`, `200` with `ok`, outside every limit, not logged; both answer the same today; an endpoint cannot use either as its `path` | the names orchestrators already use; no second port; a probe that a limit can fail gets a working gateway restarted | y |
| Must never list | the twelve rows above | drawn from the five roadmap items and AD-001 to AD-005 | y |
| Dependencies | none added: `reqwest` timeouts, `tokio::sync::Semaphore`, `tokio::signal`, a hand-written token bucket | the orchestrating instruction prefers installed crates and small hand-written pieces | y |
| Delivery | branch `feat/milestone-2a-resilience` from `development`, one commit per slice, one pull request; each slice updates the README for its own fields | the slices share `proxy_handler`, `app_router` and `src/parser.rs`; AD-005 ties a field to its README entry | y |

**Open questions:** none - all resolved or logged above.

## Answers

The user was not available for questions during planning. Their standing instruction is quoted on each line, and each question records the recommended option, which that instruction selects.

- Q1 how the three timeouts are written and what they mean. Options: A, a `timeouts` object per endpoint in milliseconds, `response_ms` until the headers, `total_ms` until the last body byte, `504` on a timeout (recommended); B, flat fields in seconds and `502` for every upstream failure. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 2, 3, 4, 5, 6, 7 / Assumptions
- Q2 whether an endpoint that names no timeout gets one. Options: A, defaults `5000`, `30000`, `60000` ms with an upgrade note (recommended); B, no timeout unless the config asks. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 1, 8 / Assumptions
- Q3 where the drain deadline is set and its default. Options: A, startup setting `--shutdown-timeout` in seconds, default `25` (recommended); B, a config file field; C, a fixed value. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 9, 10, 14 / Assumptions
- Q4 the exit code when the drain is cut by the timeout or by a second signal. Options: A, `0` with a `WARN` line (recommended); B, `1`. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 11, 12, 13 / Assumptions
- Q5 the concurrency limit fields and what a full limit does. Options: A, `max_concurrent_requests` at both levels, no default limit, `503` at once, counted until the response body ends (recommended); B, a default global limit; C, a short queue before `503`. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 15, 16, 17, 18, 19 / Assumptions
- Q6 what "per client and per endpoint" means for the rate limiter. Options: A, one `rate_limit` on an endpoint, counted per client, token bucket with `requests` and `per_seconds` (recommended); B, two separate limits, one per client across endpoints and one per endpoint across clients. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 21, 22, 26 / Assumptions / Out of scope
- Q7 who a client is. Options: A, the peer address, IPv6 by /64, no header, with a cap of 100000 tracked clients per endpoint (recommended); B, `X-Forwarded-For`; C, the auth header value. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 24, 25 / Assumptions / Out of scope
- Q8 the order of the checks. Options: A, method, then rate limit, then auth, then concurrency limits (recommended); B, auth before the rate limit, so only authenticated requests take tokens. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 15, 23 / Assumptions
- Q9 where the health routes live and what readiness means. Options: A, `/healthz` and `/readyz` on the listen address, both `200` while serving, outside every limit, the two paths rejected as endpoint paths (recommended); B, a second listener; C, readiness that answers `503` during a drain delay. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 28, 29, 30, 31, 32 / Assumptions / Out of scope
- Q10 what must never happen, with the twelve rows of Must never as the recommended list. Reply: "Start working on it and follow all the recommended." - that list taken - criteria 1, 2, 3, 5, 7, 8, 10, 11, 12, 13, 15, 17, 18, 19, 22, 24, 25, 26, 30, 31, 32 / Assumptions
- Q11 housekeeping. Options: A, no new dependency, one branch, one commit per slice, one pull request, README updated in each slice, four decisions written to `.specs/STATE.md` (recommended). Reply: "Start working on it and follow all the recommended." - option A taken - criteria 33, 34, 35, 36 / Assumptions

## Differences from the source

None - the product matches the source

## Sources

- `ROADMAP.md`, section "Milestone 2: Resilience", items 1 to 5 - binding - the five unchecked items this plan delivers; items 6 to 8 are plan 2B
- `AGENTS.md` - binding - no code comments, Plain English, branch naming, branch from `development`
- `.specs/STATE.md` AD-001 to AD-005 - binding - request ID layers, header order and untrusted forwarding headers, startup failure shape, settings contract, strict config
- `.specs/features/milestone-1-configuration/plan.md`, Out of scope row "Milestone 2" - binding - the cut of Milestone 2 into plans 2A and 2B
- The orchestrating request for this plan - binding - smallest design, no new dependency unless clearly safer, no knob beyond the roadmap line, library behavior verified against `Cargo.lock`, `cargo +1.92.0` for every cargo command
- RFC 9110 sections 15.5.5, 15.6.4 and 15.6.5, and RFC 6585 section 4 - binding - `504`, `503`, `429` and the `Retry-After` header in whole seconds
