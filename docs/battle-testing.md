# Battle testing

This page holds what was measured and tested before `v0.0.1`, and how to measure it again. Every number on it is the report of a committed script, copied word for word, with the machine, the commit, the build profile, the tool versions, the configs, the duration and the date beside it. A script writes a report only when every one of its checks passed.

## Load test

Command:

```sh
RAPIG_CARGO="cargo +1.92.0" scripts/load-test.sh
```

`make load` runs the same script with `cargo` from the path. The arguments are `--duration <seconds>` (30), `--rate <per second>` (5000), `--body-rate <per second>` (200) and `--out <directory>` (a new directory under `target/battle/`). The script refuses to run on a tree with uncommitted changes, so the commit its report names is the code that ran.

Method: the script builds the gateway and `examples/bench_upstream.rs` with `--release --locked`, and pins three programs to separate CPUs with `taskset`: the gateway to `GATEWAY_CPUS` (`0-7`), the upstream to `UPSTREAM_CPUS` (`8-11`) and `k6` to `LOADGEN_CPUS` (`12-19`). Everything listens on `127.0.0.1`. Each row of the matrix runs once as a closed loop of 64 virtual users and once as an open loop at a fixed arrival rate, each for the duration after a warm-up of 5 seconds that is not recorded, over keep-alive connections:

| Row | Target | Request | Fixed rate |
| --- | --- | --- | --- |
| `baseline` | the upstream itself | `GET`, 2 byte answer, HTTP/1.1 | `--rate` |
| `plain` | gateway, endpoint with `base` only | the same | `--rate` |
| `plain-warn` | the same gateway started with `--log-level warn` | the same | `--rate` |
| `guarded` | gateway, endpoint with header `auth`, a `rate_limit` of 1000000 per second and `max_concurrent_requests` 100000 | the same with the secret header | `--rate` |
| `tls-h1` | gateway with the test certificate, HTTP/1.1 | the same | `--rate` |
| `tls-h2` | the same gateway, HTTP/2 | the same | `--rate` |
| `baseline-download` | the upstream itself | `GET /bytes/1048576` | `--body-rate` |
| `download` | gateway | the same | `--body-rate` |
| `baseline-upload` | the upstream itself | `POST` with a 1048576 byte body | `--body-rate` |
| `upload` | gateway, `max_body_bytes` 2097152 | the same | `--body-rate` |

Each run is one `k6` process: its requests are tagged `warmup` for the first 5 seconds and `measured` after them, so the measured requests use the connections the warm-up opened, and only the measured ones are published. The requests per second are the measured count divided by the duration. The open loop has 1000 pre-allocated virtual users for the small request and 100 for the 1048576 byte bodies, each of which holds its own copy of the upload body. A run fails, and no report is written, when `k6` counts a failed request, an answer other than `200` or a dropped iteration, in the warm-up or after it; when a gateway's `/metrics` afterwards shows a request in flight, an upstream error, a status other than `200` or fewer answers `200` than `k6` sent; when a gateway does not exit with code `0` after `SIGTERM`; or when a baseline's closed loop is not faster than its gateway row, because then the upstream or the load generator set the number.

What the setup does to the numbers: the three programs share one machine, its caches and its memory bandwidth, so the numbers are lower and less steady than on separate machines. The loopback interface has no network latency and no packet loss. The frequency governor was the one the report names and was not changed. The upstream answers from memory in microseconds, so the table shows what the gateway adds and not what a real service takes. A closed loop number is the throughput at 64 connections and not a maximum. Numbers from another machine or another commit are not comparable with these.

Result: the report below is the output of `RAPIG_CARGO="cargo +1.92.0" scripts/load-test.sh` with the defaults, on a clean tree at the commit it names, word for word. A first run of the same command on the same commit, at 14:32 UTC, also passed and is not published, because a `shellcheck` container ran on the machine during it.

### Load test run of 2026-12-13T14:57:03Z

- Date (UTC): 2026-12-13
- Commit: `093b894`
- CPU: 13th Gen Intel(R) Core(TM) i5-13500T, 20 CPUs
- CPU lists: gateway `0-7`, upstream `8-11`, load generator `12-19`
- Kernel: 6.8.0-149-generic
- Frequency governor: powersave
- rustc: rustc 1.92.0 (ded5c06cf 2025-12-08)
- cargo: cargo 1.92.0 (344c4567c 2025-10-21)
- k6: k6 v2.0.0 (commit/8c3be52cc1, go1.26.3, linux/amd64)
- Build profile: release, `--locked`
- Duration: 30 s per run after a warm-up of 5 s that is not recorded
- Closed loop: 64 virtual users; open loop: 1000 pre-allocated virtual users for the small request, 100 for the bodies
- Open loop rate: 5000 per second for the small request, 200 per second for the 1048576 byte bodies

Config of the gateways (`configs/gateway.json`):

```json
{ "max_body_bytes": 2097152, "endpoints": [
    { "base": "http://127.0.0.1:18080", "path": "/plain" },
    { "base": "http://127.0.0.1:18080", "path": "/guarded",
      "auth": { "header_name": "x-bench-key", "expected_value": "bench-key-for-tests-only" },
      "rate_limit": { "requests": 1000000, "per_seconds": 1 },
      "max_concurrent_requests": 100000 },
    { "base": "http://127.0.0.1:18080/bytes", "path": "/download", "strip_prefix": true },
    { "base": "http://127.0.0.1:18080", "path": "/upload" }
] }
```

Flags of the three gateway processes:

```text
main: --listen-addr 127.0.0.1:18081 --metrics-addr 127.0.0.1:18091
warn: --listen-addr 127.0.0.1:18082 --metrics-addr 127.0.0.1:18092 --log-level warn
tls: --listen-addr 127.0.0.1:18083 --metrics-addr 127.0.0.1:18093 --tls-cert tests/fixtures/tls-cert.pem --tls-key tests/fixtures/tls-key.pem
```

| Row | Closed loop requests per second | Ratio to its baseline | Open loop requests per second held | med ms | p(90) ms | p(99) ms | p(99.9) ms | max ms | med minus its baseline ms | p(99) minus its baseline ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `baseline` | 73900 | - | 5000 | 0.128 | 0.182 | 0.510 | 1.33 | 6.16 | - | - |
| `plain` | 61400 | 0.831 | 5000 | 0.224 | 0.295 | 0.823 | 1.37 | 3.71 | 0.0964 | 0.314 |
| `plain-warn` | 61800 | 0.837 | 5000 | 0.217 | 0.286 | 0.834 | 1.55 | 14.7 | 0.0890 | 0.324 |
| `guarded` | 60800 | 0.823 | 5000 | 0.232 | 0.306 | 0.860 | 1.51 | 5.32 | 0.105 | 0.351 |
| `tls-h1` | 58300 | 0.789 | 5000 | 0.255 | 0.334 | 0.972 | 1.63 | 9.31 | 0.128 | 0.462 |
| `tls-h2` | 58500 | 0.792 | 5000 | 0.340 | 0.437 | 0.990 | 1.58 | 2.46 | 0.213 | 0.480 |
| `baseline-download` | 12400 | - | 200 | 0.861 | 0.932 | 1.02 | 1.38 | 4.19 | - | - |
| `download` | 3940 | 0.318 | 200 | 1.21 | 1.33 | 1.64 | 2.05 | 4.48 | 0.351 | 0.619 |
| `baseline-upload` | 1860 | - | 200 | 1.40 | 1.53 | 2.57 | 3.80 | 4.73 | - | - |
| `upload` | 1320 | 0.707 | 200 | 1.54 | 1.76 | 2.45 | 3.90 | 5.80 | 0.138 | -0.120 |

The load generator, the gateway and the upstream ran on one machine.

## Soak test

Commands:

```sh
RAPIG_CARGO="cargo +1.92.0" scripts/soak-test.sh --duration 1800
RAPIG_CARGO="cargo +1.92.0" scripts/soak-test.sh --duration 600 --tls
```

`make soak` runs the script with `cargo` from the path, and `make soak DURATION=86400` runs it for 24 hours. The arguments are `--duration <seconds>` (1800, at least 120), `--tls` and `--out <directory>`. Like the load test, the script refuses a tree with uncommitted changes.

Method: the script starts two example upstreams, A and B, and the gateway on `127.0.0.1` with a metrics address and `--log-level warn`, its output kept in `gateway.log`. `scripts/sample-gateway.sh` writes one line to `samples.csv` every 10 seconds: resident memory, open descriptors, threads, established client and upstream connections, and the sums of the in-flight gauge, the requests, the `5xx` answers and the upstream errors. `scripts/k6/soak.js` drives this mix at fixed arrival rates for the whole duration:

| Part | Requests per second | Expected answers |
| --- | --- | --- |
| `steady`: `GET` on a plain endpoint to upstream A | 1000 | `200` |
| `auth`: header `auth` with the right secret, and with a wrong one | 100 and 10 | `200`, and `401` |
| `upload`: `POST` with a 65536 byte body | 50 | `200` |
| `download`: `GET /bytes/1048576` | 20 | `200` |
| `timeout`: an endpoint with `response_ms: 200` to `/delay/1000` | 10 | `504` |
| `gone`: `GET /delay/500` with a client timeout of 50 ms, so the client closes first | 10 | none, the client gave up |
| `limited`: an endpoint with a `rate_limit` of 5 per second | 20 | `200` or `429` |
| `flapping`: an endpoint with `circuit_breaker`, `retries` and the targets B and A | 50 | `200`, `502`, `503` or `504` |
| `unmatched`: a path no endpoint has | 5 | `404` |

While it runs, the script stops upstream B for 10 seconds out of every 40 and makes about one reload every 20 seconds, in turn by `SIGHUP` after rewriting the config, by a rename over the config file, and by writing a file that does not load and restoring the good one 5 seconds later. Each good config adds or removes the endpoint `/toggle`, and the script checks that `/toggle` answers `200` or `404` as the new config says, and that a file that does not load leaves the running config in place.

The rule, fixed before any run: once the load has ended and 5 seconds have passed, a run passes only when every answer of `k6` is in the expected set of its part, the gateway is still the process the script started, its log holds no `panicked`, every in-flight gauge reads `0`, no client connection to the listen port is left, `/steady` and `/flapping`, the endpoints with a concurrency limit, answer `200`, every reload took effect and every bad file left the running config in place, `scripts/check-samples.sh` exits `0`, and the gateway exits with code `0` within 30 seconds of `SIGTERM`. `scripts/check-samples.sh` treats the first fifth of the samples as warm-up and compares the median of the last fifth with the median of the second fifth: resident memory may grow by at most the larger of 10 percent and 4096 kB, open descriptors by at most 8 and threads by at most 2. A column that holds `NA` is skipped and named. The upstream connections are sampled and reported but not judged, because the pool keeps idle connections for 90 seconds by design.

Both runs below are short soaks. A growth that needs hours to show is not excluded by them. The roadmap item stays open until a run of at least 24 hours (`make soak DURATION=86400` or `scripts/soak-test.sh --duration 86400`) has passed and its report is added to this section by the owner.

Result: not run yet.

## Failure tests

The failure tests run in `cargo test`, over real connections against raw upstreams written in the tests (`src/tests/failures.rs`) and through the built binary (`tests/startup.rs`). Each case asserts the status the client receives, the log line, the metrics, and that the in-flight gauge returns to `0` and a following request to an endpoint with `max_concurrent_requests: 1` is answered `200`.

| Upstream behavior | What the gateway does |
| --- | --- |
| Resets before any response byte, sends half a status line, or sends bytes that are not HTTP | `502`, one `Upstream request failed` line, `error="failed"`, one failure for the target |
| Sends its body in pieces inside `total_ms` | relays every byte with no `ERROR` line; `response_ms` ends at the headers |
| Never answers, or answers after `response_ms` | `504`, one `Upstream did not answer in time` line, `error="timeout"` |
| Answers `301`, `302`, `303`, `307` or `308` | relays the status, the `Location` byte for byte and the body after one upstream call; a host named in `Location` receives nothing |
| Resets during a 3 MB upload | `502`, `error="failed"`, no failure for the target |
| Answers `403` with `Connection: close` during an upload, then closes after reading what is left | relays the `403`; an upstream that closes with unread bytes sends a reset, which gets `502` like the case above |
| Cuts its body after the headers | the client's body ends in an error, one `Upstream response body ended early` line, `error="body"`, no failure for the target and no second call |
| `total_ms` passes during the body | the existing `Upstream response body was cut by the total timeout` line and `error="body"` |
| Closes an idle keep-alive connection | the next request opens a new connection and is answered `200` |
| Refuses connections, then accepts them again | `502` with `error="connect"`, then `200` without a restart or a reload |
| Closes a reused connection without answering | `502`, sent once; with `retries`, a `GET` is sent again on a new connection and answered |
| Cuts one response while 20 others are in flight | the 20 others are answered whole |
| A storm of all of these, with clients that leave | every gauge at `0`, every slot free, no task and no file descriptor left |

A client that leaves while its response body is relayed, or while it still sends its request body, counts nothing in `rapig_upstream_errors_total` and no failure for the target.

An upstream host name that does not resolve is not in `cargo test`, because it needs a resolver. A probe on 2026-12-13 saw `502` and `error="connect"` for it.

Defects found by these tests and fixed in this milestone, each with a regression test that failed before the fix:

- The gateway followed upstream redirects for a `POST` answered `301` or `302` and for any request answered `303`, called the upstream twice, and sent the client's headers to the host the `Location` named. Test: `test_an_upstream_redirect_is_relayed_and_never_followed`, `test_a_redirect_to_another_host_sends_it_nothing`.
- A body cut after the headers left no log line and no count. Test: `test_a_body_cut_after_the_headers_is_logged_and_counted_once`, `test_a_body_cut_by_total_ms_keeps_its_line_and_counts_as_body`.
- A client that left during its upload was counted as `error="failed"`. Test: `test_a_client_that_leaves_during_its_upload_counts_no_upstream_error`.

## Sustained run

Not run yet.

## Known limits

- A request that meets an upstream connection the upstream is closing gets `502` when the endpoint has no `retries`, and always when the request has a body or a method that is not retried; the pool keeps an idle connection for 90 seconds. Set `retries` and an upstream keep-alive time above 90 seconds. See the README section "Retries".
