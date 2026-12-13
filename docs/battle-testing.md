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

Result: not run yet.

## Soak test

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
