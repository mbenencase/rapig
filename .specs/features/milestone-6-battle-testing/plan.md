# Milestone 6 Battle Testing

**Approved**: 2026-12-13 - user: "Start working on it and follow all the recommended."
**Settled mid-build:** none
**Review:** sent at 04a0361 - reviewed: items 1, 2 and 4 are built and the page is honest, but 3 findings, and the cause of both soak failures is found - F1 (high) over HTTP/2 the relayed upstream header values (`src/main.rs:1893`) are slices of the upstream read buffer, and the header table of each client connection keeps about 26 of them, so a connection that downloads holds about 10.5 MB until it closes: the TLS soak fails for this and not for a missing HTTP/2 setting, as the page and issue 6 say; copying the values brought the heap in use of the TLS mix from 650 MB to 41 MB. F2 (medium) the plain soak fails on memory that glibc keeps in its arenas while the heap in use is level at 23 MB; with `MALLOC_ARENA_MAX=1` the same 900 s run passes, so the 24 hour run can fail without a leak. F3 (low) `scripts/sustained-run.sh` leaves its container when `SIGTERM` or `SIGHUP` reaches the script alone during `docker run` (`:51`, `:54`, `:69`). Held under probes: 105 redirect cases, the cut body, the client that leaves, retries and the breaker, the load test run again in the same range, the page against the raw files, the roadmap. The suite passed 8 plain and 3 single thread runs and failed 9 of 9 under CPU load. See `review.md`
**Fix pass:** done - F1 fixed at `816ce55`: relayed response header values are copied out of the upstream read buffer, with a regression test over one HTTP/2 connection; F3 fixed: `scripts/sustained-run.sh` traps INT, TERM and HUP before `docker build` and the sampler stops its sleep; F2 not adopted: `MALLOC_ARENA_MAX=2` passed a 600 s soak but cut the `plain` closed loop from 61100 to 51700 requests per second, so the image and scripts are unchanged and the choice is issue 5 for the owner; four tests made to hold under 40 busy loops; the page and issues corrected; the load report replaced by the run of `816ce55`; after the fix the 600 s TLS soak passed and is published, the 1800 s plain soak still failed on memory the allocator keeps and is not published
**Break the plan:** round 1 - critical: 0, high: 4 - no critical finding. H1 the known limit about a request that meets a closing upstream connection was wrong: `TargetSet::pick` falls back to a target the request already tried (`src/main.rs:460-464`, README "Retries"), so `retries` on an endpoint with one target already answers an idempotent request without a body with `200` on a new connection, as the round probed; criterion 16 gains that case, and criterion 17, criterion 42, Q4, the Problem, the External behavior row and the Out of scope row now say that the limit is an endpoint without `retries` and every request with a body, and no longer say that a retry on the same target would change AD-012. The round also found that the `502` dates from the first commit and that `.retry(never())` of Milestone 2B removed no protection. H2 two configs could not load, because `rate_limit` holds `requests` from 1 to 1000000 and `per_seconds`: the `guarded` row is now 1000000 requests per 1 second and `limited` is 5 per 1 second, and every config of the plan was loaded by the scratch gateway (new External behavior row). H3 the example of criterion 32 contradicted its rule: 20000 to 23000 kB passes and 20000 to 24200 kB fails, and the script and its test run under `mawk`. H4 a report would have named the commit before the scripts and a dirty tree: S3 and S4 are now two commits each, the scripts first, then the runs on that commit with a clean tree, then the page; the scripts exit `1` on a dirty tree (criteria 21, 28, 29, 36). Notes folded in: following a redirect also sent the client's headers to the second host, which the round probed with `x-api-key` (Problem, Must never, criteria 10 and 46); the raw upstreams reset with `TcpStream::set_zero_linger`, because `set_linger` is deprecated in `tokio` 1.54.2 and fails `-D warnings` (criterion 7). Checked and held: latency only from open loop rows without a dropped iteration, an answer other than `200` fails the run, the CPU lists are whole cores, the leak rule of the soak as stated, and no path ticks a roadmap box without evidence

## Problem

The five items of ROADMAP Milestone 6 are unchecked, and `main` and `v0.0.1` wait for them. The gateway has about 364 tests, yet nobody can say today how it behaves under load, over hours, or in front of an upstream that misbehaves.

- The roadmap line about integration tests is stale ("There is one handler test today"), but the audit of 2026-12-13 found real gaps. Every check of the proxy path is proven in process; through the real binary only header auth, JWT auth, `404` and a refused connection are. Longest prefix routing is proven only by a unit test of `match_endpoint`, with no request. `strip_prefix`, the three timeouts, `405`, `413`, `429` and the `503` of a full limit are never asserted through the binary, and every binary test sends `Connection: close`, so a client connection that carries several requests is never exercised end to end.
- No throughput or latency number exists. An operator cannot size the gateway, and nobody knows what it adds on top of the upstream.
- No run longer than a test exists. Resident memory was read once, by hand, during the Milestone 5 review (level between 2000 and 4000 reloads); file descriptors are counted only around reloads (`test_many_reloads_leak_no_file_descriptor`); memory, threads and upstream connections are never sampled under traffic.
- The failure tests cover a late answer, a silent upstream, a clean close before the headers and a refused connection. Nothing covers a reset before the headers, half a header, bytes that are not HTTP, a response cut in the middle of its body, an upstream that closes a keep-alive connection between two requests, a reset during an upload, or an answer that arrives before the request body was read. Every mock upstream of the tests sends `Connection: close`, so the connection pool the gateway runs on in production is exercised by one reload test only.
- Three probes made for this plan on 2026-12-13, with the release build of `c792cfa`, already found behavior nobody chose:
  - The gateway follows upstream redirects by itself. A `POST` answered `301` or `302`, and any request answered `303`, makes the gateway send a second request, a `GET` to the `Location`, and hand the client that second answer with `200`. A `GET` answered `301`, `302`, `307` or `308` is relayed untouched. The upstream is called twice, the client never sees the redirect, and the `Location` may name any host, which then receives the client's request headers: the break round saw `x-api-key` arrive there, because the client library removes only `Authorization` and `Cookie`.
  - A response that the upstream cuts in the middle of its body reaches the client as `200` and a broken body, and the gateway writes no log line and counts nothing (`src/main.rs:1910-1920` logs only a timeout). The Milestone 2A review left this as a note.
  - A request that reaches a pooled connection at the moment the upstream closes it gets `502`, for a `GET` as for a `POST`, on an endpoint without `retries`; with `retries` the `GET` is sent again on a new connection and answered, and a request with a body is never sent twice, so it still gets `502`. An upstream whose keep-alive time is shorter than the 90 seconds the pool keeps an idle connection will produce such answers now and then. The answer is as old as the first commit; no milestone made it worse.
- The gateway has never run in front of a real service for longer than a review probe.

The evidence is the code, the test audit, the three probes and the five unchecked lines in `ROADMAP.md`; no incident report exists.

When this ships: a reader finds, in one page of the repository, throughput and latency numbers that were measured on a named machine with committed scripts and can be measured again with one command; the result of a soak of a stated length with what was sampled and the rule it passed; and a runbook for the sustained run with the place its result is recorded. An operator's upstream that redirects, resets, stalls or goes away gets an answer, a log line and a metric that tests pin, and leaves no slot, gauge, task or connection behind. And the roadmap says plainly which of the five items are done and which wait for a run only the owner can make.

## Must never

| Must never | Mechanism | Criterion |
| --- | --- | --- |
| A number is published that was not measured by the committed scripts on the machine named beside it, or a failed run is published as a result | the load and soak scripts write their report only when every acceptance check passed and exit `1` otherwise; the report carries machine, commit, build profile, tool versions, configs, duration and date, written by the script, which refuses to run on a tree with uncommitted changes, so the commit it names is the code that ran; the page of results holds the report verbatim and a test refuses a page with a placeholder or without those fields | 21, 26, 28, 35, 43 |
| ROADMAP item 3 (soak) or item 5 (sustained run) is ticked by an agent, `main` is created, or `v0.0.1` is tagged | the roadmap test asserts that both items stay `- [ ]`; the plan holds no step that creates a branch or a tag | 44 |
| A request body, or a request that is not idempotent, reaches an upstream twice (AD-012) | the upstream client follows no redirect, and the gateway's own retry rules are unchanged; the failure tests count the upstream's sightings of each request | 10, 16 |
| The gateway follows a redirect to a host the operator did not configure, or sends a client's headers, an API key among them, to such a host | every upstream client is built by `upstream_client` with `redirect(Policy::none())`; the test's second listener receives no connection | 10 |
| A failed or cut upstream call leaves a concurrency slot taken, the in-flight gauge above zero, a task alive or a breaker trial held | the slot, gauge and trial are values dropped with the request or its response body, on every path; a storm test reads the gauge, the slots and the count of alive tasks afterwards | 11, 12, 19 |
| A client that goes away is counted as an upstream failure | the body failure is counted only where the upstream body stream returns an error, which a dropped response never does | 13 |
| A load, soak or sustained-run script leaves a gateway, an upstream, a load generator or a container running, or files outside its output directory | each script installs an `EXIT` trap that stops by process ID or container name what it started and removes its temporary directory | 27, 37, 40 |
| A long-running script runs in `cargo test` or in CI | no test starts `k6`, the scripts or Docker; the workflow files are not changed; a structure test asserts that no workflow names the scripts | 30, 45 |
| A battle script binds a public address, or sends traffic to a host other than this machine | every address the load and soak scripts use is `127.0.0.1` with a port taken from arguments or defaults | 27, 37 |
| A log line written by a new code path holds a secret, a query string or user information (AD-014) | the new line holds the request ID, the trace ID and the error text through `without_url()` only | 12 |
| A fix made in this milestone changes an answer, a log line or a metric that an existing test pins, without the test's claim changing with it | a test changes only together with the criterion that names the new behavior (criteria 10 and 12); every other existing test passes untouched | 10, 12, 45 |

## External behavior

No third-party system is written to: nothing is pushed, no image is published and no request leaves this machine. The rows below are library, tool and platform behavior the plan relies on. `sandbox` rows were run on 2026-12-13 under `/tmp/claude-1001/s/310945027494/scratchpad`: a copy of `HEAD` (`c792cfa`) in `m6repo`, built with `cargo +1.92.0 build --release --locked`, and probe files in `probe`. The scratch directory may be gone when the build starts; each row says what was run so the builder can run it again. The numbers in these rows are planner probes of 4 to 8 seconds; they show that the tools work and are never published.

| Behavior relied on | Verified by | Evidence |
| --- | --- | --- |
| `k6` v2.0.0 (`/usr/bin/k6`, go1.26.3) sends HTTP/1.1 over keep-alive connections, runs a closed loop with a fixed number of virtual users and an open loop at a fixed arrival rate (`constant-arrival-rate`, which counts `dropped_iterations` when the rate is not held), reports `med`, `p(90)`, `p(99)`, `p(99.9)` and `max` with `summaryTrendStats`, and writes a JSON summary with `--summary-export` | sandbox | 2026-12-13: `closed.js` with 64 users for 8 s and `rate.js` at 5000 per second for 8 s against the gateway; the summary JSON held `http_reqs.rate`, `http_req_duration` with the five statistics and `http_req_failed.value`; the fixed rate run made 40001 requests, 4999 per second, with no dropped iteration |
| Over TLS `k6` speaks HTTP/2 by default, and HTTP/1.1 with `GODEBUG=http2client=0`; `insecureSkipTLSVerify` accepts the test certificate of `tests/fixtures/` | sandbox | 2026-12-13: a counter on `response.proto` against the gateway with `--tls-cert tests/fixtures/tls-cert.pem`: every request `HTTP/2.0` without the variable, every request `HTTP/1.1` with it, no failed request in either |
| `k6` pinned to the 8 efficiency cores is not the bottleneck for the small request: it drives the upstream alone harder than the gateway | sandbox | 2026-12-13, 64 users, 8 s, `taskset -c 12-19 k6`: the example upstream alone on CPUs 8-11 answered more requests per second than the same upstream behind the gateway on CPUs 0-7, with no failed request in either run. The load script checks the same thing at every run (criterion 26) |
| A server written with the `axum` this crate already depends on, built as a Cargo example, is an upstream that answers a small body and a body of a requested size with no new dependency | sandbox | 2026-12-13: `examples/bench_upstream.rs` of 12 lines in the scratch copy, `cargo +1.92.0 build --release --locked --example bench_upstream` in 10 s, a 3.1 MB binary; `GET /bytes/1048576` returned 1048576 bytes |
| `tokio` sizes its worker threads from the CPUs the process may run on, so `taskset` also sets the gateway's thread count | sandbox | 2026-12-13: the gateway under `taskset -c 0-7` showed `Threads: 10` in `/proc/<pid>/status` on this 20 CPU machine |
| This machine: Intel Core i5-13500T, 6 performance cores with two threads each (CPUs 0-11) and 8 efficiency cores (CPUs 12-19), 15 GiB of memory, Linux 6.8.0-149, frequency governor `powersave`, `ulimit -n` 1048576, Docker 29.5.2, `ab` 2.3, `jq`, `ss`, `taskset` and `curl` present, `shellcheck` absent | sandbox | 2026-12-13: `lscpu`, `/sys/devices/cpu_core/cpus`, `/sys/devices/cpu_atom/cpus`, `free -g`, `scaling_governor`, `which` |
| The image `rhysd/actionlint:1.7.12`, which `scripts/check-workflows.sh` already uses, holds `shellcheck` 0.11.0 | sandbox | 2026-12-13: `docker run --rm --entrypoint shellcheck rhysd/actionlint:1.7.12 --version` |
| The upstream client of `reqwest` 0.13.4 follows a redirect whenever it needs no copy of the request body: a `POST` answered `301` or `302` and any request answered `303` are sent again as `GET` to the `Location`; `301`, `302`, `307` and `308` for a `GET`, and `307` and `308` for a `POST`, are relayed, because the gateway's body is a stream that cannot be copied | sandbox | 2026-12-13: a raw upstream answering `/f/r<code>` with `Location: /f/landed`; through the gateway, `curl` got `landed` with `200` for `POST` on `301`, `302` and `303` and for `GET` on `303`, and the status with its `Location` in every other case |
| Following a redirect sends the client's request headers to the second host, without `Authorization` and `Cookie` only | sandbox | 2026-12-13, break round: a `POST` answered `302` to a second listener; that listener received `x-api-key: s3cret` |
| `tokio` 1.54.2, the version in `Cargo.lock`, deprecates `TcpStream::set_linger` and offers `TcpStream::set_zero_linger`, which makes a close send `RST` | doc | `tokio-1.54.2/src/net/tcp/stream.rs:1334` (`#[deprecated]` on `set_linger`) and `:1368` (`pub fn set_zero_linger(&self) -> io::Result<()>`); the break round saw `-D warnings` fail on `set_linger` |
| Every config this plan describes loads: `rate_limit` holds `requests` from 1 to 1000000 and `per_seconds` from 1 to 86400, `timeouts` may hold any of its three fields, and `max_concurrent_requests` goes up to 1000000 | sandbox | 2026-12-13, after the break round: the scratch gateway wrote its listening line for a load config (plain and `guarded` endpoints, `max_body_bytes` 2097152), a soak config (the eight endpoints of criterion 33 with `/toggle`) and a config with the endpoints of criteria 1 to 4, 7 and 16; `src/parser.rs:167-173` holds the bounds |
| `/usr/bin/awk` on this machine is `mawk`, which has no `asort` | sandbox | 2026-12-13, break round |
| `reqwest::redirect::Policy::none()` exists and the exporter client already uses it (AD-022) | test | `test_a_failed_call_drops_its_batch_and_follows_no_redirect` in `src/tests/observability.rs` |
| An upstream that resets before any response byte, sends half a status line and resets, or sends bytes that are not HTTP gives `502` with the `Upstream request failed` line and `error="failed"`; a name that does not resolve gives `502` with `error="connect"`; the in-flight gauge reads `0` afterwards | sandbox | 2026-12-13: the raw upstream `up.py` with one mode per path; `/metrics` showed `rapig_upstream_errors_total{endpoint="/f",error="failed"} 5`, `{endpoint="/dns",error="connect"} 1` and both gauges at `0` |
| A response cut after its headers reaches the client as the upstream status and a body that ends in an error, and the gateway writes nothing | sandbox | 2026-12-13: `content-length: 100`, 4 bytes, then a reset: `curl` printed `half`, status `200`, exit code `18`; the gateway log held no line for the request beyond the `INFO` line of the `200` |
| An upstream that answers `403` with `Connection: close` before it read a 3 MB upload has its `403` relayed; an upstream that resets during that upload gives `502` | sandbox | 2026-12-13: the same probe, `curl --data-binary @big.bin` |
| The connection pool reuses a keep-alive connection, opens a new one once it has seen the upstream close an idle one, and fails the request with `502` when the upstream closes the connection after the request was written to it | sandbox | 2026-12-13: the upstream numbered its connections and requests: `conn1-req1`, `conn1-req2`; after a close and 300 ms, `conn2-req1` with `200`; a request sent within the 50 ms before the upstream closed got `502`, as a `GET` and as a `POST`, on an endpoint without `retries`. The break round ran the same on one target with `retries` of `per_request` 1: the `GET` got `200` on a new connection after a `Retrying upstream call` line, because `TargetSet::pick` falls back to a target already tried (`src/main.rs:460-464`). It also read that the retry `reqwest` makes by default needs a copy of the body, which the gateway's stream bodies cannot give, so `.retry(never())` removed no protection, and that the pool still sends again a request it never wrote |
| `axum::serve` 0.8.9 sets no timer on its connection builder, so the 30 second header read timeout of `hyper` 1.10.1 is not armed and an idle client connection is kept without limit | doc | `axum-0.8.9/src/serve/mod.rs:391-394` holds `Builder::new(TokioExecutor::new())` and no `timer`; `hyper-1.10.1/src/server/conn/http1.rs:345` ("Requires a `Timer` set by `Builder::timer` to take effect"). Named by the reviews of Milestones 2A and 3; recorded as issue text by criterion 42, not changed here |
| `reqwest` 0.13.4 keeps an idle upstream connection for 90 seconds and has no limit of idle connections per host | doc | `reqwest-0.13.4/src/async_impl/client.rs:301-302` |
| Resident memory, thread count and open descriptors of a process the user owns are readable from `/proc/<pid>/status` and `/proc/<pid>/fd`; the descriptors of the container process, which runs as UID `65532`, are not readable without root | sandbox | 2026-12-13: `VmRSS` 20360 kB, `Threads` 10 and 77 descriptors read for the scratch gateway after 1.2 million requests; `tests/startup.rs:3135` reads the same directory |

Not verified, and named where it matters: how the numbers move on another machine; a run longer than the probes; and anything about a real service, which is the owner's run.

## Shape

This reuses the mock upstreams, `serve_gateway`, `captured_logs` and the metrics router of the in-process tests, the binary helpers of `tests/startup.rs` (`serving_gateway`, `echo_upstream`, `upstream`, `get`, `exchange`, `send_signal`, `exit_within`, `fd_count`), the image and `scripts/check-container.sh` of Milestone 5, `/metrics` as the one source of counts for every script, the installed `k6`, and `axum`, which the example upstream is built on; it adds no dependency of the gateway and no development dependency. Every rule that changes an outcome runs where `cargo test` reaches: the redirect rule and the body failure line and count in `src/main.rs`, under in-process tests over real connections; the pass rule of a soak in `scripts/check-samples.sh`, which an integration test runs on sample files with `bash` and `awk` and no Docker or network. What `cargo test` cannot reach, minutes of load and a container, is three scripts that are run by hand, checked with `shellcheck`, and that publish nothing unless their own checks pass.

The default `stable` toolchain on the development machine is Rust 1.81 and cannot build this edition 2024 crate. Every cargo command in the build is run as `cargo +1.92.0 ...`: `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings`, `cargo +1.92.0 test`. The scripts build with the command in the variable `RAPIG_CARGO`, `cargo` by default, and the builder runs them with `RAPIG_CARGO="cargo +1.92.0"`. No cargo build is run inside the repository directory by an agent that only plans or reviews; the builder works in the repository as in every milestone.

`src/main.rs` is not split in this milestone. New in-process tests go beside the tests they extend or into a new file under `src/tests/`; where is the builder's choice, and each new source file joins the list of the comment test in `src/parser.rs`.

1. client request -> request ID layers (exists) -> `proxy_handler` (exists) -> `route_request` (exists) - unchanged checks in the order of AD-007 and AD-015
2. `endpoint_handler` (exists) -> `upstream_client` (exists, door 1) - the one function that builds every upstream client now also sets `redirect(Policy::none())`, so a `3xx` is an answer like any other
3. `endpoint_handler` (exists) -> upstream target - one attempt, or several by the unchanged rules of AD-012; an attempt without response headers is answered, logged and counted as today
4. `endpoint_handler` (exists) -> `metrics::Metrics` (exists, door 2) - when the upstream body stream returns an error after the headers, one `ERROR` line is written and `rapig_upstream_errors_total{error="body"}` gains one
5. out: the relayed response; the slot, the gauge and the breaker trial are released when the response body ends or is dropped, as today
6. developer -> `scripts/load-test.sh` (door 3) - builds the gateway and `examples/bench_upstream.rs` (door 3) in release mode, pins them and `k6` with `taskset`, runs the matrix of `scripts/k6/load.js` (door 3), checks every run and the gateway's `/metrics`, and writes `report.md`
7. developer -> `scripts/soak-test.sh` (door 3) - starts the gateway and two upstreams, drives the traffic mix of `scripts/k6/soak.js` (door 3) for the given duration while it reloads the config and stops and starts one upstream, and runs `scripts/sample-gateway.sh` (door 3) beside it
8. `scripts/sample-gateway.sh` (door 3) - every 10 seconds reads `/proc/<pid>` and `/metrics` and appends one line to `samples.csv`
9. `scripts/check-samples.sh` (door 3) - reads `samples.csv`, applies the growth rule and exits `0`, `1` or `2`; the soak script writes `report.md` only on `0` and when its own end checks passed
10. owner -> `scripts/sustained-run.sh` (door 3) - builds the image from the `Dockerfile` (exists), runs it in front of the owner's service with the owner's config and samples it with step 8 until stopped; the owner applies step 9 and records the result
11. out: `docs/battle-testing.md` (door 3) holds each report verbatim; nothing is persisted by the gateway

```mermaid
sequenceDiagram
    participant C as Client
    participant H as proxy_handler
    participant RR as route_request
    participant E as endpoint_handler
    participant UC as upstream_client
    participant M as metrics::Metrics
    participant U as Upstream target
    C->>H: 1. request through the request ID layers
    H->>RR: 1. checks in today's order
    RR->>E: 1. matched request
    E->>UC: 2. client that follows no redirect
    E->>U: 3. attempt
    U-->>E: 3. headers, a 3xx included, or no headers
    E-->>C: 5. status and headers, or 502, 503, 504 as today
    U--xE: 4. body stream fails after the headers
    E->>M: 4. error line and one count under body
    E--xC: 5. body ends in an error, slot and gauge released
```

```mermaid
flowchart LR
    D[6. scripts/load-test.sh, door 3] --> K1[6. scripts/k6/load.js]
    D --> BU[6. examples/bench_upstream.rs, door 3]
    D --> G[gateway release build, exists]
    K1 --> G
    G --> BU
    D --> R1[6. report.md, door 3]
    S[7. scripts/soak-test.sh, door 3] --> K2[7. scripts/k6/soak.js]
    S --> G
    S --> SA[8. scripts/sample-gateway.sh, door 3]
    SA --> CSV[samples.csv]
    CSV --> CH[9. scripts/check-samples.sh, door 3]
    CH --> R2[9. report.md, door 3]
    O[10. scripts/sustained-run.sh, door 3] --> DF[10. Dockerfile]
    O --> SA
    R1 --> DOC[11. docs/battle-testing.md, door 3]
    R2 --> DOC
    CH --> DOC
```

**Changes underneath**

| Front | What changes |
| --- | --- |
| domain | "An upstream answer" now includes every `3xx`: the gateway relays it with its `Location` and calls the upstream once - today `endpoint_handler` hands the client whatever the `reqwest` client ended on. "`rapig_upstream_errors_total`" meant each attempt that ended without response headers (README "Metrics") and now also counts, under `error="body"`, a response whose body failed after the headers. "Battle tested" becomes a page of dated results and two roadmap items that only the owner can close |
| stored data | nothing to migrate - the gateway stores nothing; the scripts write only into the output directory they are given |
| readers | a client behind an upstream that redirects a `POST`, or answers `303`, now receives the redirect itself; Prometheus sees a new value `body` of the `error` label; operators' log queries see one new line, `Upstream response body ended early`; readers of the README find a section "Battle testing" - criteria 10, 12, 43 |
| shared code | `upstream_client` (`src/main.rs:1047`) gains the redirect policy - callers (`grep -n "upstream_client(" src`): `build_runtime` at `src/main.rs:1116`, which is production, and the tests at `:5035`, `:5562`, `:6816`, `:6826`, `:6834`, `:6848`, `:6886` and `:6933`, which use it as a plain client toward the gateway and expect no redirect. `test_every_upstream_client_comes_from_one_function` keeps holding and gains the policy. The `map_err` on the upstream body (`src/main.rs:1910-1921`) gains the line and the count for an error that is not a timeout and the count for one that is; its timeout line is unchanged. `AttemptError::metric_label` (`:309`) is unchanged; `Metrics::upstream_error` (`src/metrics.rs:127`) is called from one more place with the fixed word `body`. `Cargo.toml` is unchanged: Cargo finds `examples/bench_upstream.rs` by itself. The `Makefile` gains targets and keeps the five it has. `.dockerignore` is unchanged, so `examples/`, `scripts/` and `docs/` stay out of the image. The source list of the comment test (`src/parser.rs:1393-1406`) gains every new source file. No workflow file changes |
| conventions | AD-012 holds and is what door 1 protects: the gateway's attempts are the only repeats. AD-011 holds: response headers are a success for the breaker, so a body failure never opens a target. AD-014 holds for the new line. AD-020 holds: `body` is a word from a fixed list. AD-023 holds: a body failure of a request whose path a reload removed is not counted. AD-025 and AD-026 hold: the image and the workflows are not changed, and no source or script holds a comment line. Three new decisions are written to `.specs/STATE.md` by criterion 46 |

Data: none - the gateway persists nothing; samples and reports are files the scripts write into an output directory, and the page of results is a document.

States: none - no entity of the gateway gains a state; the breaker states of AD-011 are read by the failure tests and not changed.

## Surface

No route is added and no route changes its signature. The contracts below are consumed outside the gateway.

| Route | In | Out | Status | Who |
| --- | --- | --- | --- | --- |
| `ANY /<any proxied path>` | unchanged | unchanged, except that an upstream `301`, `302`, `303`, `307` or `308` is relayed with its `Location` for every method | unchanged, such as `404`, `502`, `503` and `504`; no status is added | anyone; on an endpoint with `auth`, a caller without the secret or a valid token gets `401` |

The metric is a consumed contract: `rapig_upstream_errors_total` gains the `error` value `body`, counted once for a response whose body failed after its headers, by the `total_ms` deadline or by the upstream.

The log line is a consumed contract:

| Line | Level | Fields |
| --- | --- | --- |
| `Upstream response body ended early` | `ERROR` | `trace_id`, `request_id`, `error` (the error text without its URL) |
| `Upstream response body was cut by the total timeout` | `ERROR` | unchanged |

The sample file is a consumed contract: `samples.csv` starts with the line `time_s,rss_kb,fds,threads,client_conns,upstream_conns,in_flight,requests_total,responses_5xx,upstream_errors`, one line per sample, `NA` where a value cannot be read.

The commands are a consumed contract:

| Command | Arguments | Exit codes |
| --- | --- | --- |
| `scripts/load-test.sh` | `--duration <seconds>` (30), `--rate <per second>` (5000), `--body-rate <per second>` (200), `--out <directory>` (a new directory under `target/battle/`) | `0` report written; `1` a check failed, no report; `2` a tool is missing or an argument is unusable |
| `scripts/soak-test.sh` | `--duration <seconds>` (1800), `--tls`, `--out <directory>` | the same three |
| `scripts/sample-gateway.sh` | `--pid <pid>` or `--container <name>`, `--metrics <url>`, `--listen-port <port>`, `--upstream-ports <list>`, `--interval <seconds>` (10), `--out <file>` | `0` when stopped by a signal or when the process is gone; `2` unusable arguments |
| `scripts/check-samples.sh` | `<samples.csv>` | `0` no growth; `1` growth, named; `2` fewer than 10 samples or an unreadable file |
| `scripts/sustained-run.sh` | `--config-dir <directory>`, `--port <port>` (3000), `--out <directory>` | `0` stopped by the owner with the gateway exit code `0`; `1` the gateway ended by itself or with another code; `2` unusable arguments |

## Landing

| One-way door | Literal shape | Alternative rejected |
| --- | --- | --- |
| 1. The gateway follows no upstream redirect: an answer clients and upstreams bind to | `fn upstream_client(connect_ms: u64) -> reqwest::ClientBuilder` returns `reqwest::Client::builder().connect_timeout(...).retry(reqwest::retry::never()).redirect(reqwest::redirect::Policy::none())`. A `3xx` from the upstream is relayed with its status, its `Location` as the upstream wrote it and its body, for every method, after exactly one upstream call | Keeping today's behavior and documenting it - a `POST` reaches the upstream and is then answered with the page of another URL, the upstream is called twice outside the retry rules of AD-012, and a `Location` can send the gateway to a host nobody configured. A per-endpoint setting - a knob for a behavior no reverse proxy has by default. Rewriting `Location` to the gateway's address - a feature of its own that needs the public address of the gateway |
| 2. A body failure after the headers is logged and counted: a log line and a label value dashboards bind to | `ERROR` line `Upstream response body ended early` with `trace_id`, `request_id` and `error` (`without_url()`), written when the upstream body stream returns an error that is not a timeout; `rapig_upstream_errors_total{endpoint="<path>",error="body"}` gains one for that error and for the existing `total_ms` cut, once per response. The status, already sent, stays; the client's body ends in an error; the breaker is not told (AD-011); nothing is retried | A new metric - one more name for the same question, "did the upstream fail". Counting it under `failed` - the README defines `failed` as an attempt without response headers, and the breaker and the retry read that meaning. Log only - a dashboard would show a healthy endpoint whose clients receive broken bodies. Leaving it - the Milestone 2A review note stays open through the battle test |
| 3. The battle tooling: files, names, a sample format and a page that later work and the owner bind to | `examples/bench_upstream.rs` (an `axum` server: any path answers `200` with the body `ok` after reading the request body; `/bytes/<n>` answers `n` bytes; `/delay/<ms>` answers after that many milliseconds; the listen address is its first argument). `scripts/k6/load.js` and `scripts/k6/soak.js`. `scripts/load-test.sh`, `scripts/soak-test.sh`, `scripts/sample-gateway.sh`, `scripts/check-samples.sh`, `scripts/sustained-run.sh`, each starting with `#!/usr/bin/env bash` and `set -euo pipefail`, with the arguments and exit codes of the Surface table. `samples.csv` with the header of the Surface section. `docs/battle-testing.md` with the sections `## Load test`, `## Soak test`, `## Failure tests`, `## Sustained run` and `## Known limits`. `Makefile` targets `load`, `soak` and `check-scripts`. Output under `target/battle/`, which `.gitignore` already covers | `ab` - no fixed arrival rate and no `p(99.9)`. A Rust load generator or `criterion` as a development dependency - a new dependency when an installed tool does it. `nginx` in a container as the upstream - a container network between the gateway and the upstream, and one more program whose settings shape the numbers. A second package or a workspace for the tooling - a restructuring for one small server. Putting the numbers in the README - two copies of every number. Running the scripts in CI - minutes of load on a shared runner give numbers nobody can compare, and the workflows would need `k6` |

- Nothing else in this change is hard to reverse

## Criteria

Each slice is built end to end and committed on its own, and at each commit the three cargo commands of criterion 45 pass. S3 and S4 are two commits each, the tooling first and the measured report second, because a report names the commit it ran on (criteria 29 and 36). A time bound in an example is what the test asserts. "Through the binary" means a test in `tests/startup.rs` that starts the real gateway with its helpers; "over a real connection" means an in-process test that serves the router on a local port with `serve_gateway`; "a raw upstream" means a TCP listener of the test that reads and writes bytes by hand, like `spawn_raw_upstream` and `Mock`; "the metrics" means the body of `GET /metrics` on the metrics router that shares the registry; "the gauge" means `rapig_http_requests_in_flight` of the endpoint. "The storm" is the test of criterion 19. No test added by this plan starts `k6`, Docker or a script that runs longer than a test, and none needs the network. Marker values and paths in examples are made up for the tests. A number in a criterion of S3 to S5 is a setting or a bound of the method, never a result.

A defect that a test or a run of this milestone finds is handled by criterion 41. The three found while planning are handled by criteria 10 and 12 (fixed) and 17 (pinned and recorded).

### S1: The proxy path is proven through the real binary (P1)

A maintainer sees every check of the roadmap line answered by the built gateway in front of a mock upstream, on connections that stay open.

**Acceptance Criteria**

1. WHEN a request arrives through the binary for a config with the endpoints `/api`, `/api/v1` and `/api/v1/users`, each with its own upstream, THEN the gateway SHALL send it to the endpoint with the longest `path` that matches on segment boundaries
   - `/api/v1/users/7` → the third upstream; `/api/v1/usersx` → the second; `/api/v2` → the first; `/apix` → `404` and no upstream sees it
   - the same four cases also run in process through the router, which today only a unit test of `match_endpoint` covers
2. WHEN a request arrives through the binary for an endpoint with `strip_prefix` THEN the upstream SHALL receive the path without the endpoint `path`, joined to the path of its `base`, with the query string unchanged
   - endpoint `/svc` with `base` 'http://127.0.0.1:<port>/root': `GET /svc/a/b?x=1` → the upstream reads `GET /root/a/b?x=1`; `GET /svc` → `GET /root/`
3. IF a request through the binary breaks a check of the gateway THEN the gateway SHALL give the answer of the README table "Gateway answers", with `x-request-id` on it and one log line that holds the same ID and the status: `405` with `Allow` for a method outside `methods`; `413` for a body above `max_body_bytes`, sent with `Content-Length` and sent chunked; `429` with `Retry-After` once the bucket of a `rate_limit` of 2 requests per 60 seconds is empty; `503` while the one slot of `max_concurrent_requests: 1` is held by a request in flight, and `200` again after that request ended
   - each case asserts that the upstream saw only the requests that were allowed through
4. IF the upstream of an endpoint does not let the gateway connect within `connect_ms`, sends no response headers within `response_ms`, or sends none within `total_ms`, THEN the gateway SHALL answer `504` through the binary with one `ERROR` line `Upstream did not answer in time` whose `gateway.timeout` is `connect`, `response` or `total`, within the configured time plus 2 seconds
   - `response_ms: 300` against an upstream that never answers → `504`, `response`; `total_ms: 300` with `response_ms: 5000` → `504`, `total`; `connect_ms: 300` against a listener whose backlog is full → `504`, `connect`
   - WHERE the full backlog cannot be made dependable outside the test process, the `connect` case stays in process, where `test_connect_timeout_answers_504_per_endpoint` holds it, and the builder says so in the commit message
5. WHEN a client sends 20 requests one after another on one connection through the binary, to an endpoint with header `auth`, alternating a right and a wrong secret, THEN the gateway SHALL answer `200` and `401` in turn on that one connection and SHALL accept exactly one connection for them
   - the client reads each answer by its `Content-Length` and sends no `Connection: close`; the listening socket count and the gateway's accepted connections are read as `test_reloads_close_no_connection_and_refuse_none` reads them
6. WHEN the upstream of an endpoint refuses connections and the endpoint has `circuit_breaker` and two targets, one of them alive, THEN the gateway through the binary SHALL answer `200` from the alive target for a `GET` with `retries`, and its metrics address SHALL show `rapig_upstream_errors_total` with `error="connect"` for the endpoint
   - this is the one case of S1 that reads `/metrics` of the real binary after proxied requests

### S2: An upstream that fails gets an answer, a log line and a count, and leaves nothing behind (P1)

An operator whose upstream redirects, resets, stalls or disappears finds each case in the status, the log and the metrics, and the gateway holds nothing afterwards.

**Acceptance Criteria**

Unless a criterion says otherwise, each case runs over a real connection against a raw upstream that keeps the connection open between requests where the case allows it, and asserts four things: the status the client receives, the log line, the metrics, and that the gauge reads `0` and a following request to the same endpoint with `max_concurrent_requests: 1` gets `200`.

7. IF an upstream resets the connection before it sent a response byte, sends part of a status line or of a header block and then closes, or sends bytes that are not an HTTP response, THEN the gateway SHALL answer `502` with one `ERROR` line `Upstream request failed`, SHALL add one to `rapig_upstream_errors_total{error="failed"}`, and SHALL count one failure for the target when the request had no body
   - the reset is a close after `TcpStream::set_zero_linger()`, which sends `RST`; `set_linger` is deprecated in the `tokio` of the lock file and would fail `clippy` with `-D warnings`; `HTTP/1.1 200 OK\r\ncontent-le` then a close → `502`; `\x00\x01garbage\r\n\r\n` → `502`
   - with `circuit_breaker` of 2 failures, two such requests open the target and the third gets `503` with no upstream call
8. WHILE an upstream sends its response body in pieces with pauses, and the whole response ends inside `total_ms`, the gateway SHALL relay every byte with the upstream status and write no `ERROR` line
   - 10 pieces of 100 bytes with 50 ms between them, `total_ms: 5000`, `response_ms: 200` → `200` and 1000 bytes: `response_ms` ends at the headers and does not cut a body that is still arriving
9. IF an upstream accepts the connection and never answers, or answers its headers after `response_ms`, THEN the gateway SHALL answer `504` as the existing tests assert, and the case SHALL also assert the four things above
   - no new behavior: `test_response_timeout_answers_504_and_stops_the_call` and `test_slot_is_returned_after_a_gateway_error` hold the status and the slot today; the gauge and the following request are added
10. WHEN an upstream answers `301`, `302`, `303`, `307` or `308` with a `Location` THEN the gateway SHALL relay that status, that `Location` byte for byte and the body to the client, for `GET` and for `POST` with and without a body, and the upstream SHALL see exactly one request
    - `POST` with a body answered `302` with `Location: /elsewhere` → the client receives `302` and `Location: /elsewhere`, and the upstream's list of request lines holds the one `POST`; before the fix the list also held `GET /elsewhere` and the client received its `200`
    - a `Location` of 'http://127.0.0.1:<other port>/x' on a `303`, and on a `302` for a `POST` that carries `x-api-key: hunter7` → relayed, and the listener on the other port accepts no connection and so receives no header of the client; before the fix it received the request with `x-api-key`
    - `test_every_upstream_client_comes_from_one_function` also asserts that the function sets the redirect policy
11. IF an upstream resets or closes the connection while a client is still sending its request body THEN the gateway SHALL answer `502` or relay the response the upstream sent before it closed, SHALL count no failure for the target, and SHALL stop reading the client's body
    - a reset after the request head, during a 3 MB upload → `502`, `error="failed"`, and with `circuit_breaker` of 1 failure the target stays closed, because the gateway did not hold the whole body (AD-011)
    - `HTTP/1.1 403 Forbidden` with `Connection: close` written after the request head, then a close, during the same upload → the client receives `403`
12. IF the upstream body stream returns an error after the response headers were relayed THEN the gateway SHALL end the client's body in an error and never as a complete body, SHALL write one `ERROR` line `Upstream response body ended early` with `trace_id`, `request_id` and `error` when the cause is not the `total_ms` deadline, SHALL add one to `rapig_upstream_errors_total{error="body"}` in both cases, SHALL count no failure for the target, and SHALL make no further upstream call
    - `content-length: 100`, 4 bytes, then a reset → status `200`, the client's read of the body fails, one line, `body` `1`, `failed` `0`
    - a chunked response with one chunk and then a close without the last chunk → the same, and the bytes the client receives hold no terminating `0\r\n\r\n`
    - the `total_ms` cut of `test_total_timeout_after_headers_cuts_the_body` → its existing line, no second line, `body` `1`
    - the new line holds no query string and no user information when the target URL has both (AD-014)
13. WHEN a client closes its connection while a response body is being relayed, or while it is still sending its request body, THEN the gateway SHALL release the slot and the gauge, SHALL close or return its upstream connection, and SHALL count nothing in `rapig_upstream_errors_total` and no failure for the target
    - the upload case is new: a client that sends half of a 1 MB body and closes; within 2 seconds the gauge reads `0`, the upstream sees its connection end, and `/metrics` holds no `rapig_upstream_errors_total` sample for the endpoint
14. WHEN an upstream answers two requests on one connection and then closes it while it is idle, THEN the next request, sent after the gateway had 300 ms to see the close, SHALL be answered `200` over a new upstream connection with no `rapig_upstream_errors_total` sample
    - the upstream counts 2 accepted connections and 3 requests; the case runs for a `GET` and for a `POST` with a body
15. WHEN a target that refused connections accepts them again on the same address THEN the next request SHALL be answered `200` without a restart or a reload, and with `circuit_breaker` the first request after `open_ms` SHALL close the target
    - refused → `502` and `error="connect"`; the listener is bound again on the same port → `200`
16. IF an upstream reads a request on a connection it already answered a request on, and closes without answering, THEN the gateway SHALL answer `502` with `error="failed"`, and the upstream SHALL have seen that request exactly once, for a `POST` with a body and for a `GET` on an endpoint without `retries`
    - WHERE the endpoint has one target and `retries` with `per_request` 1, the `GET` is answered `200` over a new connection to the same target after one `Retrying upstream call` line, and the upstream has seen it exactly twice; the `POST` with a body still gets `502` and is seen once
    - WHERE the endpoint has `retries` and a second target, the `GET` is answered `200` by the second target and the `POST` still gets `502`
17. The behavior of criterion 16 SHALL be named in the README section "Retries" and in `docs/battle-testing.md` under `## Known limits`: a request that meets an upstream connection the upstream is closing gets `502` when the endpoint has no `retries`, and always when the request has a body or a method that is not retried; the pool keeps an idle connection for 90 seconds, so an upstream with a shorter keep-alive time produces such answers; and what an operator can do today is to set `retries` on the endpoint, which sends an idempotent request without a body again, on the same target when it is the only one, and to set the upstream's keep-alive time above 90 seconds for the requests that are never retried
    - the issue text for it is written by criterion 42; no gateway code changes for it in this milestone, see Q4
18. IF an upstream closes during the response body of one request while 20 other requests to the same endpoint are in flight on other connections THEN the 20 SHALL each receive their complete `200`
    - one failing connection never fails another
19. WHEN 300 requests have been sent over real connections, 50 at a time, to endpoints whose raw upstreams reset before the headers, cut the body, never answer (`response_ms: 100`), refuse connections and answer normally, mixed with clients that close before the answer, THEN within 5 seconds of the last one every gauge SHALL read `0`, every concurrency slot SHALL be free, the number of alive tasks of the runtime SHALL be back at its value before the storm plus the tasks of the test's own servers, and `rapig_http_requests_total` SHALL hold one count per request that received an answer
    - the tasks are read with `Handle::current().metrics().num_alive_tasks()`, as `test_replaced_state_is_freed_and_reloads_start_no_task` reads them; the slots are read by taking `max_concurrent_requests` of them at once
    - the same storm through the binary, 100 requests: the descriptor count of the gateway process, read with `fd_count` 2 seconds after the clients closed, is at most its value before the storm plus the number of upstreams, each of which may hold one pooled connection

### S3: Throughput and latency are measured by a script and published with their setup (P1)

A reader finds numbers measured on a named machine and can measure them again with one command.

**Acceptance Criteria**

20. The repository SHALL hold `examples/bench_upstream.rs`, an `axum` server with no dependency beyond those of the crate: it listens on the address given as its first argument; `ANY /bytes/<n>` answers `200` with `n` bytes; `ANY /delay/<ms>` answers `200` with `ok` after `ms` milliseconds; every other request answers `200` with `ok` after the request body was read to its end; and it writes nothing per request
    - `cargo +1.92.0 build --release --example bench_upstream` builds it; `Cargo.toml` and `Cargo.lock` do not change
    - a test asserts that the file holds no comment line and is in the list of the comment test
21. WHEN a developer runs `scripts/load-test.sh` THEN the script SHALL build the gateway and the example upstream with `$RAPIG_CARGO build --release --locked`, start the upstream under `taskset -c "$UPSTREAM_CPUS"` (default `8-11`), the gateway under `taskset -c "$GATEWAY_CPUS"` (default `0-7`) and each `k6` run under `taskset -c "$LOADGEN_CPUS"` (default `12-19`), on `127.0.0.1` only, with the gateway at its default log level and its output discarded; SHALL exit `1` before building anything IF `git status --porcelain` prints a line, naming the files, so that the commit a report names is the code that ran; and SHALL exit `2` before starting anything IF `k6`, `taskset`, `curl` or `jq` is missing, IF the machine has fewer CPUs than the three lists name, or IF two of the lists overlap
    - why the defaults: on this machine CPUs 0-11 are the six performance cores and 12-19 the efficiency cores; the gateway gets four whole performance cores, the upstream two, and the load generator the rest
22. The script SHALL run this matrix, each row once as a closed loop of 64 virtual users and once as an open loop at a fixed arrival rate, each for `--duration` seconds (30 by default) after a warm-up of 5 seconds that is not recorded, over keep-alive connections:

    | Row | Target | Request | Fixed rate |
    | --- | --- | --- | --- |
    | `baseline` | the upstream itself | `GET`, 2 byte answer, HTTP/1.1 | `--rate` (5000 per second) |
    | `plain` | gateway, endpoint with `base` only | the same | `--rate` |
    | `plain-warn` | the same gateway started with `--log-level warn` | the same | `--rate` |
    | `guarded` | gateway, endpoint with header `auth`, `rate_limit` of `requests` 1000000 and `per_seconds` 1, the largest the parser accepts, and `max_concurrent_requests` 100000, none of which refuses a request at the rates of this matrix | the same with the secret header | `--rate` |
    | `tls-h1` | gateway with the test certificate of `tests/fixtures/`, HTTP/1.1 (`GODEBUG=http2client=0`) | the same | `--rate` |
    | `tls-h2` | the same gateway, HTTP/2 | the same | `--rate` |
    | `baseline-download` | the upstream itself | `GET /bytes/1048576` | `--body-rate` (200 per second) |
    | `download` | gateway, plain | the same | `--body-rate` |
    | `baseline-upload` | the upstream itself | `POST` with a 1048576 byte body | `--body-rate` |
    | `upload` | gateway, plain, `max_body_bytes` 2097152 | the same | `--body-rate` |

    - with the defaults the matrix takes about 12 minutes: 10 rows, two runs of 35 seconds each
    - the configs the script writes are part of the report, so a reader sees exactly what `guarded` held; an endpoint whose upstream path matters, such as the one for `/bytes/1048576`, has `strip_prefix`
    - the closed loop of `guarded` stays below 1000000 requests per second on any machine, so the bucket never empties; criterion 24 would fail the run on a `429`
23. The script SHALL take every published value from the JSON summary `k6` writes: requests per second of the closed loop; and for the open loop the rate that was held and the `med`, `p(90)`, `p(99)`, `p(99.9)` and `max` of `http_req_duration` in milliseconds; and SHALL compute beside each gateway row the difference of its `med` and `p(99)` to its baseline row and the ratio of its closed loop throughput to the baseline's
    - `plain`, `plain-warn`, `guarded`, `tls-h1` and `tls-h2` compare with `baseline`; `download` and `upload` with their own baseline
    - no value is typed, rounded up or carried over from another run; a value is printed with at most three significant digits after the script computed it
24. IF a run of the matrix ends with a failed request, with an answer whose status is not `200`, or, for an open loop, with a dropped iteration, THEN the script SHALL print which row and which check, write no report and exit `1`
    - a rate the machine cannot hold is not published as if it had been: the developer lowers `--rate` or `--body-rate` and runs the whole matrix again, and the report states the rate that ran
25. WHEN the matrix has ended THEN the script SHALL read the gateway's `/metrics` and SHALL exit `1` with no report IF `rapig_http_requests_in_flight` is not `0` for every endpoint, IF `rapig_upstream_errors_total` holds a sample, IF `rapig_http_requests_total` holds a status other than `200`, or IF its count of `200` is below the number of requests `k6` reported for the gateway rows; and it SHALL then send `SIGTERM` and exit `1` IF the gateway does not exit with code `0`
26. IF the closed loop throughput of `baseline` is not above that of `plain` THEN the script SHALL exit `1` with no report, because the upstream or the load generator, and not the gateway, set the number
    - the same check holds between each body baseline and its gateway row
27. WHEN the script exits, for any reason, THEN it SHALL have stopped the gateway, the upstream and any `k6` it started, by process ID, and removed its temporary files, and everything it keeps SHALL be under `--out`
    - the builder checks after a run and after a run interrupted with `Ctrl-C`: `pgrep -f 'rapig|bench_upstream|k6'` prints nothing
28. WHEN every check passed THEN the script SHALL write `<out>/report.md` with: the UTC date; `git rev-parse --short HEAD`, which criterion 21 made the exact code that ran; the CPU model, the number of CPUs and the three CPU lists; the kernel release; the frequency governor; the `rustc`, `cargo` and `k6` versions; the build profile (`release`, `--locked`); the duration, the users, and the two rates; the config files; the table of criterion 23; and the sentence "The load generator, the gateway and the upstream ran on one machine."
29. The page `docs/battle-testing.md` SHALL hold, under `## Load test`, the report of the builder's run word for word, the command that produced it, and what the setup does to the numbers: the three programs share one machine, its caches and its memory bandwidth, so the numbers are lower and less steady than on separate machines; the loopback interface has no network latency and no packet loss; the frequency governor was the one the report names and was not changed; the upstream answers from memory in microseconds, so the table shows what the gateway adds and not what a real service takes; a closed loop number is the throughput at 64 connections and not a maximum; and numbers from another machine or another commit are not comparable with these
    - the slice is two commits: first the example upstream, the scripts, the `k6` files, the `Makefile` targets and their tests, with the page holding the method and the words `not run yet` under `## Load test`; then the builder runs `RAPIG_CARGO="cargo +1.92.0" scripts/load-test.sh` with the defaults on that commit with a clean tree; then a second commit adds the report to the page and nothing else, so the commit the report names is the first one, which holds every line of code that ran; IF the script cannot pass on this machine THEN the section says which check failed and holds no table, and criterion 44 leaves the roadmap item unchecked
30. The scripts and the `k6` files SHALL hold no comment line beyond the first line of a script, the scripts SHALL pass `shellcheck`, and the `Makefile` SHALL gain `load` (runs `scripts/load-test.sh`), `soak` (runs `scripts/soak-test.sh`, with `--duration "$(DURATION)"` when `DURATION` is given) and `check-scripts` (runs `shellcheck` on `scripts/*.sh` from the path or, when there is none, from the image `rhysd/actionlint:1.7.12` with `--entrypoint shellcheck`)
    - a structure test asserts for every file under `scripts/`: a `.sh` file starts with `#!/usr/bin/env bash`, holds `set -euo pipefail` and no other line that starts with `#`; a `.js` file holds no line that starts with `//` or `/*`; and no file under `.github/workflows/` names `load-test`, `soak-test`, `sustained-run` or `k6`
    - the builder runs `make check-scripts` before each slice commit that changes a script and it exits `0`

### S4: A short soak samples the gateway under a mixed load and judges growth by a fixed rule (P1)

A maintainer runs one command for a chosen duration and gets a verdict on memory, descriptors, threads and connections, and the owner can run the same command for a day.

**Acceptance Criteria**

31. WHEN `scripts/sample-gateway.sh` runs for a process THEN it SHALL append one line to its output file every `--interval` seconds (10 by default) in the format of the Surface section: seconds since it started; `VmRSS` in kB and `Threads` from `/proc/<pid>/status`; the number of entries of `/proc/<pid>/fd`; the established TCP connections to the listen port and to the upstream ports, counted with `ss`; the sum of `rapig_http_requests_in_flight`; the sum of `rapig_http_requests_total`; the sum of its samples whose status starts with `5`; and the sum of `rapig_upstream_errors_total`; with `NA` for a value it cannot read, and SHALL end with code `0` when the process is gone or a signal stops it
    - with `--container <name>` the process is the one `docker inspect` names, and `fds` is `NA` unless the script may read that directory
32. WHEN `scripts/check-samples.sh` reads a sample file THEN it SHALL compare the median of the last fifth of the lines with the median of the second fifth, the first fifth being warm-up, and SHALL exit `1` and name the column IF `rss_kb` grew by more than the larger of 10 percent and 4096 kB, IF `fds` grew by more than 8, or IF `threads` grew by more than 2; exit `2` IF the file holds fewer than 10 samples; and otherwise print the two medians of each column and exit `0`; a column that holds `NA` is skipped and named as skipped
    - a test in `tests/` runs the script with `bash` on sample files it writes: 50 level lines → `0`; `rss_kb` of 20000 in the second fifth and 24200 in the last → `1` naming `rss_kb`, because the growth of 4200 kB is above 4096 kB, the larger bound for that size; 20000 to 23000 → `0`; 20000 to 24096 → `0`; 100000 to 104200 → `0`, because 10 percent is the larger bound there, and to 110100 → `1`; `fds` plus 9 → `1`; `threads` plus 3 → `1`; 9 lines → `2`; `fds` all `NA` with the rest level → `0` and the word `skipped`
    - the test needs `bash` and `awk` and no Docker, `k6` or network; the script uses only what POSIX `awk` has, so it runs under `mawk`, which is `/usr/bin/awk` on this machine and has no `asort`: the lines are sorted with `sort -n` or inside the script by hand
33. WHEN a developer runs `scripts/soak-test.sh --duration <seconds>` THEN the script SHALL start two example upstreams and the gateway on `127.0.0.1`, with a metrics address, `--log-level warn` and its output kept in `<out>/gateway.log`, start the sampler, and drive this mix with `scripts/k6/soak.js` at fixed arrival rates for the whole duration:

    | Part | Requests per second | Expected answers |
    | --- | --- | --- |
    | `steady`: `GET` on a plain endpoint to upstream A | 1000 | `200` only |
    | `auth`: header `auth` with the right secret, and with a wrong one | 100 and 10 | `200`, and `401` |
    | `upload`: `POST` with a 65536 byte body | 50 | `200` |
    | `download`: `GET /bytes/1048576` | 20 | `200` |
    | `timeout`: an endpoint with `response_ms: 200` to `/delay/1000` | 10 | `504` |
    | `gone`: `GET /delay/500` with a client timeout of 50 ms, so the client closes first | 10 | none, the client gave up |
    | `limited`: an endpoint with `rate_limit` of `requests` 5 and `per_seconds` 1 | 20 | `200` or `429` |
    | `flapping`: an endpoint with `circuit_breaker`, `retries` and the targets upstream B and upstream A, in that order | 50 | `200`, `502`, `503` or `504` |
    | `unmatched`: a path no endpoint has | 5 | `404` |

    - while it runs, the script stops upstream B for 10 seconds out of every 40, and every 20 seconds makes one reload, in turn by `SIGHUP` after rewriting the config, by a rename over the config file alone, and by writing a file that does not load and restoring the good one 5 seconds later; each good config adds or removes one endpoint `/toggle`, and the script checks with one `curl` after each good reload that `/toggle` answers `200` or `404` as the new config says
    - with `--tls` the gateway is started with the test certificate and the same mix runs over TLS
    - the endpoints for `timeout`, `gone` and `download` have `strip_prefix`, so the upstream receives `/delay/<ms>` and `/bytes/<n>`
34. WHEN the duration has passed THEN the script SHALL stop the load, wait 5 seconds, and exit `1` with no report IF any of these does not hold: `k6` counted no answer outside the expected set of its part, and no failed request in `steady`, `auth`, `upload` and `download`; the gateway is still the process the script started; `<out>/gateway.log` holds no `panicked`; every `rapig_http_requests_in_flight` reads `0`; no established client connection to the listen port is left; one request to each endpoint that has a concurrency limit is answered `200`; every reload the script checked took effect and every bad file left the running config in place; `scripts/check-samples.sh` exits `0`; and the gateway exits with code `0` within its shutdown timeout after `SIGTERM`
    - `upstream_conns` is sampled and reported, and is not part of the rule: idle pooled connections live for 90 seconds by design
35. WHEN every check passed THEN the script SHALL write `<out>/report.md` with the fields of criterion 28 that apply, the real duration in seconds as measured, whether TLS was on, the mix, the number of reloads and of upstream stops made, the count of answers per part and status, the first and last sample, the medians `check-samples.sh` printed, and the sentence "This run lasted <n> minutes." with the measured number
36. The page `docs/battle-testing.md` SHALL hold, under `## Soak test`, the reports of two runs the builder made, word for word and each under a heading that names its real duration: `scripts/soak-test.sh --duration 1800` and `scripts/soak-test.sh --duration 600 --tls`; the commands; and these statements: both are short soaks; a growth that needs hours to show is not excluded by them; the roadmap item stays open until a run of at least 24 hours (`make soak DURATION=86400` or `scripts/soak-test.sh --duration 86400`) has passed and its report is added to this section by the owner; and the rule of criterion 32 in words
    - the slice is two commits, as in criterion 29: first the sampler, the checker, the soak script and their tests, with `not run yet` under `## Soak test`; then both runs on that commit with a clean tree, which the soak script checks as criterion 21 does and with the same exit code `1`; then a commit that adds the two reports to the page and nothing else
    - IF a run fails THEN the builder handles the cause by criterion 41, commits the fix, and runs both again on the new commit; a failed run is never recorded as passed, and a failure that stays is recorded in the section as a failure with its output
37. WHEN the soak script exits, for any reason, THEN it SHALL have stopped the gateway, both upstreams, the sampler and `k6` by process ID, and everything it keeps SHALL be under `--out`

### S5: The sustained run is ready for the owner, and stays open (P1)

The owner has a command, a list of what to watch, a pass rule and a place to record the result; nothing claims the run was made.

**Acceptance Criteria**

38. WHEN the owner runs `scripts/sustained-run.sh --config-dir <directory>` THEN the script SHALL build the image from the `Dockerfile`, start one container from it with the flags `scripts/check-container.sh` uses (`--read-only`, `--cap-drop ALL`, `--security-opt no-new-privileges`), the config directory mounted read-only at `/etc/rapig`, port `3000` published on `--port`, `--metrics-addr 0.0.0.0:9090` published on `127.0.0.1` only, `--restart no` and a stop timeout of 30 seconds, write the container's log to `<out>/gateway.log`, and run `scripts/sample-gateway.sh --container` with an interval of 60 seconds into `<out>/samples.csv` until the owner stops it with `Ctrl-C`
    - `--restart no` because a restart would hide a crash
    - the builder runs it once for 3 minutes with a config whose one endpoint points at the example upstream on the host, sends a few requests, stops it and checks that `samples.csv` holds lines and that no container is left; this proves the script, and is recorded nowhere as a sustained run
39. WHEN the owner stops the script THEN it SHALL stop the container with `SIGTERM`, print the container's exit code, `OOMKilled` and restart count, run `scripts/check-samples.sh` on the samples and print its verdict, and exit `1` IF the gateway had ended by itself, was killed for memory, or exited with a code other than `0`
40. WHEN the script exits, for any reason, THEN it SHALL have removed the container it started and left the image tag and `<out>` in place, and SHALL touch no other container
41. IF a test or a run of this milestone shows the gateway doing something a criterion of an earlier plan, an `AD` or the README says it does not do, or leaking, panicking or hanging, THEN the builder SHALL fix the cause in the gateway with a regression test that failed before the fix, in the slice that found it, WHERE the fix needs no new config field, no new dependency, no change to an active `AD` and no more than one function's worth of production code; and otherwise SHALL change no production code for it and write it up by criterion 42
    - the fix and its test are named in the slice's commit message and in `docs/battle-testing.md` under `## Failure tests`
    - an existing test is never changed to make a suite pass; a test that pins the behavior being fixed changes with the criterion that names the new behavior, and the builder stops and asks when no criterion does
42. The file `.specs/features/milestone-6-battle-testing/issues.md` SHALL hold, for the owner to file on GitHub, one issue text per defect or limit that was found and not fixed, each with a title, what happens, what was expected, the steps to see it again with the commands or the test name, and the commit it was seen on; and it SHALL hold at least these three, found while planning: a request with a body, or any request on an endpoint without `retries`, that meets an upstream connection the upstream is closing gets `502`, with `retries` named as what already covers idempotent requests without a body (criterion 16); an inbound connection has no header read timeout and no idle limit, so a client that sends nothing holds a connection and a descriptor without end; and the upstream clients read `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` from the environment
    - nothing is sent to GitHub by the builder; the final report names the file
    - `docs/battle-testing.md` lists the same items under `## Known limits` in one line each
43. The page `docs/battle-testing.md` SHALL hold, under `## Sustained run`: that the run has not been made and that only the owner can make it; the command of criterion 38 and what it starts; what to put in front of which service; what to watch on `/metrics` and why: `rapig_http_requests_in_flight` returning to its idle level, `rapig_http_requests_total` by status with every `5xx` explained by the service or by `rapig_upstream_errors_total`, the `error` values `connect`, `timeout`, `failed` and `body`, and the latency histogram; what to watch outside it: `rss_kb`, `threads` and connections in `samples.csv`, the container's restart count and `OOMKilled`, and `ERROR` lines and `panicked` in the log; the pass rule: at least 7 days without a stop, real traffic on every one of those days, the container never restarted or killed, no `panicked`, `scripts/check-samples.sh` exits `0`, and every `502`, `503` and `504` traced to a cause; and a table `Started`, `Ended`, `Commit`, `Service`, `Requests`, `Answers by class`, `Memory first and last`, `Verdict` whose one row reads `not run yet` in every cell
    - a test asserts that the page holds the five section headings of Landing door 3, the words `not run yet` in the sustained run table, each field name of criterion 28 under `## Load test` once a report is there, no report that names a tree with uncommitted changes, and no `TODO`, `TBD`, `<` followed by a letter or `expected` in a table row
    - the README gains a section `## Battle testing` of a few lines that links the page and the three commands and holds no number; a test asserts the link

### S6: The documents and the decisions say what was done and what was not (P2)

A reader of the roadmap and the decisions log finds which items are closed, by what, and which wait for the owner.

**Acceptance Criteria**

44. The file `ROADMAP.md` SHALL show item 1 (integration tests) and item 4 (failure tests) of Milestone 6 ticked; item 2 (load test) ticked only WHERE `docs/battle-testing.md` holds a report of criterion 28 from a run that passed; item 3 (soak test) and item 5 (sustained run) as `- [ ]`, each followed by a line that says what exists and what closes it: for item 3 the two short soaks and "a run of at least 24 hours by the owner", for item 5 the runbook and "a run of at least 7 days by the owner"; the stale sentence "There is one handler test today." removed; the line "Required before `main` is created and `v0.0.1` is released." kept; and its Current State list SHALL gain lines for: redirects relayed and never followed, the `body` value of `rapig_upstream_errors_total` with its log line, and the battle tooling with the page of results
    - a test beside the roadmap tests of `src/parser.rs` asserts that the Milestone 6 section holds the soak and the sustained run items unchecked, at least two `- [x]`, and that the current state holds `redirect` and `docs/battle-testing.md`
    - no branch `main` and no tag is created, and the crate version is not changed
45. The commands `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings` and `cargo +1.92.0 test` SHALL pass at every slice commit; `grep -rnE '^\s*//' src tests examples` SHALL print nothing; `git diff c792cfa -- Cargo.toml Cargo.lock .github Dockerfile .dockerignore` SHALL print nothing; every test that exists at `c792cfa` SHALL pass unchanged except where criterion 10 or 12 names a new behavior for it; and no test SHALL need Docker, `k6` or the network
46. The file `.specs/STATE.md` SHALL hold three new `active` rows dated the day they are written: AD-028, the gateway follows no upstream redirect, which would call an upstream twice and send a client's headers to a host nobody configured: every upstream client is built by `upstream_client` with `redirect(Policy::none())` beside `retry(never())`, and a `3xx` is relayed with its `Location` for every method; a later feature that needs the gateway to act on a redirect adds its own rule and never turns the client's following on. AD-029, a response body that fails after its headers ends the client's body in an error, writes `Upstream response body ended early` unless the cause is the `total_ms` deadline, which keeps its own line, and counts once under `rapig_upstream_errors_total{error="body"}`; it never counts for the breaker and is never retried; a client that goes away is not an upstream error. AD-030, a published performance or soak result is the verbatim report of a committed script, with machine, commit, build profile, tool versions, configs, duration and date beside it, in `docs/battle-testing.md` and nowhere else; a script writes a report only when its checks passed; long-running scripts live in `scripts/`, stay out of `cargo test` and CI, pass `shellcheck`, bind `127.0.0.1` only and stop what they started; `samples.csv` keeps its header; test tooling that needs a server is a Cargo example on the crate's own dependencies; and a roadmap item that needs a run by the owner is ticked by the owner with the run recorded
    - a test beside the roadmap tests asserts that the rows AD-028 to AD-030 are `active`
    - the README section "Metrics" names `body`, the section "Gateway answers" says below its table that an upstream redirect is relayed and never followed and that a body that fails after the headers ends the connection in the middle of the body with the line of criterion 12, and the "Upgrade note" names the redirect change and says that it also closes a leak: until now a redirect the gateway followed sent the client's request headers, an API key among them, to the host the `Location` named; a test beside the README tests asserts `Upstream response body ended early`, `error="body"` or the word `body` in the metrics list, and `never followed`

## Out of scope

| Excluded | Why |
| --- | --- |
| A setting for the pool's idle time, a shorter fixed idle time, or a retry turned on by default | `retries` already sends an idempotent request without a body again, on the same target too; what is left, a request with a body and an endpoint without `retries`, needs a config field or a new default and so a plan of its own; the behavior is pinned by criterion 16, named in the README by criterion 17 and written up by criterion 42, see Q4 |
| A header read timeout, an idle timeout or a connection limit for inbound connections | a new capability the reviews of Milestones 2A and 3 already left out; written up by criterion 42 |
| Making the upstream clients ignore the proxy variables | a behavior change with deployments that may rely on it; written up by criterion 42 |
| A test in `cargo test` for an upstream host name that does not resolve | it needs a resolver, which is the network; the probe of 2026-12-13 saw `502` and `error="connect"`, and the page of results says so under `## Failure tests` |
| Ticking the soak item or the sustained run item, creating `main`, tagging `v0.0.1`, changing the crate version | the first two need runs only the owner can make; the rest follow them |
| Load from a second machine, a network between the programs, or a real service as the upstream of the load test | one machine is what exists here; the page says what that does to the numbers |
| HTTP/2 to the upstream, WebSocket, gRPC, HTTP/3 in the load matrix | not proxied features of `v0.0.1`, see `ROADMAP.md` |
| A latency or throughput target that fails the build | a target is a service level, not a criterion; the script's rules are about the run being valid, not about how large a number is |
| Running the load or soak scripts, or `shellcheck`, in CI | minutes of load on a shared runner, and tools the workflows do not hold; AD-026 keeps the workflows as they are |
| Profiling or tuning the gateway for a better number | the milestone measures; a change for speed is its own plan with these numbers as its baseline |
| Changing the frequency governor or other machine settings | it needs root and would publish numbers from a machine state nobody runs; the report names the governor |
| Splitting `src/main.rs` into modules | as in Milestones 3 to 5; new tests may go into new files |
| Sending issues to GitHub | nothing is sent in this work; the texts are written for the owner by criterion 42 |

## Assumptions

| Assumption | Chosen default | Rationale | Confirmed? |
| --- | --- | --- | --- |
| Scope of the integration tests | only the gaps of the audit, through the binary, plus routing through the router | the checks are already proven in process; proving them twice the same way adds nothing | y |
| Upstream redirects | relayed for every method, never followed, fixed now | a second upstream call outside AD-012 and a client that never sees its redirect are defects, and the fix is one line | y |
| A body that fails after the headers | one `ERROR` line and a count under `error="body"`, fixed now | an operator must be able to see that clients receive broken bodies | y |
| A request that meets a closing upstream connection | pinned by tests with and without `retries`, named in the README with `retries` as the cure for idempotent requests, written up; no code change | `retries` already covers what can be sent twice; the rest needs a setting or a new default | y |
| Load tool | `k6` 2.0.0, a closed loop and a fixed rate per row | it is installed and does fixed rate, percentiles and a JSON summary | y |
| Upstream of the load and soak tests | a Cargo example on `axum`, no new dependency | in the repository, pinned by the lock file, and faster than the gateway in the probe | y |
| Load matrix | the ten rows of criterion 22, default log level, 30 seconds per run, CPUs pinned with `taskset` | covers plain, auth with limits not hit, TLS in both protocols, and a large body each way, in about 12 minutes | y |
| Where numbers live | `docs/battle-testing.md` only, linked from the README | one copy of every number | y |
| Soak length and the roadmap box | 30 minutes plain and 10 minutes TLS, the duration an argument; the box stays unchecked until a run of 24 hours by the owner | half an hour cannot show a growth that takes hours | y |
| Soak pass rule | the growth bounds of criterion 32 and the end checks of criterion 34 | fixed before any run, so a result cannot shape its own rule | y |
| Sustained run | a runbook, a script and a pass rule of 7 days; the box stays unchecked | an agent cannot run a service for days | y |
| Defects found while building | fixed with a regression test when small by the bound of criterion 41, otherwise written up | `AGENTS.md` asks for an issue, and nothing is sent to GitHub here | y |
| Must never list | the eleven rows above | drawn from the five roadmap items, the orchestrating request and AD-001 to AD-027 | y |
| Dependencies and delivery | no new dependency; scripts by hand, checked with `shellcheck` from the actionlint image; `cargo +1.92.0`; this branch; one commit per slice; three decisions; nothing pushed | as in every milestone | y |
| What stays out of `cargo test` | a name that does not resolve, inbound clients that send nothing | the first needs the network; the second is a missing capability, not a failing one | y |

**Open questions:** none - all resolved or logged above.

## Answers

The user was not available for questions during planning. Their standing instruction is quoted on each line, and each question records the recommended option, which that instruction selects.

- Q1 how much of roadmap item 1 is built. Options: A, only what the audit found missing: routing, `strip_prefix`, the timeouts, `405`, `413`, `429`, `503`, a kept connection and a refused target through the binary, and routing through the router (recommended); B, a second full suite of every check through the binary. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 1, 2, 3, 4, 5, 6 / Assumptions
- Q2 what the gateway does with an upstream redirect, which the probe showed it follows for `POST` on `301` and `302` and for every method on `303`. Options: A, relay every `3xx` with its `Location` and never follow, fixed in this milestone with a regression test (recommended; it is also a security fix, because a followed redirect hands the client's headers to the host the `Location` names); B, keep following and document it; C, a per-endpoint setting. Reply: "Start working on it and follow all the recommended." - option A taken - criterion 10 / Assumptions / AD-028
- Q3 what the gateway does when the upstream fails after the response headers, which today leaves no trace. Options: A, one `ERROR` line `Upstream response body ended early` and one count under `rapig_upstream_errors_total{error="body"}`, which also counts the existing `total_ms` cut (recommended); B, the log line only; C, leave it. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 12, 13 / Assumptions / AD-029
- Q4 what is done about a request that meets a pooled connection the upstream is closing, which gets `502`. Options: A, pin the behavior with tests, with and without `retries`, name it in the README and the page of results with `retries` as what an operator sets for idempotent requests without a body, and write the issue text for what is left, a request with a body and an endpoint without `retries`; no code change in this milestone (recommended: `retries` already sends such a request again, on the same target when it is the only one, as the break round probed; the rest needs a config field or a new default); B, turn one retry on by default for every endpoint, now; C, add an idle time setting for the pool, now. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 14, 16, 17, 42 / Assumptions / Out of scope
- Q5 which tool makes the load. Options: A, the installed `k6` 2.0.0, each row once as a closed loop of 64 users and once at a fixed arrival rate (recommended); B, the installed `ab`, which has no fixed rate and no `p(99.9)`; C, a new development dependency. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 21, 22, 23 / Assumptions
- Q6 what the upstream of the load and soak tests is. Options: A, `examples/bench_upstream.rs`, a small `axum` server built from the crate's own dependencies (recommended); B, `nginx` in a container; C, a script in another language. Reply: "Start working on it and follow all the recommended." - option A taken - criterion 20 / Assumptions / AD-030
- Q7 what the load test covers and how it is pinned. Options: A, the ten rows of criterion 22, with the upstream alone as the baseline of each kind, the default log level plus one row at `warn`, 30 seconds per run, and the three programs on separate CPU lists with `taskset` (recommended); B, the plain proxy only. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 21, 22, 24, 25, 26 / Assumptions
- Q8 where the numbers are published. Options: A, in `docs/battle-testing.md` as the script's report word for word, with the README linking it and holding no number (recommended); B, in the README. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 28, 29, 43 / Assumptions / AD-030
- Q9 how long the soak of this work session is, and whether it ticks the roadmap item. Options: A, 30 minutes over plain HTTP and 10 minutes over TLS, each published under its real duration, the duration an argument, and the roadmap item left unchecked until the owner has run at least 24 hours (recommended, the honest one: a short soak cannot show a growth that takes hours); B, tick the item after the short soak. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 33, 35, 36, 44 / Assumptions
- Q10 what makes a soak pass. Options: A, medians of the last fifth against the second fifth: memory at most 10 percent or 4096 kB more, descriptors at most 8 more, threads at most 2 more; plus the end checks of criterion 34 (recommended); B, a reading by eye of a chart. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 31, 32, 34 / Assumptions
- Q11 what is done for the sustained run. Options: A, a script that runs the image in front of the owner's service and samples it, a runbook with what to watch and a pass rule of at least 7 days, a result table that reads `not run yet`, and the roadmap item left unchecked (recommended); B, a run of an hour in front of a public test service, ticked. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 38, 39, 40, 43, 44 / Assumptions / Out of scope
- Q12 what happens to a defect a test or a run finds. Options: A, fixed at its cause with a regression test in the same slice when the fix needs no new config field, dependency or changed decision and stays within one function's worth of code; otherwise no code change and an issue text in `.specs/features/milestone-6-battle-testing/issues.md` for the owner to file (recommended); B, every defect is only written up. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 41, 42 / Assumptions
- Q13 what must never happen, with the eleven rows of Must never as the recommended list. Reply: "Start working on it and follow all the recommended." - that list taken - criteria 10, 11, 12, 13, 16, 19, 26, 27, 28, 30, 35, 37, 40, 43, 44, 45 / Assumptions
- Q14 what stays out of `cargo test`. Options: A, an upstream name that does not resolve, which needs a resolver, and inbound clients that send nothing, which is a missing limit; both are named on the page and the second is written up (recommended); B, tests that need the network. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 42, 45 / Assumptions / Out of scope
- Q15 housekeeping. Options: A, no new dependency of any kind, the scripts run by hand and by `make`, checked with `shellcheck` from the actionlint image, every cargo command as `cargo +1.92.0`, this branch, one commit per slice, three decisions written to `.specs/STATE.md`, nothing pushed, no `main` and no tag (recommended). Reply: "Start working on it and follow all the recommended." - option A taken - criteria 20, 30, 44, 45, 46 / Assumptions

## Differences from the source

None - the product matches the source

## Sources

- `ROADMAP.md`, section "Milestone 6: Battle Testing", the five unchecked items - binding - what this plan delivers, and which two items it leaves open
- `AGENTS.md` - binding - no code comments, Plain English, an issue for an observed defect, `main` does not exist yet
- `.specs/STATE.md` AD-001 to AD-027 - binding - the order of checks, the answers, the breaker and retry rules, the log rule, the metrics rules, the reload, the image and the workflows
- The orchestrating request for this plan - binding - the honesty rules for published numbers, the soak length and the sustained run, the tools on this machine, `cargo +1.92.0`, vertical slices, nothing pushed
- The notes left open by the reviews under `.specs/features/*/review.md` - non-binding - user: "Start working on it and follow all the recommended." - candidates for the failure tests: the body cut without a log line (2A), redirects followed (3), no inbound limits (2A, 3), the proxy variables (4)
- The planner's probes of 2026-12-13 on `c792cfa` - binding - the three behaviors of the Problem section and the tool checks of External behavior
- The break round of 2026-12-13, as the orchestrator reported it - binding - the four high findings and the two notes on the `**Break the plan:**` line
