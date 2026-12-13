# Roadmap

This document lists the work needed to take RAPIG from its current state to a battle-tested `v0.0.1`.

Items are grouped by milestone and ordered by priority. Each milestone should be finished before the next one starts.

## Current State

RAPIG is a single-binary reverse proxy built on `axum` and `reqwest`.

What works today:

- Reads the listen address, the config file path and the log level from `--listen-addr`, `--config` and `--log-level`, or from `RAPIG_LISTEN_ADDR`, `RAPIG_CONFIG` and `RAPIG_LOG_LEVEL`.
- TLS termination: with `--tls-cert` and `--tls-key`, or `RAPIG_TLS_CERT` and `RAPIG_TLS_KEY`, the gateway serves only HTTPS, TLS 1.2 and 1.3 with HTTP/2 and HTTP/1.1, and `X-Forwarded-Proto` follows the connection.
- Loads a list of endpoints from the config file, `./config.json` by default.
- Config validation at startup: every upstream URL is an absolute `http` or `https` URL, every path starts with `/` and no path appears twice.
- Unknown field rejection: a config field the gateway does not read stops it at startup.
- Method restriction: an endpoint with `methods` answers `405` with `Allow` to every other method.
- Request limits: a request target above 8192 bytes gets `414`, header fields above 16384 bytes get `431`, and a request with both `Content-Length` and `Transfer-Encoding` or with two `Host` headers gets `400`.
- Rejects a request path that holds a `.` or `..` segment with `400`, also when written with `%2e`, `%2f` or `%5c` or followed by `;`, and a path with an invalid percent escape, so a request cannot leave the endpoint it matched.
- Routes a request to the endpoint with the longest `path` that matches the canonical form of the request path on segment boundaries, and forwards the path as the client wrote it.
- Optional per-endpoint authentication in one of two forms: one header compared with a secret, or a signed JWT in `Authorization: Bearer` checked with one of `HS256`, `RS256` and `ES256` and the `exp`, `nbf`, `iss` and `aud` claims.
- Secrets from environment variables or files: a secret or a JWT key can be named by `_env` or `_file` instead of being written in `config.json`, and is read at startup and at every reload.
- The header secret is compared by SHA-256 digest in constant time, so a wrong value takes the same time whatever it holds.
- CORS per endpoint: an endpoint with `cors` answers preflights itself and adds the CORS headers for the origins it lists.
- Forwards method, headers, query string and body to the upstream and returns the upstream response, streaming both bodies.
- Hop-by-hop filtering: drops `Connection`, `Keep-Alive`, `Transfer-Encoding`, `Upgrade`, the other hop-by-hop headers and every header that `Connection` names, in both directions.
- Forwarded headers: sets `X-Forwarded-For`, `X-Forwarded-Proto` and `X-Forwarded-Host` on upstream requests and drops the forwarding headers a client sends.
- Request IDs: keeps a valid `x-request-id` or generates a UUID v4, forwards it upstream and returns it on every response.
- Rejects request bodies larger than `max_body_bytes` with `413`.
- Timeouts: a connect, a response and a total timeout per endpoint, `5000`, `30000` and `60000` ms by default; a timeout before the response headers answers `504`.
- Graceful shutdown: on `SIGTERM` or `SIGINT` the gateway stops accepting connections and drains in-flight requests for up to `--shutdown-timeout` (`RAPIG_SHUTDOWN_TIMEOUT`, `25` seconds by default), and a second signal ends the drain.
- Concurrency limits: a global and a per-endpoint `max_concurrent_requests`; a request over a full limit gets `503` at once.
- Rate limiter: a token bucket per client and per endpoint with `rate_limit`; a client over the limit gets `429` with `Retry-After`.
- Health routes: `/healthz` (liveness) and `/readyz` (readiness) answer `200` from the gateway itself.
- Metrics: with `--metrics-addr` (`RAPIG_METRICS_ADDR`) the gateway serves `/metrics` for Prometheus on that separate plain HTTP address only, with `rapig_http_requests_total` by `endpoint` and `status`, `rapig_http_request_duration_seconds` by `endpoint` and `status_class`, `rapig_http_requests_in_flight` by `endpoint` and `rapig_upstream_errors_total` by `endpoint` and `error`.
- Tracing: with `--otlp-endpoint` (`RAPIG_OTLP_ENDPOINT`) the gateway continues one valid W3C `traceparent` with its `sampled` flag or starts a new trace, sends the upstream its own `traceparent`, and exports one span per proxied request over OTLP/HTTP in the JSON form, without ever delaying a request.
- Targets: an endpoint may list several upstream URLs in `targets` instead of one `base`, and sends its requests to them in turn, round robin per endpoint.
- Circuit breaker: an endpoint with `circuit_breaker` stops calling a target after `failures` failed attempts in a row, lets one trial request through after `open_ms`, and answers `503` at once when no target is left. The same per-target state is the passive health check.
- Retries: an endpoint with `retries` repeats a `GET`, `HEAD`, `OPTIONS`, `TRACE`, `PUT` or `DELETE` request without a body when an attempt ends without a response, on a target not yet tried, inside one `total_ms` and inside a per-endpoint retry budget refilled by `budget_percent`.
- Emits JSON logs with the request ID as `request_id`, and `trace_id`, which holds the W3C trace ID of the request while tracing is on and the request ID while it is off, beside method, path, status code, latency and upstream URL. No log line at any level holds a secret, a token, a request header value other than `x-request-id`, a query string or the user information of a URL.
- Reports a startup failure in one error log line and exits with code `1`.
- Config reload: `SIGHUP`, or a change to the bytes of the config file or of a secret or key file it names, found by a look every 2 seconds and loaded once two looks agree, makes the gateway load the config again without closing a connection. Requests in flight end on the config they started with, an endpoint whose upstream and limit settings did not change keeps its runtime state, and a file that does not load keeps the running config and writes one error line, once per content. Startup settings, the TLS files among them, still need a restart.
- Container image: the `Dockerfile` builds the gateway in `rust:1.92.0-bookworm` and runs it on `gcr.io/distroless/cc-debian12:nonroot`, both pinned by digest, as user `65532:65532`, with no shell and `SIGTERM` as the stop signal.
- Release workflow: a pushed tag `v<version>` that equals the crate version, on a commit of `development` or `main`, is tested and audited and then publishes a release with the `x86_64-unknown-linux-gnu` archive and its `SHA256SUMS`, and the image `ghcr.io/mbenencase/rapig:<version>`.
- CI runs formatter, linter and tests on pull requests and pushes to `development`, and a `cargo audit` job fails on a dependency with a known vulnerability; the auto-merge of a pull request waits for both, and is followed by a run of the checks on `development`.
- Upstream redirects are relayed to the client and never followed, so an upstream is called once and a host named in `Location` receives nothing.
- A response body that fails after its headers writes `Upstream response body ended early` and counts under the `body` value of `rapig_upstream_errors_total`.
- Battle tooling: `scripts/load-test.sh`, `scripts/soak-test.sh` and `scripts/sustained-run.sh`, with the results and the runbook in `docs/battle-testing.md`.

## Milestone 0: Correctness Fixes

Defects in the existing code. These come first because every later feature builds on the proxy path.

- [x] Apply `strip_prefix` when building the upstream URL. (#2)
- [x] Use or remove `port`. The field is required in the config but never read.
- [x] Match routes on path segments and pick the longest prefix. (#3)
- [x] Limit the request body size with `max_body_bytes`, returning `413` when a body is larger. (#4, #11)
- [x] Stream request and response bodies instead of buffering them fully in memory. (#4)
- [x] Remove hop-by-hop headers (`Connection`, `Transfer-Encoding`, `Keep-Alive`, `Upgrade` and others) in both directions.
- [x] Add `X-Forwarded-For`, `X-Forwarded-Proto` and `X-Forwarded-Host` to upstream requests.
- [x] Generate a request ID when `x-request-id` is missing, forward it upstream and return it to the client. Today the logs record `unknown`.
- [x] Make `TraceLayer` effective or remove it. It is added before `fallback`, so it does not wrap the proxy handler.
- [x] Replace the `unwrap` calls at startup with clear error messages and a non-zero exit code.
- [x] Remove code comments to follow the rule in `AGENTS.md`.

## Milestone 1: Configuration

- [x] Read the listen address, config file path and log level from CLI arguments or environment variables.
- [x] Validate the config at startup: upstream URLs parse, paths start with `/`, no duplicate paths.
- [x] Reject unknown config fields so typos fail loudly.
- [x] Restrict endpoints by HTTP method.
- [x] Document every config field in the README with a full example.

## Milestone 2: Resilience

- [x] Timeouts and deadlines: connect timeout, upstream response timeout and total request timeout, configurable per endpoint. The upstream client has no timeout today.
- [x] Graceful shutdown: stop accepting connections on `SIGTERM` and `SIGINT`, then drain in-flight requests with a deadline.
- [x] Load shedding and backpressure: global and per-endpoint concurrency limits, returning `503` when full.
- [x] Rate limiter: per client and per endpoint, returning `429` with `Retry-After`.
- [x] Health check: liveness and readiness endpoints for the gateway itself.
- [x] Retries for idempotent requests with a retry budget.
- [x] Circuit breaker per upstream.
- [x] Multiple upstream targets per endpoint with load balancing and passive health checks.

## Milestone 3: Security

- [x] Secrets manager: load secrets from environment variables or files instead of plain text in `config.json`. Add a provider interface only when a second source is needed.
- [x] Compare authentication values in constant time.
- [x] Never write secret values or authentication headers to logs.
- [x] Input sanitization: reject path traversal, invalid header values, oversized headers and oversized URIs.
- [x] JWT validation as an authentication option.
- [x] TLS termination for incoming connections.
- [x] CORS configuration per endpoint.

## Milestone 4: Observability

- [x] Structured logging in JSON format.
- [x] Prometheus support: `/metrics` endpoint with request count, latency histogram, in-flight requests and upstream errors, labelled by endpoint and status.
- [x] Distributed tracing with OpenTelemetry: accept and propagate W3C `traceparent`, export spans over OTLP.
- [x] Use the OpenTelemetry trace ID in logs so logs and traces can be joined.

## Milestone 5: Operations

- [x] Container for production-ready deployment: multi-stage build, minimal base image, non-root user.
- [x] Hot reload: reload the config on `SIGHUP` or file change without dropping connections, keeping the old config if the new one is invalid.
- [x] Release workflow: build tagged binaries and container images.
- [x] Run CI on pushes to `development`, not only on pull requests.
- [x] Add `cargo audit` or `cargo deny` to CI.

## Milestone 6: Battle Testing

Required before `main` is created and `v0.0.1` is released.

- [x] Integration tests against a mock upstream covering routing, authentication, prefix stripping, timeouts and error paths.
- [x] Load test with published throughput and latency numbers.
- [ ] Soak test to detect memory growth and connection leaks.
  `scripts/soak-test.sh` exists. After the fix pass the 10 minute soak over TLS passed, and the 30 minute soak over plain HTTP still fails its memory rule on memory the allocator keeps (see `docs/battle-testing.md`). This closes with a run of at least 24 hours by the owner that passes.
- [x] Failure tests: slow upstream, upstream that resets connections, upstream that is down.
- [ ] Run the gateway in front of a real service for a sustained period.
  `scripts/sustained-run.sh` and the runbook in `docs/battle-testing.md` exist. This closes with a run of at least 7 days by the owner.

## Out of Scope for v0.0.1

- WebSocket and gRPC proxying.
- HTTP/3.
- Plugin system.
- Admin API or dashboard.
- Service discovery.
