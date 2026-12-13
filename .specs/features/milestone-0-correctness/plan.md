# Milestone 0 Correctness

**Approved**: 2026-12-13 - user: "Yes approved. Delegate it to a Fable 5.2 agent to implement it."
**Settled mid-build:** none
**Review:** sent at 05b4f3a
**Fix pass:** done - no changes needed. F1 (a `400` or `414` that `hyper` writes before the router carries no `x-request-id`) stays: such a request never reaches any layer, `hyper` offers no hook on its own parse-error responses, and the four statuses criterion 4 names all carry the header
**Break the plan:** round 1 - critical: 0, high: 4 - H1 an upstream `x-request-id`, an invalid inbound ID or `Connection: x-request-id` could split the client's ID from the logged one: criteria 1, 3, 4, 7 and new 5 now make the gateway's ID win, and Shape sets gateway headers after the filter. H2 overwriting `X-Forwarded-*` hides the real client behind a TLS terminator: asked as Q2. H3 `Forwarded`, `X-Real-IP` and other `X-Forwarded-*` passed through: criterion 12 drops them. H4 the client IP needs `into_make_service_with_connect_info`: Shape step 7 and criterion 13 name it

## Problem

Seven items of ROADMAP Milestone 0 are unchecked, and each is a defect in the proxy path that every later milestone builds on.

- A client can send `Connection`, `Transfer-Encoding`, `Upgrade` or any header nominated by `Connection`, and the gateway forwards it upstream unchanged. The upstream's own hop-by-hop headers travel back to the client the same way (`src/main.rs:159`, `src/main.rs:201`).
- The upstream never learns the client address, the original host or the original scheme, so it cannot log, rate limit or build absolute links correctly.
- A request without `x-request-id` is logged with `trace_id: "unknown"` (`src/main.rs:101`). Nothing ties a client report to a gateway log line or to an upstream log line.
- `TraceLayer` is added before `fallback` (`src/main.rs:52`), so it wraps no route and does nothing.
- A missing `config.json`, invalid JSON or a busy port ends in a Rust panic with a backtrace hint (`src/main.rs:34`, `38`, `42`). The operator reads a panic instead of a cause.
- `port` is required in every endpoint and never read (`src/parser.rs:16`). An operator who changes it sees no effect.
- The source holds code comments that `AGENTS.md` forbids (`src/main.rs:89`, `94`, `106`, `117`, `220`, `src/parser.rs:48`).

The evidence is the code itself and `ROADMAP.md`; no incident report exists.

When this ships: an upstream receives only end-to-end headers plus `X-Forwarded-For`, `X-Forwarded-Proto`, `X-Forwarded-Host` and `x-request-id`; a client always gets `x-request-id` back and finds the same value in the gateway logs; an operator gets a one-line cause and exit code `1` when startup fails; and `port` is gone from the config.

## Must never

| Must never | Mechanism | Criterion |
| --- | --- | --- |
| A client-supplied hop-by-hop header, or a header nominated by `Connection`, reaches the upstream | header filter in `proxy_handler` applied to the forwarded header map | 6, 7 |
| A client spoofs its address, scheme or host through `X-Forwarded-*` | the three headers are overwritten, and `Forwarded`, `X-Real-IP` and every other `X-Forwarded-*` header from the client is dropped | 11, 12 |
| A request is logged with `trace_id: "unknown"` or without an ID | request ID layer wraps the fallback handler and replaces an invalid inbound value | 1, 3, 4 |
| A config file that loads today stops loading because it still holds `port` | `port` is dropped from the struct and unknown fields stay accepted | 20 |
| A startup failure exits with code `0` or prints a panic | `main` maps each failure to a message and `exit(1)` | 16, 17, 18 |

## External behavior

None - no third-party system is called. The upstream is whatever the operator configures, and the tests replace it with a local `axum` server. The library behavior relied on is checked in the repo: `tower-http` 0.7.0 ships `SetRequestIdLayer`, `PropagateRequestIdLayer` and `MakeRequestUuid` behind the `request-id` feature (`tower-http-0.7.0/Cargo.toml:226`, read 2026-12-13).

## Shape

This reuses `proxy_handler`, the `post_chunked` raw TCP test pattern and `tower-http`, which is already a dependency, instead of a hand-written ID generator or a second middleware stack. Every rule that changes an outcome runs in `src/main.rs` functions that `cargo test` reaches through `app_router` and a local upstream.

1. client request -> request ID layer (door 1) - keeps a valid inbound `x-request-id`, and replaces a missing or invalid one with a new UUID v4; the validity rule is the gateway's own, because the stock `SetRequestIdLayer` keeps any inbound value
2. `proxy_handler` (exists) - reads the ID for logs, matches the endpoint, checks auth and the body limit as today
3. `proxy_handler` (exists) - drops hop-by-hop headers, `Connection`-nominated headers and client forwarding headers from the forwarded map, and only then sets `x-request-id`, `X-Forwarded-For`, `X-Forwarded-Proto`, `X-Forwarded-Host`, so a client cannot nominate them away
4. `proxy_handler` (exists) - sends the request to the upstream through its `reqwest` client with `x-request-id` and the filtered headers
5. `proxy_handler` (exists) - drops hop-by-hop headers and any upstream `x-request-id` from the upstream response
6. out: request ID layer (door 1) copies `x-request-id` onto every response, gateway errors included
7. `main` (exists) - serves with `into_make_service_with_connect_info::<SocketAddr>()` so the handler knows the client address; on a config, bind or serve failure logs one error and exits with `1`, before or instead of step 1

```mermaid
sequenceDiagram
    participant M as main
    participant C as Client
    participant L as Request ID layer
    participant H as proxy_handler
    participant U as Upstream
    C->>L: 1. request
    L->>H: 2. request with x-request-id
    H->>H: 3. filter headers, set X-Forwarded-*
    H->>U: 4. forwarded request
    U-->>H: 5. response, hop-by-hop dropped
    H-->>L: response
    L-->>C: 6. response with x-request-id
    M->>M: 7. startup failure, log and exit 1
```

**Changes underneath**

| Front | What changes |
| --- | --- |
| domain | `trace_id` in logs meant the client's `x-request-id` or `"unknown"`; it now always holds an ID. Nobody branches on it |
| stored data | nothing to migrate - the gateway stores nothing |
| readers | log consumers see a UUID where `"unknown"` was; upstreams see three new headers and lose hop-by-hop ones |
| shared code | `parser::Endpoint` loses `port` - readers (`grep -rn "port" src config.json`): `src/parser.rs:16`, `src/parser.rs:71` test assertion, test fixtures in `src/main.rs` and `src/parser.rs`, `config.json`. `app_router` gains layers - callers: `main`, four tests in `src/main.rs`. `axum::serve(listener, app)` changes to serve with connect info - callers: `main`, and the `post_chunked` test helper, which must serve the same way |
| conventions | the request ID contract is AD-001 and the upstream header order is AD-002 in `.specs/STATE.md` |

Data: none - the gateway persists nothing.

States: none - a request is handled in one pass and nothing moves through states.

## Surface

| Route | In | Out | Status | Who |
| --- | --- | --- | --- | --- |
| `ANY /<any path>` | optional `x-request-id` | `x-request-id` on every response | unchanged: upstream status, `401`, `404`, `413`, `502` | anyone |

The config file contract also changes: an endpoint no longer reads `port` (door 3).

## Landing

| One-way door | Literal shape | Alternative rejected |
| --- | --- | --- |
| 1. New dependency `uuid`, pulled by a `tower-http` feature | `tower-http = { version = "0.7.0", features = ["request-id"] }` | hand-written ID - the standard library has no random source, so it needs a dependency anyway or a weak ID |
| 2. `x-request-id` response header that clients and upstreams bind to | `x-request-id: 0b0e6c1e-6d1c-4c0a-9d3e-2f6f1f0a7b11` (UUID v4, lowercase, hyphenated) | W3C `traceparent` - belongs to Milestone 4 and needs span semantics the gateway does not have |
| 3. `port` leaves the config schema | `{ "base": "https://host:8443", "path": "/todos" }` | reading `port` to override the port in `base` - two sources of truth for one value |

- Nothing else in this change is hard to reverse

## Criteria

### S1: Every request carries a request ID (P1)

A client, the gateway logs and the upstream all see the same `x-request-id`.

**Acceptance Criteria**

1. WHEN a request arrives without `x-request-id` THEN the gateway SHALL generate a UUID v4, send it upstream as `x-request-id` and return the same value in the response `x-request-id` header
2. WHEN a request arrives with a valid `x-request-id` THEN the gateway SHALL forward that value upstream and return it unchanged
   - `x-request-id: abc-123` → upstream and client both see `abc-123`
3. IF the inbound `x-request-id` is empty, is not visible ASCII or is longer than 128 bytes THEN the gateway SHALL replace it with a generated UUID v4
   - 128 bytes → kept; 129 bytes → replaced; empty → replaced; a byte `0xFF` in the value → replaced, and the log holds the UUID, not `unknown`
4. The gateway SHALL return `x-request-id` on responses it produces itself and write the same value as `trace_id` in the matching log line
   - `404` for an unknown path, `401` for a failed auth, `413` for a large body and `502` for a dead upstream each carry the header; no log line holds `unknown`
5. IF the upstream response carries its own `x-request-id` THEN the gateway SHALL return the gateway's ID to the client, not the upstream's
   - gateway ID `A`, upstream answers `x-request-id: B` → client sees exactly one `x-request-id: A`

### S2: Hop-by-hop headers stop at the gateway (P1)

Connection-level headers never cross the gateway in either direction.

**Acceptance Criteria**

6. WHEN a request is forwarded THEN the gateway SHALL NOT send the client's `Connection`, `Keep-Alive`, `Proxy-Authenticate`, `Proxy-Authorization`, `Proxy-Connection`, `TE`, `Trailer`, `Transfer-Encoding` or `Upgrade` header upstream
   - `Keep-Alive: timeout=5` and `TE: trailers` sent by the client → absent upstream; `Accept: */*` → present upstream
7. WHEN the client's `Connection` header names other headers THEN the gateway SHALL also drop each named header, except the headers the gateway sets itself
   - `Connection: close, X-Secret-Hop` with `X-Secret-Hop: 1` → upstream sees no `X-Secret-Hop`; names match without regard to case; `Connection: x-request-id, x-forwarded-for` → upstream still sees the gateway's `x-request-id` and `X-Forwarded-For`
8. WHEN the upstream responds THEN the gateway SHALL drop the same header set, and any header the upstream's `Connection` names, from the response to the client
   - upstream `Keep-Alive: timeout=5` and `Connection: X-Up-Hop` with `X-Up-Hop: 1` → client sees neither; upstream `Content-Type` → client sees it
9. WHEN a client sends a chunked body THEN the gateway SHALL still deliver the full body upstream and keep the `413` limit
   - `test_chunked_body_is_limited` keeps its two assertions; only its helper's serve call changes

### S3: The upstream learns who called (P1)

The upstream sees the client address, scheme and host the gateway saw.

**Acceptance Criteria**

10. WHEN a request is forwarded THEN the gateway SHALL set `X-Forwarded-For` to the client socket IP, `X-Forwarded-Proto` to `http` and `X-Forwarded-Host` to the request's `Host` value
    - client `127.0.0.1` calling `Host: gateway.test:3000` over a real socket → `X-Forwarded-For: 127.0.0.1`, `X-Forwarded-Proto: http`, `X-Forwarded-Host: gateway.test:3000`
11. IF the client sends its own `X-Forwarded-For`, `X-Forwarded-Proto` or `X-Forwarded-Host` THEN the gateway SHALL overwrite each one with its own value
    - client sends `X-Forwarded-For: 1.2.3.4` and `X-Forwarded-Proto: https` → upstream sees only `127.0.0.1` and `http`
12. IF the client sends `Forwarded`, `X-Real-IP` or any other header whose name starts with `x-forwarded-` THEN the gateway SHALL NOT send it upstream
    - `Forwarded: for=10.0.0.1;proto=https`, `X-Real-IP: 10.0.0.1`, `X-Forwarded-Port: 443` → all absent upstream
13. IF the client socket address is unknown THEN the gateway SHALL send no `X-Forwarded-For` and still drop the client's own
    - a request served without connect info, as in the `oneshot` tests → proxied normally, never `500`; the binary itself always serves with connect info
14. The gateway SHALL keep replacing the upstream `Host` header with the upstream's own host, as today

### S4: Startup failures say why (P2)

An operator reads one line with the cause and gets a non-zero exit code.

**Acceptance Criteria**

15. The files `src/main.rs` and `src/parser.rs` SHALL hold no `unwrap` or `expect` call outside `#[cfg(test)]` code on the startup path
16. IF `./config.json` is missing THEN the gateway SHALL write one error log line that names `./config.json` and the cause, and exit with code `1`
17. IF `./config.json` is not valid config JSON THEN the gateway SHALL write one error log line that names the file and the parse error with its line and column, and exit with code `1`
18. IF `0.0.0.0:3000` cannot be bound THEN the gateway SHALL write one error log line that names the address and the cause, and exit with code `1`
    - in all three cases the output holds no `panicked at`

### S5: Dead configuration and dead code are gone (P2)

The config and the source hold nothing that does nothing.

**Acceptance Criteria**

19. The `Endpoint` struct SHALL have no `port` field, and `config.json`, the README and every test fixture SHALL not mention `port`
20. WHEN a config file still holds `"port"` on an endpoint THEN the gateway SHALL load it and ignore the field
21. The `app_router` function SHALL not add `TraceLayer`, and `Cargo.toml` SHALL not enable the `tower-http` `trace` feature
22. The command `grep -rnE '^\s*//' src` SHALL print nothing
23. The file `ROADMAP.md` SHALL show every Milestone 0 item ticked, and the Current State list SHALL name request IDs, forwarded headers and hop-by-hop filtering
24. The commands `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test` SHALL pass

## Out of scope

| Excluded | Why |
| --- | --- |
| WebSocket and other `Upgrade` proxying | a new capability; it does not work today either, and dropping `Upgrade` turns it into a plain request |
| A trusted proxy list that lets `X-Forwarded-For` be appended | a new capability; it belongs with Milestone 3 security work |
| The `Forwarded` header of RFC 7239 | the roadmap names only the three `X-Forwarded-*` headers |
| Rejecting unknown config fields | Milestone 1; when it lands, `port` becomes an error and that milestone owns the migration note |
| Configurable listen address, config path and log level | Milestone 1 |
| W3C `traceparent` and OpenTelemetry trace IDs | Milestone 4 |
| `X-Forwarded-Proto: https` | the gateway has no TLS listener until Milestone 3 |

## Assumptions

| Assumption | Chosen default | Rationale | Confirmed? |
| --- | --- | --- | --- |
| `port`: use or remove | remove; old configs that hold it still load | `base` already carries the port | y |
| Inbound `X-Forwarded-*` | overwrite all three and drop `Forwarded`, `X-Real-IP` and other `X-Forwarded-*`; behind a load balancer the upstream sees the balancer's IP and `http` | no trusted proxy list exists, so anything else lets a client spoof its address | y |
| Inbound `x-request-id` | keep when valid (non-empty, visible ASCII, at most 128 bytes), else generate | lets a caller correlate across systems without letting it flood the logs | y |
| `TraceLayer`: fix or remove | remove | `proxy_handler` already logs every request with more fields | y |
| Startup error format | one JSON error log line through `tracing`, exit code `1` | same stream and shape as every other gateway log | y |
| Must never list | the five rows above | drawn from the roadmap items | y |
| Delivery | one branch `fix/milestone-0-correctness` from `development`, one commit per slice, one pull request | the slices share `proxy_handler` and would conflict as parallel branches | y |

**Open questions:** none - all resolved or logged above.

## Answers

- Q1 `port`, use or remove: "Remove (Recommended)" - criteria 19, 20 / Assumptions
- Q2 inbound `X-Forwarded-*`: "Overwrite (Recommended)" - criteria 10, 11, 12, 13 / Assumptions / Out of scope (trusted proxy list)
- Q3 keep a client's `x-request-id`: "Keep when valid (Recommended)" - criteria 2, 3 / Assumptions
- Q4 `TraceLayer`, fix or remove: "Remove (Recommended)" - criterion 21 / Assumptions
- Q5 startup failure report: "JSON log line, exit 1 (Recommended)" - criteria 16, 17, 18 / Assumptions
- Q6 what must never happen: "That list (Recommended)" - Must never rows 1 to 5, criteria 1, 3, 4, 6, 7, 11, 12, 16, 17, 18, 20
- Q7 delivery: "One branch, one PR (Recommended)" - Assumptions

## Differences from the source

None - the product matches the source

## Sources

- `ROADMAP.md`, section "Milestone 0: Correctness Fixes" - binding - the seven unchecked items this plan delivers
- `AGENTS.md` - binding - no code comments, Plain English, branch naming, branch from `development`
- RFC 9110 section 7.6.1 - binding - the hop-by-hop header set and the `Connection` nomination rule
