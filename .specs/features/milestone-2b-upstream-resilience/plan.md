# Milestone 2B Upstream Resilience

**Approved**: 2026-12-13 - user: "Start working on it and follow all the recommended."
**Settled mid-build:** none
**Review:** sent at ec60f09 - reviewed: the work does what the plan asks; 3 findings - F1 (medium) clients that never finish an upload take every trial and keep a recovered target ejected, F2 (medium to low) a budget refusal after the pick moves the rotation so one healthy target gets no requests, F3 (low) a bodyless `POST` or `DELETE` no longer reaches the upstream as an empty chunked body - see `review.md`
**Fix pass:** done - F1: a request with a body takes the trial of a half-open target only once the gateway has read its whole body, a request without a body takes it when picked, a body that ends after another request took the trial gets `503` and its upload is cut, and a trial with no verdict frees the trial at once without starting `open_ms` again; this departs from criterion 11 as written ("exactly one request through to it as a trial" now means one request with a whole body), decided by the orchestrator in the fix pass and recorded in AD-011 and the README. F2: a retry takes its budget before it picks a target, and the budget is refunded when no target admits one, so a refused retry no longer moves the rotation. F3: a request without a body is sent upstream with the empty streamed body of Milestone 2A again, on every attempt, so a bodyless `POST` or `DELETE` keeps `transfer-encoding: chunked`. Flake: `tests/startup.rs` closed probe and holder listeners while another test thread was between `fork` and `exec`, so a copy kept the port listening; spawning and closing now share one lock, readiness waits for the gateway's own `Gateway listening on` line, the test's own bind of port 3000 is checked, and every spawned gateway is killed when its guard drops
**Break the plan:** round 1 - critical: 0, high: 3 - H1 the retry `reqwest` makes by itself on HTTP/2 stacked with the gateway's: probed against an HTTP/2 server that refuses every stream, one `send()` without a body reached the upstream 3 times for `GET` and for `POST`, outside the budget, the breaker and the log: every upstream client is now built with `.retry(reqwest::retry::never())` (new criterion 29, a new Must never row, the External behavior row reworded, the Out of scope row removed, AD-012 extended). H2 a retry cut short by the shared `total_ms` deadline counted as a failure and could open a healthy target: an attempt ended by that deadline now counts as a failure only when it is the first attempt of its request and as nothing on a retry (criterion 8, Landing door 3, the Assumptions row). H3 F requests in a row to one route slower than `response_ms` open the target for every client: asked as Q13 and kept, with the Must never row narrowed to what a client does on its own connection and a warning in the README section of criterion 15. Checked and held: the connection counts of criterion 19, no gateway retry after a body byte, slots released on every error path, the budget arithmetic of criterion 20, the rotations of criteria 9 and 18

## Problem

The last three items of ROADMAP Milestone 2 are unchecked, and together they leave every endpoint tied to one upstream address that the gateway keeps calling whatever happens to it.

- An endpoint has exactly one upstream (`src/parser.rs:13`, `pub base: String`, and `src/main.rs:525`, `upstream_url` reads `endpoint.base`). An operator who runs two copies of a service cannot put both behind one endpoint, so one copy going away takes the endpoint with it.
- The gateway makes one upstream call per request and relays its failure (`src/main.rs:741-768`). A connection that the upstream refuses or closes, which a second call would have survived, reaches the client as `502` even for a `GET`.
- The gateway keeps no memory of an upstream's failures (`src/main.rs:72`, `Route` holds a client, a limit and a limiter). Every request to a dead upstream waits out `connect_ms` or `response_ms` again, holds a concurrency slot while it waits, and keeps load on an upstream that is trying to come back.

The evidence is the code itself and the three unchecked lines in `ROADMAP.md`; no incident report exists.

When this ships: an endpoint can name several targets and the gateway spreads requests over them in turn; an endpoint with `circuit_breaker` stops calling a target that fails several times in a row, tries it again with one request after a pause, and answers `503` at once when no target is left; and an endpoint with `retries` makes a second call, on another target when there is one, for a request that is safe to repeat, inside the endpoint's total timeout and inside a budget that keeps retries from multiplying load. A config that uses none of the new fields behaves as it does today.

## Must never

| Must never | Mechanism | Criterion |
| --- | --- | --- |
| A request body, or a request that is not idempotent, reaches an upstream twice | a request is retried only when its method is `GET`, `HEAD`, `OPTIONS`, `TRACE`, `PUT` or `DELETE` and its body is empty when it arrives, so there is no body to replay; the gateway never buffers a body | 17 |
| A layer below the gateway repeats an upstream call, so a `POST` without a body is sent several times or one attempt becomes three calls that the budget, the breaker and the log do not see | every upstream client is built with `.retry(reqwest::retry::never())` | 29 |
| A request is repeated after the upstream started to answer it | an attempt is retried only when it ended without response headers; a response is relayed whatever its status | 16 |
| Retries multiply the load on an upstream that is failing | a per-endpoint retry budget and a cap of retries per request | 16, 20 |
| Retries keep a request alive past the endpoint's `total_ms` | every attempt of one request shares one deadline, counted from the start of the first attempt | 19 |
| A deployment that asked for none of this starts to answer `503`, or sends more upstream calls than requests | `circuit_breaker` and `retries` are absent by default and absent means off; `base` keeps its meaning | 2, 13, 24 |
| A client ejects a target for every other client by what it does on its own connection: an upload it never finishes, a body over the limit, a connection it drops. Requests to a route of the upstream that is slower than `response_ms` are not in this row: they count, by Q13, and the README says so | an attempt counts as a failure only when the connection could not be opened, or when it ended without response headers after the gateway had the whole request body; everything else counts as nothing | 8, 15 |
| A retry that ran out of the request's `total_ms` ejects a target that was about to answer | an attempt ended by the `total_ms` deadline counts as a failure only when it is the first attempt of its request | 8 |
| A status the upstream chose to send, such as `404`, `500` or `503`, ejects a target or is swallowed by a retry | response headers are a success for the breaker and end the retries | 8, 16 |
| A target stays ejected for ever, because its trial request was dropped or never sent | after `open_ms` the target takes one request in its turn of the rotation, and a trial that ends with no verdict frees the target for the next trial | 11 |
| A target that just came back gets the whole traffic of the endpoint before it has answered once | exactly one trial request while the target is half-open | 11 |
| A failing target of one endpoint takes another endpoint down | breaker state, rotation and budget are kept per endpoint | 10, 20 |
| A `503` from the breaker leaves the gateway without `x-request-id` (AD-001) | the answer is produced inside `proxy_handler`, inside the request ID layers | 10 |
| One client request takes several rate limit tokens or several concurrency slots because it was retried | the token and the slots are taken once, before the first attempt | 21 |
| A config value makes the gateway panic at startup or on a request, such as an empty `targets` list or a pause too long to add to a point in time | every new field has a checked range in the one validation function (AD-005) | 4, 14, 23 |
| A target URL, which can hold a credential, is written in a config error (AD-005) | config errors name `endpoints[<index>].targets[<index>]` and never the value | 4 |
| An orchestrator takes every gateway replica out of service because one upstream is down | `/healthz` and `/readyz` do not read target state | 12 |
| An operator learns from a failed start or a new `503` what changed | upgrade note in the README | 6, 15, 25 |

## External behavior

No third-party system is called. The rows below are library behavior the plan relies on, each checked against the versions in `Cargo.lock` (axum 0.8.9, reqwest 0.13.4, hyper 1.10.1, hyper-util 0.1.20, http-body-util 0.1.4, tokio 1.52.4). `sandbox` rows come from a throwaway probe crate, outside the repository, that copied `Cargo.toml` and `Cargo.lock` and ran under `cargo +1.92.0 test --offline` on 2026-12-13. `doc` rows quote the vendored sources under `~/.cargo/registry/src`.

| Behavior relied on | Verified by | Evidence |
| --- | --- | --- |
| `axum::body::Body::is_end_stream()` on the request an axum handler receives is `true` for a request without a body and for `Content-Length: 0`, and `false` for a request with `Content-Length` above `0` and for every chunked request, a chunked request with no data included. `Body::empty()` in a test is `true` | sandbox | 2026-12-13 probe over a real connection: `GET` and `DELETE` without a body and `PUT` with `Content-Length: 0` gave `end=true exact=Some(0)`; `PUT` with `Content-Length: 5` gave `end=false exact=Some(5)`; chunked `PUT` with `hello` and chunked `PUT` with only `0\r\n\r\n` both gave `end=false exact=None` |
| `reqwest` reports a refused connection with `is_connect() == true` and `is_timeout() == false`, and an upstream that accepts, reads the request and closes without answering with both `false`. Each `send()` on a new connection opens exactly one connection: nothing below the gateway repeats the call | sandbox | 2026-12-13 probe: `http://127.0.0.1:1` gave `connect=true timeout=false`; three calls to an upstream that closes gave `connect=false timeout=false` and the upstream counted 1, 2 and 3 connections, also with a `wrap_stream` body (4) |
| On a kept-alive connection that the upstream closes after it has read the next request, `send()` fails and the request is not sent again | sandbox | 2026-12-13 probe: first call `200`, second call failed with `hyper::Error(IncompleteMessage)`, the upstream counted 1 connection and 2 requests read |
| `hyper-util` sends a request again by itself only when the request was never started on a reused connection, so no byte of it or of its body was written | doc | `hyper-util-0.1.20/src/client/legacy/client.rs:252-262`: "a fresh connection means we definitely can't retry" and "unstarted request canceled, trying again"; `:326-331` returns `Retryable` only when `err.take_message()` hands the whole request back. A mock upstream in a test therefore answers with `connection: close` or counts requests, not connections |
| `reqwest` has a retry policy of its own that is on by default: after an HTTP/2 `GOAWAY` with `NO_ERROR` or a `REFUSED_STREAM` it sends the request again, at most twice, when the body can be cloned. A request without a body and a `Body::from("")` can be cloned, whatever the method; a streamed body cannot. `ClientBuilder::retry(reqwest::retry::never())` turns the policy off | sandbox | `reqwest-0.13.4/src/retry.rs:195-203` (`classifier: ProtocolNacks`, `max_retries_per_request: 2`), `:248-262` (`let body = req.body().try_clone()?`), `:88` (`pub fn never()`), `src/async_impl/client.rs:1405`. Probed by the break round on 2026-12-13 against an HTTP/2 server that refuses every stream: one `send()` with no body or with `Body::from("")` reached the upstream 3 times for `GET` and for `POST`, once with a `wrap_stream` body, and once in every case with `.retry(reqwest::retry::never())`. Criterion 29 turns the policy off, so the gateway's attempts are the only repeats |
| `reqwest::RequestBuilder::timeout(d)` with a `d` of `0`, 1 ns or 1 ms fails with `is_timeout() == true` and `is_connect() == false` within a few milliseconds, without a panic. It bounds the exchange up to the last body byte | sandbox | 2026-12-13 probe: `0ns` failed after 0.3 ms, `1ns` after 1.9 ms, `1ms` after 2.1 ms, each with `timeout=true connect=false` |
| That same timeout before and after the response headers, and `tokio::time::timeout` around `send()` stopping the call | test | `test_response_timeout_answers_504_and_stops_the_call`, `test_total_timeout_before_headers_answers_504` and `test_total_timeout_after_headers_cuts_the_body` in `src/main.rs`, built for Milestone 2A |
| The end of a request body can be seen without a new dependency: `http_body_util::BodyExt::with_trailers(future)` polls its future only after the wrapped body has yielded its last frame, a future that resolves to `None` adds no trailers, and the result still goes through `Body::new(..).into_data_stream()` into `reqwest::Body::wrap_stream` | sandbox | 2026-12-13 probe around `Limited::new(Body::from("hello"), 100)`: the flag set by the future was `false` before the first frame, `false` after it and `true` after the end; with a limit of `2` the body yielded an error and the flag stayed `false`. This is one way to know that the gateway had the whole request body; the build may use another |
| `std::time::Instant + Duration` may panic when the sum cannot be represented, and `Instant::checked_add` returns `None` instead | doc | std documentation of `impl Add<Duration> for Instant`: "This function may panic if the resulting point in time cannot be represented by the underlying data structure. See `Instant::checked_add` for a version without panic". The 2026-12-13 probe on Linux added `86400000` ms without overflow, which is the largest `open_ms` criterion 14 lets through |

## Shape

This reuses `proxy_handler` and its one upstream call, the per-endpoint client and the timeouts of Milestone 2A, the strict structs and the one validation function of AD-005, the startup failure path of AD-003 and the explicit-instant style of the 2A rate limiter, instead of `reqwest::retry`, `tower::retry`, `tower::balance` or a breaker crate; no dependency is added. Every rule that changes an outcome runs where `cargo test` reaches: config rules in `src/parser.rs` unit tests; the rotation, the breaker states and the retry budget as plain functions of explicit points in time and explicit outcomes, in `src/main.rs` unit tests that do not sleep; and the answers, the retry rule and the timeouts through `app_router` against in-process mock upstreams in `src/main.rs` tests.

The default `stable` toolchain on the development machine is Rust 1.81 and cannot build this edition 2024 crate. Every cargo command in the build is run as `cargo +1.92.0 ...`: `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings`, `cargo +1.92.0 test`.

Rotation, breaker and passive health are one thing: each endpoint has one `target set`, which holds the position of the rotation and one state per target. A pick walks the rotation and takes the first target whose state admits a request; the outcome of every attempt is reported back to the same object and moves that target's state. There is no second health table and no balancer that asks a breaker.

1. process start -> `parser::parse_config_from_file` (exists) - reads `targets`, `circuit_breaker` and `retries` (door 1), checks that an endpoint holds exactly one of `base` and `targets`, and checks the ranges
2. `app_router` (exists) - builds, per endpoint, the upstream client as today but with the retry of `reqwest` turned off, one `target set` (new) with every target closed, and one `retry budget` (new) when the endpoint has `retries`
3. client request -> `proxy_handler` (exists) - path `400`, endpoint match `404`, method `405`, rate limit `429`, auth `401`, concurrency limits `503` and body size `413` as today (AD-007); it then notes whether the request is retryable and starts the `total_ms` deadline
4. `proxy_handler` (exists) asks the `target set` (new) for a target - the first in rotation that admits a request, skipping the targets this request already tried while another admits; when no target admits a first attempt, the answer is `503` and no upstream is called (door 2)
5. `proxy_handler` (exists) calls that target under `response_ms` and what is left of `total_ms`, then reports the outcome to the `target set` (new) - success, failure or nothing - which closes, opens or half-opens the target (door 3)
6. `proxy_handler` (exists) - when the attempt ended without response headers, the request is retryable, retries are left, the deadline has not passed and the `retry budget` (new) holds a retry, it goes back to hop 4; otherwise it answers `502` or `504` as today
7. out: the relayed response, or the gateway's own `502`, `503` or `504`; nothing is persisted

```mermaid
sequenceDiagram
    participant O as Operator
    participant P as parser::parse_config_from_file
    participant A as app_router
    participant C as Client
    participant H as proxy_handler
    participant T as target set
    participant B as retry budget
    participant U as Upstream target
    O->>P: 1. config with targets, circuit_breaker, retries
    P-->>O: config, or every problem in one error
    O->>A: 2. one target set and one retry budget per endpoint
    C->>H: 3. request, checks of AD-007 as today
    H->>T: 4. pick a target, skipping the ones already tried
    T-->>H: a target, or none
    H-->>C: 4. 503 when no target admits the first attempt
    H->>U: 5. attempt under response_ms and the rest of total_ms
    U-->>H: response headers, or a failure
    H->>T: 5. report success, failure or nothing
    H->>B: 6. take one retry when the request is retryable
    B-->>H: granted or refused
    H->>T: 6. pick again when granted
    H-->>C: 7. relayed response, or 502 or 504 of the last attempt
```

**Changes underneath**

| Front | What changes |
| --- | --- |
| domain | "the upstream of an endpoint" meant one URL, `base`, and now means a list of targets; `base` is the short form of a list of one - `upstream_url` and the log field `gateway.upstream_url` read it today. "A `503` from the gateway" meant a full concurrency limit and can now also mean that every target is ejected. "An upstream failure answers `502` or `504`" still holds for the last attempt, but one client request can now be several upstream calls |
| stored data | nothing to migrate - the gateway stores nothing. Rotation position, breaker states and retry budgets live in memory and start fresh at every start: every target closed, every budget full |
| readers | clients see a new cause of `503`; operators see three new log lines (`Circuit breaker opened`, `Circuit breaker closed`, `Retrying upstream call`) and the field `gateway.breaker`; an operator whose config has an endpoint with no `base` sees a different error text - criteria 3 and 6 |
| shared code | `parser::Endpoint.base` stops being a required string - readers (`grep -n "\.base\b" src`): `src/main.rs:533`, `:535` in `upstream_url`, `src/main.rs:1188` in a test, `src/parser.rs:135` in `validate`, and the parser tests at `src/parser.rs:228`, `:335`. `upstream_url` in `src/main.rs:525` takes the target it was given instead of reading the endpoint - callers (`grep -n "upstream_url(" src`): `src/main.rs:699` in `proxy_handler` and the test `test_upstream_url_applies_strip_prefix` at `:1170`, `:1174`, `:1177`. `base_problem` in `src/parser.rs:99` is applied to every target too - caller: `validate` at `:135`. `Route` in `src/main.rs:72` gains the target set and the budget - reader: `proxy_handler` at `:619`; built in `app_router` at `:433`. The upstream call in `proxy_handler` (`src/main.rs:738-768`) becomes a loop of attempts; `Limited`, the `413` flag and the body `map_err` that holds the slots keep their place. `test_config_with_a_missing_field_exits_with_one_error_line` in `tests/startup.rs:149` asserts ``missing field `base` `` with line and column: its claim, that a parser error carries line and column, moves to a missing `path`, and the claim about a missing `base` becomes criterion 3. `test_readme_example_loads_and_uses_every_field` in `src/parser.rs:505` lists the fields, and `test_readme_lists_every_gateway_answer_in_check_order` in `src/parser.rs:738` lists the checks: both gain rows with criteria 6, 15 and 25. `app_router` keeps its signature - its call sites (`grep -n "app_router(" src`: `main` at `src/main.rs:344` and 15 test call sites) do not change |
| conventions | AD-001 holds: no layer is added and the new `503` is produced inside the request ID layers. AD-002 holds: every attempt carries the same headers, built once in the fixed order. AD-005 holds for the new fields. AD-007 holds: the new check states its place, after body size and before the upstream call. AD-009 holds: one upstream client per endpoint, shared by its targets, and `open_ms` names its unit. Three new decisions are written to `.specs/STATE.md` by criterion 27 |

Data: none - the gateway persists nothing; rotation, breaker states and budgets are in memory only.

The state of one target of one endpoint. An endpoint without `circuit_breaker` keeps every target in `Closed` and never counts.

```mermaid
stateDiagram-v2
    [*] --> Closed
    Closed --> Closed : success, the failure count goes back to 0
    Closed --> Closed : failure below the limit, the count grows by 1
    Closed --> Open : the failure that reaches `failures` in a row
    Open --> Open : pick before `open_ms` has passed, the target is skipped
    Open --> HalfOpen : pick after `open_ms` has passed, this request is the trial
    HalfOpen --> HalfOpen : pick while the trial is in flight, the target is skipped
    HalfOpen --> Closed : the trial succeeds
    HalfOpen --> Open : the trial fails, a new `open_ms` starts
    HalfOpen --> Open : the trial ends with no verdict, the next pick may be a trial
```

## Surface

| Route | In | Out | Status | Who |
| --- | --- | --- | --- | --- |
| `ANY /<any proxied path>` | unchanged | unchanged | adds `503` with an empty body when every target of the endpoint is ejected; `502` and `504` now describe the last attempt; the rest unchanged | anyone |

The config file is a consumed contract too:

| Config field | Where | Type | Default |
| --- | --- | --- | --- |
| `base` | endpoint | string, required unless `targets` is present | none |
| `targets` | endpoint | list of one or more URL strings, each under the rules of `base`, no string twice; required unless `base` is present | none |
| `circuit_breaker.failures` | endpoint | integer `1` to `1000`, required inside `circuit_breaker` | no breaker |
| `circuit_breaker.open_ms` | endpoint | integer `1` to `86400000`, required inside `circuit_breaker` | no breaker |
| `retries.per_request` | endpoint | integer `1` to `10`, required inside `retries` | no retry |
| `retries.budget_percent` | endpoint | integer `1` to `100`, required inside `retries` | no retry |

## Landing

| One-way door | Literal shape | Alternative rejected |
| --- | --- | --- |
| 1. New config fields that operators' files bind to, under the strict config of AD-005 | `{ "endpoints": [ { "path": "/users", "targets": ["http://users-1:8000", "http://users-2:8000"], "circuit_breaker": { "failures": 5, "open_ms": 30000 }, "retries": { "per_request": 2, "budget_percent": 20 } }, { "path": "/todos", "base": "http://todos:8000" } ] }` | `base` that takes a string or a list - one field with two types, and every reader of `base` has to branch. Targets as objects such as `{ "url": "...", "weight": 2 }` - weights are a knob the roadmap line does not name; a list of strings can grow into objects later without breaking a file. Top-level `circuit_breaker` or `retries` defaults - a knob nobody asked for. `open_seconds` - tests and short pauses need milliseconds, and the timeouts already use `_ms` (AD-009). Accepted cost, as in AD-005: an older binary does not load a config that uses these fields |
| 2. The answer when no target admits a request, and its place in the order of checks (AD-007) | `503`, empty body, no `Retry-After`, after the body size check and before any upstream call; the log line holds `"gateway.breaker":"open"` | `502` - a client cannot tell "the gateway did not try" from "the upstream failed". `503` with `Retry-After` - a second shape of `503` beside AD-009, for a header the roadmap does not name. Checking before `auth` or the rate limit - an unauthenticated caller would learn the health of an upstream |
| 3. What one attempt means to the breaker and to a retry: the rule operators, and the metrics of Milestone 4, bind to | failure: the connection could not be opened, or the attempt ended without response headers after the gateway had the whole request body, except that an attempt ended by the `total_ms` deadline is a failure only when it is the first attempt of its request. Success: response headers arrived, whatever the status. Nothing: every other end. Retried: only a retryable request (method `GET`, `HEAD`, `OPTIONS`, `TRACE`, `PUT` or `DELETE`, empty body) whose attempt ended without response headers. One state per target of an endpoint: `Closed`, `Open`, `HalfOpen` | Counting `502`, `503` and `504` from the upstream as failures - a client that can make one route of the upstream answer `503` could eject the target for everyone, and it needs a knob to choose the statuses. Buffering a body to replay it - memory per request and a size knob. `reqwest::retry` - it repeats a call to the same URL inside `send()`, so it cannot move to another target and the breaker cannot see each attempt, and its budget is a 10 s time window that a test cannot drive. `tower::retry` and `tower::balance` - features that are not enabled, built around a `Service` the handler does not have. Separate health table, breaker and balancer - three states that can disagree about one target |

- Nothing else in this change is hard to reverse

## Criteria

Each slice is built end to end and committed on its own, and at each commit the three cargo commands of criterion 28 pass. A time bound in an example, such as "between 500 ms and 1.5 s", is what the test asserts. Mock upstreams that fail do so in a way the gateway can count: `closing` means an upstream that accepts the connection, reads the request, counts it and closes without answering; `silent` means one that accepts, counts the connection and never answers. A mock that answers sends `connection: close` or counts requests, not connections.

The rotation rule, used by every slice: each endpoint remembers the target it picked last. A pick starts at the target after that one in the order of the list, the first listed target for the first pick, wraps around, and takes the first target that admits a request. A retry skips the targets its request already tried while any other target admits, and falls back to a tried one only when no other does.

### S1: An endpoint spreads its requests over several targets (P1)

An operator lists several upstream URLs for one endpoint and each takes its turn.

**Acceptance Criteria**

1. WHERE an endpoint has `targets`, the gateway SHALL send each request for that endpoint to one target chosen by the rotation rule, build the upstream URL from that target as it does from `base` today, and write that URL as `gateway.upstream_url` in the request's log line
   - `targets` A, B, C and six `GET` requests one after the other → A, B, C, A, B, C
   - two endpoints `/x` and `/y` that both list A, B → the first request to `/x` goes to A and the first request to `/y` goes to A: the rotation is per endpoint
   - a target B written with the path `/api`, `"path": "/users"`, `"strip_prefix": true`, request `/users/1?a=b` → the upstream B receives `/api/1?a=b`
2. WHERE an endpoint has `base`, the gateway SHALL treat it as a list of exactly that one target, so every config that loaded before this change loads and routes as before
   - `config.json` in the repository loads; an endpoint with `base` A and ten requests → A receives ten
   - every test that exists before this slice passes without a change, except the one named in criterion 3
3. IF an endpoint holds both `base` and `targets`, or neither THEN the gateway SHALL refuse to start with one error log line that names `endpoints[<index>]` and says the endpoint must hold exactly one of `base` and `targets`, and exit with code `1`
   - `{ "path": "/a" }` → the line holds `endpoints[0]`, `base` and `targets`, and no longer the parser's ``missing field `base` ``; `{ "path": "/a", "base": "http://a", "targets": ["http://b"] }` on endpoint 1 → the line holds `endpoints[1]`
   - a missing `path` still gives the parser's ``missing field `path` `` with line and column, which is what `test_config_with_a_missing_field_exits_with_one_error_line` asserts from now on
4. IF `targets` is empty, holds a string that breaks a rule of `base`, or holds the same string twice THEN the gateway SHALL refuse to start with one error log line that names `endpoints[<index>].targets` or `endpoints[<index>].targets[<index>]` with the cause, never holds any part of a target URL, and exit with code `1`
   - `"targets": []` → `endpoints[0].targets` must not be empty; `["http://a", "ftp://b"]` → `endpoints[0].targets[1]` with the scheme cause; `["http://a", "http://a"]` → the line names `endpoints[0].targets[0]` and `endpoints[0].targets[1]`
   - `["http://user:hunter2@host?x=1"]` → the line holds `endpoints[0].targets[0]` and does not hold `hunter2`; `"targets": "http://hunter2"` and `"targets": [5]` → the parser error without the value, as AD-005
   - `["http://a", "http://a/"]` → loads: only the same string counts as twice
5. WHERE an endpoint has no `circuit_breaker`, the gateway SHALL keep every target in the rotation whatever its attempts return
   - `targets` A (closing), B (answers `200`), four `GET` requests → `502`, `200`, `502`, `200`
6. The README SHALL document `targets` in the endpoint field table, say that an endpoint holds exactly one of `base` and `targets` and that `base` is the short form of one target, describe the rotation, use both `base` and `targets` in the full example, and hold an upgrade note that says an endpoint with neither `base` nor `targets` is now reported as `endpoints[<index>]` instead of ``missing field `base` ``
   - `test_readme_example_loads_and_uses_every_field` also lists `targets` and checks the targets it loaded

### S2: A target that keeps failing is left alone, then tried again (P1)

An endpoint with `circuit_breaker` stops sending requests to a target that fails in a row, and brings it back after one request has passed.

**Acceptance Criteria**

7. WHERE an endpoint has `circuit_breaker` with `failures` F and `open_ms` M, WHEN F attempts in a row on one target of that endpoint count as a failure THEN the gateway SHALL open that target for M ms and write one `WARN` log line `Circuit breaker opened` with `gateway.endpoint` holding the endpoint's `path` and `gateway.target` holding the position of the target in the list, `0` for `base`
   - F `3`, outcomes on one target, as a unit test with no upstream: failure, failure, success, failure, failure → still closed; one more failure → open
   - the count is per target: F `2`, one failure on A and one on B → both closed
   - `base` (closing), F `2`: two `GET` requests → `502`, `502`, and the captured logs hold one `Circuit breaker opened` line with `"gateway.target":0`
8. The gateway SHALL count an attempt as a failure when the connection to the target was refused or not opened within `connect_ms`, or when the attempt ended without response headers after the gateway had read the whole request body from the client or the request had none, except that an attempt ended by the `total_ms` deadline SHALL count as a failure only when it is the first attempt of its request; as a success when response headers arrived, whatever the status; and as nothing in every other case
   - an upstream that answers `500`, or `503`, to F `2` requests, then a third request → the upstream receives the third: a status never opens a target
   - F `2`, a refused port → `502`, `502`, then open; F `2`, a silent upstream with `response_ms` `300` → `504`, `504`, then open; the same with `total_ms` `300` and `response_ms` `5000` → open
   - a retry that runs out of `total_ms` counts as nothing: `targets` A (silent), B (answers after 250 ms), `response_ms` `300`, `total_ms` `500`, `retries` with `per_request` `1`, F `1`: `GET` → `504` with `total`, A is open and B is still closed, so the next `GET` → `200` from B and not `503`
   - requests to one route that is slower than `response_ms` do count, by Q13: F `2`, `base` whose route `/slow` answers after 600 ms and whose route `/ok` answers at once, `response_ms` `300`: two `GET /slow` → `504`, `504`, then `GET /ok` → `503`
   - F `2`, a silent upstream, two `POST` requests that send `Content-Length: 5` and `hello` → open: a body the gateway has read in full does not hide the failure
   - F `2`, a silent upstream, `response_ms` `300`, three requests from a client that sends `Content-Length: 10` and one byte → `504` each time as in Milestone 2A, and the target is still closed: the logs hold no `Circuit breaker opened` line, and a fourth request still reaches the upstream, which counts a fourth connection
   - F `1`, a request body over `max_body_bytes` sent chunked → `413`, and the next request still reaches the upstream; a client that closes its connection while the upstream is silent → the next request still reaches the upstream
9. WHILE a target is open and its `open_ms` has not passed, the gateway SHALL send it no request and SHALL rotate over the targets that admit one
   - `targets` A (closing), B, C, F `2`, no `retries`: eight `GET` requests → `502` from A, B, C, `502` from A, then B, C, B, C; A has counted exactly two requests
10. WHILE no target of an endpoint admits a request, WHEN a request for that endpoint has passed the path, method, rate limit, auth, concurrency and body size checks THEN the gateway SHALL answer `503` with an empty body and `x-request-id`, SHALL NOT contact any upstream, and SHALL write one `WARN` log line with the `trace_id`, `"http.status_code":503` and `"gateway.breaker":"open"`
    - `base` (closing), F `2`, M `60000`: `GET` three times → `502`, `502`, `503`, and the upstream has counted two requests
    - the earlier checks still win: with that target open, a request without the endpoint's `auth` header → `401`; a request with `Content-Length` above `max_body_bytes` → `413`
    - the answer keeps no slot: endpoint `max_concurrent_requests` `1`, ten such `503` answers one after the other → each is `503` with `gateway.breaker`, none is the `503` with `gateway.limit`
    - state is per endpoint: `/a` and `/b` both name the same closing URL with F `1`; one request to `/a` opens it for `/a`, and a request to `/b` still reaches the upstream and gets `502`
11. WHEN `open_ms` has passed since a target opened THEN the gateway SHALL let exactly one request through to it as a trial, in that target's turn of the rotation, and keep every other request away from it until the trial ends: a trial that counts as a success SHALL close the target with a failure count of `0` and write one `INFO` log line `Circuit breaker closed` with the same two fields; a trial that counts as a failure SHALL open it for another M ms and write `Circuit breaker opened` again; a trial that counts as nothing, or whose request is dropped, SHALL leave the target free for the next request to be the trial
    - as unit tests on explicit points in time, M `1000`, opened at `t`: a pick at `t + 999 ms` → no target; a pick at `t + 1000 ms` → the target, as the trial; a second pick while the trial is in flight → no target; the trial reports success → the next pick gets the target and a later single failure does not open it when F is `2`
    - the trial reports failure at `u` → a pick at `u + 999 ms` gets no target
    - the trial is dropped without a report → the next pick gets the target as a trial at once
    - a late answer does not count: a request picked before the target opened that reports success after it opened → the target stays open
    - through the gateway, an upstream the test can switch between closing and answering, F `2`, M `300`: `502`, `502`, `503`; the upstream is switched to answering; 400 ms later `GET` → `200`, the next `GET` → `200`, and the logs hold one `Circuit breaker opened` and one `Circuit breaker closed`
    - the same without the switch: 400 ms later `GET` → `502`, the next `GET` at once → `503`, and the logs hold two `Circuit breaker opened` lines
    - `targets` A (switched to answering after it opened), B, F `1`, M `300`: `502` from A, then B, B; 400 ms later the next request goes to A and gets `200`
12. The gateway SHALL answer `/healthz` and `/readyz` with `200` whatever the state of any target
    - `base` (closing), F `1`, one request so the target is open → `GET /readyz` and `GET /healthz` both `200`
13. WHERE an endpoint has no `circuit_breaker`, the gateway SHALL NOT open a target and SHALL NOT answer `503` for target state
    - `base` (closing) and no `circuit_breaker`: twenty `GET` requests → twenty `502`, the upstream has counted twenty, and no log line holds `gateway.breaker`
14. IF `circuit_breaker.failures` is not an integer from `1` to `1000`, or `circuit_breaker.open_ms` is not an integer from `1` to `86400000`, or either is missing THEN the gateway SHALL refuse to start with one error log line that names `endpoints[<index>].circuit_breaker.failures` or `endpoints[<index>].circuit_breaker.open_ms`, or the parser's `missing field` error, and exit with code `1`
    - `"failures": 0` → named; `"open_ms": 86400001` on endpoint 2 → `endpoints[2].circuit_breaker.open_ms`; `{ "failures": 5 }` → ``missing field `open_ms` ``; `{ "failures": 5, "open_ms": 1, "half_open": 2 }` → `unknown field`; `1` and `1000`, `1` and `86400000` → loads, and a request through an endpoint with `open_ms` `86400000` whose target opens gets `503` without a panic
15. The README SHALL document `circuit_breaker`, `circuit_breaker.failures` and `circuit_breaker.open_ms` in the endpoint field table, use them in the full example, hold a section that says what counts as a failure, as a success and as nothing, that a status from the upstream never counts, that requests in a row to one route of the upstream that is slower than `response_ms` open the target for every client of the endpoint, so `failures` and `response_ms` are chosen with the slowest route in mind, that a retry cut by `total_ms` does not count, that the breaker is the passive health check of each target, how a target comes back and that the trial is a real client request, that the state is per endpoint and is lost at a restart, and that `/readyz` does not reflect it; and the table of gateway answers SHALL list the check `target selection` with `503` after `body size` and before `upstream`
    - `test_readme_example_loads_and_uses_every_field` also lists `circuit_breaker`, `failures` and `open_ms`; `test_readme_lists_every_gateway_answer_in_check_order` expects the row `target selection`, `503` between `body size` and the two `upstream` rows

### S3: A request that is safe to repeat gets a second call (P1)

An endpoint with `retries` repeats an idempotent request without a body when an attempt ends with no answer, on another target when there is one, inside the total timeout and inside a budget.

**Acceptance Criteria**

16. WHERE an endpoint has `retries` with `per_request` N, IF an attempt of a retryable request ends without response headers, fewer than N retries were made for this request, the deadline of criterion 19 has not passed, a target admits a request and the budget of criterion 20 holds a retry THEN the gateway SHALL make another attempt and write one `WARN` log line `Retrying upstream call` with the `trace_id`, `gateway.attempt` holding the number of the attempt that failed, counted from `1`, and `gateway.upstream_url` of that attempt; otherwise it SHALL answer as it does today for the attempt that just ended
    - `targets` A (closing), B (answers), N `1`: `GET` → `200`, A counted one request, B counted one, and the logs hold one `Retrying upstream call` line with `"gateway.attempt":1`
    - `base` (closing), N `2`: `GET` → `502` and the upstream counted exactly three requests; with a refused port → `502`; with a silent upstream and `response_ms` `200`, `total_ms` `5000` → `504`
    - an answer ends the retries: an upstream that answers `503`, or `500`, N `2` → the client gets that status and body, and the upstream counted one request
17. The gateway SHALL treat a request as retryable only when its method is `GET`, `HEAD`, `OPTIONS`, `TRACE`, `PUT` or `DELETE` and its body is empty when the request arrives, which is a request without a body or with `Content-Length: 0`, and SHALL make exactly one attempt for every other request
    - `base` (closing), N `2`: `POST` without a body → one request counted, `502`; `PATCH` → one; `PUT` with `Content-Length: 5` and `hello` → one, and the upstream never receives `hello` twice; `PUT` with `Transfer-Encoding: chunked` and only the last chunk → one; `GET` with `Content-Length: 5` → one
    - `PUT` with `Content-Length: 0` → three; `DELETE` without a body → three; `HEAD` → three
18. WHEN the gateway retries THEN the next attempt SHALL go to the target the rotation rule gives: a target this request has not tried while one admits a request, else a target it already tried, and when no target admits a request no retry is made and the answer is the one of the last attempt
    - `targets` A, B (both closing), C (answers), N `2` → A, B, C each counted one, `200`
    - `targets` A (closing), B (answers), N `3` → two calls in all, `200`
    - `base` (closing), N `2`, `circuit_breaker` with F `1` → one call, `502`, not `503`: the first failure opened the only target, so no retry was possible; the next request → `503`
    - failed attempts feed the breaker: `targets` A (closing), B (answers), N `1`, F `2`: three `GET` requests → `200` each, A counted exactly two requests, and the third request wrote no `Retrying upstream call` line
19. The gateway SHALL count `total_ms` once per client request, from the start of the first attempt to the last byte of the response body, SHALL apply `connect_ms` and `response_ms` to each attempt anew, and IF `total_ms` has passed THEN it SHALL start no attempt and answer `504` with `"gateway.timeout":"total"`
    - `base` (silent), `response_ms` `300`, `total_ms` `500`, N `5`, `budget_percent` `100`: `GET` → `504` between 500 ms and 1.5 s, the final log line says `total`, and the upstream counted two connections
    - `base` (silent), `response_ms` `200`, `total_ms` `5000`, N `1`: `GET` → `504` between 400 ms and 2 s, the final log line says `response`, two connections
    - the body of a retried request is still cut at the first deadline: `targets` A (silent), B (sends its headers, the chunk `hello` and then nothing), `response_ms` `300`, `total_ms` `1000`, N `1` → a raw client reads `HTTP/1.1 200`, `hello` and end of stream between 1 s and 2.5 s after it sent the request, and never the final `0\r\n\r\n`
20. The gateway SHALL keep one retry budget per endpoint with `retries` and `budget_percent` P: the budget holds at most `10` retries and starts with `10`; each request that reaches target selection adds P hundredths of a retry; each retry takes one; and IF the budget holds less than one retry THEN the gateway SHALL NOT retry
    - as a unit test, P `20`, one hundred requests that each ask for one retry → the retries are granted to requests 1 to 12 and to requests 16, 21, 26 and so on up to 96, which is 29 retries
    - P `100`, thirty requests that each ask for one retry → 30 granted; P `1`, fifteen requests → 10 granted, to requests 1 to 10
    - through the gateway, `base` (closing), N `1`, P `1`, fifteen `GET` requests one after the other → fifteen `502` and the upstream counted exactly 25 requests
    - one request can take several: N `3`, P `1`, `base` (closing): the first `GET` → four requests counted; after the third such `GET` twelve are counted, and the fourth `GET` adds two, its first attempt and the one retry the budget still holds
    - the budget is per endpoint: `/a` with an empty budget and `/b` with the same closing upstream and its own `retries` → a `GET` on `/b` is still retried
21. The gateway SHALL take the rate limit token and the concurrency slots of a request once, before its first attempt, hold the slots until the response body of its last attempt ends, send the same request headers, `x-request-id` included, on every attempt, and write one final log line for the request
    - `rate_limit` with `requests` `1` and `targets` A (closing), B (answers), N `1`: one `GET` → `200`, not `429`
    - endpoint `max_concurrent_requests` `1`, the same targets: five `GET` requests one after the other → five `200`
    - A (closing) and B (echoes its request headers): the `x-request-id` A read equals the one B read and the one the client gets
22. The gateway SHALL NOT repeat an attempt after response headers arrived, also when the response body fails afterwards
    - an upstream that sends its headers and half of its body and then closes, N `2`, `GET` → the upstream counted one request
23. IF `retries.per_request` is not an integer from `1` to `10`, or `retries.budget_percent` is not an integer from `1` to `100`, or either is missing THEN the gateway SHALL refuse to start with one error log line that names `endpoints[<index>].retries.per_request` or `endpoints[<index>].retries.budget_percent`, or the parser's `missing field` error, and exit with code `1`
    - `"per_request": 0` → named; `"per_request": 11` → named; `"budget_percent": 101` on endpoint 1 → `endpoints[1].retries.budget_percent`; `{ "per_request": 2 }` → ``missing field `budget_percent` ``; `{ "per_request": 2, "budget_percent": 20, "backoff_ms": 5 }` → `unknown field`
24. WHERE an endpoint has no `retries`, the gateway SHALL make exactly one upstream call per request
    - `targets` A (closing), B (answers), no `retries`: `GET` → `502`, A counted one and B counted none
25. The README SHALL document `retries`, `retries.per_request` and `retries.budget_percent` in the endpoint field table, use them in the full example, and hold a section that says which requests are retried and that a request with a body never is, which attempts are retried and that an answered status never is, that a retry prefers a target not yet tried, that all attempts share `total_ms` while `connect_ms` and `response_ms` apply to each, how the budget works with its size of `10`, that a retried request takes one rate limit token and one slot, and that `retries` works best with `circuit_breaker`, which takes a dead target out so that later requests need no retry; and the upgrade note SHALL say that a config without the new fields behaves as before and that a `503` can now also come from the circuit breaker of an endpoint that has one
    - `test_readme_example_loads_and_uses_every_field` also lists `retries`, `per_request` and `budget_percent`

29. The gateway SHALL build every upstream client with `.retry(reqwest::retry::never())`, so that one attempt is one upstream call for every method and every body, also over HTTP/2. This criterion was added by the break round and keeps its number out of order so that no other number moves
    - the one function that builds the client for `app_router`, with HTTP/2 prior knowledge added by the test, against a mock that speaks HTTP/2 and refuses every stream with `REFUSED_STREAM`: one `GET` without a body → the mock counted one stream; one `POST` without a body → one stream
    - `grep -n "reqwest::Client::builder\|Client::new" src` shows no client built outside that function

### S4: The documents and the decisions are current (P2)

A reader of the roadmap and the decisions log finds what the gateway now does.

**Acceptance Criteria**

26. The file `ROADMAP.md` SHALL show every Milestone 2 item ticked, and its Current State list SHALL name the targets with their round-robin rotation, the circuit breaker with its `503` and its trial request, and the retries with the retryable rule and the budget
27. The file `.specs/STATE.md` SHALL hold three new `active` rows dated the day they are written: AD-010, the upstream of an endpoint is a list of targets, `base` is the short form of one, an endpoint holds exactly one of the two, the rotation is round robin per endpoint, the targets of an endpoint share its client and its timeouts, and a config error never holds a target URL; AD-011, each target of an endpoint has one state, `Closed`, `Open` or `HalfOpen`, which is at once the circuit breaker, the passive health check and what the rotation reads, an attempt counts as a failure, a success or nothing by the rule of Landing door 3, a status from the upstream never counts, no target left answers `503` with an empty body after the body size check and before the upstream call, `/healthz` and `/readyz` do not read it, and a later feature that judges a target, such as an active health check, drives this state instead of adding a second one; AD-012, the gateway retries only a request with an idempotent method and an empty body, only an attempt that ended without response headers, inside one `total_ms` per client request and inside a per-endpoint budget, it never buffers a request body, every upstream client is built with the retry of `reqwest` turned off so the gateway's attempts are the only repeats, and `circuit_breaker` and `retries` are off unless an endpoint names them
28. The commands `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings` and `cargo +1.92.0 test` SHALL pass at every slice commit, `grep -rnE '^\s*//' src tests` SHALL print nothing, and `git diff development -- Cargo.toml Cargo.lock` SHALL show no new dependency

## Out of scope

| Excluded | Why |
| --- | --- |
| Counting `502`, `503` or `504` from the upstream as a failure, or retrying them | see Landing door 3: a client could eject a target through one bad route, and it needs a knob for the statuses. A response is always relayed |
| Retrying a request with a body, by buffering it or by replaying it after a connect failure | memory per request and a size knob; the roadmap line says idempotent requests, and a body the gateway streamed is gone |
| Retrying `POST` or `PATCH` after a failure that happened before the request was sent | the roadmap line says idempotent requests |
| A delay or a backoff between attempts | a new knob and a timer; the budget and `per_request` bound the extra load, and `total_ms` bounds the time |
| Weights, least-connections, random or sticky balancing | the roadmap line says load balancing; round robin is the smallest rule that spreads load |
| Active health checks, that is requests the gateway sends on its own | the roadmap line says passive; AD-011 says where they would plug in |
| A breaker that opens on a failure rate or on latency | consecutive failures need no time window and no second knob |
| Breaker state shared between endpoints that name the same URL, between gateway processes, or kept across a restart | per endpoint keeps one endpoint's trouble away from another, and the gateway has no store |
| `Retry-After` on the breaker's `503` | AD-009 gives `503` no `Retry-After`, and the roadmap names the header for `429` only |
| `/readyz` that fails when targets are open | an orchestrator would take every gateway replica out for one upstream that is down; see Q10 |
| A timeout, a client or a limit per target | AD-009 keeps them per endpoint; the targets of an endpoint are copies of one service |
| Top-level defaults for `circuit_breaker` or `retries`, or a size knob for the budget | knobs the roadmap lines do not name; the budget size is the constant `10` |
| Metrics for retries, openings and target state | Milestone 4; the log lines carry `gateway.breaker`, `gateway.attempt`, `gateway.endpoint` and `gateway.target` until then |
| Hiding a credential inside a target URL from the request log field `gateway.upstream_url` | that field exists today for `base`; Milestone 3 owns secrets in logs. The new breaker lines name a target by its position, not its URL |
| Service discovery, DNS re-resolution per target | out of scope for v0.0.1 in `ROADMAP.md` |

## Assumptions

| Assumption | Chosen default | Rationale | Confirmed? |
| --- | --- | --- | --- |
| How several targets are written | `targets`, a list of URL strings, on the endpoint; exactly one of `base` and `targets`; `base` means one target | existing configs load unchanged, one type per field, and a list of strings can grow into objects later | y |
| Balancing rule | round robin per endpoint, starting at the first listed target, over the targets that admit a request | the smallest rule that spreads load, and tests can predict it | y |
| Breaker default | off; an endpoint opts in with `circuit_breaker` holding `failures` and `open_ms`, both required; without it no target is ever opened | a deployment that did not ask must not start to answer `503`, the same rule Milestone 2A used for limits | y |
| Passive health check | it is the breaker: the same per-target state, fed by the outcome of real attempts | the orchestrating request asks for one state machine, and two would disagree | y |
| What counts as a failure | the connection could not be opened, or no response headers after the gateway had the whole request body; headers are a success whatever the status; the rest counts as nothing | what nginx counts by default; a status is the upstream's own answer, and a client must not be able to eject a target with an upload it never finishes | y |
| A total timeout in a late attempt | an attempt ended by the `total_ms` deadline counts as a failure only when it is the first attempt of its request; on a retry it counts as nothing | a retry may start with almost no time left, and a target that was about to answer must not be opened for it; the first attempt had the whole `total_ms` | y |
| A route slower than `response_ms` | its timeouts count as failures, so `failures` such requests in a row open the target for every client of the endpoint; the README warns about it | a hung upstream is the case a breaker exists for, the breaker is opt-in, and the operator picks `failures` | y |
| The retry `reqwest` makes by itself | turned off on every upstream client | it repeated a `POST` without a body and hid calls from the budget, the breaker and the log | y |
| Breaker scope | one state per target of one endpoint; two endpoints that name the same URL do not share it | one endpoint's trouble stays its own, and no global table is needed | y |
| No target admits a request | `503`, empty body, no `Retry-After`, after the body size check and before the upstream call | the gateway did not try, which `502` would hide; AD-009 gives `503` its shape | y |
| How a target comes back | after `open_ms` one real request is the trial; success closes, failure opens again, no verdict frees the trial | one trial protects a target that is coming back, and no request is invented by the gateway | y |
| Retry default | off; an endpoint opts in with `retries` holding `per_request` and `budget_percent`, both required | a deployment that did not ask must not send more upstream calls than requests | y |
| Which requests are retried | method `GET`, `HEAD`, `OPTIONS`, `TRACE`, `PUT` or `DELETE` with an empty body on arrival; a chunked request counts as having a body | the idempotent methods of RFC 9110 section 9.2.2; a streamed body cannot be replayed, and `is_end_stream` is `false` for every chunked request | y |
| Which attempts are retried | any attempt that ended without response headers: refused, closed, `connect_ms`, `response_ms` | the request is safe to repeat by its method, so the kind of failure does not matter; a response is never thrown away | y |
| Retry budget | per endpoint, at most `10` retries held, starts full, each request adds `budget_percent` hundredths, each retry takes one, no clock | a token budget is exact in a test and needs one knob; `10` lets a quiet endpoint retry at all | y |
| Retry timing and target | at once, on a target not yet tried when one admits; all attempts inside one `total_ms`; `connect_ms` and `response_ms` per attempt | Milestone 2A left `total_ms` as the budget of the whole request; a backoff is a new knob | y |
| `/readyz` | unchanged: `200` while the gateway serves | a readiness that follows one upstream removes every replica at once | y |
| Log fields | `gateway.breaker` on the `503`; `gateway.endpoint` and `gateway.target` (position) on the open and close lines; `gateway.attempt` and `gateway.upstream_url` on the retry line | an operator can tell the two `503` apart and follow a target, and a position holds no credential | y |
| Must never list | the eighteen rows above | drawn from the three roadmap items, the orchestrating request and AD-001 to AD-009 | y |
| Dependencies | none added: hand-written rotation, breaker state and budget; `reqwest::retry` and the `tower` retry and balance features are not used | the orchestrating request prefers small hand-written pieces, and Landing door 3 says why the library pieces do not fit | y |
| Delivery | this branch, `feat/milestone-2b-upstream-resilience`, stacked on the Milestone 2A branch; one commit per slice; each slice updates the README for its own fields | the slices share `proxy_handler`, `app_router` and `src/parser.rs`; AD-005 ties a field to its README entry | y |

**Open questions:** none - all resolved or logged above.

## Answers

The user was not available for questions during planning. Their standing instruction is quoted on each line, and each question records the recommended option, which that instruction selects.

- Q1 how several targets are written and balanced. Options: A, a `targets` list of URL strings beside `base`, exactly one of the two, round robin (recommended); B, `base` takes a string or a list; C, a list of objects with weights. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 1, 2, 3, 4 / Assumptions / AD-010
- Q2 whether the circuit breaker is on for every endpoint. Options: A, off unless the endpoint has `circuit_breaker` with `failures` and `open_ms`, one state per target of an endpoint, and that state is also the passive health check (recommended); B, on everywhere with built-in values and an upgrade note. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 5, 7, 13, 14 / Assumptions / AD-011
- Q3 what counts as a failure of a target. Options: A, no connection, or no response headers once the gateway had the whole request body; a status never counts (recommended); B, also `502`, `503` and `504` from the upstream. Reply: "Start working on it and follow all the recommended." - option A taken - criterion 8 / Assumptions / Out of scope
- Q4 what a client gets when no target is left. Options: A, `503` with an empty body and no `Retry-After`, after the body size check (recommended); B, `502`; C, `503` with `Retry-After`. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 9, 10 / Assumptions / Out of scope
- Q5 how an open target comes back. Options: A, after `open_ms` one real request is the trial, success closes and failure opens again (recommended); B, all traffic returns after `open_ms`. Reply: "Start working on it and follow all the recommended." - option A taken - criterion 11 / Assumptions
- Q6 whether retries are on for every endpoint. Options: A, off unless the endpoint has `retries` with `per_request` and `budget_percent` (recommended); B, one retry at 20 percent everywhere. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 16, 23, 24 / Assumptions
- Q7 which requests and which attempts are retried. Options: A, an idempotent method with an empty body, after any attempt that ended without response headers; a request with a body is never retried (recommended); B, buffer bodies up to a size so they can be replayed; C, also retry any method after a connect failure. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 16, 17, 22 / Assumptions / Out of scope
- Q8 what the retry budget is. Options: A, a per-endpoint token budget of at most `10` retries that each request refills by `budget_percent` hundredths (recommended); B, a share of the requests of the last ten seconds. Reply: "Start working on it and follow all the recommended." - option A taken - criterion 20 / Assumptions
- Q9 when and where a retry goes. Options: A, at once, to a target not yet tried when one admits, all attempts inside one `total_ms`, one rate limit token and one slot per client request (recommended); B, after a backoff with jitter. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 18, 19, 21 / Assumptions / Out of scope
- Q10 whether `/readyz` follows target state. Options: A, no, it stays `200` while the gateway serves (recommended); B, `503` when every target of an endpoint is open. Reply: "Start working on it and follow all the recommended." - option A taken - criterion 12 / Assumptions / Out of scope
- Q11 what must never happen, with the eighteen rows of Must never as the recommended list. Reply: "Start working on it and follow all the recommended." - that list taken - criteria 2, 4, 6, 8, 10, 11, 12, 13, 14, 15, 16, 17, 19, 20, 21, 23, 24, 25, 29 / Assumptions
- Q12 housekeeping. Options: A, no new dependency, this branch, one commit per slice, README updated in each slice, three decisions written to `.specs/STATE.md`, and the retry `reqwest` makes by itself turned off (recommended). Reply: "Start working on it and follow all the recommended." - option A taken - criteria 6, 15, 25, 26, 27, 28, 29 / Assumptions
- Q13 whether a timeout on a route that is slower than `response_ms` counts as a failure, asked after the break round showed that F such requests in a row open the target for every client. Options: A, keep counting `response_ms` timeouts, narrow the Must never row to what a client does on its own connection, and warn in the README section of criterion 15 (recommended: a hung upstream is the case a breaker exists for, the breaker is opt-in, and the operator picks `failures`); B, count only connection failures. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 8, 15 / Assumptions

## Differences from the source

None - the product matches the source

## Sources

- `ROADMAP.md`, section "Milestone 2: Resilience", items 6 to 8 - binding - the three unchecked items this plan delivers
- `AGENTS.md` - binding - no code comments, Plain English, branch naming
- `.specs/STATE.md` AD-001 to AD-009 - binding - request ID layers, header order, startup failure shape, strict config, gateway routes, order of checks, the shape of `503` and `504`, one client per endpoint, units in duration names
- `.specs/features/milestone-2a-resilience/plan.md`, Out of scope row "Retries, circuit breaker, multiple targets per endpoint, passive health checks" - binding - `total_ms` is the budget of the whole request, `response_ms` is a wait per call, and `/readyz` is the route that could change
- The orchestrating request for this plan - binding - smallest design, no new dependency, no knob beyond the roadmap lines, a streamed body is never replayed, retries stay inside the total timeout and prefer another target, breaker, passive health and balancing are one state machine, library behavior verified against `Cargo.lock`, `cargo +1.92.0` for every cargo command
- RFC 9110 sections 9.2.2 and 15.6.4 - binding - which methods are idempotent, and `503`
