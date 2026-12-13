# Milestone 4 Observability

**Approved**: 2026-12-13 - user: "Start working on it and follow all the recommended."
**Settled mid-build:** none
**Review:** sent at 0abe650 - reviewed: the work does what the plan asks; 1 finding, low - F1 the `Trace flush did not finish` warning is written at shutdown when no span was waiting, every time the drain used the whole shutdown timeout and in 8 of 40 stops with `--shutdown-timeout 0` (`src/main.rs:968-977`). No collector failure delayed or failed a request, the export ignored the proxy variables, `promtool` and a real OpenTelemetry Collector accepted the outputs, and the test suite passed 18 runs, with one thread and under load included. See `review.md`
**Fix pass:** done - F1 the exporter counts its unsent spans, those queued and those of a batch whose call has not ended, and `Trace flush did not finish` is written only when that count is above zero at the deadline, so an empty exporter never warns, whether the drain used the whole shutdown timeout or the timeout is `0`; exit code and exit time are unchanged; `test_an_empty_exporter_never_warns_that_the_flush_did_not_finish` covers both shapes, and `test_the_flush_ends_at_the_shutdown_timeout_or_a_second_signal` still proves the warning when a span is really lost
**Break the plan:** round 1 - critical: 0, high: 2 - H1 a default `reqwest` client uses the system proxy (`reqwest-0.13.4/src/async_impl/client.rs:309`, `:415`), so `HTTP_PROXY`, `HTTPS_PROXY` or `ALL_PROXY` would have moved the span export to another host, a variable the operator did not set for the gateway: the exporter client is now built with `.no_proxy()` (Landing door 4, criteria 11 and 21, the Must never row on outside variables, a new External behavior row). H2 the same client follows a `307` or `308` from the collector address up to ten times and would have posted the batch again to the `Location` host and counted it as sent: the exporter client is now built with `.redirect(reqwest::redirect::Policy::none())`, and a `3xx` is a failed call (door 4, criteria 21 and 26, the same rows). Lower findings folded in: the latency histogram is labelled by `endpoint` and `status_class` and no longer by the exact status, so an upstream that echoes a status a client chose cannot grow a full set of bucket lines per status, while the request counter keeps the exact code (Q3, criteria 2, 3 and 4, door 1); a `200` whose body reports rejected spans writes a warning (new criterion 37); an OTLP endpoint whose path ends in `/v1/traces` is refused at startup (criterion 12). Q2 changed because of the finding that an always-on `/metrics` on the public listener tells any client every configured endpoint path, those behind `auth` included: metrics are now off unless `--metrics-addr` or `RAPIG_METRICS_ADDR` is set, and are then served at `/metrics` on that separate plain HTTP listener only; `/metrics` on the listen address is not a gateway path and not reserved (Q2, S1 reworked, new criteria 38 and 39, door 1, the Must never rows on metrics, AD-020). New criteria keep their numbers out of order so that no other number moves. Checked and held: the shutdown cannot be held past the flush deadline, memory and delay are bounded, `TextEncoder` is there without default features, the OTLP JSON and `traceparent` rules, and the join on `trace_id`

## Problem

Three items of ROADMAP Milestone 4 are unchecked. Together they leave an operator with log lines as the only view into the gateway.

- No number can be read from the gateway. How many requests an endpoint answers, with which status, how long they take, how many are in flight and how often an upstream fails can only be worked out by parsing log lines. The router has two routes of its own, `/healthz` and `/readyz` (`src/main.rs:964-971`), and neither says anything about traffic. The only count the process keeps is `IN_FLIGHT` (`src/main.rs:65`), which is read once, at shutdown (`src/main.rs:867`).
- A request cannot be followed through the gateway. A `traceparent` header that a client sends is forwarded like any other header (`src/main.rs:1378-1384`), so the gateway appears in no trace, the time it adds is invisible, and a request that arrives without `traceparent` reaches the upstream with no trace context at all. Nothing is exported anywhere.
- The logs call the request ID `trace_id` (`src/main.rs:1139-1144`, written at 19 places from `:1149` to `:1605`). It is the value of `x-request-id`, a UUID or whatever the client sent, and no tracing system knows it, so a log line cannot be joined with a trace.

The evidence is the code itself and the three unchecked lines in `ROADMAP.md`; no incident report exists.

When this ships: Prometheus scrapes `/metrics` on a metrics address the operator names, apart from the address clients use, and reads, per endpoint and status code, the request count, per endpoint and status class a latency histogram, per endpoint the requests in flight, and per endpoint the upstream attempts that failed; an operator who names an OTLP collector gets one span per proxied request, in the trace the client started or in a new one, and every upstream receives a `traceparent` that names the gateway's span; and the log lines of that request carry the same trace ID, so a log line and a trace can be joined. A deployment that does not name a collector sends its upstreams what it sends today and keeps `trace_id` as it is today, and a deployment that names no metrics address opens no second port.

## Must never

| Must never | Mechanism | Criterion |
| --- | --- | --- |
| A collector that is down, does not answer or answers with an error delays or fails a request | a finished span is handed over with `try_send` on a bounded queue, which never waits, and the export runs in one background task with a 10 second limit per call | 26, 27 |
| Spans pile up in memory while the collector is away | the queue holds at most 2048 spans, a span that does not fit is dropped and counted, and a failed batch is dropped, not kept | 26, 27 |
| The gateway does not exit after a shutdown signal because spans are still waiting, or a flush outlives the shutdown timeout | the flush runs after the drain and ends at the shutdown timeout counted from the signal, and a second signal ends it at once | 30, 31 |
| A secret, a token, a header value, a query string, user information of a URL or a request path reaches a metric label or a span (AD-014) | a label value is a configured endpoint path, a status code or a word from a fixed list; a span holds the method out of a fixed list, the configured endpoint path and the status code, and nothing else from the request | 2, 22, 32 |
| A client grows the number of metric series without bound by sending new paths, methods or headers, or by making an upstream answer with statuses of its choice | the `endpoint` label is the configured `path` of the matched endpoint or the one word `unmatched`, never the request path, no label is taken from a request header, and the histogram, which writes 16 lines per series, is labelled by one of six status classes and not by the status code | 2, 3, 4 |
| One request with unusual bytes makes the collector refuse a whole batch of spans | trace and span IDs are generated, or accepted only as lowercase hexadecimal of the exact length, and no free text from the request is written into a span | 14, 22 |
| A deployment that named no collector sees its upstream headers or its `trace_id` change | without `--otlp-endpoint` the gateway neither reads nor writes `traceparent` and `tracestate`, and `trace_id` keeps the request ID | 16, 18 |
| Tracing turns on, or spans go to another host than the one the operator named, because of a variable that was not set for the gateway, such as `OTEL_EXPORTER_OTLP_ENDPOINT` or `HTTP_PROXY` put there for another program, or because the collector address answered with a redirect | only `--otlp-endpoint` and `RAPIG_OTLP_ENDPOINT` are read, no OpenTelemetry SDK that reads `OTEL_*` on its own is linked, and the exporter's HTTP client is built with `.no_proxy()` and follows no redirect | 11, 21, 26 |
| A client removes or forges the gateway's `traceparent` on the way to the upstream, for example with `Connection: traceparent` or with two header fields | the gateway sets its own `traceparent` after the hop-by-hop filter and after the forwarded headers (AD-002), replacing every value the client sent | 15 |
| The `x-request-id` a client and an upstream see changes (AD-001) | the request ID layers are not touched, and the header rule is carried over into AD-019 word for word | 19 |
| The address of the collector with a credential inside is written to a log or an error | a value with user information is refused at startup without being printed, and an export error is logged without its URL | 12, 26 |
| A client of the public listener reads the metrics, and with them every configured endpoint path, those behind `auth` included, and the traffic numbers | the metrics are served only on the metrics address, a listener of its own that does not exist unless the operator sets it, and the listen address never answers `/metrics` itself | 1, 6 |
| A scrape is refused by `auth`, a rate limit, a concurrency limit, a request limit or TLS, or a scrape or a health probe shows up as traffic of an endpoint | the metrics listener serves one route and passes no check, and only requests that reach `proxy_handler` are counted and traced | 1, 5, 24 |
| An upstream route at `/metrics`, or an endpoint whose `path` is `/metrics`, stops working after the upgrade | `/metrics` on the listen address is not a gateway path and not reserved: it goes to the endpoints like any other path | 6 |
| A metrics address that cannot be bound leaves the gateway running without metrics and without a word, or the metrics listener keeps the gateway from exiting | a bind failure is a startup failure in the shape of AD-003, the metrics listener closes at the shutdown signal, and the exit does not wait for it | 38, 39 |
| The in-flight gauge of an endpoint stays above zero after its requests ended, because a client went away or a request was refused | the gauge is lowered by a guard that is dropped on every path, together with the existing `InFlight` guard | 8 |
| An operator learns from a broken log query what changed | upgrade note in the README | 20 |

## External behavior

No third-party system is written to except the collector the operator names, and what is sent there is the span of criterion 21. The rows below are library, tool and protocol behavior the plan relies on. `sandbox` rows come from a throwaway probe crate at `/tmp/claude-1001/s/310945027494/scratchpad/m4probe`, outside the repository, that copied `Cargo.toml` and `Cargo.lock`, added the crates named in each row and ran under `cargo +1.92.0` on 2026-12-13, with the network up; from the Docker images `otel/opentelemetry-collector:latest` (otelcol 0.167.0, OTLP receiver v1.73.0) and `prom/prometheus:latest` (promtool 3.17.0), pulled the same day; and they ran against axum 0.8.9, hyper 1.10.1, reqwest 0.13.4, tokio 1.52.4, aws-lc-rs 1.17.1 and prometheus 0.14.0. `doc` rows quote the vendored sources under `~/.cargo/registry/src` or a published specification. The probe directory may be gone when the build starts; each row says what was run so the builder can run it again.

| Behavior relied on | Verified by | Evidence |
| --- | --- | --- |
| The network can fetch the one crate that is not in `Cargo.lock`: `prometheus` 0.14.0 with `default-features = false` builds on Rust 1.92.0 and adds exactly 1 package to the lock, `prometheus` itself; its other dependencies (`cfg-if`, `fnv`, `lazy_static`, `memchr`, `parking_lot`, `thiserror`) are in the lock already | sandbox | 2026-12-13: `cargo +1.92.0 info prometheus` printed `version: 0.14.0`, `rust-version: 1.81`; `cargo +1.92.0 fetch` and `cargo +1.92.0 build` of the probe passed; the package list is the difference of the two lock files, 221 packages before and 222 after |
| A `prometheus::Registry::new()` is separate from every other registry in the process. `TextEncoder` writes, for each family that has a series, `# HELP`, `# TYPE` and the series; a family without a series is left out, so an empty registry encodes to an empty body; families come in the order of their names and series in the order of their label values; a label value has `\`, `"` and line feed written as `\\`, `\"` and `\n`; a histogram writes one `_bucket` line per bound with `le`, then `le="+Inf"`, then `_sum` and `_count`, with cumulative counts; `format_type()` is `text/plain; version=0.0.4` | sandbox | 2026-12-13 probe: an `IntCounterVec`, a `HistogramVec` with the 13 bounds of criterion 3, and an `IntGaugeVec` on one registry printed text in the form of the Surface example, with the histogram still labelled `status` as the plan stood before the break round; three observations of 0.005, 0.0051 and 61 gave `le="0.005"` 1, `le="0.01"` 2, `le="60"` 2, `le="+Inf"` 3, `_sum` 61.0101, `_count` 3; the label value `/we"ird\pa<LF>th` printed as `/we\"ird\\pa\nth`; before any series the body was `""`. `prometheus-0.14.0/src/registry.rs:126`, `src/encoder/text.rs:15`, `:17`, `:260` |
| The text the `prometheus` crate writes is accepted by Prometheus itself | sandbox | 2026-12-13: `docker run --rm -i --entrypoint promtool prom/prometheus:latest check metrics < metrics.txt` on the probe output, with the names, labels and help texts of this plan, exited `0` and printed nothing |
| An OpenTelemetry Collector accepts `POST /v1/traces` with `Content-Type: application/json` and the JSON body of the Surface example, answers `200` with `{"partialSuccess":{}}`, and reads from it the trace ID, the span ID, the parent span ID, the name, the kind `Server`, both times, the attributes with their types and the status `Error` | sandbox | 2026-12-13: the probe posted the body with `reqwest` to otelcol 0.167.0 running with an `otlp` receiver on HTTP and a `debug` exporter at `verbosity: detailed`; the collector log printed `Trace ID: 4bf92f3577b34da6a3ce929d0e0e4736`, `Parent ID: b7ad6b7169203331`, `ID: 00f067aa0ba902b7`, `Name: GET /todos`, `Kind: Server`, `Status code: Error`, `http.response.status_code: Int(502)`, `http.route: Str(/todos)`, the resource `service.name: Str(rapig)` and the scope `rapig 0.1.0`; a span without `parentSpanId` and without `status` printed an empty parent and `Status code: Unset` |
| The same JSON body is a valid `ExportTraceServiceRequest` for the official protocol types | sandbox | 2026-12-13 probe: `serde_json::from_value` into `opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest` (`opentelemetry-proto` 0.33.1, features `gen-tonic-messages`, `trace`, `with-serde`, in the probe only) gave the 16 and 8 ID bytes, `kind=2`, both times as numbers and `IntValue(502)` |
| The collector refuses a whole request with `400` when one span in it holds an ID that is not hexadecimal of the right length | sandbox | 2026-12-13 probe: a body with `"traceId":"zz"` got `400` with `ID.UnmarshalJSONIter: length mismatch`; this is why criteria 14 and 22 let no ID and no free text from a request into a span |
| OTLP over HTTP with JSON: the path for traces is `/v1/traces`, the default port is `4318`, the content type is `application/json`, `traceId` and `spanId` are hexadecimal strings, enum fields are integers, 64 bit integers are decimal strings, keys are in lowerCamelCase, a success is `200`, and a server should accept the binary and the JSON form on the same port. A client should retry `429`, `502`, `503` and `504`; this plan does not, see Q12 | doc | https://opentelemetry.io/docs/specs/otlp/ read on 2026-12-13, sections "OTLP/HTTP", "JSON Protobuf Encoding" and "Failures" |
| W3C Trace Context: `traceparent` is `version-traceid-parentid-flags` in lowercase hexadecimal with 2, 32, 16 and 2 characters; version `ff`, an all-zero trace ID and an all-zero parent ID are invalid; a higher version is parsed from its first 55 characters when what follows is the end or `-`, and the outgoing header is written as version `00`; the lowest flag bit is `sampled` and the other bits are sent as zero; when `traceparent` cannot be parsed a new one is created and `tracestate` is deleted; a `tracestate` without `traceparent` is discarded; `tracestate` may be forwarded unchanged when `traceparent` changes. The document does not say what to do with two `traceparent` fields | doc | https://www.w3.org/TR/trace-context/ read on 2026-12-13, sections 3.2.2, 3.2.2.5, 3.2.4, 3.3, 3.5, 4.2 and 4.3; criterion 14 treats two fields as invalid |
| A `reqwest` call with a client timeout ends with an error at the timeout when the server accepts the connection and never answers; the `Display` of the error holds the request URL, and `without_url()` removes it | sandbox | 2026-12-13 probe: a `POST` with a 300 ms timeout to a listener that holds connections ended after 301 ms with `is_timeout()` true; `error sending request for url (http://127.0.0.1:<port>/v1/traces)` became `error sending request` |
| A default `reqwest` client sends its requests through the proxy named by `HTTP_PROXY`, `HTTPS_PROXY` or `ALL_PROXY`, and follows up to ten redirects, posting the body again for `307` and `308`; `.no_proxy()` turns the first off and `.redirect(reqwest::redirect::Policy::none())` the second, after which a `3xx` is returned to the caller as the response | doc | found by the break round on 2026-12-13, which also probed the proxy for a loopback address: `reqwest-0.13.4/src/async_impl/client.rs:309` `auto_sys_proxy: true`, `:310` `redirect::Policy::default()`, `:415` `ProxyMatcher::system()`, `:1386` `redirect`, `:1430` `no_proxy`; `src/redirect.rs:161-163` `Policy::limited(10)`. Criteria 11 and 26 prove both through the gateway |
| `tokio::sync::mpsc::Sender::try_send` returns at once, with an error when the channel is full, and never waits | doc | `tokio-1.52.4/src/sync/mpsc/bounded.rs:924` and the text above it: "Attempts to immediately send a message on this `Sender`", "returns an error if the channel is closed or the buffer is full" |
| `aws_lc_rs::rand::fill` fills a byte slice with random bytes from the system and returns a `Result` | sandbox | 2026-12-13 probe: 16 bytes filled, not all zero; `aws-lc-rs-1.17.1/src/rand.rs:205`. `aws-lc-rs` is a direct dependency since Milestone 3 |
| When a client closes its connection while its request waits for the upstream, `hyper` drops the handler's future, so a guard held by the request is dropped | test | `test_slot_is_returned_when_the_client_goes_away` (`src/main.rs:3015`) proves it for the concurrency slot; `hyper-1.10.1/src/proto/h1/conn.rs:491` is where an HTTP/1.1 connection notices the end of the stream |
| An `axum` route added with `get` beside the fallback answers `GET` and `HEAD`, and every other method with `405` and `Allow: GET,HEAD` | test | `test_health_routes_allow_only_get_and_head` (`src/main.rs:3410`) proves it for `/healthz` and `/readyz` |
| The OpenTelemetry SDK was the alternative: `opentelemetry` 0.33.1, `opentelemetry_sdk` 0.33.1 and `opentelemetry-otlp` 0.33.1 with `default-features = false` and the features `trace`, `http-proto` and `reqwest-blocking-client` resolve with this lock file, build on Rust 1.92.0, share the one `reqwest` 0.13.4 and pull no `tonic`, but add 24 packages to the lock, run the export on a thread of their own with a blocking `reqwest` client, and read many `OTEL_*` variables by themselves | sandbox | 2026-12-13: `cargo +1.92.0 fetch` and `cargo +1.92.0 build` passed; the lock grew by `anyhow`, `async-trait`, `either`, `futures-executor`, `getrandom` 0.3.4, `itertools`, the five `opentelemetry` crates, `portable-atomic`, `ppv-lite86`, `prost`, `prost-derive`, `rand` 0.9.5, `rand_chacha`, `rand_core` 0.9.5, `r-efi` 5.3.0, `syn` 3.0.10, `wasip2`, `wit-bindgen`, `zerocopy`, `zerocopy-derive`; `cargo +1.92.0 tree -i reqwest` showed one version. `opentelemetry_sdk-0.33.1/src/trace/span_processor.rs:571` starts the thread; `grep -rno "OTEL_[A-Z_]*"` over the two crates lists `OTEL_BSP_*`, `OTEL_TRACES_SAMPLER_ARG`, `OTEL_RESOURCE_ATTRIBUTES`, `OTEL_SERVICE_NAME`, `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TIMEOUT` and more |

## Shape

This reuses `proxy_handler` and its order of checks (AD-007, AD-015), the startup settings of AD-004 and the startup failure path of AD-003, the shutdown drain of Milestone 2A, `log_url` and `without_url()` of Milestone 3, `serde_json`, `reqwest` and `aws-lc-rs`, which are direct dependencies already, and the text encoder of the `prometheus` crate; it adds that one crate and no OpenTelemetry crate. Every rule that changes an outcome runs where `cargo test` reaches: what is counted, under which labels, what a span holds and what happens to `traceparent` through `app_router` in `src/main.rs` tests, in process and over real connections, with an in-process mock collector that speaks HTTP; the setting, the shutdown flush and what reaches the logs and the collector through the binary with the helpers of `tests/startup.rs`.

The default `stable` toolchain on the development machine is Rust 1.81 and cannot build this edition 2024 crate. Every cargo command in the build is run as `cargo +1.92.0 ...`: `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings`, `cargo +1.92.0 test`.

`src/main.rs` is not split in this milestone, as in Milestone 3. Code that is new, such as the metrics, the trace context and the span exporter, may live in new modules; where is the builder's choice. In-process tests build the exporter with a small queue, a small batch, a short interval and a short call limit, so no test waits for the production values; the production values are constants.

1. process start -> `resolve_settings` (exists) - also reads `--metrics-addr` and `--otlp-endpoint` with their variables, and refuses an OTLP endpoint that is not a usable collector address (doors 1 and 3)
2. `run` (exists) - when the OTLP endpoint is present, starts the `span exporter` (new): one bounded queue and one background task that posts batches to the collector (door 4)
3. `app_router` (exists) - builds the `metrics registry` (new) with one in-flight series per endpoint; the routes of the listen address do not change
4. `run` (exists) - binds the listen address as today and, when the metrics address is present, a second plain listener that serves only `metrics_handler` (new); a bind failure of either stops the start (door 1)
5. client request -> request ID layers (exists) -> `proxy_handler` (exists) - notes the time; with tracing on it reads `traceparent` through the `trace context` (new) and continues that trace or starts one; from here every log line of the request carries `request_id`, and `trace_id` holds the trace ID with tracing on (door 2)
6. `proxy_handler` (exists) - runs its checks in today's order and hands a matched request to `endpoint_handler` (exists), which raises the in-flight gauge of the endpoint until the response body ends
7. `endpoint_handler` (exists) - builds the upstream headers in the order of AD-002 and then, with tracing on, sets the gateway's own `traceparent` (door 3); each attempt that ends without response headers is counted as an upstream error
8. `proxy_handler` (exists) - when the status of the answer is known, counts the request and observes its duration in the `metrics registry` (new), and with tracing on and a sampled trace hands one finished span to the `span exporter` (new) without waiting
9. `span exporter` (new) -> collector - posts the waiting spans as OTLP JSON to `/v1/traces`, through no proxy and following no redirect; a call that fails drops its batch and writes one warning (door 4)
10. Prometheus -> metrics listener -> `metrics_handler` (new) - answers `GET /metrics` with the text of the `metrics registry` (new), without any check
11. shutdown signal -> `run` (exists) - closes both listeners, drains the listen address as today, then lets the `span exporter` (new) send what waits until the shutdown timeout has passed since the signal
12. out: the relayed response or the gateway's own answer, the upstream request with `traceparent`, the metrics text on the metrics address, and batches of spans to the collector; nothing is persisted

```mermaid
sequenceDiagram
    participant O as Operator
    participant S as resolve_settings
    participant R as run
    participant A as app_router
    participant C as Client
    participant H as proxy_handler
    participant E as endpoint_handler
    participant U as Upstream target
    participant X as span exporter
    participant L as Collector
    participant M as Prometheus
    participant G as metrics_handler
    O->>S: 1. flags and variables, with --metrics-addr and --otlp-endpoint
    O->>R: 2. start the span exporter when tracing is on
    R->>A: 3. metrics registry
    R->>G: 4. second listener on the metrics address, when it is set
    C->>H: 5. request, trace context read from traceparent, request_id and trace_id for the logs
    H-->>C: 6. 414, 431, 400 or 404, counted as unmatched
    H->>E: 6. matched request, in-flight gauge up
    E-->>C: 6. 405, 429, 401, 503 or 413, counted for the endpoint
    E->>U: 7. upstream call with the gateway's traceparent
    U-->>E: response, or an upstream error that is counted
    E-->>H: answer
    H->>X: 8. count and duration into the metrics registry, one finished span with try_send
    H-->>C: response
    X->>L: 9. POST /v1/traces, OTLP JSON, no proxy, no redirect
    L-->>X: 200, or a failure that drops the batch
    M->>G: 10. GET /metrics on the metrics address
    G-->>M: 200 with the text of the metrics registry
    O->>R: 11. SIGTERM, both listeners close, drain, then the span exporter sends what waits
    R->>X: 11. flush until the shutdown timeout
```

**Changes underneath**

| Front | What changes |
| --- | --- |
| domain | "`trace_id`" meant the request ID in every log line and now means the W3C trace ID while tracing is on, and the request ID otherwise - read by operators' log queries and by the test helper `LogBuffer::lines_for` (`src/main.rs:1632-1639`), which runs with tracing off and keeps working. "The listener" meant the one socket on the listen address, and the process can now hold a second one, on the metrics address, which serves nothing but the metrics. "In flight" meant the one process-wide count the shutdown reads (`IN_FLIGHT`, `src/main.rs:65`, `:867`), which stays as it is; the gauge is a second count, per endpoint and per router. "`traceparent`" was a header the gateway passed along like any other, and with tracing on it is a header the gateway reads and writes |
| stored data | nothing to migrate - the gateway stores nothing. Counts and waiting spans live in memory and are gone at exit, which is what Prometheus expects of a counter |
| readers | Prometheus reads `/metrics` on the metrics address; a collector receives spans; an upstream receives the gateway's `traceparent` and, for a new trace, no client `tracestate`; operators' log queries see `request_id` on every request line and, with tracing on, a `trace_id` of 32 hexadecimal characters; the `Gateway listening on` line gains `gateway.metrics` and `gateway.tracing` - criteria 1, 11, 13, 14, 17, 18, 20, 21, 38 |
| shared code | `app_router` (`src/main.rs:912`) keeps its signature and builds a router with tracing off and a registry of its own - its 21 call sites (`grep -n "app_router(" src/main.rs`: `run` at `:791` and 20 in tests) do not change; a router with tracing on, and the small router of the metrics listener over the same registry, are built through a second constructor that takes the exporter, used by `run` and by the new tests. The router of the listen address (`src/main.rs:964-971`) keeps its two health routes and its fallback and gains no route. `proxy_handler` (`src/main.rs:1132`) gains the observation around its checks - its only caller is the fallback at `:967`. `endpoint_handler` (`src/main.rs:1234`) gains the gauge, the `traceparent` step after `set_forwarded_headers` (`:1384`) and the error count in the attempt loop (`:1504-1527`) - callers `:1219` and `:1225`. The 19 log sites of `trace_id` (`grep -n '"trace_id"' src/main.rs`, `:1149` to `:1605`) each gain `request_id`; the tests that filter on `"trace_id":"<request id>"` run with tracing off and keep passing. `Settings`, `usage` and `resolve_settings` (`src/main.rs:568`, `:581`, `:623`) gain two settings - `test_help_prints_the_settings_and_exits_with_zero` (`tests/startup.rs:575`) gains the four names, and `spawn_gateway` (`tests/startup.rs:83`) also removes `RAPIG_METRICS_ADDR` and `RAPIG_OTLP_ENDPOINT` from the child environment. `run` (`src/main.rs:830-857`) binds and serves a second listener when the metrics address is set, with a serve call of its own that ends at the same signal. The `Gateway listening on` line (`src/main.rs:842-847`) gains `gateway.metrics` and `gateway.tracing` after its two fields - `tests/startup.rs:849`, `:1500` and `:1558` assert those two fields and keep passing. The shutdown `select!` in `run` (`src/main.rs:859-875`) gains the flush after the drain - the shutdown tests of `tests/startup.rs` (`:872` to `:1003`, `:1627`) run with tracing off and keep passing. `parser::GATEWAY_PATHS` (`src/parser.rs:166`) does not change: `/metrics` is not kept for the gateway, and `src/parser.rs` is not touched by this milestone. `InFlight` (`src/main.rs:67-80`) is unchanged; the gauge guard travels beside it in `slots` (`:1349`). `test_trace_logs_hold_no_secret_header_value_or_query` and `test_tls_trace_logs_hold_no_marker_and_no_key` (`tests/startup.rs:1336`, `:1692`) are joined by the run of criterion 32. `test_readme_example_loads_and_uses_every_field` and `test_readme_lists_every_gateway_answer_in_check_order` (`src/parser.rs:988`, `:1279`) do not change: no config field and no check is added |
| conventions | AD-001 is superseded by AD-019, which keeps its header rule and its layer rule and changes only what the logs call the request ID. AD-002 holds and is extended: `traceparent` is one more header the gateway sets after the filter. AD-003 and AD-004 hold for the new setting. AD-005 is untouched: no config field is added. AD-006 holds and is not used: the listen address gains no gateway route, and `/metrics` there stays an ordinary path. AD-007 and AD-015 hold: no check is added and none moves. AD-014 holds and is extended to metric labels and spans. AD-018 holds for the listen address, which is still one listener, plain or TLS, with `Peer`; the metrics listener is a second, plain one that proxies nothing and reads no `Peer`, and AD-020 records it. Four new decisions are written to `.specs/STATE.md` by criterion 35 |

Data: none - the gateway persists nothing; counts and waiting spans are kept in memory only and are lost at exit.

A span moves through these states, and the last four are where it can end:

```mermaid
stateDiagram-v2
    [*] --> Open : a request reaches proxy_handler with tracing on
    Open --> Abandoned : the client goes away before an answer exists
    Open --> NotSampled : the answer is known and the inbound flag was 00
    Open --> Queued : the answer is known, the trace is sampled, the queue has room
    Open --> Dropped : the answer is known and the queue is full
    Queued --> Sent : the collector answers 2xx
    Queued --> Dropped : the call fails, times out or gets another status
    Queued --> Dropped : the shutdown timeout passes or a second signal arrives
    Abandoned --> [*]
    NotSampled --> [*]
    Sent --> [*]
    Dropped --> [*]
```

## Surface

| Route | In | Out | Status | Who |
| --- | --- | --- | --- | --- |
| `GET /metrics` on the metrics address, plain HTTP, only when that address is set | nothing; a query string is ignored | the metrics in the Prometheus text format, `Content-Type: text/plain; version=0.0.4` | `200`; `405` with `Allow: GET,HEAD` for another method; `404` for every other path | anyone who can reach the metrics address |
| `ANY /<any proxied path>` | unchanged; with tracing on the gateway also reads `traceparent` | unchanged for the client; the upstream request carries the gateway's `traceparent` with tracing on | unchanged, such as `404` and `502`; no status is added | anyone; on an endpoint with `auth`, a caller without the secret or a valid token gets `401` |

The startup settings are a consumed contract (AD-004):

| Setting | Flag | Variable | Default |
| --- | --- | --- | --- |
| Metrics address | `--metrics-addr <addr>` | `RAPIG_METRICS_ADDR` | none: no metrics listener |
| OTLP collector, base URL | `--otlp-endpoint <url>` | `RAPIG_OTLP_ENDPOINT` | none: tracing is off |

The metrics are a consumed contract; dashboards and alerts bind to the names and the labels:

| Metric | Type | Labels | Counts |
| --- | --- | --- | --- |
| `rapig_http_requests_total` | counter | `endpoint`, `status` | proxied requests answered |
| `rapig_http_request_duration_seconds` | histogram | `endpoint`, `status_class` | seconds until the status of the answer is known; bounds `0.005`, `0.01`, `0.025`, `0.05`, `0.1`, `0.25`, `0.5`, `1`, `2.5`, `5`, `10`, `30`, `60` |
| `rapig_http_requests_in_flight` | gauge | `endpoint` | requests of the endpoint between the endpoint match and the end of the response body |
| `rapig_upstream_errors_total` | counter | `endpoint`, `error` | upstream attempts that ended without response headers; `error` is `connect`, `timeout` or `failed` |

`endpoint` is the `path` of the endpoint as the config writes it, or `unmatched`. `status` is the three digit status code of the answer, and `status_class` is `1xx`, `2xx`, `3xx`, `4xx` or `5xx` by its first digit, or `other`. A scrape looks like this:

```text
# HELP rapig_http_request_duration_seconds Seconds from the request to the response headers.
# TYPE rapig_http_request_duration_seconds histogram
rapig_http_request_duration_seconds_bucket{endpoint="/todos",status_class="2xx",le="0.005"} 1
rapig_http_request_duration_seconds_bucket{endpoint="/todos",status_class="2xx",le="0.01"} 2
rapig_http_request_duration_seconds_bucket{endpoint="/todos",status_class="2xx",le="60"} 2
rapig_http_request_duration_seconds_bucket{endpoint="/todos",status_class="2xx",le="+Inf"} 3
rapig_http_request_duration_seconds_sum{endpoint="/todos",status_class="2xx"} 61.0101
rapig_http_request_duration_seconds_count{endpoint="/todos",status_class="2xx"} 3
# HELP rapig_http_requests_in_flight Requests in flight.
# TYPE rapig_http_requests_in_flight gauge
rapig_http_requests_in_flight{endpoint="/todos"} 0
# HELP rapig_http_requests_total Requests answered by the gateway.
# TYPE rapig_http_requests_total counter
rapig_http_requests_total{endpoint="/todos",status="200"} 2
rapig_http_requests_total{endpoint="unmatched",status="404"} 1
# HELP rapig_upstream_errors_total Upstream attempts that ended without a response.
# TYPE rapig_upstream_errors_total counter
rapig_upstream_errors_total{endpoint="/a",error="connect"} 1
```

The log fields are a consumed contract:

| Log field | Tracing off | Tracing on |
| --- | --- | --- |
| `request_id` | the value of `x-request-id` | the value of `x-request-id` |
| `trace_id` | the value of `x-request-id`, as today | the W3C trace ID of the request, 32 lowercase hexadecimal characters |

The header the upstream receives with tracing on is `traceparent: 00-<trace id>-<span id of the gateway>-<01 or 00>`.

The export request is a consumed contract: `POST <otlp endpoint>/v1/traces` with `Content-Type: application/json` and this body, which the collector of the probe accepted. `parentSpanId` is left out for a new trace, `http.route` for an unmatched request, and `status` unless the status code is `500` or above:

```json
{
  "resourceSpans": [{
    "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "rapig" } }] },
    "scopeSpans": [{
      "scope": { "name": "rapig", "version": "0.1.0" },
      "spans": [{
        "traceId": "4bf92f3577b34da6a3ce929d0e0e4736",
        "spanId": "00f067aa0ba902b7",
        "parentSpanId": "b7ad6b7169203331",
        "name": "GET /todos",
        "kind": 2,
        "startTimeUnixNano": "1796000000000000000",
        "endTimeUnixNano": "1796000000250000000",
        "attributes": [
          { "key": "http.request.method", "value": { "stringValue": "GET" } },
          { "key": "http.route", "value": { "stringValue": "/todos" } },
          { "key": "http.response.status_code", "value": { "intValue": "502" } }
        ],
        "status": { "code": 2 }
      }]
    }]
  }]
}
```

## Landing

| One-way door | Literal shape | Alternative rejected |
| --- | --- | --- |
| 1. A metrics address, the metric names and labels, and one new dependency: a setting and a port scrape configs bind to, names dashboards bind to | `rapig --metrics-addr 127.0.0.1:9100` or `RAPIG_METRICS_ADDR`; absent, there is no metrics listener; present, a second listener in plain HTTP answers `GET /metrics` and nothing else, outside TLS, `auth`, CORS and every limit, and a bind failure stops the start. The listen address never answers `/metrics` itself, and the path is not reserved. The four families of the Surface table, all starting with `rapig_`, with `endpoint` as the configured path or `unmatched`, `status` as the exact code on the request counter and `status_class` on the histogram. `Cargo.toml`: `prometheus = { version = "0.14.0", default-features = false }`, one registry per router, never the process-wide default registry | `/metrics` on the listen address beside `/healthz`, always on - any client of the public listener would read every configured endpoint path, those behind `auth` included, and the traffic numbers; this was the plan before the break round. The same route behind a setting that only turns it on - still on the public listener. TLS or `auth` on the metrics listener - settings nobody asked for; the operator binds it to loopback or a private interface. A hand-written text format - the crate is one package and its output was checked with `promtool`. The `metrics` crate with its Prometheus exporter - 32 packages. The request path or the method as a label - a client could create series without bound. The exact status on the histogram - 16 lines per status and endpoint, for ever, for every status an upstream can be made to answer. The status class on the counter too - it hides `429` from `401` and `502` from `504`, which are the answers the gateway itself gives. Process-wide statics - every in-process test shares one process, so counts would leak between tests |
| 2. What the logs call the request ID and the trace ID: fields that operators' queries read | every log line of a request carries `"request_id":"<x-request-id>"`; `"trace_id"` holds the W3C trace ID while tracing is on and the request ID while it is off. AD-019 supersedes AD-001 for this and repeats the rest of it | `trace_id` always a W3C trace ID or absent - every deployment that never asked for tracing would lose the field its queries read. A new name such as `otel.trace_id` beside an unchanged `trace_id` - the roadmap line says the trace ID is used in the logs, and tracing backends look for `trace_id`. Renaming without keeping `trace_id` when tracing is off - a break for no gain |
| 3. The tracing setting and what happens to `traceparent`: a flag scripts bind to and a header upstreams bind to | `rapig --otlp-endpoint http://collector:4318` or `RAPIG_OTLP_ENDPOINT`; an absolute `http` or `https` URL without user information, query or fragment; spans go to `<url>/v1/traces`; no `OTEL_*` variable is read. With tracing on: one valid inbound `traceparent` is continued with its `sampled` flag, anything else starts a new sampled trace and drops the client's `tracestate`; the upstream gets `traceparent: 00-<trace id>-<gateway span id>-<flags>`, set after `X-Forwarded-*` in the order of AD-002. With tracing off neither header is read or written | Honouring `OTEL_EXPORTER_OTLP_ENDPOINT` - it is often set for a whole pod or host for other programs, so the gateway would start tracing unasked, and AD-004 names settings `RAPIG_*`. A `tracing` object in `config.json` - the collector is a property of the deployment like the listen address, not of an endpoint. Propagating a new `traceparent` while tracing is off - every upstream span would point at a gateway span nobody exported. Sampling every request whatever the inbound flag says - a caller that samples one request in a hundred would have every one recorded by all upstreams. User information in the URL as the collector credential - the flag would hold a secret in plain text, which AD-013 rules out for a new field |
| 4. How spans are made and sent: a pattern the codebase does not have, and a shape trace queries bind to | hand-written OTLP over HTTP with JSON through `reqwest` and `serde_json`, no new crate; the exporter's client is built with `.no_proxy()`, `.redirect(reqwest::redirect::Policy::none())` and `.retry(reqwest::retry::never())`, so a batch goes to the named address or nowhere. One span of kind server per proxied request, named `<METHOD> <endpoint path>`, with `http.request.method`, `http.route` and `http.response.status_code`, status error from `500`, resource `service.name` `rapig`. A queue of 2048 spans filled with `try_send`; one task sends up to 512 spans per call, when 512 wait or 5 seconds after the first, with 10 seconds per call; a failed call drops its batch with one warning and is not retried; at shutdown the task sends what waits until the shutdown timeout | The OpenTelemetry SDK with `opentelemetry-otlp` over HTTP and protobuf - 24 packages for one span per request, a thread of its own with a blocking HTTP client, an API that changes with every 0.x release, and some twenty `OTEL_*` variables it reads by itself, which are knobs nobody asked for and a way to turn tracing on from outside; the cost taken instead is a backend that takes only binary protobuf, which needs a collector in front, and an encoder this project owns, pinned by criterion 21 and checked against a real collector. gRPC export - it pulls `tonic`. Retrying a failed batch - it needs a backoff, a second bound and a rule for shutdown, see Q12. The request path, the upstream URL or the client address in the span - free text from a request in a batch is how one request gets a whole batch refused, and how a secret in a path leaves the gateway |

- Nothing else in this change is hard to reverse

## Criteria

Each slice is built end to end and committed on its own, and at each commit the three cargo commands of criterion 36 pass. Each slice updates the README for what it adds. A time bound in an example is what the test asserts. "Through the binary" means a test in `tests/startup.rs` that starts the real gateway with its helpers; "over a real connection" means a test that serves the router on a local port, as the tests of Milestone 2A do; every other example is an in-process test through the router or a unit test. "The metrics" in an example means the body of `GET /metrics` on the router of the metrics listener that shares the registry of the router under test; "the metrics address" and "the listen address" in an in-process example mean those two routers. "The mock collector" is an HTTP server inside the test that records each `POST /v1/traces` with its headers and its body parsed as JSON and answers `200` with `{}` unless the example says otherwise; through the binary it is a thread on a local port like the `upstream` helper. "With tracing on" in an in-process example means a router built with an exporter that points at the mock collector, with the queue size, batch size, interval and call limit the example names. Marker values such as `hunter7` are made up for the tests. The trace ID `4bf92f3577b34da6a3ce929d0e0e4736` and the parent ID `00f067aa0ba902b7` are the examples of the W3C document. A URL in an example is written between single quotes.

### S1: Prometheus reads request counts and latencies from a metrics address (P1)

An operator names a metrics address, points Prometheus at it and sees, per endpoint, how many requests were answered with which status and how long they took, while a client of the gateway sees none of it.

**Acceptance Criteria**

1. WHERE the metrics address is set, the gateway SHALL listen on it in plain HTTP beside its listen address and answer `GET /metrics` there with `200`, `Content-Type: text/plain; version=0.0.4`, `x-request-id` and its metrics in the Prometheus text format as the body, without contacting an upstream, without TLS, `auth`, CORS, a rate limit, a concurrency limit or the request limits of AD-015, and without writing a log line, and SHALL answer every other path on that address with `404`
   - one endpoint `/` with `auth`, `cors`, `rate_limit` of one request and `max_concurrent_requests` of `1`: three `GET /metrics` on the metrics address without the secret → `200` each, without a CORS header, and the mock upstream counted no request
   - `GET /metrics?<9000 bytes>` → `200`; `GET /metrics` with 20000 bytes of headers → `200`
   - `HEAD /metrics` → `200` with an empty body; `POST /metrics` → `405` with `Allow: GET,HEAD`
   - a config without endpoints and no request yet → `200` with an empty body
   - on the metrics address, with the endpoint `/` in front of the counting upstream: `/`, `/healthz`, `/todos/1`, `/metrics/` and `/metrics/x` → `404` each, and the upstream counted no request: the metrics listener proxies nothing
   - through the binary with the TLS settings of Milestone 3 and `--metrics-addr`: a plain HTTP `GET /metrics` to the metrics address gets `200`, while the listen address answers only HTTPS
2. WHEN the status of the answer to a request that reached `proxy_handler` is known THEN the gateway SHALL add one to `rapig_http_requests_total` under the label `endpoint`, which is the `path` of the endpoint the request matched as the config writes it, or `unmatched` when the answer was given before a match or because nothing matched, and the label `status`, which is the three digit status code the client gets
   - endpoint `/todos` in front of the echo upstream: two `GET /todos/1` → the metrics hold the line `rapig_http_requests_total{endpoint="/todos",status="200"} 2`
   - `GET /nope` → `rapig_http_requests_total{endpoint="unmatched",status="404"} 1`; a target of 8193 bytes → `unmatched` and `414`; `/a/../b` → `unmatched` and `400`
   - endpoint `/private` with `auth`, no secret → `endpoint="/private",status="401"`; a method outside `methods` → `405`; over the rate limit → `429`; a closed upstream → `502`; an upstream that answers `503` → `503`; a CORS preflight on an endpoint with `cors` → that endpoint and `200`
   - 100 requests for 100 different paths under `/todos`, each with another query string and another `x-trace` header → exactly one `rapig_http_requests_total` line, with `endpoint="/todos",status="200"` and the value `100`; 100 different paths that match nothing → exactly one line with `endpoint="unmatched"`
   - `GET /todos/hunter7?token=hunter8` with `Authorization: Bearer hunter9` → the metrics hold none of the three markers
   - a request that is retried once on a second target and then answered `200` → counted once, with `200`
   - endpoint `/we"ird` written in the config, request `/we%22ird` → the line holds `endpoint="/we\"ird"`
3. WHEN the status of the answer to a request that reached `proxy_handler` is known THEN the gateway SHALL observe in the histogram `rapig_http_request_duration_seconds`, under the label `endpoint` of criterion 2 and the label `status_class`, which is `1xx`, `2xx`, `3xx`, `4xx` or `5xx` by the first digit of the status code and `other` for every other code, the seconds from the moment `proxy_handler` received the request to that moment, with the bucket bounds `0.005`, `0.01`, `0.025`, `0.05`, `0.1`, `0.25`, `0.5`, `1`, `2.5`, `5`, `10`, `30` and `60`
   - an upstream that answers after 300 ms, one request → `rapig_http_request_duration_seconds_bucket{endpoint="/up",status_class="2xx",le="0.25"} 0`, the `le="+Inf"` line `1`, `_count` `1`, and `_sum` between `0.3` and `5`
   - the 14 `_bucket` lines of one series come in the order of the bounds with `le="+Inf"` last, and no count is smaller than the one before it
   - `200` and `204` → `2xx`; `404` and `429` → `4xx`; `502` → `5xx`; as a unit test of the class, `100` → `1xx`, `302` → `3xx`, `600` and `999` → `other`
   - an upstream that answers with the status a query parameter names, asked for the 50 statuses from `200` to `249` → 50 `rapig_http_requests_total` lines for the endpoint and exactly one histogram series, 16 lines with `status_class="2xx"` and `_count` `50`
   - for every endpoint and class, `_count` equals the sum of the `rapig_http_requests_total` values of that endpoint whose status is in the class
   - an upstream that sends its headers at once and its body over 1 s → the observation is below `0.5`: the body is not part of the duration
4. The body of `/metrics` SHALL hold, for each metric family that has a series, one `# HELP` line and one `# TYPE` line before its series, with the type `counter`, `histogram` or `gauge` of the Surface table, SHALL write every label value with `\`, `"` and line feed escaped, and SHALL take no label value from a request: only a configured endpoint `path`, `unmatched`, a status code, a status class, a bucket bound, or `connect`, `timeout` and `failed`
   - after one proxied request: `# TYPE rapig_http_requests_total counter` and `# TYPE rapig_http_request_duration_seconds histogram` each appear once, each before the first line of its family
   - every line that is not a comment matches `^[a-z_]+(\{[^}]*\})? [0-9.e+-]+$`, with the label part of the `/we"ird` line checked apart
   - the set of label names in the body is `endpoint`, `status`, `status_class`, `le` and, from S2, `error`
5. The gateway SHALL count in no metric a request on the metrics address, a request for `/healthz` or `/readyz`, nor a request the HTTP library refuses before the gateway sees it
   - three `GET /metrics` and one `GET /nope` on the metrics address, two `GET /healthz` and one `GET /readyz` on the listen address, on a router with one endpoint → the metrics hold no `rapig_http_requests_total` line
   - over a real connection, a request with a raw space in its target, which `hyper` answers with `400` → no `rapig_http_requests_total` line
6. The gateway SHALL treat `/metrics` on its listen address like any other path, with the metrics address set and without it: it never answers that path itself, it matches it against the endpoints, and an endpoint whose `path` is `/metrics` loads
   - a config without endpoints: `GET /metrics` on the listen address → `404`, and the metrics hold `rapig_http_requests_total{endpoint="unmatched",status="404"} 1`
   - endpoint `/` with `auth` in front of the counting upstream: `GET /metrics` on the listen address without the secret → `401`; with the secret → proxied, the upstream counted one request, and the body is the upstream's, not the metrics text
   - `"path": "/metrics"` → the config loads and the endpoint proxies; `/healthz` and `/readyz` are refused as before, with the same sentence
   - through the binary without the metrics address: `"gateway.metrics":false`, and a `GET /metrics` on the listen address with a config without endpoints gets `404`
7. The README SHALL list the metrics address in the startup settings table and hold a section "Metrics" that says metrics are served only when the metrics address is set, on that address, in plain HTTP also when TLS is on, at the path `/metrics` and at no other path, with the content type; that the listener passes no `auth` and no limit and shows every configured endpoint path and the traffic numbers, so it belongs on loopback or on a private interface that only Prometheus reaches, never on an address clients reach; that the listen address never answers `/metrics` itself; the four metric families with their type and labels, what `endpoint`, `status` and `status_class` hold and that `unmatched` stands for a request answered before or without a match; the bucket bounds; that the duration ends when the status of the answer is known; that requests on the metrics address, the health routes and requests the HTTP library refuses are not counted, and neither is a request the client abandons before an answer exists; that the counts start at zero with each start; that `rapig_http_requests_total` has one line per endpoint and status code seen, so an upstream that answers with many different codes makes many lines; and a scrape example
   - a test beside the README tests of `src/parser.rs` asserts that the README holds `--metrics-addr`, `RAPIG_METRICS_ADDR`, `rapig_http_requests_total`, `rapig_http_request_duration_seconds`, `rapig_http_requests_in_flight` and `rapig_upstream_errors_total`

38. The gateway SHALL resolve the metrics address as AD-004 says, from `--metrics-addr`, then `RAPIG_METRICS_ADDR`, then not set, an empty variable counting as not set, SHALL list it in `--help`, SHALL write `"gateway.metrics":true` or `"gateway.metrics":false` in the `Gateway listening on` line, and IF the metrics address is set and cannot be bound THEN SHALL refuse to start with one error log line that holds the address as `gateway.metrics_addr` and the cause, without the `Gateway listening on` line, and exit with code `1`. This criterion and criterion 39 were added by the break round and keep their numbers out of order so that no other number moves
   - through the binary: no setting → `"gateway.metrics":false` and nothing listens on a second port; `--metrics-addr 127.0.0.1:<port>` → `true` and `GET /metrics` there gets `200`; `RAPIG_METRICS_ADDR` → the same; `RAPIG_METRICS_ADDR=""` → `false`; the flag beats the variable; `--help` holds `--metrics-addr` and `RAPIG_METRICS_ADDR`
   - `--metrics-addr not-an-address` → exit code `1`, one error line with `"gateway.metrics_addr":"not-an-address"`
   - the metrics address equal to the listen address → exit code `1`, one error line with `gateway.metrics_addr`; a metrics address another socket holds → the same, and nothing is left listening on the listen address
39. WHEN a shutdown signal arrives THEN the gateway SHALL close the metrics listener together with the listener of the listen address, SHALL NOT count a connection or a request of the metrics listener as a request in flight, and SHALL NOT wait for one before it exits
   - through the binary with `--metrics-addr`: one scrape answered, its keep-alive connection left open, `SIGTERM` → exit code `0` within 2 s, the output does not hold `Shutdown timeout passed`, and a new connection to the metrics address is refused
   - a request in flight on the listen address to an upstream that answers after 1 s, `SIGTERM` → the client reads `200` and `slow ok` as today, with the metrics address set
   - the shutdown tests of `tests/startup.rs` pass without a change when the metrics address is not set

### S2: `/metrics` shows requests in flight and upstream errors (P1)

An operator sees how many requests each endpoint is working on right now, and how often its upstreams fail to answer.

**Acceptance Criteria**

8. The gateway SHALL hold in the gauge `rapig_http_requests_in_flight`, under the label `endpoint`, one series per configured endpoint from the start, whose value is the number of requests that matched the endpoint and are past the endpoint match, the path prefix check and the CORS preflight answer, and whose response body has not ended, whose refusal has not been given and whose client has not gone away
   - two endpoints and no request yet → `rapig_http_requests_in_flight{endpoint="/a"} 0` and the same line for `/b`, and no series with `unmatched`
   - the gated upstream holds two requests → the line for that endpoint reads `2`; after the gate opens and both bodies are read → `0`
   - an upstream that sent its headers and half of its body → `1` while the body is open, `0` after it ends
   - over a real connection, a request waits for the silent upstream and the client closes its connection → the line reads `0` within 2 s
   - a request refused with `401`, one with `429` and one with `405` → the line reads `0` afterwards
9. WHEN an upstream attempt ends without response headers THEN the gateway SHALL add one to `rapig_upstream_errors_total` under the label `endpoint` and the label `error`, which is `connect` when the connection could not be opened, in time or at all, `timeout` when `response_ms` or `total_ms` passed first, and `failed` otherwise; an attempt that ended because the request body was too large or because another request took the trial of a target SHALL NOT be counted, and neither SHALL a status the upstream answered
   - `base` on a closed port, one request → `rapig_upstream_errors_total{endpoint="/a",error="connect"} 1`, and the request itself under `status="502"`
   - the silent upstream with `response_ms` `100` → `error="timeout"` `1` and `status="504"`
   - an upstream that reads the request and closes the connection without answering → `error="failed"` `1` and `status="502"`
   - `targets` with a closed port first and the echo upstream second, `retries` on, one `GET` → `error="connect"` `1` and `rapig_http_requests_total{endpoint="/a",status="200"} 1`
   - an upstream that answers `500` → no `rapig_upstream_errors_total` line; a body above `max_body_bytes` → none; a request that gets `503` because every target is open → none
10. The README section "Metrics" SHALL say when a request is in flight for the gauge, that an abandoned request leaves it, the three values of `error` and what each means, that the count is per attempt, so a retried request can add more than one, and that a status the upstream answers is counted in `rapig_http_requests_total` and never as an upstream error
   - the README test of criterion 7 passes, and the scrape example of the section holds one line of each of the four families

### S3: A request carries a trace context through the gateway, and the logs name it (P1)

An operator who names a collector sees every upstream receive a `traceparent` that names the gateway, and finds the trace ID in the gateway's log lines.

**Acceptance Criteria**

11. The gateway SHALL resolve the OTLP endpoint as AD-004 says, from `--otlp-endpoint`, then `RAPIG_OTLP_ENDPOINT`, then not set, an empty variable counting as not set, SHALL list it in `--help`, SHALL trace only when it is set, SHALL write `"gateway.tracing":true` or `"gateway.tracing":false` in the `Gateway listening on` line, and SHALL read no variable whose name starts with `OTEL_`
   - through the binary: no setting → `"gateway.tracing":false`; '--otlp-endpoint http://127.0.0.1:<port>' → `true`; `RAPIG_OTLP_ENDPOINT` → `true`; `RAPIG_OTLP_ENDPOINT=""` → `false`; the flag beats the variable; `--help` holds `--otlp-endpoint` and `RAPIG_OTLP_ENDPOINT`
   - through the binary with `OTEL_EXPORTER_OTLP_ENDPOINT` and `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` pointing at the mock collector and no gateway setting → `"gateway.tracing":false`, a proxied request reaches the echo upstream without `traceparent`, and the mock collector got no connection within 1 s after the request
   - a collector address nothing listens on → the gateway starts, serves and writes `"gateway.tracing":true`
   - through the binary with `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY`, in both letter cases, pointing at a second mock, and the mock collector on a loopback address as the OTLP endpoint: one proxied request → the mock collector receives its span, and the second mock got no connection
12. IF the OTLP endpoint is not an absolute URL with the scheme `http` or `https` and a host, or holds user information, a query string or a fragment, or has a path that ends in `/v1/traces` THEN the gateway SHALL refuse to start with one error log line that names `--otlp-endpoint` and the rule, never holds the value, and exit with code `1`
   - `collector:4318`, 'ftp://collector', 'http://' and `not a url` → named, exit code `1`
   - 'http://user:hunter7@collector:4318' → the line names `--otlp-endpoint` and user information, and the output does not hold `hunter7`; 'http://collector:4318?key=hunter7' → the same for the query string
   - 'http://collector:4318/v1/traces', 'http://collector:4318/v1/traces/' and 'http://collector:4318/otlp/v1/traces' → the line names `--otlp-endpoint` and says to give the base address of the collector, without `/v1/traces`; exit code `1`
   - 'http://collector:4318', 'http://collector:4318/' and 'https://collector.example/otlp' → the gateway starts
13. WHILE tracing is on, WHEN a request reaches `proxy_handler` with exactly one `traceparent` header field that is valid by the W3C rules THEN the gateway SHALL continue that trace: it keeps the trace ID, makes a new random span ID of 16 lowercase hexadecimal characters that is not all zero, sends the upstream exactly one `traceparent` of the form `00-<trace id>-<span id>-<flags>` with the flags `01` when the lowest bit of the inbound flags is set and `00` otherwise, and forwards the client's `tracestate` unchanged
   - `traceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01` with `tracestate: vendor=value` → the echo upstream reports one `traceparent` that starts with `00-4bf92f3577b34da6a3ce929d0e0e4736-`, ends with `-01`, holds a span ID other than `00f067aa0ba902b7`, and reports `tracestate: vendor=value`
   - the same with the flags `00` → the upstream's ends with `-00`; with the flags `03` → `-01`
   - `01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-future` → continued, and the upstream's starts with `00-4bf92f3577b34da6a3ce929d0e0e4736-`
   - two requests with the same `traceparent` → two different span IDs
14. WHILE tracing is on, IF a request reaches `proxy_handler` without `traceparent`, with more than one `traceparent` header field, or with one that is not valid THEN the gateway SHALL start a new trace: a random trace ID of 32 lowercase hexadecimal characters that is not all zero, a new span ID, the flags `01`, exactly one `traceparent` to the upstream that holds them, and no `tracestate` of the client
   - no header, with `tracestate: vendor=value` → the upstream reports a `traceparent` that matches `^00-[0-9a-f]{32}-[0-9a-f]{16}-01$` and no `tracestate`
   - not valid, each replaced and none of its characters forwarded: version `ff`; an upper case `4BF9...` trace ID; a trace ID of 32 zeros; a parent ID of 16 zeros; `00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7` without flags; version `00` followed by `-extra`; a trace ID with `g` in it; `hunter7`; the empty value
   - two `traceparent` fields that are both valid → a new trace ID that is neither of the two
   - two requests without the header → two different trace IDs
15. WHILE tracing is on, the gateway SHALL set its `traceparent` on the upstream request after the hop-by-hop filter, after `x-request-id` and after the forwarded headers of AD-002, SHALL send the same `traceparent` with every attempt of one request, and SHALL add no `traceparent` to the response for the client
   - `Connection: traceparent` beside a valid `traceparent` → the trace is continued and the upstream still receives the gateway's `traceparent`
   - `Connection: tracestate` beside a valid pair → the upstream receives no `tracestate`, as for any nominated header
   - `targets` with a mock that closes the connection first and the echo upstream second, `retries` on → both attempts carry the same `traceparent`
   - the response of a proxied request holds no `traceparent` unless the upstream sent one
16. WHILE tracing is off, the gateway SHALL neither read nor change `traceparent` and `tracestate`: the upstream receives what the client sent, valid or not, as it does today
   - `traceparent: hunter7` with `tracestate: vendor=value` → the echo upstream reports both unchanged; no header → the upstream reports neither
   - every test that exists before this slice passes without a change to what it asserts
17. The gateway SHALL write the value of the request's `x-request-id` as `request_id` in every log line that carries `trace_id`, with tracing on and with tracing off
   - tracing off, a request with `x-request-id: abc-123` that gets `404` → the line holds `"request_id":"abc-123"` and `"trace_id":"abc-123"`
   - the final line of a proxied request, and the `401`, `405`, `413`, `414`, `429`, `431`, `502`, `503`, `504` and retry lines each hold `request_id`
   - every log call in the production code of `src/main.rs` that writes `trace_id` also writes `request_id`: the two names appear the same number of times above the test module
18. WHILE tracing is on, the gateway SHALL write the W3C trace ID of the request as `trace_id` in every log line of that request; WHILE tracing is off, it SHALL write the request ID as `trace_id` as it does today
   - tracing on, `traceparent` with the trace ID `4bf92f3577b34da6a3ce929d0e0e4736` and `x-request-id: abc-123`, a path that matches nothing → the `404` line holds `"trace_id":"4bf92f3577b34da6a3ce929d0e0e4736"` and `"request_id":"abc-123"`
   - tracing on, no `traceparent`, a proxied request → the `trace_id` of the final line equals the trace ID in the `traceparent` the echo upstream reports
   - tracing on, an inbound `traceparent` with the flags `00` → the lines still hold its trace ID
   - tracing on: the `401`, `429`, `502`, `504` and retry lines of a request hold the trace ID
   - tracing off → `trace_id` equals `request_id` in every line
19. The gateway SHALL treat `x-request-id` as AD-001 says with tracing on as with tracing off: one usable inbound value is kept, anything else is replaced with a UUID v4, the upstream receives it and every answer of the gateway carries it
   - tracing on: `x-request-id: abc-123` → the upstream reports `x-request-id: abc-123` and the response carries it; no header → a UUID v4 on both; a `404` and a `401` carry the header
20. The README SHALL list the setting in the startup settings table and hold a section "Tracing" that says tracing is off unless the OTLP endpoint is set, the form of the value and that it must hold no user information, that no `OTEL_*` variable is read, when an inbound `traceparent` is continued and when it is replaced, that a continued trace keeps the caller's `sampled` flag, what the upstream receives, what happens to `tracestate`, that any client may send a `traceparent` and so choose the trace ID its request is logged under, that the value must be the base address of the collector and not the full `/v1/traces` address, that the export goes straight to that address, through no proxy of the environment and following no redirect, and that the health routes and the metrics address are not traced; the section "Logs and secrets" SHALL say that `request_id` holds `x-request-id` and what `trace_id` holds in each mode; and the upgrade note SHALL say that every request log line now carries `request_id`, that a log query for a request ID should read `request_id` from now on, that `trace_id` changes to the W3C trace ID once tracing is turned on, and that with tracing on a client's `traceparent` is replaced on the way to the upstream and its `tracestate` is dropped when the `traceparent` is missing or not valid
   - a test beside the README tests asserts that the README holds `--otlp-endpoint`, `RAPIG_OTLP_ENDPOINT`, `request_id` and `traceparent`

### S4: The gateway sends a span for each proxied request to the collector (P1)

An operator opens a trace in the tracing backend and sees the gateway's span between the caller and the upstream.

**Acceptance Criteria**

21. WHILE tracing is on, WHEN the status of the answer to a request that reached `proxy_handler` is known and its trace is sampled THEN the gateway SHALL put one span in the export queue, and SHALL send the queued spans to the collector, through an HTTP client built with `.no_proxy()` and `.redirect(reqwest::redirect::Policy::none())`, with `POST <otlp endpoint>/v1/traces`, `Content-Type: application/json` and the OTLP JSON body of the Surface example: one resource with `service.name` `rapig`, one scope named `rapig` with the gateway's version, and per span `traceId`, `spanId`, `parentSpanId` only when the trace was continued, `name`, `kind` `2`, `startTimeUnixNano` and `endTimeUnixNano` as decimal strings, `attributes`, and `status` with `code` `2` only when the status code is `500` or above
   - a request with `traceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01` to the endpoint `/todos` in front of an upstream that records its request headers and answers `502` → within 2 s the mock collector holds one request with the path `/v1/traces`, the content type `application/json`, and one span with `traceId` `4bf92f3577b34da6a3ce929d0e0e4736`, `parentSpanId` `00f067aa0ba902b7`, a `spanId` equal to the span ID in the `traceparent` the upstream received, `name` `GET /todos`, `kind` `2`, `status.code` `2`, and the attribute `http.response.status_code` with `intValue` `"502"`
   - the endpoint on a closed port → the span has `status.code` `2` and the status code `502`, although no upstream answered
   - a request without `traceparent` that is answered `200` → the span has no `parentSpanId` key and no `status` key, and its `traceId` equals the `trace_id` of the final log line and the trace ID the echo upstream reports
   - `endTimeUnixNano` is not below `startTimeUnixNano`, both parse as numbers, and for an upstream that answers after 300 ms their difference is at least 300000000
   - the body parses with these keys and no key in snake case: `resourceSpans`, `scopeSpans`, `traceId`, `spanId`, `startTimeUnixNano`, `endTimeUnixNano`
   - the endpoint 'http://127.0.0.1:<port>/' posts to `/v1/traces`, and 'http://127.0.0.1:<port>/otlp' posts to `/otlp/v1/traces`
22. The span of a request SHALL hold nothing from the request but these: the name `<METHOD> <endpoint path>` for a matched request and `<METHOD>` for an unmatched one, where `<METHOD>` is the request method when it is one of `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `TRACE` and `CONNECT` and `HTTP` otherwise; the attribute `http.request.method` with that method or `_OTHER`; the attribute `http.route` with the configured endpoint `path`, only for a matched request; and the attribute `http.response.status_code` as an integer
   - `GET /todos/1` on the endpoint `/todos` → name `GET /todos`, `http.route` `/todos`; `GET /nope` → name `GET`, no `http.route`, status code `404`
   - the method `PURGE` → name `HTTP /todos` and `http.request.method` `_OTHER`
   - `GET /todos/hunter7?token=hunter8` with `Authorization: Bearer hunter9`, `Cookie: hunter10`, `x-request-id: hunter11` and `tracestate: hunter12=1` → the bodies the mock collector received hold none of the six markers
   - an endpoint whose `base` holds `user:hunter13@` → the bodies do not hold `hunter13`
   - the attribute keys of every span are a subset of the three names above
23. WHILE tracing is on, IF the inbound `traceparent` of a request is valid and the lowest bit of its flags is not set THEN the gateway SHALL put no span of that request in the queue
   - one request with the flags `00` and then one with the flags `01`, another trace ID → the mock collector receives exactly one span, of the second trace
24. The gateway SHALL make no span for a request for `/healthz` or `/readyz`, nor for a request on the metrics address, with tracing on
   - tracing on with a batch interval of 100 ms: three probes of each health path and three scrapes of the metrics address, then 500 ms → the mock collector received nothing
25. WHILE tracing is on, the gateway SHALL send the queued spans from one background task, one call at a time: a call goes out when 512 spans wait, or 5 seconds after the first waiting span arrived, holds at most 512 spans, and ends after at most 10 seconds
   - an exporter with a batch of 3 and an interval of 200 ms, 7 requests → the mock collector receives 7 spans in at least 3 requests, none with more than 3 spans, within 2 s
   - an interval of 300 ms and one request → the mock collector receives it between 200 ms and 2 s after the answer
   - the production values `2048`, `512`, `5` seconds and `10` seconds are constants, and no setting or variable changes them
26. WHILE tracing is on, IF the collector cannot be reached, does not answer within the call limit, or answers with a status outside `200` to `299`, a redirect included, THEN the gateway SHALL answer every request as it does with tracing off, SHALL drop the spans of that call without sending them again, and SHALL write one `WARN` log line `Trace export failed` with the number of spans as `gateway.spans_dropped` and either the error without its URL as `error` or the status as `gateway.collector_status`
   - a collector address on a closed port, an interval of 100 ms, 20 requests to the echo upstream → each gets `200` with the echoed body within 1 s, and the log holds `Trace export failed` with `gateway.spans_dropped`
   - a mock collector that accepts connections and never answers, a call limit of 300 ms, a queue of 4, 20 requests one after another → each gets `200` within 1 s, and a `Trace export failed` line holds `error sending request` and neither the address nor `/v1/traces`
   - a mock collector that answers `500` → the line holds `"gateway.collector_status":500`, and the mock received each batch once
   - a mock collector that answers `307` with a `Location` that names a second mock, and the same with `308`, `301` and `302` → the line holds `"gateway.collector_status":307`, or the status sent, and the second mock got no request
   - the statuses, the headers and the bodies of the 20 answers are the same as from a router with tracing off, apart from `x-request-id` and `date`
27. WHILE tracing is on, IF a span is finished while the export queue holds 2048 spans THEN the gateway SHALL drop that span at once, count it, and write the count as `gateway.spans_dropped` in one `WARN` log line `Trace queue is full` no more than once per export call
   - a queue of 4, a batch of 2, a mock collector that never answers and a call limit of 2 s: 30 requests one after another → each gets `200` within 1 s, and the `gateway.spans_dropped` values of the `Trace queue is full` lines written within 5 s add up to at least 20 and at most 26, because no more than the 2 spans of the open call and the 4 of the queue can wait
28. WHILE tracing is on, WHEN a call to the collector succeeds after one that failed THEN the gateway SHALL have sent the spans that were queued after the failure
   - a mock collector that answers `500` to its first request and `200` afterwards: one request, wait for the `Trace export failed` line, a second request → the mock holds the span of the second request and not that of the first
37. WHILE tracing is on, IF the collector answers a call with `200` and a JSON body whose `partialSuccess.rejectedSpans`, as a number or as a decimal string, is above zero THEN the gateway SHALL write one `WARN` log line `Trace export was partly rejected` with that number as `gateway.spans_rejected`, SHALL NOT send the spans again, and SHALL read no more than 65536 bytes of the answer. This criterion was added by the break round and keeps its number out of order
   - a mock collector that answers `200` with `{"partialSuccess":{"rejectedSpans":"3","errorMessage":"hunter7"}}` → one line with `"gateway.spans_rejected":3`, without `hunter7`, and the mock received the batch once; the same with `"rejectedSpans":3` as a number
   - `{"partialSuccess":{}}`, `{}`, an empty body and a body that is not JSON → no line
   - a `200` whose body never ends → the call ends at the call limit or at 65536 bytes, and the next batch is sent
29. The README section "Tracing" SHALL say what a span holds, with its name, kind, the three attributes and the status rule, and that it never holds the request path, a query string, a header value or the upstream address; that spans are sent as OTLP over HTTP in the JSON form to `<endpoint>/v1/traces`, so a backend that takes only the binary form needs an OpenTelemetry Collector in front; that one request makes one span and upstream attempts make none; that an unsampled trace is propagated and not exported; the queue of 2048 spans, the batch of 512, the 5 seconds and the 10 seconds; that a failed call, a redirect included, drops its spans and is not retried, with the two warning lines, and that a collector that rejects part of a batch is reported with `Trace export was partly rejected`; and that tracing never delays or fails a request
   - the README test of criterion 20 also asserts `/v1/traces` and `Trace export failed`

### S5: Waiting spans are sent before the gateway exits (P1)

An operator who restarts the gateway keeps the spans of the last requests, and the restart takes no longer than the shutdown timeout.

**Acceptance Criteria**

30. WHILE tracing is on, WHEN a shutdown signal arrives and the drain of Milestone 2A has ended THEN the gateway SHALL send every waiting span to the collector before it exits, and exit with code `0`
   - through the binary with the mock collector and the default shutdown timeout: one request answered `200`, `SIGTERM` at once → the gateway exits with code `0` within 5 s, and the mock collector holds a span named `GET /up` that it received before the exit
   - an upstream that answers after 1 s, a request in flight, `SIGTERM` → the client reads `200` and `slow ok`, and the mock collector holds the span of that request after the exit
   - tracing off → the shutdown tests of `tests/startup.rs` pass without a change
31. WHILE tracing is on, IF the waiting spans are not sent when the shutdown timeout has passed since the signal, or a second signal arrives THEN the gateway SHALL exit with code `0` without waiting longer, and for the timeout SHALL write one `WARN` log line `Trace flush did not finish`
   - through the binary with a mock collector that never answers and `--shutdown-timeout 2`: one request answered, `SIGTERM` → exit code `0` between 1 s and 4 s after the signal, and the output holds `Trace flush did not finish`
   - the same with `--shutdown-timeout 0` → exit code `0` within 1 s
   - the same with `--shutdown-timeout 20` and a second `SIGTERM` 500 ms after the first → exit code `0` within 2 s of the second
   - a collector address on a closed port, one request answered, `SIGTERM` → exit code `0` within 2 s
32. The gateway SHALL write no marker of AD-014 to its logs, to a span or to the metrics, at any log level, with tracing on
   - through the binary at `--log-level trace` with the marker config and the marker requests of `test_trace_logs_hold_no_secret_header_value_or_query`, the mock collector as the OTLP endpoint, `--metrics-addr` set, each marker request also sent with `traceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01` and `tracestate: <marker>=1`, then `GET /metrics` on the metrics address, then `SIGTERM` → none of the markers is in the output of the gateway, in a body the mock collector received or in the body of `/metrics`, and the mock collector received at least one span
33. The README sections "Tracing" and "Shutdown" SHALL say that after the drain the gateway sends the waiting spans, that this ends at the shutdown timeout counted from the signal or at a second signal, that the exit code is `0` either way, that a shutdown timeout of `0` sends nothing, and that the span of a request cut by the shutdown timeout is lost
   - the README test of criterion 20 also asserts `Trace flush did not finish`

### S6: The documents and the decisions are current (P2)

A reader of the roadmap and the decisions log finds what the gateway now does.

**Acceptance Criteria**

34. The file `ROADMAP.md` SHALL show every Milestone 4 item ticked, and its Current State list SHALL name the metrics address with `--metrics-addr`, its `/metrics` route and the four metric families with their labels, tracing with `--otlp-endpoint`, the `traceparent` rule and the export over OTLP, and SHALL replace the line about JSON logs with one that names `request_id` and says what `trace_id` holds with tracing on and off; the line about the health routes SHALL stay
35. The file `.specs/STATE.md` SHALL hold four new `active` rows dated the day they are written, and the row AD-001 SHALL read `superseded by AD-019`: AD-019, every request carries one `x-request-id` by the unchanged rule of AD-001, every layer added later sits inside the request ID layers, the logs write the request ID as `request_id` in every request line, and `trace_id` holds the W3C trace ID while tracing is on and the request ID while it is off. AD-020, metrics are off unless `--metrics-addr` or `RAPIG_METRICS_ADDR` is set, and are then served at `/metrics` on that second listener only, in plain HTTP, outside TLS, `auth`, CORS and every limit, with a bind failure as a startup failure and the listener closed at the shutdown signal without being waited for; the listen address never answers `/metrics` itself and the path is not reserved, and AD-018 keeps describing the listen address; the text comes from one `prometheus` registry per router and never the process-wide one; metric names start with `rapig_`; a label value is a configured endpoint `path`, `unmatched`, a status code, a status class or a word from a fixed list, and never comes from a request; a histogram is labelled by the status class and never by the status code; only requests that reach `proxy_handler` are observed, once, when the status of the answer is known; a metric added later follows the same rules. AD-021, tracing is on only with `--otlp-endpoint` or `RAPIG_OTLP_ENDPOINT`, a URL without user information, and no `OTEL_*` variable is read; with tracing on one valid inbound `traceparent` is continued with its `sampled` flag and anything else starts a new sampled trace without the client's `tracestate`; the gateway's `traceparent` is set after the forwarded headers in the order of AD-002; with tracing off neither header is read or written. AD-022, spans are sent as OTLP over HTTP in the JSON form by code of this project, without the OpenTelemetry SDK, through a client that uses no proxy of the environment and follows no redirect; one server span per proxied request, which holds the method out of a fixed list, the configured endpoint `path` and the status code and nothing else from the request (AD-014); the request path never waits for the collector: a bounded queue filled with `try_send`, a failed call drops its batch, and the flush at shutdown ends at the shutdown timeout
36. The commands `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings` and `cargo +1.92.0 test` SHALL pass at every slice commit, `grep -rnE '^\s*//' src tests` SHALL print nothing, and `git diff 86a64b8 -- Cargo.toml` SHALL show exactly one new dependency, `prometheus = { version = "0.14.0", default-features = false }`, and no crate whose name starts with `opentelemetry`

## Out of scope

| Excluded | Why |
| --- | --- |
| TLS or `auth` on the metrics listener, another path than `/metrics`, or the health routes on the metrics address | settings the roadmap line does not name; the operator binds the address to loopback or a private interface, and an admin API is out of scope for `v0.0.1` in `ROADMAP.md` |
| `/metrics` on the listen address | see Landing door 1 and Q2: it would show every endpoint path to every client |
| A bound on the number of status codes in `rapig_http_requests_total` | one line per endpoint and code, at most 900 codes; the histogram, which is the heavy one, is by class, and the README names the rest |
| Labels for the method, the target or the client; metrics for the rate limiter, the breaker state, token failures, TLS handshakes or dropped spans; process metrics such as memory and CPU | the roadmap line names four things and two labels; each further series is a contract of its own |
| Counting a request the client abandons before an answer exists, and a status such as `499` for it | there is no status to count it under; it leaves the in-flight gauge |
| Counting a response body cut by `total_ms` after the headers as an upstream error | the status was already counted, and the cut can be the client's own slowness; the existing error log line stays |
| Counting an upstream `5xx` answer as an upstream error | AD-011: a status from the upstream never counts as a failure; it is in `rapig_http_requests_total` |
| Config fields for the bucket bounds, the queue, the batch, the interval or the call limit | knobs the roadmap line does not name; the values are those common tools default to |
| Honouring `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_SERVICE_NAME` or any other `OTEL_*` variable; a setting for the service name | see Landing door 3 and Q7; two gateways are told apart by the attributes a collector adds |
| Headers on the export request, such as an API key for a hosted backend | a credential needs a secret source by AD-013 and is a setting the roadmap line does not name; a collector in front adds it |
| Export over gRPC or in the binary protobuf form; `gzip` on the export | see Landing door 4 and Q8 |
| Retrying a failed export call | see Q12; the OTLP document says a client should, and the README says the gateway does not |
| A sampling ratio, or sampling a request whose caller did not | a knob the roadmap line does not name; the caller's flag is kept, and a new trace is always sampled |
| A span per upstream attempt, span events for retries, the upstream address, the request path, the client address or the request ID as span attributes | one span per request is what joins the caller's trace with the upstream's; the rest is in the log line with the same trace ID, and Landing door 4 says why no request text goes into a span |
| `span_id` in the logs; a `traceparent` or `traceresponse` header on the response to the client | the roadmap line asks for the trace ID in the logs; `traceresponse` is not a finished standard |
| Adding the gateway's own entry to `tracestate` | the gateway has no vendor state to carry |
| `baggage` handling | it is forwarded like any other header, as today |
| Trusting `traceparent` only from listed proxies | a trusted proxy list does not exist yet (AD-002); the README names the risk |
| Exporting logs or metrics over OTLP | the roadmap asks for Prometheus for metrics and for spans over OTLP |
| Splitting `src/main.rs` into modules | as in Milestone 3; new code may go into new modules |

## Assumptions

| Assumption | Chosen default | Rationale | Confirmed? |
| --- | --- | --- | --- |
| How the metrics text is made | the `prometheus` crate 0.14.0 without default features, one registry per router | one package, a maintained encoder that `promtool` accepted in the probe, and no process-wide state between tests | y |
| Where `/metrics` is served | only on a metrics address set with `--metrics-addr` or `RAPIG_METRICS_ADDR`, a second plain HTTP listener; off when absent; never on the listen address, where the path is not reserved | the metrics name every endpoint path, those behind `auth` included, so they must not be readable by clients; changed by the break round | y |
| Labels | `endpoint` is the configured path or `unmatched`; `status` is the exact code on the request counter; the histogram carries `status_class` | the exact code tells `429` from `401` and `502` from `504`; a histogram series is 16 lines, so it is bounded by six classes; changed by the break round | y |
| What is counted | every request that reaches `proxy_handler`, once, when the status of its answer is known; not the gateway routes, not what `hyper` refuses, not an abandoned request | probes and scrapes would drown the numbers of an idle endpoint, and the other two never reach the gateway's code with a status | y |
| Duration and buckets | from `proxy_handler` receiving the request to the status of the answer; the default Prometheus bounds plus `30` and `60` | the gateway does not control how long a client reads a body; the default `total_ms` is 60 s | y |
| In flight | per configured endpoint, from the endpoint match to the end of the response body, the same span of time as the existing `InFlight` guard | one meaning of "in flight" in the process | y |
| Upstream errors | per attempt that ended without response headers, with `error` as `connect`, `timeout` or `failed`; the roadmap's "status" label is on the request counter | the same definition of a failed attempt as AD-011 and AD-012; an attempt without an answer has no status | y |
| The tracing setting | `--otlp-endpoint` and `RAPIG_OTLP_ENDPOINT`, a base URL without user information; off when absent; no `OTEL_*` variable read | AD-004 for the names; a variable set for other programs must not turn tracing on | y |
| How spans are exported | hand-written OTLP over HTTP with JSON through `reqwest`, no OpenTelemetry crate | no new package against 24, no extra thread, no variables read unasked, and the JSON form was accepted by a real collector in the probe | y |
| Trace context | one valid inbound `traceparent` is continued with its `sampled` flag, anything else starts a sampled trace; `tracestate` is kept for a continued trace and dropped for a new one; any client may send it | the W3C rules and the default sampler of OpenTelemetry; the roadmap line says accept and propagate | y |
| Log fields | `request_id` on every request line always; `trace_id` is the W3C trace ID with tracing on and the request ID with tracing off | the logs join with traces where traces exist, and no query of a deployment without tracing breaks | y |
| What a span holds | one server span per proxied request with a name, three attributes and an error status from `500`; no path, query, header, address or request ID | enough to place the gateway in a trace; AD-014 and one bad request must not cost a batch | y |
| Export failure | the batch is dropped with a warning and never retried, a redirect is a failure, no proxy of the environment is used, a partly rejected batch is reported; a queue of 2048, batches of 512, 5 seconds, 10 seconds per call | bounded memory and a simple shutdown; the values are the defaults of the OpenTelemetry batch processor and OTLP exporter | y |
| Shutdown | the waiting spans are sent after the drain, inside the shutdown timeout counted from the signal; a second signal ends it; exit code `0` either way | the orchestrator's grace period is already tuned to the shutdown timeout | y |
| Must never list | the eighteen rows above | drawn from the three roadmap items, the orchestrating request and AD-001 to AD-018 | y |
| Dependencies and delivery | one new dependency, `prometheus`; `src/main.rs` not split; this branch, `feat/milestone-4-observability`, stacked on Milestone 3; one commit per slice; README updated in each slice; four decisions, AD-001 superseded by AD-019 | the slices share `proxy_handler`; the decisions later milestones must follow are written when the code exists | y |

**Open questions:** none - all resolved or logged above.

## Answers

The user was not available for questions during planning. Their standing instruction is quoted on each line, and each question records the recommended option, which that instruction selects.

- Q1 how the metrics text is produced. Options: A, the `prometheus` crate 0.14.0 without default features, which adds one package and whose output `promtool` accepted (recommended); B, a hand-written text format on atomics, no package; C, the `metrics` crate with its Prometheus exporter, 32 packages. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 1, 4, 36 / Assumptions / AD-020
- Q2 where `/metrics` is served, and who can read it, revised after the break round showed that an always-on route on the public listener tells any client every configured endpoint path, those behind `auth` included. Options: A, metrics are off unless `--metrics-addr` or `RAPIG_METRICS_ADDR` is set, and are then served at `/metrics` on that separate plain HTTP listener only, never on the listen address, where the path is not reserved (recommended); B, on the listen address beside `/healthz`, always on, without `auth` and limits, which was the recommendation before the break round; C, on the listen address but only when a new setting turns it on. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 1, 5, 6, 7, 38, 39 / Assumptions / Out of scope / AD-020
- Q3 what the labels hold, revised after the break round. Options: A, `endpoint` is the configured path or `unmatched`, the request counter carries the exact code as `status`, and the histogram carries the class as `status_class`, one of `1xx` to `5xx` or `other` (recommended); B, the exact code on both, which was the recommendation before the break round and lets an upstream that echoes a status grow 16 lines per code; C, the class on both. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 2, 3, 4 / Assumptions / AD-020
- Q4 which requests are counted. Options: A, every request that reaches `proxy_handler`, and not the health routes, requests on the metrics address, what the HTTP library refuses or a request the client abandons (recommended); B, the gateway routes too, under a label value of their own. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 2, 5 / Assumptions / Out of scope
- Q5 what the latency is. Options: A, the time until the status of the answer is known, with the fixed bounds of criterion 3 (recommended); B, the time until the last byte of the body. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 3, 8 / Assumptions
- Q6 what an upstream error is. Options: A, an attempt that ended without response headers, counted per attempt under `error` as `connect`, `timeout` or `failed`, while the status label of the roadmap line is on the request counter (recommended); B, also every `5xx` answer of an upstream. Reply: "Start working on it and follow all the recommended." - option A taken - criterion 9 / Assumptions / Out of scope
- Q7 how tracing is turned on. Options: A, `--otlp-endpoint` and `RAPIG_OTLP_ENDPOINT` hold the base URL of the collector, without user information, and no `OTEL_*` variable is read (recommended); B, also honour `OTEL_EXPORTER_OTLP_ENDPOINT` when the gateway's own setting is absent. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 11, 12 / Assumptions / Out of scope / AD-021
- Q8 how spans reach the collector. Options: A, hand-written OTLP over HTTP in the JSON form through the `reqwest` and `serde_json` already linked, no new package, at the cost that a backend which takes only binary protobuf needs a collector in front (recommended); B, the OpenTelemetry SDK with `opentelemetry-otlp` over HTTP and protobuf, 24 packages, its own thread and the `OTEL_*` variables it reads. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 21, 25, 36 / Assumptions / Out of scope / AD-022
- Q9 what happens to an inbound trace context. Options: A, one valid `traceparent` from any client is continued with its `sampled` flag, anything else starts a new sampled trace, `tracestate` is kept for a continued trace and dropped for a new one, and with tracing off both headers pass untouched (recommended); B, every request is sampled whatever the caller's flag says; C, a client's `traceparent` is never trusted and every request starts a trace. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 13, 14, 15, 16, 23 / Assumptions / Out of scope / AD-021
- Q10 what the logs call the IDs. Options: A, `request_id` is added to every request line, and `trace_id` holds the W3C trace ID with tracing on and the request ID with tracing off, with an upgrade note (recommended); B, `trace_id` is always a W3C trace ID and is absent without one, which breaks the queries of every deployment; C, `trace_id` stays the request ID and the trace ID gets a new name. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 17, 18, 19, 20 / Assumptions / AD-019
- Q11 what a span holds. Options: A, one server span per proxied request with the name, the three attributes and the status of criterion 22, and nothing else from the request (recommended); B, also the request path and the upstream address; C, also one client span per upstream attempt. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 21, 22, 24 / Assumptions / Out of scope / AD-022
- Q12 what happens when the collector is away. Options: A, the batch is dropped with one warning and never sent again, behind a queue of 2048 spans, batches of 512, 5 seconds and 10 seconds per call (recommended); B, a failed batch is retried with a backoff, as the OTLP document says a client should. Under A a redirect counts as a failure and a partly rejected batch is reported, both added by the break round. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 25, 26, 27, 28, 37 / Assumptions / Out of scope / AD-022
- Q13 what a shutdown does with waiting spans. Options: A, they are sent after the drain, inside the shutdown timeout counted from the signal, a second signal ends it, and the exit code is `0` either way (recommended); B, a flush timeout of its own on top of the shutdown timeout. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 30, 31, 33 / Assumptions / AD-022
- Q14 what must never happen, with the eighteen rows of Must never as the recommended list, four of them rewritten or added after the break round. Reply: "Start working on it and follow all the recommended." - that list taken - criteria 1, 2, 3, 4, 5, 6, 7, 8, 11, 12, 14, 15, 16, 18, 19, 20, 21, 22, 24, 26, 27, 30, 31, 32, 38, 39 / Assumptions
- Q15 housekeeping. Options: A, one new dependency, `src/main.rs` not split, this branch, one commit per slice, README updated in each slice, four decisions written to `.specs/STATE.md` with AD-001 superseded (recommended). Reply: "Start working on it and follow all the recommended." - option A taken - criteria 34, 35, 36 / Assumptions

## Differences from the source

None - the product matches the source

## Sources

- `ROADMAP.md`, section "Milestone 4: Observability", the three unchecked items - binding - what this plan delivers
- `AGENTS.md` - binding - no code comments, Plain English, branch naming
- `.specs/STATE.md` AD-001 to AD-018 - binding - request ID, header order, startup failure shape, settings precedence, strict config, gateway routes, order of checks, timeouts, targets, breaker, retries, secrets, the log rule, the canonical path and TLS
- `.specs/features/milestone-3-security/plan.md`, Out of scope row "Metrics for refusals, token failures and handshakes" - binding - this milestone owns metrics, and counts refusals by their status
- The break round of 2026-12-13, as the orchestrator reported it - binding - the two high findings and the four lower ones on the `**Break the plan:**` line
- The orchestrating request for this plan - binding - smallest design per roadmap line, no knob the roadmap does not name, bounded label cardinality, tracing off unless configured, a request never waits for the collector, a flush inside the shutdown timeout, the Milestone 3 secret rules for labels and spans, library behavior verified against real versions, `cargo +1.92.0` for every cargo command
- W3C Trace Context, https://www.w3.org/TR/trace-context/ - binding - the form of `traceparent`, when it is invalid, the flags and `tracestate`
- OpenTelemetry Protocol specification, https://opentelemetry.io/docs/specs/otlp/ - binding - the path, the content type and the JSON form of the export request
- OpenTelemetry semantic conventions for HTTP server spans - a reference the planner chose, not a source that came with the request - the span name and the three attribute names follow them; the path attribute they ask for is left out by Q11
- Prometheus text exposition format 0.0.4 - binding - what `/metrics` answers
