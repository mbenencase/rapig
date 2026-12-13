# RAPIG

![](https://img.shields.io/badge/Rust-000000?logo=rust&logoColor=white)

Rust API Gateway

![](./assets/RAPIG.png)

## Overview

The project's goal is to provide a production-ready API Gateway written in Rust similar to other tools available.

## Running

```sh
rapig --listen-addr 0.0.0.0:8080 --config /etc/rapig/config.json --log-level warn
```

Each startup setting is read from its flag, then from its environment variable, then from its default. A variable set to an empty string counts as not set.

| Setting | Flag | Variable | Default |
| --- | --- | --- | --- |
| Listen address | `--listen-addr <addr>` | `RAPIG_LISTEN_ADDR` | `0.0.0.0:3000` |
| Config file path | `--config <path>` | `RAPIG_CONFIG` | `./config.json` |
| Log level | `--log-level <level>` | `RAPIG_LOG_LEVEL` | `info` |
| Shutdown timeout | `--shutdown-timeout <seconds>` | `RAPIG_SHUTDOWN_TIMEOUT` | `25` |
| TLS certificate chain, PEM | `--tls-cert <path>` | `RAPIG_TLS_CERT` | none: plain HTTP |
| TLS private key, PEM | `--tls-key <path>` | `RAPIG_TLS_KEY` | none: plain HTTP |
| Metrics address | `--metrics-addr <addr>` | `RAPIG_METRICS_ADDR` | none: no metrics listener |
| OTLP collector, base URL | `--otlp-endpoint <url>` | `RAPIG_OTLP_ENDPOINT` | none: tracing is off |

A flag takes its value as the next argument or after `=`, so `--config=/etc/rapig/config.json` works too. When a flag is given twice, the last one wins. The log level is one of `trace`, `debug`, `info`, `warn` or `error`, in any letter case. The shutdown timeout is a whole number of seconds from `0` to `3600`, and the `Gateway listening on` log line shows the value in use as `gateway.shutdown_timeout_s`.

`--help` prints the settings and `--version` prints the version. Both exit with code `0`.

A startup problem, such as an unknown flag, a config that does not load, or a listen address or a metrics address that cannot be bound, is written as one JSON `ERROR` log line and the gateway exits with code `1`.

### TLS

With `--tls-cert` and `--tls-key`, or `RAPIG_TLS_CERT` and `RAPIG_TLS_KEY`, the gateway serves HTTPS itself:

```sh
rapig --tls-cert /etc/rapig/tls/cert.pem --tls-key /etc/rapig/tls/key.pem
```

- Both settings are needed. Only one of them stops the start with one error log line that names both.
- `--tls-cert` names a PEM file with the certificate chain, the server certificate first. `--tls-key` names a PEM file with its private key, in PKCS#8, PKCS#1 or SEC1 form. A path that is not a regular file, such as a directory or a named pipe, a file that cannot be read, a certificate file with no certificate, a key file with no private key, or a key that does not belong to the certificate stops the start with one error log line that names the path as `gateway.tls_cert` or `gateway.tls_key` and the cause, never a line of the key.
- The listener then speaks only HTTPS, with TLS 1.2 and 1.3 and the default cipher suites of `rustls`, and HTTP/2 or HTTP/1.1 chosen by ALPN. A plain HTTP request to it gets no HTTP answer, so health probes must use HTTPS too. There is no redirect from HTTP to HTTPS, no client certificate check, and the files are read once at startup: a new certificate needs a restart.
- A client has 10 seconds to finish its TLS handshake, or its connection is closed. A slow handshake never delays other clients, and a failed one writes no log line above `DEBUG`.
- `X-Forwarded-Proto` tells the upstream the truth: `https` for a request that came over TLS, `http` for one that did not, whatever the client wrote in that header.
- Shutdown works as on plain connections: the listener closes, requests in flight are answered in full, and the shutdown timeout and a second signal end the drain.

The `Gateway listening on` log line holds `"gateway.tls":true` when the gateway serves HTTPS, and `false` otherwise.

### Shutdown

On `SIGTERM` or `SIGINT` the gateway writes the `Shutdown signal received` log line, closes its listener so new connections are refused, closes idle connections and lets every request in flight finish. It exits with code `0` when the last one ends.

When requests are still in flight once the shutdown timeout has passed since the signal, the gateway writes the `Shutdown timeout passed` warning and exits with code `0` without waiting for them. A second `SIGTERM` or `SIGINT` during the drain makes the gateway exit with code `0` at once.

With tracing on, the gateway then sends the spans that wait for the collector, until the shutdown timeout has passed since the signal or a second signal arrives, and writes the `Trace flush did not finish` warning when the timeout ends it. The exit code is `0` either way. A shutdown timeout of `0` therefore sends no span, and the span of a request cut by the shutdown timeout is lost. See [Tracing](#tracing).

The health probes are refused while the gateway drains, because the listener is already closed. Set the shutdown timeout below the grace period of your orchestrator, so the gateway ends the drain itself before it is killed.

### Reloading the config

`SIGHUP` makes the gateway load its config again without a restart:

```sh
kill -HUP <pid>
```

Each `SIGHUP` makes one reload attempt. An attempt reads the config file at the config path again, and every `expected_value_file` and JWT `key_file` it names; reads every `expected_value_env` and `key_env` variable again from the environment of the gateway, which a running process cannot change; validates the result exactly as at startup; and builds the complete new state of the gateway. Only then does it take the new config in use, in one step. Requests that arrive from then on use the new config. A request that started before keeps the config it started with until its response body ends: its upstream, its limits and its timeouts stay those of the old config. No listener and no connection is closed, and the next request on an open connection is answered by the new config.

A file that does not load changes nothing: the gateway keeps the running config, unchanged in every part, writes one error log line and goes on serving. It loads the next file that is valid. An attempt writes exactly one of these log lines:

| Line | Level | Fields |
| --- | --- | --- |
| `Config reloaded` | `INFO` | `gateway.config_path`, `gateway.reload_trigger` (`SIGHUP` or `file change`), `gateway.endpoints` (the number of endpoints now in use) |
| `Config reload failed; the running config is kept` | `ERROR` | `gateway.config_path`, `gateway.reload_trigger`, `error` (the text a startup with the same file would write) |

Neither line ever holds a secret, a token, a key or the user information of a URL.

The gateway also reloads by itself when the bytes of the config file, or of an `expected_value_file` or `key_file` the config file on disk names, change. It looks every 2 seconds, and loads a change once two looks in a row read the same bytes, so a change is live 2 to 4 seconds after the last write, with `"gateway.reload_trigger":"file change"`. It compares the bytes and not the modification time, so a file replaced by a rename, a Kubernetes ConfigMap or Secret update that swaps the `..data` link, and an edit in place all work, and a new modification time alone is not a change. A file that does not load is reported once, and not tried again until its bytes change or `SIGHUP` arrives. `SIGHUP` loads at once, without waiting for a second look, so do not send it while a file is still being written. The TLS files and the variables are not watched. The watch is always on and has no setting: when a half-made edit that happens to be valid must not go live, edit a copy of the config and move it into place.

A reload keeps what did not change. The runtime state of an endpoint is one unit: its upstream client with its open connections, its concurrency slots, its rate limit buckets, the circuit breaker state of each target, its rotation position and its retry budget. One rule decides it: when the old config holds an endpoint with the same `path` whose target list (`base` or `targets`, the same URLs in the same order), `timeouts`, `max_concurrent_requests`, `rate_limit`, `circuit_breaker` and `retries` are all equal, the endpoint keeps that runtime state. Otherwise it starts fresh, with full rate limit buckets, every target closed, the rotation at the first target, a full retry budget, every slot free and a new upstream client. A change to `strip_prefix`, `methods`, `auth` or `cors`, to another endpoint, to the order of the endpoints or to `max_body_bytes` never resets it, and `"base": "<url>"` counts as equal to `"targets": ["<url>"]`. So a reload does not hand a client a full rate limit, close a tripped circuit breaker or empty a full concurrency limit.

The global concurrency slots in use are kept when the global `max_concurrent_requests` is equal in both configs, and all of them start free when it changed, was added or was removed.

Requests in flight on replaced runtime state end on it and are not counted against the new limit, so for as long as they run, an endpoint whose limit changed can hold its old requests in flight plus its new limit. The same holds for the global limit.

The metric series of an endpoint whose `path` a reload removes disappear at that reload, in every family, and a request still running for it is not counted when it ends. The series of every path that stays keep their values, a new path gets `rapig_http_requests_in_flight` with `0` at once, and a path that comes back later starts its counters from zero. Nothing of a replaced config stays in memory once the last request that started on it has ended, and its idle upstream connections are closed then.

The attempts run one at a time. Signals that arrive while an attempt runs lead to one more attempt at most, which reads the files as they are after the last signal.

The listen address, the TLS certificate and key files, the metrics address, the OTLP endpoint, the log level, the shutdown timeout and the config path are startup settings. A reload never reads or changes them, so a change to one of them, a new TLS certificate included, needs a restart.

The gateway takes `SIGHUP` from the moment it starts. A `SIGHUP` that arrives before the `Gateway listening on` line never ends the gateway: it leads to one reload attempt right after that line, however many arrived. From the `Shutdown signal received` line on, `SIGHUP` does nothing: no attempt is made, and it never counts as the second signal that ends the drain. Windows has no `SIGHUP`.

Whoever can write the config file or a secret file changes the routing and the secrets of the running gateway, so both must be writable by the operator only.

### Health probes

The gateway answers two paths itself, on its listen address:

| Path | Probe | Answer |
| --- | --- | --- |
| `/healthz` | liveness | `200` with the body `ok` while the gateway serves |
| `/readyz` | readiness | `200` with the body `ok` while the gateway serves |

Both answer `GET` and `HEAD`, and any other method gets `405` with `Allow: GET,HEAD`. A query string does not change the answer. A probe never reaches an upstream, never passes `auth`, a concurrency limit or a rate limit, and writes no log line. Only the exact paths are health routes: `/healthz/` or `/healthz/x` go to the endpoints like any other path. Both probes answer the same today, but a later version may make `/readyz` fail while `/healthz` still passes, so point each probe of your orchestrator at the path that matches its purpose.

### Metrics

The gateway serves metrics for Prometheus only when the metrics address is set, with `--metrics-addr` or `RAPIG_METRICS_ADDR`:

```sh
rapig --metrics-addr 127.0.0.1:9100
```

- The gateway then opens a second listener on that address, beside its listen address. It speaks plain HTTP, also when TLS is on, and answers `GET` and `HEAD` at the path `/metrics` and at no other path: every other path gets `404`, and another method gets `405` with `Allow: GET,HEAD`. The answer is `200` with `Content-Type: text/plain; version=0.0.4` and the metrics in the Prometheus text format. A query string does not change it.
- This listener passes no `auth`, no CORS, no rate limit, no concurrency limit and no request limit, writes no log line, and shows every configured endpoint path, those behind `auth` included, and the traffic numbers. Bind it to loopback or to a private interface that only Prometheus reaches, never to an address clients reach.
- The listen address never answers `/metrics` itself: there, `/metrics` is an ordinary path that goes to the endpoints like any other, and an endpoint may have `/metrics` as its `path`.
- A metrics address that cannot be bound stops the start with one error log line that names it as `gateway.metrics_addr`. On `SIGTERM` or `SIGINT` the metrics listener closes together with the listen address, and the gateway does not wait for a scrape before it exits.
- The `Gateway listening on` log line holds `"gateway.metrics":true` when the metrics listener is open, and `false` otherwise.

| Metric | Type | Labels | What it counts |
| --- | --- | --- | --- |
| `rapig_http_requests_total` | counter | `endpoint`, `status` | Proxied requests answered. |
| `rapig_http_request_duration_seconds` | histogram | `endpoint`, `status_class` | Seconds from the moment the gateway received a request to the moment the status of its answer is known. |
| `rapig_http_requests_in_flight` | gauge | `endpoint` | Requests of the endpoint in flight now. |
| `rapig_upstream_errors_total` | counter | `endpoint`, `error` | Upstream attempts that ended without a response, and responses whose body failed after the headers. |

- `endpoint` is the `path` of the endpoint the request matched, as the config writes it. `unmatched` stands for a request that was answered before an endpoint was matched, such as a `414`, `431` or `400` of [Request limits](#request-limits), or that matched no endpoint, a `404`. No label ever holds the request path, the query string or a header.
- `status` is the three digit status code the client got. `status_class` is `1xx`, `2xx`, `3xx`, `4xx` or `5xx` by the first digit of the status code, and `other` for any other code.
- The histogram buckets end at `0.005`, `0.01`, `0.025`, `0.05`, `0.1`, `0.25`, `0.5`, `1`, `2.5`, `5`, `10`, `30` and `60` seconds. The duration ends when the status of the answer is known, so the time the response body takes is not part of it.
- Only proxied requests are counted, each once, with the status of its answer, a retried request included. Requests on the metrics address, `/healthz` and `/readyz`, requests the HTTP library refuses before the gateway sees them, and a request whose client goes away before an answer exists are not counted.
- The counts live in memory and start at zero with each start of the gateway.
- `rapig_http_requests_total` has one line per endpoint and status code seen, so an upstream that answers with many different status codes makes many lines. The histogram has one series per endpoint and status class.
- `rapig_http_requests_in_flight` has one series per configured endpoint from the start. A request is in flight from the moment it matched its endpoint and passed the path prefix check, a CORS preflight excluded, until its response body has been sent in full, its refusal, such as a `401`, `405` or `429`, has been given, or its client went away. A request whose client goes away leaves the gauge at once.
- `rapig_upstream_errors_total` counts each upstream attempt that ended without response headers, under `error`: `connect` when the connection to the upstream could not be opened, in time or at all; `timeout` when `response_ms` or `total_ms` passed first; and `failed` for any other end, such as an upstream that closed the connection without answering. The count is per attempt, so a retried request can add more than one. An attempt cut because the request body is over `max_body_bytes`, or because another request took the trial of a target, is not counted. A status the upstream answers, a `500` or a `503` included, is counted in `rapig_http_requests_total` and never as an upstream error. A response whose body fails after its headers, because the upstream cut it or `total_ms` passed, adds one under `error`: `body`, once per response; the breaker is not told. A client that goes away, during its upload or during the response, is never counted.

A scrape looks like this, shortened:

```text
# HELP rapig_http_request_duration_seconds Seconds from the request to the response headers.
# TYPE rapig_http_request_duration_seconds histogram
rapig_http_request_duration_seconds_bucket{endpoint="/todos",status_class="2xx",le="0.005"} 1
rapig_http_request_duration_seconds_bucket{endpoint="/todos",status_class="2xx",le="0.01"} 2
rapig_http_request_duration_seconds_bucket{endpoint="/todos",status_class="2xx",le="60"} 2
rapig_http_request_duration_seconds_bucket{endpoint="/todos",status_class="2xx",le="+Inf"} 2
rapig_http_request_duration_seconds_sum{endpoint="/todos",status_class="2xx"} 0.0101
rapig_http_request_duration_seconds_count{endpoint="/todos",status_class="2xx"} 2
# HELP rapig_http_requests_in_flight Requests in flight.
# TYPE rapig_http_requests_in_flight gauge
rapig_http_requests_in_flight{endpoint="/todos"} 0
# HELP rapig_http_requests_total Requests answered by the gateway.
# TYPE rapig_http_requests_total counter
rapig_http_requests_total{endpoint="/todos",status="200"} 2
rapig_http_requests_total{endpoint="unmatched",status="404"} 1
# HELP rapig_upstream_errors_total Upstream attempts that ended without a response.
# TYPE rapig_upstream_errors_total counter
rapig_upstream_errors_total{endpoint="/todos",error="connect"} 1
```

### Tracing

Tracing is off unless the OTLP endpoint is set, with `--otlp-endpoint` or `RAPIG_OTLP_ENDPOINT`:

```sh
rapig --otlp-endpoint http://collector:4318
```

- The value is the base address of an OpenTelemetry collector: an absolute `http` or `https` URL with a host, such as `http://collector:4318` or `https://collector.example/otlp`, without user information such as `user:password@`, without a query string and without a fragment. It is not the full `/v1/traces` address: the gateway adds `/v1/traces` itself, and a value whose path ends in `/v1/traces` stops the start. A value that breaks one of these rules stops the start with one error log line that names `--otlp-endpoint` and the rule, never the value.
- No `OTEL_*` variable is read, such as `OTEL_EXPORTER_OTLP_ENDPOINT`: a variable set for other programs never turns tracing on.
- The export goes straight to that address, through no proxy named by `HTTP_PROXY`, `HTTPS_PROXY` or `ALL_PROXY`, and follows no redirect.
- A collector that is down does not stop the start: the gateway starts and serves.
- The `Gateway listening on` log line holds `"gateway.tracing":true` when tracing is on, and `false` otherwise.

With tracing on, the gateway reads the W3C `traceparent` header of each proxied request:

- A request with exactly one `traceparent` that is valid by the W3C Trace Context rules is continued: the gateway keeps its trace ID and its `sampled` flag, makes a new span ID of its own, and forwards the client's `tracestate` unchanged.
- A request without `traceparent`, with more than one, or with one that is not valid, such as one in upper case, one of version `ff` or one with an all-zero ID, starts a new trace with a random trace ID, sampled. The client's `tracestate` is then dropped.
- The upstream receives exactly one `traceparent: 00-<trace id>-<span id of the gateway>-<flags>`, with the flags `01` when the trace is sampled and `00` otherwise, set after the forwarded headers, so a client cannot remove it with `Connection: traceparent`. Every attempt of one request carries the same `traceparent`. The response to the client gets no `traceparent` of the gateway.
- Any client may send a `traceparent`, and so choose the trace ID its request is logged under and continue a trace of its own.

With tracing off, `traceparent` and `tracestate` are forwarded like any other header, unchanged. The health routes and the metrics address are never traced.

Each proxied request of a sampled trace makes one span, sent to the collector:

- The span is of kind server and is named `<METHOD> <endpoint path>`, such as `GET /todos`, or `<METHOD>` alone for a request that matched no endpoint. `<METHOD>` is the request method when it is one of `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `TRACE` and `CONNECT`, and `HTTP` otherwise.
- It holds three attributes: `http.request.method`, with the method or `_OTHER`; `http.route`, with the `path` of the endpoint as the config writes it, only for a matched request; and `http.response.status_code`, as an integer. Its status is error when the status code is `500` or above, and is left unset otherwise. The resource holds `service.name` `rapig`.
- A span never holds the request path, a query string, a header value, the client address or the upstream address.
- One request makes one span, from the moment the gateway received it to the moment the status of its answer is known; the upstream attempts of a retried request make no span of their own. A trace whose caller sent the `sampled` flag `00` is propagated to the upstream but not exported.
- Spans are sent as OTLP over HTTP in the JSON form, with `POST <endpoint>/v1/traces` and `Content-Type: application/json`. A tracing backend that takes only the binary protobuf form needs an OpenTelemetry Collector in front of it.
- A finished span waits in a queue of at most 2048 spans. One background task sends them, up to 512 spans per call, when 512 spans wait or 5 seconds after the first one arrived, and gives each call 10 seconds. These values are fixed.
- A call that fails, because the collector cannot be reached, does not answer in time or answers with a status outside `200` to `299`, a redirect included, drops its spans and is not retried. It writes one `Trace export failed` warning with the number of spans as `gateway.spans_dropped` and either the error, without the URL, as `error` or the status as `gateway.collector_status`. A span finished while the queue is full is dropped at once, and the number of such spans is written as `gateway.spans_dropped` in one `Trace queue is full` warning before the next call.
- A collector that answers `200` but reports rejected spans in `partialSuccess.rejectedSpans` is reported with one `Trace export was partly rejected` warning, with the number as `gateway.spans_rejected`. Those spans are not sent again.
- Tracing never delays or fails a request: a span is handed to the queue without waiting, and a request is answered the same whether the collector is up, slow or down.
- On `SIGTERM` or `SIGINT`, once the drain has ended, the gateway sends every waiting span to the collector before it exits. This ends at the shutdown timeout, counted from the signal, with the `Trace flush did not finish` warning, or at once on a second signal. The exit code is `0` either way. A shutdown timeout of `0` sends nothing, and the span of a request cut by the shutdown timeout is lost.

## Running in a container

Build the image from the repository:

```sh
docker build --tag rapig .
```

Run it with the directory that holds `config.json` mounted read-only at `/etc/rapig`, so the gateway reads `/etc/rapig/config.json`, and port `3000` published:

```sh
docker run --rm --name rapig \
  --volume "$PWD/config:/etc/rapig:ro" \
  --publish 3000:3000 \
  --read-only --cap-drop ALL --security-opt no-new-privileges \
  rapig --log-level warn
```

- The image holds the gateway, the C libraries it links and the CA certificates its HTTPS upstream calls need, on the distroless `gcr.io/distroless/cc-debian12:nonroot` base, and no shell or package manager. Both base images are pinned by digest in the `Dockerfile`.
- The gateway runs as UID and GID `65532`, not as root. The config, the secret and key files and the TLS files must be readable by that user, and the gateway cannot bind a port below `1024`.
- `RAPIG_CONFIG` is set to `/etc/rapig/config.json`. Every other setting is a flag after the image name, as `--log-level warn` above, or a variable given with `--env`.
- Mount the directory that holds the config, not the single file, when the file will be replaced: a file mount keeps pointing at the old file after a rename or a ConfigMap update, so a reload would not see the new one.
- The image has no health check command, because it holds no program that could make the request. The orchestrator probes `/healthz` and `/readyz` over HTTP instead, for example in Kubernetes:

```yaml
livenessProbe:
  httpGet:
    path: /healthz
    port: 3000
readinessProbe:
  httpGet:
    path: /readyz
    port: 3000
```

- `docker stop` sends `SIGTERM` and waits 10 seconds by default before it kills the gateway, which is shorter than the default shutdown timeout of 25 seconds. Give `docker stop --time 30`, or lower `--shutdown-timeout`, so the drain can end by itself. The exit code is `0`.
- `docker kill --signal HUP rapig` reloads the config, see [Reloading the config](#reloading-the-config).
- The image also runs with a read-only root file system, without capabilities and with `no-new-privileges`, as in the run command above; the gateway writes nothing to disk.

`scripts/check-container.sh` builds the image and checks it on a machine with Docker and `curl`: the image user, the version it prints, that it holds no shell, that it answers `/healthz` with the flags above, that it runs as UID `65532`, that `SIGHUP` reloads, and that `docker stop` ends it with code `0` within 5 seconds. It prints `container check passed`, and it removes its container, its image tag and its temporary directory when it ends.

```sh
./scripts/check-container.sh
```

## Configuration

The config file is a JSON document. This example uses every field:

```json
{
    "max_body_bytes": 1048576,
    "max_concurrent_requests": 1000,
    "endpoints": [
        {
            "targets": ["http://todos-1:8000", "http://todos-2:8000"],
            "path": "/todos",
            "methods": ["GET", "HEAD"],
            "circuit_breaker": {
                "failures": 5,
                "open_ms": 30000
            },
            "retries": {
                "per_request": 2,
                "budget_percent": 20
            }
        },
        {
            "base": "https://jsonplaceholder.typicode.com/users",
            "path": "/secure-users",
            "strip_prefix": true,
            "auth": {
                "header_name": "my-auth-header",
                "expected_value_env": "RAPIG_USERS_KEY"
            },
            "timeouts": {
                "connect_ms": 2000,
                "response_ms": 10000,
                "total_ms": 30000
            },
            "max_concurrent_requests": 100,
            "rate_limit": {
                "requests": 100,
                "per_seconds": 60
            }
        },
        {
            "base": "http://orders:8000",
            "path": "/orders",
            "cors": {
                "allow_origins": ["https://app.example"],
                "allow_methods": ["GET", "POST"],
                "allow_headers": ["authorization", "content-type"],
                "expose_headers": ["x-total"],
                "allow_credentials": true,
                "max_age_s": 600
            },
            "auth": {
                "jwt": {
                    "algorithm": "RS256",
                    "key_file": "/etc/rapig/issuer-public.pem",
                    "issuer": "https://issuer.example",
                    "audience": "orders-api"
                }
            }
        }
    ]
}
```

Top-level fields:

| Field | Type | Required | Default | What it does |
| --- | --- | --- | --- | --- |
| `endpoints` | list of endpoints | yes | none | The routes the gateway serves. A request goes to the endpoint with the longest `path` that matches the canonical form of the request path on segment boundaries: see [Request limits](#request-limits). A request that matches no endpoint gets `404`. A request path that holds a `.` or `..` segment, also when written with `%2e`, `%2f` or `%5c` or followed by `;`, gets `400`, so a request cannot leave the endpoint it matched. The list may be empty. |
| `max_body_bytes` | integer | no | `10485760` (10 MiB) | The largest request body the gateway forwards. A larger body gets `413`. |
| `max_concurrent_requests` | integer from `1` to `1000000` | no | no limit | The most proxied requests in flight at once across every endpoint. A request over the limit gets `503` at once. |

Endpoint fields:

| Field | Type | Required | Default | What it does |
| --- | --- | --- | --- | --- |
| `base` | string | yes, unless `targets` is present | none | The upstream URL the request is forwarded to. It must be an absolute `http` or `https` URL with a host and without a query string or a fragment. The request path is appended to it. `base` is the short form of `targets` with one URL. |
| `targets` | list of strings | yes, unless `base` is present | none | Several upstream URLs that serve the same requests, such as copies of one service. Each one follows the rules of `base`, the list cannot be empty and no string may appear twice. The gateway sends each request to one of them, in turn: see [Targets](#targets). An endpoint holds exactly one of `base` and `targets`. |
| `path` | string | yes | none | The path prefix this endpoint serves. It must start with `/`, must be in canonical form, two endpoints cannot hold the same `path`, and it cannot be `/healthz` or `/readyz`, which the gateway keeps for itself. |
| `strip_prefix` | boolean | no | `false` | When `true`, `path` is removed from the request path before it is appended to `base` or to the target, always joined with a `/`, so the rest of the path can never change the scheme, the host or the port of the upstream; a URL that would is answered `400` and never sent. A request whose path matches the endpoint only in its canonical form, such as `/api/%61dmin/x` for `/api/admin`, gets `400`. |
| `methods` | list of strings | no | every method is forwarded | The HTTP methods this endpoint accepts. Each value is one of `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `TRACE` or `CONNECT` in upper case, the list cannot be empty and no value may appear twice. A request with any other method gets `405` with an `Allow` header and does not reach the upstream. The method is checked before `auth`. |
| `auth` | object | no | no authentication | Requires a credential on every request to this endpoint, in one of two forms. The header form holds `header_name` and exactly one of `expected_value`, `expected_value_env` and `expected_value_file`: see [Secrets](#secrets). The JWT form holds only `jwt`: see [JWT](#jwt). A request without a valid credential gets `401`. |
| `auth.header_name` | string | yes, inside `auth` | none | The name of the request header that carries the secret. It must be a valid HTTP header name. |
| `auth.expected_value` | string | one of the three | none | The secret in plain text, the value the header must hold. It still works, but it puts the secret in the config file: prefer `expected_value_env` or `expected_value_file`. |
| `auth.expected_value_env` | string | one of the three | none | The name of an environment variable that holds the secret. The variable must be set and not empty when the gateway starts. |
| `auth.expected_value_file` | string | one of the three | none | The path of a file that holds the secret, such as a Docker or Kubernetes secret. A relative path is read from the working directory, as `--config` is. |
| `auth.jwt` | object | no | no JWT check | Requires a signed JWT in `Authorization: Bearer <token>`. An `auth` with `jwt` holds no field of the header form. |
| `auth.jwt.algorithm` | `HS256`, `RS256` or `ES256` | yes, inside `jwt` | none | The one algorithm a token of this endpoint must be signed with. |
| `auth.jwt.key_env` | string | one of `key_env` and `key_file` | none | The name of an environment variable that holds the key. |
| `auth.jwt.key_file` | string | one of `key_env` and `key_file` | none | The path of a file that holds the key, read as `expected_value_file` is. |
| `auth.jwt.issuer` | string, not empty | no | `iss` is not checked | The value the `iss` claim of a token must hold. |
| `auth.jwt.audience` | string, not empty | no | a token with `aud` is refused | The value the `aud` claim of a token must hold or list. |
| `cors` | object | no | no CORS handling | Lets a browser application on another origin call this endpoint: see [CORS](#cors). |
| `cors.allow_origins` | list of strings | yes, inside `cors` | none | The origins that may call the endpoint, each an `http` or `https` origin in canonical form such as `https://app.example`, with no path, no trailing `/`, a lower case host and no default port; or exactly `["*"]` for any origin. No value may appear twice. |
| `cors.allow_methods` | list of strings | yes, inside `cors` | none | The methods a preflight allows, by the rules of `methods`. |
| `cors.allow_headers` | list of header names | no | `[]` | The request headers a preflight allows, such as `authorization`. |
| `cors.expose_headers` | list of header names | no | `[]` | The response headers a browser lets the application read. |
| `cors.allow_credentials` | boolean | no | `false` | Sends `Access-Control-Allow-Credentials: true`, so a browser may send cookies and `Authorization`. It cannot be `true` with `allow_origins` of `["*"]`. |
| `cors.max_age_s` | integer from `0` to `86400` | no | header not sent | Seconds a browser may cache a preflight answer, sent as `Access-Control-Max-Age`. |
| `timeouts` | object | no | every field at its default | How long the gateway waits on the upstream. Each timeout is counted from the start of the upstream call, and a field left out takes its default. With `retries`, `connect_ms` and `response_ms` apply to each attempt and `total_ms` to all attempts of a request together. |
| `timeouts.connect_ms` | integer, at least `1` | no | `5000` | Milliseconds to open the connection to the upstream. |
| `timeouts.response_ms` | integer, at least `1` | no | `30000` | Milliseconds until the upstream sends its response headers. |
| `timeouts.total_ms` | integer, at least `1` | no | `60000` | Milliseconds until the last byte of the upstream response body. |
| `max_concurrent_requests` | integer from `1` to `1000000` | no | no limit | The most requests to this endpoint in flight at once. A request over the limit gets `503` at once. |
| `rate_limit` | object | no | no rate limit | Limits how often one client may call this endpoint. A client over the limit gets `429` with `Retry-After`. |
| `rate_limit.requests` | integer from `1` to `1000000` | yes, inside `rate_limit` | none | The number of requests a client may make in `per_seconds` seconds, and the largest burst it may send at once. |
| `rate_limit.per_seconds` | integer from `1` to `86400` | yes, inside `rate_limit` | none | The number of seconds in which a client's allowance of `requests` refills. |
| `circuit_breaker` | object | no | no circuit breaker | Stops sending requests to a target that fails several times in a row, and tries it again later: see [Circuit breaker](#circuit-breaker). Without it, no target is ever left out. |
| `circuit_breaker.failures` | integer from `1` to `1000` | yes, inside `circuit_breaker` | none | The number of attempts in a row on one target that must count as a failure to open it. |
| `circuit_breaker.open_ms` | integer from `1` to `86400000` | yes, inside `circuit_breaker` | none | Milliseconds an open target gets no request before one request may try it again. |
| `retries` | object | no | no retry | Makes another attempt for a request that is safe to repeat when an attempt ends without a response: see [Retries](#retries). Without it, every request makes exactly one upstream call. |
| `retries.per_request` | integer from `1` to `10` | yes, inside `retries` | none | The most retries one request may make. |
| `retries.budget_percent` | integer from `1` to `100` | yes, inside `retries` | none | How fast the endpoint's retry budget refills: each request adds this many hundredths of a retry. |

The config is checked at startup. An unknown field, an endpoint without exactly one of `base` and `targets`, a `base` or a target that is not a usable URL, an empty `targets` list or one that holds a URL twice, a `path` without a leading `/`, a duplicate `path`, a `path` of `/healthz` or `/readyz`, a bad `methods` list, a timeout of `0`, or a `max_concurrent_requests`, `rate_limit`, `circuit_breaker` or `retries` value out of range stops the gateway with one error log line that names every problem by its location, such as `endpoints[0].base`. The line never holds the value of `base`, of a target or of `auth.expected_value`, nor the content of a variable or of a file a secret comes from: a target is named by its position, such as `endpoints[0].targets[1]`, and a secret by the field, the variable name or the path it came from.

### Secrets

The secret of an endpoint comes from exactly one of three fields of `auth`:

- `expected_value` holds the secret itself. It keeps working, but whoever can read the config file, its backups or its repository then holds the secret, so it is discouraged.
- `expected_value_env` names an environment variable, such as `RAPIG_USERS_KEY`, whose value is the secret.
- `expected_value_file` names a file whose content is the secret. The file is read up to 65536 bytes; a larger file, an empty file, a path that is not a regular file, such as a directory, a named pipe or a device, or a file that cannot be read stops the start. The same rule holds for a JWT `key_file`, the TLS files and the config file. One trailing `\n` or `\r\n` is removed, so a file written by `echo` works.

A variable or a file is read at startup and at each reload, see [Reloading the config](#reloading-the-config). A changed file is used from the reload on; a variable cannot change while the gateway runs.

The secret must not be empty, must not start or end with a space or a tab, and must hold only bytes a header value can hold, so no line feed or other control character. A secret that breaks one of these rules, a variable that is not set, empty or not UTF-8, and a file that cannot be used stop the start with one error log line that names the field and the variable or the path, never the secret.

The gateway compares the SHA-256 digest of the header value with the digest of the secret in constant time, so a wrong value takes the same time whatever it holds and however long it is. Only the first value of the header counts.

### Targets

An endpoint with `targets` spreads its requests over them in turn, round robin. Each endpoint remembers the target it used last, and the next request goes to the target after it in the order of the list, wrapping around to the first. The first request goes to the first target. Each endpoint keeps its own turn, also when two endpoints list the same URLs. The targets of an endpoint share its `timeouts`, and the URL of each request is built from its target as it is from `base`, so the log field `gateway.upstream_url` names the target that was called.

### Circuit breaker

An endpoint with `circuit_breaker` keeps one state for each of its targets: closed, open or half-open. This state is the passive health check of the target: the gateway learns it from the outcome of real client requests and sends no request of its own.

Each attempt on a target counts as a failure, as a success or as nothing:

- A failure: the connection to the target was refused or not opened within `connect_ms`, or the attempt ended without response headers after the gateway had read the whole request body from the client, or the request had none. `response_ms` or `total_ms` passing before the headers is a failure too, except that a retry cut short by `total_ms` counts as nothing.
- A success: response headers arrived, whatever the status. A status the upstream sends, such as `404`, `500` or `503`, never counts as a failure, and the response is relayed to the client.
- Nothing: every other end, such as a client that does not finish its upload, a body over `max_body_bytes` or a client that goes away. What a client does on its own connection never opens a target for the other clients.

When `failures` attempts in a row on one target count as a failure, the target opens: the gateway writes the `Circuit breaker opened` warning, with `gateway.endpoint` holding the endpoint's `path` and `gateway.target` holding the position of the target in `targets`, `0` for `base`, and sends the target no request for `open_ms` milliseconds. The other targets of the endpoint take its turns. A success sets the count of failures in a row back to `0`.

Once `open_ms` has passed, the next request whose turn falls on the target is its trial. The trial is a real client request, and every other request keeps away from the target until the trial ends. A request with a body becomes the trial only once the gateway has read its whole body: until then it is sent to the target but holds nothing, so a client that never finishes its upload cannot keep the target out, and another request may take the trial meanwhile. A request whose body ends after another request took the trial gets `503` and its upload to the target is cut, so at most one complete request at a time tests a target that may still be down. A trial that counts as a success closes the target and writes the `Circuit breaker closed` log line. A trial that counts as a failure opens the target for another `open_ms` and writes `Circuit breaker opened` again. A trial that counts as nothing, or whose client goes away, lets the next request be the trial.

When no target of the endpoint admits a request, the request gets `503` with an empty body and no `Retry-After`, no upstream is called, and the log line holds `"gateway.breaker":"open"`. This check runs after the body size check, so the path, method, rate limit, `auth`, concurrency and body size checks still give their own answers first.

Requests to a route of the upstream that is slower than `response_ms` count as failures, so `failures` such requests in a row open the target for every client of the endpoint, also for the requests to its fast routes. Choose `failures` and `response_ms` with the slowest route of the upstream in mind.

The state is kept per endpoint: two endpoints that name the same URL each keep their own. It lives in memory only, so a restart closes every target. `/healthz` and `/readyz` do not reflect it: they answer `200` while targets are open, so an orchestrator does not take every gateway replica out of service because one upstream is down.

### Retries

An endpoint with `retries` makes another attempt for a request that is safe to repeat, when an attempt ended without a response.

- Which requests: only a request whose method is `GET`, `HEAD`, `OPTIONS`, `TRACE`, `PUT` or `DELETE` and whose body is empty when it arrives, that is a request without a body or with `Content-Length: 0`. A request with a body, a chunked one included, is never retried, because the gateway streams the body to the upstream and keeps no copy of it. Every other request gets exactly one attempt.
- Which attempts: only an attempt that ended without response headers, such as a refused or closed connection, or `connect_ms` or `response_ms` passing. Once response headers arrive, the response is relayed whatever its status, so a `500` or a `503` from the upstream is never retried, and neither is a response whose body fails later.
- Where: the next target in the rotation that this request has not tried yet, when one admits a request, and otherwise a target it already tried. When no target admits a request, no retry is made and the client gets the answer of the last attempt.
- How many: at most `per_request` retries for one request, and each retry takes one retry from the budget below. Each retry writes the `Retrying upstream call` warning, with `gateway.attempt` holding the number of the attempt that failed, counted from `1`, and `gateway.upstream_url` holding the URL of that attempt.
- How long: all attempts of one request share one `total_ms`, counted from the start of the first attempt to the last byte of the response body, while `connect_ms` and `response_ms` apply to each attempt anew. When `total_ms` has passed, no attempt starts and the request gets `504`.
- The budget: each endpoint with `retries` keeps one retry budget. It holds at most `10` retries and starts with `10`. Each request that reaches target selection adds `budget_percent` hundredths of a retry, and each retry takes one. When the budget holds less than one retry, no retry is made. An endpoint whose upstream keeps failing therefore sends at most about `budget_percent` percent more calls than it gets requests, once the first `10` retries are spent.
- Limits: a retried request takes one rate limit token and one concurrency slot, as a request with one attempt does, and every attempt carries the same request headers, `x-request-id` included. The request writes one final log line, for its last attempt.

`retries` works best together with `circuit_breaker`: every failed attempt counts for the breaker of its target, and the breaker takes a dead target out of the rotation, so later requests need no retry at all.

A request can meet an upstream connection at the moment the upstream closes it. The gateway keeps an idle upstream connection for 90 seconds, so an upstream whose keep-alive time is shorter than that closes idle connections the gateway may still pick. A request written to such a connection gets `502` when the endpoint has no `retries`, and always when the request has a body or a method that is not retried. What an operator can do today: set `retries` on the endpoint, which sends an idempotent request without a body again on a new connection, to the same target when it is the only one; and set the upstream's keep-alive time above 90 seconds for the requests that are never retried.

### Timeouts

A timeout that passes before the upstream sends its response headers gets the client `504` with an empty body. A `total_ms` that passes after the headers were sent closes the client connection in the middle of the body, because the status is already on its way. An HTTP/1.1 client, or any client of a response with `Content-Length`, sees that the body is incomplete. An HTTP/1.0 client of a response without `Content-Length` cannot tell the cut body from a complete one, so a proxy in front of the gateway must speak HTTP/1.1 to it (for nginx, `proxy_http_version 1.1`).

The request body is sent inside the upstream call, and the upstream answers only after it has the whole body. The time a client takes to upload its request body therefore counts against `response_ms` and `total_ms`.

### Concurrency limits

A request that passes the path, method and `auth` checks takes a slot in the top-level limit first, then a slot in its endpoint's limit. When a limit is full, the request gets `503` with an empty body at once: there is no queue and the upstream is not called. A request counts as in flight from the moment it takes its slots until its response body is fully sent to the client or the client goes away, whatever the answer. Health probes never take a slot.

### Rate limits

Each endpoint with `rate_limit` keeps one token bucket per client. A bucket starts with `requests` tokens, never holds more, and gains `requests` tokens every `per_seconds` seconds at an even rate. Every request that passes the path and method checks takes one token. When the bucket holds less than one token, the request gets `429` with an empty body and a `Retry-After` header that holds the whole number of seconds, rounded up, until the bucket holds one token again. A rejected request takes no token and does not reach the upstream. Health probes never take a token.

The rate limit is checked before `auth`, so a request with a wrong secret takes a token too and a client cannot guess secrets faster than its limit. It is also checked before the concurrency limits.

The client is the peer address of the connection. An IPv4-mapped IPv6 address counts as its IPv4 address, and an IPv6 address counts by its first 64 bits. The gateway does not read `X-Forwarded-For`, `Forwarded` or `X-Real-IP` for this, so every client behind one proxy, load balancer or NAT address shares one bucket. Each endpoint tracks at most 100000 clients; when that many are tracked, the buckets that are full again are dropped, and a new client that still does not fit is forwarded without being counted.

### JWT

An endpoint whose `auth` holds `jwt` passes a request only when it holds exactly one `Authorization` header of the form `Bearer <token>`, the scheme in any letter case, and the token is a JWT that meets every rule below. The check runs at the place of `auth`, after the rate limit. The token is forwarded to the upstream unchanged, in the same `Authorization` header.

- Algorithm: the endpoint names exactly one of `HS256`, `RS256` and `ES256`, and a token whose header names any other algorithm, `none` included, or none at all, is refused. A key is never used for another algorithm, so an `HS256` token signed with an RSA public key is refused by an `RS256` endpoint.
- Key: it comes from `key_env` or `key_file`, read at startup and at each reload by the rules of [Secrets](#secrets), and the same text works from either. For `HS256` it is the shared secret and must hold at least 32 bytes. For `RS256` it is a PEM RSA public key, and for `ES256` a PEM P-256 public key, as `-----BEGIN PUBLIC KEY-----`; a PEM that holds a private key does not load. Keys are not fetched from a JWKS URL, and a new key in `key_file` needs a reload.
- Signature: it must verify with the key before any claim is read.
- Time: the claim `exp` is required and must be a number, and a token whose `exp` is more than 60 seconds in the past is refused. A token with `nbf` more than 60 seconds ahead is refused.
- Issuer: with `issuer`, the `iss` claim must be present and equal to it. Without `issuer`, `iss` is not checked.
- Audience: with `audience`, the `aud` claim must be present and be that string or a list that holds it. Without `audience`, a token that carries `aud` is refused, because it was meant for someone.

A refused request gets `401` with an empty body and `WWW-Authenticate: Bearer` when it holds no `Authorization` header, more than one, another scheme or an empty token, and `WWW-Authenticate: Bearer error="invalid_token"` otherwise. The client learns nothing more. The `WARN` log line names the reason in `gateway.auth_failure`, one of `missing`, `malformed`, `algorithm`, `signature`, `expired`, `not_yet_valid`, `issuer`, `audience` and `claims`, and never holds the token or a claim.

### CORS

An endpoint with `cors` speaks CORS for browsers on the origins it lists.

- Preflight: every `OPTIONS` request that matches the endpoint is answered by the gateway with `200` and an empty body, and never reaches the upstream. The answer comes right after the endpoint match, before `methods`, the rate limit and `auth`, because a browser sends no credentials with a preflight. It carries `Access-Control-Allow-Methods` with `allow_methods`, `Access-Control-Allow-Headers` with `allow_headers` when the list is not empty, `Access-Control-Max-Age` when `max_age_s` is set, `Access-Control-Allow-Credentials: true` when `allow_credentials` is `true`, and `Vary: origin`. An endpoint with `cors` therefore cannot proxy `OPTIONS` to its upstream.
- Every other answer of the endpoint, from the upstream or from the gateway's own `405`, `429`, `401`, `503`, `502` or `504`, carries `Access-Control-Expose-Headers` when `expose_headers` is not empty, `Access-Control-Allow-Credentials: true` when configured, and `origin` in `Vary`, beside any `Vary` of the upstream.
- `Access-Control-Allow-Origin` holds the request's `Origin` only when that origin is in `allow_origins`, compared as an exact string, so the origin must be written in canonical form. With `["*"]` it is `*` for any `Origin`. `*` cannot be combined with `allow_credentials`, and such a config does not load.
- A request from an origin that is not listed, or without `Origin`, is still proxied like any other request and gets no `Access-Control-Allow-Origin`: CORS is enforced by the browser, and a client without a browser can send any `Origin` it likes.
- The upstream's own `Access-Control-*` response headers are removed before the gateway adds its own, so the browser never sees a mix of the two.

An endpoint without `cors` proxies `OPTIONS` requests and relays the upstream's `Access-Control-*` headers as before.

### Request limits

The gateway refuses a request that could confuse it or the upstream about where the request goes or where it ends, before it matches an endpoint and before any upstream is called. Each refusal has an empty body, carries `x-request-id` and writes one `WARN` log line.

- Request target size: the path, plus `?` and the query string when there is one, may hold at most 8192 bytes. A longer one gets `414`, and the log line holds the length as `gateway.target_bytes`, not the path. Over HTTP/2 the scheme and the host are not counted.
- Header size: the names and the values of every header field except `x-request-id` may hold at most 16384 bytes together. More gets `431`, and the log line holds the sum as `gateway.header_bytes`.
- Framing headers: a request that holds both `Content-Length` and `Transfer-Encoding`, or more than one `Host` header, gets `400` with the log line `Request headers are not usable`. When `Transfer-Encoding` comes before `Content-Length`, the HTTP library of the gateway has already dropped `Content-Length` and reads the body as chunked, so such a request is proxied as a chunked request, without the client's `Content-Length`.
- Dot segments: a path with a segment that is `.` or `..` gets `400`. The gateway first decodes `%2e`, `%2f` and `%5c` in any letter case, splits the path on `/` and `\`, and cuts each segment at its first `;`, so `/a/..%2fb`, `/a/%2e%2e%5cb` and `/a/..;/b` get `400` too. A `%` that is not followed by two hexadecimal digits, such as in `/a/%zz` or `/a/b%`, gets `400` as well, and so does a path that holds a `\` or `%5c` in any letter case, because the HTTP library of the gateway would send a `\` to the upstream as `/` and change the segments of the path.

The endpoint of a request is chosen on the canonical form of its path: every percent escape, in any letter case, is decoded once to its byte; each segment is cut at its first `;`; and every run of `/` becomes one `/`. Nothing is decoded twice, so `%2561` becomes `%61` and not `a`. Each endpoint `path` is put in the same form when the config loads, and the two are compared byte by byte, so every spelling of one decoded path matches the same endpoint. With an open endpoint `/api` and endpoints `/api/admin`, `/api/v1:admin`, `/api/a%2Ab` and `/api/caf%C3%A9` behind `auth`, the requests `/api/%61dmin/x`, `/api/admin;v=1/x`, `/api/admin%2fx`, `/api//admin/x`, `/api/v1%3Aadmin/x`, `/api/a*b/x`, `/api/a%2ab/x` and `/api/caf%c3%a9/x` all match their guarded endpoint and must pass its `auth`, `methods` and `rate_limit`. Two endpoint paths with the same canonical form, such as `/v1:admin` and `/v1%3Aadmin`, are the same path and do not load together.

The upstream still receives the path as the client wrote it: `/files/a%2fb` is forwarded as `/files/a%2fb`, and `/a/b;v=1/c` as `/a/b;v=1/c`. The one change is that a byte above `0x7f` that arrives raw, such as the UTF-8 of `é`, is forwarded percent-encoded, as `%C3%A9`, which names the same path. On an endpoint with `strip_prefix`, the gateway can only remove `path` from a request path that starts with it as written, so a request that matches only in canonical form, such as `/api/%61dmin/x` for `/api/admin`, gets `400` right after the endpoint match. An endpoint `path` must be written plainly itself: `/a//b`, `/a;b`, `/%61`, `/a%3bb`, `/a%5cb` and `/a\b` do not load, while `/a/`, `/a%20b`, `/v1:admin` and `/` do.

The HTTP library of the gateway refuses some requests before the gateway sees them. These answers have an empty body, carry no `x-request-id` and write no log line:

- `400` for a header value that holds NUL, a bare CR, another control byte or DEL; a header name with a space or a byte that is not ASCII; a folded header line; two `Content-Length` values that differ; a `Transfer-Encoding` that does not end in `chunked`; and a raw space in the request target;
- `414` for a request target above 65534 bytes;
- `431` for more than 100 header fields, or a header section of about a megabyte;
- over HTTP/2, `431` for a header list above 16384 bytes, counted with 32 bytes per field and with the path, and a much larger one ends the connection.

Header values with bytes from `0x80` to `0xff`, such as UTF-8 text, are forwarded unchanged.

### Logs and secrets

The gateway writes its logs as JSON lines, and no line, at any log level and from the gateway or from the libraries it uses, holds:

- the value of a request header, other than `x-request-id`, which is written as `request_id`; the `401` line names the header that carries the secret as `gateway.auth_header`, never its value;
- a query string;
- a secret, nor the content of a variable or of a file a secret comes from;
- a bearer token, a JWT claim, or a cookie.

The field `gateway.upstream_url` holds the scheme, the host, the port and the path of the URL the gateway called, without user information such as `user:password@` and without the query string: a call to `http://user:pass@users:8000/api/users/1?token=abc` is written as `http://users:8000/api/users/1`. The `Upstream request failed` line writes the error without its URL, such as `error sending request`.

The field `http.path` is written as the client sent it, so a secret must never be put in a path.

Every log line of a request carries `request_id`, which holds the value of `x-request-id`, and `trace_id`. With tracing off, `trace_id` holds the same value as `request_id`. With tracing on, `trace_id` holds the W3C trace ID of the request, 32 lowercase hexadecimal characters, so a log line and a trace can be joined.

### Upgrade note

The config is now strict. A config that holds `port` or any other field the gateway does not read no longer loads: the gateway names the field and exits. Remove `port` from every endpoint before you upgrade.

Every endpoint now has a timeout. An endpoint that names no `timeouts` waits `5000` ms to connect, `30000` ms for the response headers and `60000` ms for the whole response. An endpoint that streams a response for longer than a minute must raise `total_ms`. An endpoint that takes uploads longer than 30 s must raise both `response_ms` and `total_ms`. A proxy in front of the gateway must speak HTTP/1.1 to it, so its clients can see a body cut by `total_ms`.

The gateway now answers `/healthz` and `/readyz` itself. An upstream route at `/healthz` or `/readyz` behind an endpoint such as `/` is no longer reachable through the gateway, and a config with an endpoint whose `path` is exactly `/healthz` or `/readyz` no longer loads.

A config that uses none of `targets`, `circuit_breaker` and `retries` behaves as before: every endpoint calls its `base` once per request, and no target is ever left out. On an endpoint with `circuit_breaker`, a `503` can now also come from the circuit breaker, when every target of the endpoint is open, beside a full concurrency limit. The log line tells the two apart: `gateway.breaker` for the circuit breaker, `gateway.limit` for a concurrency limit.

An endpoint may now name several upstream URLs with `targets` instead of `base`. An endpoint that holds neither is now reported as ``endpoints[<index>] must hold exactly one of `base` and `targets` `` instead of ``missing field `base` ``, and an endpoint that holds both no longer loads.

A secret can now come from a variable or a file, and the header form of `auth` is stricter: a config with an empty `expected_value`, one that starts or ends with a space or a tab, or a `header_name` that is not a valid HTTP header name no longer loads. Such an endpoint could never be passed, or let a request with an empty header through.

The gateway now refuses requests it used to forward: a request target above 8192 bytes gets `414`, header fields above 16384 bytes get `431`, a request with both `Content-Length` and `Transfer-Encoding` or with two `Host` headers gets `400`, and a path with an invalid percent escape, with a `\` or `%5c`, or with a dot segment written with `%2f` or `;` gets `400`. A request can now match a longer endpoint than before, because its path is compared in canonical form, so `/api/%61dmin` now reaches the endpoint `/api/admin` and its `auth`. Two endpoint paths that differ only in how they escape a character are now the same path. A secret, key, TLS or config file that is not a regular file no longer loads. An endpoint `path` that is not in canonical form, such as `/a//b` or `/a;b`, no longer loads.

The log field `gateway.upstream_url` no longer holds the query string or the user information of the URL, and the `error` field of the `Upstream request failed` line no longer holds the URL. A log query that read a parameter from them must read it elsewhere.

Every request log line now carries `request_id`, which holds the value of `x-request-id`. A log query for a request ID should read `request_id` from now on: `trace_id` still holds the request ID while tracing is off, but changes to the W3C trace ID once tracing is turned on with `--otlp-endpoint`. With tracing on, a client's `traceparent` is replaced on the way to the upstream by the gateway's own, and its `tracestate` is dropped when its `traceparent` is missing or not valid.

`SIGHUP` no longer ends the gateway: it reloads the config. A supervisor that sent `SIGHUP` to stop the gateway must send `SIGTERM` instead, and a gateway started from a terminal keeps running when the terminal closes.

An upstream redirect is now relayed and never followed. Until now the gateway followed a `301` or `302` answered to a `POST`, and any `303`, by sending a `GET` to the `Location` and handing the client that second answer; a client that relied on it now receives the redirect itself and must follow it. This also closes a leak: a redirect the gateway followed sent the client's request headers, an API key among them, to the host the `Location` named. A response body the upstream cuts after its headers now writes the `ERROR` line `Upstream response body ended early` and counts under `rapig_upstream_errors_total{error="body"}`.

The same rule applies when you go back to an older version: an older binary does not load a config that uses a field added in a newer version, so roll the config back together with the binary.

## Gateway answers

The gateway checks each proxied request in this order, and the first check that fails gives the answer. Every answer the gateway gives carries `x-request-id`, and only `405`, `429`, the JWT form of `401` and the CORS answers carry headers of their own. The one exception is a request the HTTP library refuses before the gateway sees it, as [Request limits](#request-limits) lists: that answer carries no `x-request-id`.

| Order | Check | Status | Cause |
| --- | --- | --- | --- |
| 1 | request target size | `414` | The path and the query string hold more than 8192 bytes. |
| 2 | header size | `431` | The header fields other than `x-request-id` hold more than 16384 bytes. |
| 3 | framing headers | `400` | The request holds both `Content-Length` and `Transfer-Encoding`, or more than one `Host`. |
| 4 | path | `400` | The request path holds a `.` or `..` segment, also when written with `%2e` or `%2f` or followed by `;`, a `\` or `%5c`, or an invalid percent escape. |
| 5 | endpoint match | `404` | No endpoint `path` matches the canonical form of the request path. |
| 6 | path prefix | `400` | The endpoint has `strip_prefix` and the request path matches it only in canonical form. |
| 7 | cors preflight | `200` | The endpoint has `cors` and the request is `OPTIONS`. The gateway answers it with the CORS headers. |
| 8 | method | `405` | The endpoint has `methods` and the request method is not in it. The answer carries `Allow`. |
| 9 | rate limit | `429` | The client's bucket for the endpoint is empty. The answer carries `Retry-After`. |
| 10 | auth | `401` | The endpoint has `auth`, and the request lacks the header or holds a wrong value in the header form, or lacks a valid bearer token in the JWT form. The JWT form answers with `WWW-Authenticate`. |
| 11 | concurrency limits | `503` | The top-level `max_concurrent_requests` is full, checked first, or the endpoint's is full. |
| 12 | body size | `413` | The request body is larger than `max_body_bytes`. |
| 13 | target selection | `503` | The endpoint has `circuit_breaker` and every one of its targets is open. No upstream is called. |
| 14 | upstream address | `400` | The URL built for the chosen target would have another scheme, host or port than the target. Nothing is sent. |
| 15 | upstream | `502` | The last upstream attempt failed for a reason other than a timeout, such as a refused connection. |
| 15 | upstream | `504` | `connect_ms`, `response_ms` or `total_ms` passed before the upstream sent its response headers. |

A `total_ms` that passes after the headers closes the connection in the middle of the body instead. A body that the upstream cuts after the headers also ends the client connection in the middle of the body, with one `ERROR` line `Upstream response body ended early` and a count under `error="body"`. An upstream redirect, `301`, `302`, `303`, `307` or `308`, is relayed to the client with its `Location` and never followed: the upstream is called once. `/healthz` and `/readyz` are answered before every check above.

## Development

Three commands check the code, and CI runs them for every pull request to `development` and every push to it:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

The `audit` job of CI runs `cargo audit`, which checks `Cargo.lock` against the RustSec advisory database. It fails when the lock file holds a crate with a known vulnerability, and only prints warnings, such as a yanked or unmaintained crate. A new advisory therefore fails the job on every pull request and every push from the day it is published, whatever they change, and no pull request is merged by itself until the crate is updated on `development`. There is no ignore list.

A pull request to `development` is merged by the `auto-merge` job once `ci` and `audit` pass. GitHub starts no workflow for a merge made with the token of a workflow, so the same job then starts a `workflow_dispatch` run of CI on `development`, which runs the same checks on the branch as merged. A failure of that run shows as a failed CI run on `development`; it reverts nothing and blocks nothing. When a branch protection rule makes the merge wait, the pull request is not merged yet when the job looks, no run is started, and the later merge is not checked again.

Update dependencies one crate at a time with `cargo update -p <crate>`, and run the tests after each. Never run a plain `cargo update`: it moves `hyper` to 1.13, which lets a request with both `Content-Length` and `Transfer-Encoding` through instead of refusing it with `400`, so `hyper` is held at `1.10.1` until that check is rebuilt for a newer version.

`scripts/check-workflows.sh` runs `actionlint` on the workflow files, from the path or from the image `rhysd/actionlint:1.7.12`, and exits with its code. Run it after a change to `.github/workflows/`.

## Releases

No release exists yet. The first one, `v0.0.1`, comes after Milestone 6 of the roadmap.

A release is made from a tag:

1. Set `version` in `Cargo.toml`, such as `0.0.1`, and merge the change to `development`.
2. Tag that commit `v<version>`, such as `v0.0.1`, and push the tag: `git tag v0.0.1 && git push origin v0.0.1`.

The `Release` workflow runs only for a pushed tag that starts with `v`. Its `verify` job refuses, before anything is built, a tag that differs from `v` followed by the `version` of `Cargo.toml`, a commit that is on neither `development` nor `main`, a tag that has a release already, failing tests and a failing `cargo audit`. Its `publish` job then builds the image from the `Dockerfile` and takes the binary out of it, and publishes:

- `rapig-v<version>-x86_64-unknown-linux-gnu.tar.gz`, which holds the directory `rapig-v<version>-x86_64-unknown-linux-gnu` with `rapig` and `README.md`. The binary is the same as in the image, and needs Linux on `x86_64` with glibc 2.34 or newer.
- `SHA256SUMS`, which holds the SHA-256 digest of the archive. Check a download with `sha256sum -c SHA256SUMS`.
- The image `ghcr.io/mbenencase/rapig:<version>` for `linux/amd64`, such as `ghcr.io/mbenencase/rapig:0.0.1`.

There is no `latest` image tag and no other platform yet.

The workflow has not run on GitHub yet, so the first release is the first real test of the push to the registry. A new package in the registry starts private. Before it pushes, the workflow asks the registry whether the tag exists and stops unless the answer is that it does not; a first release that stops there with `denied` needs the package created or linked to the repository by hand.

A tag is never published twice: the workflow stops when the release or the image tag exists already. A release that failed half way is repeated under a new version, not under the same tag.

## Battle testing

What was measured and tested before the first release, with the machine, the commit and the date of each run, is in [docs/battle-testing.md](./docs/battle-testing.md). The three commands that produce it:

- `scripts/load-test.sh` (`make load`): throughput and latency of the gateway against an upstream that answers from memory.
- `scripts/soak-test.sh --duration <seconds>` (`make soak DURATION=<seconds>`): a mixed load with reloads and an upstream that comes and goes, judged on memory, descriptors and threads.
- `scripts/sustained-run.sh --config-dir <directory>`: the image in front of a real service, sampled until it is stopped.

Each script refuses a tree with uncommitted changes and writes a report only when its checks pass. None of them runs in `cargo test` or CI.

## Roadmap

See [ROADMAP.md](./ROADMAP.md).
