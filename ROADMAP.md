# Roadmap

This document lists the work needed to take RAPIG from its current state to a battle-tested `v0.0.1`.

Items are grouped by milestone and ordered by priority. Each milestone should be finished before the next one starts.

## Current State

RAPIG is a single-binary reverse proxy built on `axum` and `reqwest`.

What works today:

- Loads a list of endpoints from `config.json`.
- Routes a request to the first endpoint whose `path` is a prefix of the request path.
- Optional per-endpoint authentication by comparing one header against a static value.
- Forwards method, headers, query string and body to the upstream and returns the upstream response.
- Emits JSON logs with trace ID, method, path, status code, latency and upstream URL.
- CI runs formatter, linter and tests on pull requests to `development`.

## Milestone 0: Correctness Fixes

Defects in the existing code. These come first because every later feature builds on the proxy path.

- [ ] Apply `strip_prefix`. The field is parsed but never read, so the `/secure-users` example in `config.json` is forwarded to `/users/secure-users`. (#2)
- [ ] Use or remove `port`. The field is required in the config but never read.
- [ ] Match routes on path segments and pick the longest prefix. Today `/todos` also matches `/todos-anything`, and the first match in file order wins. (#3)
- [ ] Limit the request body size. The body is buffered with a limit of `usize::MAX`, so one large upload can exhaust memory. (#4)
- [ ] Stream request and response bodies instead of buffering them fully in memory.
- [ ] Remove hop-by-hop headers (`Connection`, `Transfer-Encoding`, `Keep-Alive`, `Upgrade` and others) in both directions.
- [ ] Add `X-Forwarded-For`, `X-Forwarded-Proto` and `X-Forwarded-Host` to upstream requests.
- [ ] Generate a request ID when `x-request-id` is missing, forward it upstream and return it to the client. Today the logs record `unknown`.
- [ ] Make `TraceLayer` effective or remove it. It is added before `fallback`, so it does not wrap the proxy handler.
- [ ] Replace the `unwrap` calls at startup with clear error messages and a non-zero exit code.
- [ ] Remove code comments to follow the rule in `AGENTS.md`.

## Milestone 1: Configuration

- [ ] Read the listen address, config file path and log level from CLI arguments or environment variables. All three are hard-coded today.
- [ ] Validate the config at startup: upstream URLs parse, paths start with `/`, no duplicate paths.
- [ ] Reject unknown config fields so typos fail loudly.
- [ ] Restrict endpoints by HTTP method.
- [ ] Document every config field in the README with a full example.

## Milestone 2: Resilience

- [ ] Timeouts and deadlines: connect timeout, upstream response timeout and total request timeout, configurable per endpoint. The upstream client has no timeout today.
- [ ] Graceful shutdown: stop accepting connections on `SIGTERM` and `SIGINT`, then drain in-flight requests with a deadline.
- [ ] Load shedding and backpressure: global and per-endpoint concurrency limits, returning `503` when full.
- [ ] Rate limiter: per client and per endpoint, returning `429` with `Retry-After`.
- [ ] Health check: liveness and readiness endpoints for the gateway itself.
- [ ] Retries for idempotent requests with a retry budget.
- [ ] Circuit breaker per upstream.
- [ ] Multiple upstream targets per endpoint with load balancing and passive health checks.

## Milestone 3: Security

- [ ] Secrets manager: load secrets from environment variables or files instead of plain text in `config.json`. Add a provider interface only when a second source is needed.
- [ ] Compare authentication values in constant time.
- [ ] Never write secret values or authentication headers to logs.
- [ ] Input sanitization: reject path traversal, invalid header values, oversized headers and oversized URIs.
- [ ] JWT validation as an authentication option.
- [ ] TLS termination for incoming connections.
- [ ] CORS configuration per endpoint.

## Milestone 4: Observability

- [x] Structured logging in JSON format.
- [ ] Prometheus support: `/metrics` endpoint with request count, latency histogram, in-flight requests and upstream errors, labelled by endpoint and status.
- [ ] Distributed tracing with OpenTelemetry: accept and propagate W3C `traceparent`, export spans over OTLP.
- [ ] Use the OpenTelemetry trace ID in logs so logs and traces can be joined.

## Milestone 5: Operations

- [ ] Container for production-ready deployment: multi-stage build, minimal base image, non-root user.
- [ ] Hot reload: reload the config on `SIGHUP` or file change without dropping connections, keeping the old config if the new one is invalid.
- [ ] Release workflow: build tagged binaries and container images.
- [ ] Run CI on pushes to `development`, not only on pull requests.
- [ ] Add `cargo audit` or `cargo deny` to CI.

## Milestone 6: Battle Testing

Required before `main` is created and `v0.0.1` is released.

- [ ] Integration tests against a mock upstream covering routing, authentication, prefix stripping, timeouts and error paths. There is one handler test today.
- [ ] Load test with published throughput and latency numbers.
- [ ] Soak test to detect memory growth and connection leaks.
- [ ] Failure tests: slow upstream, upstream that resets connections, upstream that is down.
- [ ] Run the gateway in front of a real service for a sustained period.

## Out of Scope for v0.0.1

- WebSocket and gRPC proxying.
- HTTP/3.
- Plugin system.
- Admin API or dashboard.
- Service discovery.
