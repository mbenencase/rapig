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

A flag takes its value as the next argument or after `=`, so `--config=/etc/rapig/config.json` works too. When a flag is given twice, the last one wins. The log level is one of `trace`, `debug`, `info`, `warn` or `error`, in any letter case. The shutdown timeout is a whole number of seconds from `0` to `3600`, and the `Gateway listening on` log line shows the value in use as `gateway.shutdown_timeout_s`.

`--help` prints the settings and `--version` prints the version. Both exit with code `0`.

A startup problem, such as an unknown flag, a config that does not load or a listen address that cannot be bound, is written as one JSON `ERROR` log line and the gateway exits with code `1`.

### Shutdown

On `SIGTERM` or `SIGINT` the gateway writes the `Shutdown signal received` log line, closes its listener so new connections are refused, closes idle connections and lets every request in flight finish. It exits with code `0` when the last one ends.

When requests are still in flight once the shutdown timeout has passed since the signal, the gateway writes the `Shutdown timeout passed` warning and exits with code `0` without waiting for them. A second `SIGTERM` or `SIGINT` during the drain makes the gateway exit with code `0` at once.

The health probes are refused while the gateway drains, because the listener is already closed. Set the shutdown timeout below the grace period of your orchestrator, so the gateway ends the drain itself before it is killed.

### Health probes

The gateway answers two paths itself, on its listen address:

| Path | Probe | Answer |
| --- | --- | --- |
| `/healthz` | liveness | `200` with the body `ok` while the gateway serves |
| `/readyz` | readiness | `200` with the body `ok` while the gateway serves |

Both answer `GET` and `HEAD`, and any other method gets `405` with `Allow: GET,HEAD`. A query string does not change the answer. A probe never reaches an upstream, never passes `auth`, a concurrency limit or a rate limit, and writes no log line. Only the exact paths are health routes: `/healthz/` or `/healthz/x` go to the endpoints like any other path. Both probes answer the same today, but a later version may make `/readyz` fail while `/healthz` still passes, so point each probe of your orchestrator at the path that matches its purpose.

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
            }
        },
        {
            "base": "https://jsonplaceholder.typicode.com/users",
            "path": "/secure-users",
            "strip_prefix": true,
            "auth": {
                "header_name": "my-auth-header",
                "expected_value": "let-me-in-123"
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
        }
    ]
}
```

Top-level fields:

| Field | Type | Required | Default | What it does |
| --- | --- | --- | --- | --- |
| `endpoints` | list of endpoints | yes | none | The routes the gateway serves. A request goes to the endpoint with the longest `path` that matches the request path on segment boundaries. A request that matches no endpoint gets `404`. A request path that holds a `.` or `..` segment, also when written as `%2e`, gets `400`, so a request cannot leave the endpoint it matched. The list may be empty. |
| `max_body_bytes` | integer | no | `10485760` (10 MiB) | The largest request body the gateway forwards. A larger body gets `413`. |
| `max_concurrent_requests` | integer from `1` to `1000000` | no | no limit | The most proxied requests in flight at once across every endpoint. A request over the limit gets `503` at once. |

Endpoint fields:

| Field | Type | Required | Default | What it does |
| --- | --- | --- | --- | --- |
| `base` | string | yes, unless `targets` is present | none | The upstream URL the request is forwarded to. It must be an absolute `http` or `https` URL with a host and without a query string or a fragment. The request path is appended to it. `base` is the short form of `targets` with one URL. |
| `targets` | list of strings | yes, unless `base` is present | none | Several upstream URLs that serve the same requests, such as copies of one service. Each one follows the rules of `base`, the list cannot be empty and no string may appear twice. The gateway sends each request to one of them, in turn: see [Targets](#targets). An endpoint holds exactly one of `base` and `targets`. |
| `path` | string | yes | none | The path prefix this endpoint serves. It must start with `/`, two endpoints cannot hold the same `path`, and it cannot be `/healthz` or `/readyz`, which the gateway keeps for itself. |
| `strip_prefix` | boolean | no | `false` | When `true`, `path` is removed from the request path before it is appended to `base` or to the target. |
| `methods` | list of strings | no | every method is forwarded | The HTTP methods this endpoint accepts. Each value is one of `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `TRACE` or `CONNECT` in upper case, the list cannot be empty and no value may appear twice. A request with any other method gets `405` with an `Allow` header and does not reach the upstream. The method is checked before `auth`. |
| `auth` | object | no | no authentication | Requires a header on every request to this endpoint. A request without the right header gets `401`. |
| `auth.header_name` | string | yes, inside `auth` | none | The name of the request header that carries the secret. |
| `auth.expected_value` | string | yes, inside `auth` | none | The value the header must hold. |
| `timeouts` | object | no | every field at its default | How long the gateway waits on the upstream. Each timeout is counted from the start of the upstream call, and a field left out takes its default. |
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

The config is checked at startup. An unknown field, an endpoint without exactly one of `base` and `targets`, a `base` or a target that is not a usable URL, an empty `targets` list or one that holds a URL twice, a `path` without a leading `/`, a duplicate `path`, a `path` of `/healthz` or `/readyz`, a bad `methods` list, a timeout of `0`, or a `max_concurrent_requests`, `rate_limit` or `circuit_breaker` value out of range stops the gateway with one error log line that names every problem by its location, such as `endpoints[0].base`. The line never holds the value of `base`, of a target or of `auth.expected_value`: a target is named by its position, such as `endpoints[0].targets[1]`.

### Targets

An endpoint with `targets` spreads its requests over them in turn, round robin. Each endpoint remembers the target it used last, and the next request goes to the target after it in the order of the list, wrapping around to the first. The first request goes to the first target. Each endpoint keeps its own turn, also when two endpoints list the same URLs. The targets of an endpoint share its `timeouts`, and the URL of each request is built from its target as it is from `base`, so the log field `gateway.upstream_url` names the target that was called.

### Circuit breaker

An endpoint with `circuit_breaker` keeps one state for each of its targets: closed, open or half-open. This state is the passive health check of the target: the gateway learns it from the outcome of real client requests and sends no request of its own.

Each attempt on a target counts as a failure, as a success or as nothing:

- A failure: the connection to the target was refused or not opened within `connect_ms`, or the attempt ended without response headers after the gateway had read the whole request body from the client, or the request had none. `response_ms` or `total_ms` passing before the headers is a failure too, except that a retry cut short by `total_ms` counts as nothing.
- A success: response headers arrived, whatever the status. A status the upstream sends, such as `404`, `500` or `503`, never counts as a failure, and the response is relayed to the client.
- Nothing: every other end, such as a client that does not finish its upload, a body over `max_body_bytes` or a client that goes away. What a client does on its own connection never opens a target for the other clients.

When `failures` attempts in a row on one target count as a failure, the target opens: the gateway writes the `Circuit breaker opened` warning, with `gateway.endpoint` holding the endpoint's `path` and `gateway.target` holding the position of the target in `targets`, `0` for `base`, and sends the target no request for `open_ms` milliseconds. The other targets of the endpoint take its turns. A success sets the count of failures in a row back to `0`.

Once `open_ms` has passed, the next request whose turn falls on the target is its trial. The trial is a real client request, and every other request keeps away from the target until the trial ends. A trial that counts as a success closes the target and writes the `Circuit breaker closed` log line. A trial that counts as a failure opens the target for another `open_ms` and writes `Circuit breaker opened` again. A trial that counts as nothing, or whose client goes away, lets the next request be the trial.

When no target of the endpoint admits a request, the request gets `503` with an empty body and no `Retry-After`, no upstream is called, and the log line holds `"gateway.breaker":"open"`. This check runs after the body size check, so the path, method, rate limit, `auth`, concurrency and body size checks still give their own answers first.

Requests to a route of the upstream that is slower than `response_ms` count as failures, so `failures` such requests in a row open the target for every client of the endpoint, also for the requests to its fast routes. Choose `failures` and `response_ms` with the slowest route of the upstream in mind.

The state is kept per endpoint: two endpoints that name the same URL each keep their own. It lives in memory only, so a restart closes every target. `/healthz` and `/readyz` do not reflect it: they answer `200` while targets are open, so an orchestrator does not take every gateway replica out of service because one upstream is down.

### Timeouts

A timeout that passes before the upstream sends its response headers gets the client `504` with an empty body. A `total_ms` that passes after the headers were sent closes the client connection in the middle of the body, because the status is already on its way. An HTTP/1.1 client, or any client of a response with `Content-Length`, sees that the body is incomplete. An HTTP/1.0 client of a response without `Content-Length` cannot tell the cut body from a complete one, so a proxy in front of the gateway must speak HTTP/1.1 to it (for nginx, `proxy_http_version 1.1`).

The request body is sent inside the upstream call, and the upstream answers only after it has the whole body. The time a client takes to upload its request body therefore counts against `response_ms` and `total_ms`.

### Concurrency limits

A request that passes the path, method and `auth` checks takes a slot in the top-level limit first, then a slot in its endpoint's limit. When a limit is full, the request gets `503` with an empty body at once: there is no queue and the upstream is not called. A request counts as in flight from the moment it takes its slots until its response body is fully sent to the client or the client goes away, whatever the answer. Health probes never take a slot.

### Rate limits

Each endpoint with `rate_limit` keeps one token bucket per client. A bucket starts with `requests` tokens, never holds more, and gains `requests` tokens every `per_seconds` seconds at an even rate. Every request that passes the path and method checks takes one token. When the bucket holds less than one token, the request gets `429` with an empty body and a `Retry-After` header that holds the whole number of seconds, rounded up, until the bucket holds one token again. A rejected request takes no token and does not reach the upstream. Health probes never take a token.

The rate limit is checked before `auth`, so a request with a wrong secret takes a token too and a client cannot guess secrets faster than its limit. It is also checked before the concurrency limits.

The client is the peer address of the connection. An IPv4-mapped IPv6 address counts as its IPv4 address, and an IPv6 address counts by its first 64 bits. The gateway does not read `X-Forwarded-For`, `Forwarded` or `X-Real-IP` for this, so every client behind one proxy, load balancer or NAT address shares one bucket. Each endpoint tracks at most 100000 clients; when that many are tracked, the buckets that are full again are dropped, and a new client that still does not fit is forwarded without being counted.

### Upgrade note

The config is now strict. A config that holds `port` or any other field the gateway does not read no longer loads: the gateway names the field and exits. Remove `port` from every endpoint before you upgrade.

Every endpoint now has a timeout. An endpoint that names no `timeouts` waits `5000` ms to connect, `30000` ms for the response headers and `60000` ms for the whole response. An endpoint that streams a response for longer than a minute must raise `total_ms`. An endpoint that takes uploads longer than 30 s must raise both `response_ms` and `total_ms`. A proxy in front of the gateway must speak HTTP/1.1 to it, so its clients can see a body cut by `total_ms`.

The gateway now answers `/healthz` and `/readyz` itself. An upstream route at `/healthz` or `/readyz` behind an endpoint such as `/` is no longer reachable through the gateway, and a config with an endpoint whose `path` is exactly `/healthz` or `/readyz` no longer loads.

An endpoint may now name several upstream URLs with `targets` instead of `base`. An endpoint that holds neither is now reported as ``endpoints[<index>] must hold exactly one of `base` and `targets` `` instead of ``missing field `base` ``, and an endpoint that holds both no longer loads.

The same rule applies when you go back to an older version: an older binary does not load a config that uses a field added in a newer version, so roll the config back together with the binary.

## Gateway answers

The gateway checks each proxied request in this order, and the first check that fails gives the answer. Every answer carries `x-request-id`, and only `405` and `429` carry a header of their own.

| Order | Check | Status | Cause |
| --- | --- | --- | --- |
| 1 | path | `400` | The request path holds a `.` or `..` segment, also when written as `%2e`. |
| 2 | endpoint match | `404` | No endpoint `path` matches the request path. |
| 3 | method | `405` | The endpoint has `methods` and the request method is not in it. The answer carries `Allow`. |
| 4 | rate limit | `429` | The client's bucket for the endpoint is empty. The answer carries `Retry-After`. |
| 5 | auth | `401` | The endpoint has `auth` and the request lacks the header or holds a wrong value. |
| 6 | concurrency limits | `503` | The top-level `max_concurrent_requests` is full, checked first, or the endpoint's is full. |
| 7 | body size | `413` | The request body is larger than `max_body_bytes`. |
| 8 | target selection | `503` | The endpoint has `circuit_breaker` and every one of its targets is open. No upstream is called. |
| 9 | upstream | `502` | The upstream call failed for a reason other than a timeout, such as a refused connection. |
| 9 | upstream | `504` | `connect_ms`, `response_ms` or `total_ms` passed before the upstream sent its response headers. |

A `total_ms` that passes after the headers closes the connection in the middle of the body instead. `/healthz` and `/readyz` are answered before every check above.

## Roadmap

See [ROADMAP.md](./ROADMAP.md).
