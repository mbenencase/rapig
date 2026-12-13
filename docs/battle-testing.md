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

Result: the report below is the output of `RAPIG_CARGO="cargo +1.92.0" scripts/load-test.sh` with the defaults, on a clean tree at the commit it names, word for word. It replaced the report of commit `093b894` after the fix pass of the review, which changed how the gateway copies response headers. The script keeps everything it writes, `report.md`, the `k6` summaries, the configs and the gateway metrics, under `target/battle/load-<UTC time>/` on the machine that ran it; `target/` is not committed, so this page holds the report itself.

### Load test run of 2026-12-13T18:15:31Z

- Date (UTC): 2026-12-13
- Commit: `816ce55`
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
| `baseline` | 74100 | - | 5000 | 0.126 | 0.183 | 0.517 | 1.67 | 4.68 | - | - |
| `plain` | 61100 | 0.824 | 5000 | 0.229 | 0.299 | 0.840 | 1.99 | 5.49 | 0.103 | 0.323 |
| `plain-warn` | 61100 | 0.825 | 5000 | 0.213 | 0.276 | 0.784 | 1.34 | 3.76 | 0.0876 | 0.267 |
| `guarded` | 60300 | 0.814 | 5000 | 0.235 | 0.307 | 0.838 | 1.40 | 9.40 | 0.109 | 0.321 |
| `tls-h1` | 57800 | 0.781 | 5000 | 0.256 | 0.334 | 0.965 | 1.96 | 8.15 | 0.130 | 0.448 |
| `tls-h2` | 58000 | 0.784 | 5000 | 0.337 | 0.420 | 0.971 | 1.58 | 3.01 | 0.212 | 0.455 |
| `baseline-download` | 12300 | - | 200 | 0.855 | 0.918 | 0.980 | 1.32 | 4.33 | - | - |
| `download` | 3930 | 0.319 | 200 | 1.20 | 1.30 | 1.49 | 1.83 | 4.98 | 0.341 | 0.508 |
| `baseline-upload` | 1870 | - | 200 | 1.46 | 1.63 | 2.76 | 3.90 | 5.20 | - | - |
| `upload` | 1300 | 0.694 | 200 | 1.53 | 1.74 | 2.54 | 4.11 | 6.12 | 0.0739 | -0.226 |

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

Results of the first runs, at `868280d`: both short soaks failed their rule, so neither wrote a report. What they printed is below. The runs after the fix pass follow them.

### Short soak of 1800 seconds over plain HTTP: failed

Command: `RAPIG_CARGO="cargo +1.92.0" scripts/soak-test.sh --duration 1800`, on a clean tree at commit `868280d`, release build with `--locked`, `rustc 1.92.0`, `k6 v2.0.0`, on the machine of the load test above (13th Gen Intel Core i5-13500T, 20 CPUs, Linux 6.8.0-149-generic, governor `powersave`), started on 2026-12-13 at 15:04 UTC. Result: **failed**, so the script wrote no report. Its output, word for word:

```text
soak test failed: check-samples.sh exited with 1: rss_kb: median of the second fifth 62530, median of the last fifth 70984
fds: median of the second fifth 655, median of the last fifth 653.5
threads: median of the second fifth 23, median of the last fifth 23
check samples: growth in rss_kb
```

Every 6th line of its `samples.csv`, with the first and the last:

```text
time_s,rss_kb,fds,threads,client_conns,upstream_conns,in_flight,requests_total,responses_5xx,upstream_errors
0,9788,11,21,0,0,0,0,0,0
61,53688,660,22,621,27,2,76392,602,616
121,56068,657,22,620,26,3,152887,1207,1228
182,56280,656,22,621,26,3,229362,1811,1846
242,58832,658,23,621,25,2,305840,2415,2457
303,59988,652,23,620,22,3,382318,3020,3076
363,60944,656,23,621,24,2,458796,3624,3687
424,61796,654,23,620,23,3,535282,4229,4306
484,63868,652,23,621,22,2,611760,4833,4917
544,61468,656,23,620,25,4,688256,5438,5535
605,62596,659,23,621,27,2,764756,6042,6147
665,63252,654,23,621,21,3,841213,6646,6763
726,63888,650,23,621,18,2,917723,7251,7377
786,63848,649,23,620,16,3,994217,7856,7992
847,62304,649,23,621,17,2,1070725,8460,8607
907,62704,647,23,620,17,3,1147226,9065,9219
968,66296,651,23,621,18,3,1223718,9669,9837
1028,65552,652,23,620,22,3,1300216,10274,10449
1088,66020,660,23,620,27,3,1376736,10879,11068
1149,69836,668,23,621,35,2,1453247,11483,11679
1209,71200,666,23,620,36,3,1529770,12088,12298
1270,72288,656,23,620,25,3,1606269,12693,12910
1330,71492,663,23,621,30,2,1682784,13297,13528
1391,71932,653,23,621,21,2,1759297,13902,14140
1451,72712,650,23,620,20,4,1835805,14507,14758
1512,72332,654,23,620,21,3,1912330,15112,15371
1572,69348,653,23,621,21,2,1988834,15716,15987
1633,67420,707,23,620,77,4,2065352,16321,16601
1693,66784,706,23,620,75,3,2141882,16926,17216
1754,70956,652,23,620,19,2,2218403,17530,17831
1804,72136,26,23,0,15,0,2277640,18001,18302
```

Every other end check passed: every answer of `k6` was in the expected set of its part, no `panicked`, the gauges at `0`, no client connection left, `/steady` and `/flapping` answered `200`, every reload took effect and every bad file left the running config in place. Resident memory climbed slowly with dips through the whole run and did not show a plateau within 30 minutes. The review of this milestone found the cause: the heap in use stayed level near 23 MB, while glibc kept freed memory in one arena per thread and returned none of it. It is not a leak. Starting the gateway with `MALLOC_ARENA_MAX` set to 2 or 1 made a 600 second run pass, but with 2 the `plain` closed loop of the load test fell by about 15 percent, so the setting was not adopted; it is written up for the owner.

### Short soak of 600 seconds over TLS: failed

Command: `RAPIG_CARGO="cargo +1.92.0" scripts/soak-test.sh --duration 600 --tls`, on a clean tree at commit `868280d`, release build with `--locked`, `rustc 1.92.0`, `k6 v2.0.0`, on the machine of the load test above (13th Gen Intel Core i5-13500T, 20 CPUs, Linux 6.8.0-149-generic, governor `powersave`), started on 2026-12-13 at 15:34 UTC. Result: **failed**, so the script wrote no report. Its output, word for word:

```text
soak test failed: check-samples.sh exited with 1: rss_kb: median of the second fifth 758056, median of the last fifth 842070
fds: median of the second fifth 670, median of the last fifth 668
threads: median of the second fifth 22, median of the last fifth 22
check samples: growth in rss_kb
```

Every 6th line of its `samples.csv`, with the first and the last:

```text
time_s,rss_kb,fds,threads,client_conns,upstream_conns,in_flight,requests_total,responses_5xx,upstream_errors
1,11448,11,21,0,0,0,0,0,0
61,470004,672,22,640,21,2,76387,602,616
121,672712,671,22,640,21,3,152883,1207,1228
182,760968,670,22,640,18,3,229381,1811,1846
242,815884,669,22,640,18,2,305888,2416,2458
303,825664,673,22,640,22,3,382391,3021,3077
363,821728,674,22,640,22,3,458899,3625,3688
424,828196,669,22,640,17,2,535418,4230,4307
484,840524,668,22,640,18,4,611914,4835,4919
545,842368,668,22,640,16,3,688412,5439,5537
605,711756,25,22,0,14,0,759137,6001,6099
```

`k6` speaks HTTP/2 over TLS, and with about 640 client connections the gateway's resident memory rose to the level above and stayed near it from the fourth minute, and stayed high after the load ended. The review of this milestone found the cause: the response header values the gateway relayed were slices of the upstream read buffer, which grows to about 400 kB while a large body is read, and the header table of each inbound HTTP/2 connection kept about 26 of them, so a connection that downloads held about 10 MB until it closed. Commit `816ce55` copies each relayed header value into its own allocation, with a regression test that holds one HTTP/2 connection through 50 downloads of 1 MB.

Runs after the fix pass, on a clean tree at commit `04f822c`, whose code is that of `816ce55`. The run of 1800 seconds over plain HTTP, `RAPIG_CARGO="cargo +1.92.0" scripts/soak-test.sh --duration 1800`, failed the same rule on resident memory, for the allocator cause given above, so it wrote no report and none is published. The run of 600 seconds over TLS, `RAPIG_CARGO="cargo +1.92.0" scripts/soak-test.sh --duration 600 --tls`, passed, and its report follows word for word. Its raw output stays under `target/battle/soak-<UTC time>/` on the machine that ran it and is not committed.

### Soak test run of 2026-12-13T18:46:39Z, 601 seconds

- Date (UTC): 2026-12-13
- Commit: `04f822c`
- CPU: 13th Gen Intel(R) Core(TM) i5-13500T, 20 CPUs, no CPU pinning
- Kernel: 6.8.0-149-generic
- Frequency governor: powersave
- rustc: rustc 1.92.0 (ded5c06cf 2025-12-08)
- cargo: cargo 1.92.0 (344c4567c 2025-10-21)
- k6: k6 v2.0.0 (commit/8c3be52cc1, go1.26.3, linux/amd64)
- Build profile: release, `--locked`
- Duration asked: 600 s; measured from the start to the end of the load: 601 s
- TLS: true
- Mix, requests per second: steady 1000, auth 100 with the right secret and 10 with a wrong one, upload of 65536 bytes 50, download of 1048576 bytes 20, timeout 10, gone 10, limited 20, flapping 50, unmatched 5
- Reloads made: 28 (about one every 20 seconds: SIGHUP, rename and a file that does not load, in turn); upstream B stops of 10 s: 14

Config at the start (`config-with-toggle.json`; the reloads switch to `config-without-toggle.json` and back):

```json
{ "endpoints": [
    { "base": "http://127.0.0.1:18182", "path": "/steady", "max_concurrent_requests": 1000 },
    { "base": "http://127.0.0.1:18182", "path": "/auth",
      "auth": { "header_name": "x-soak-key", "expected_value": "soak-key-for-tests-only" } },
    { "base": "http://127.0.0.1:18182", "path": "/upload" },
    { "base": "http://127.0.0.1:18182/bytes", "path": "/download", "strip_prefix": true },
    { "base": "http://127.0.0.1:18182/delay", "path": "/timeout", "strip_prefix": true,
      "timeouts": { "response_ms": 200 } },
    { "base": "http://127.0.0.1:18182/delay", "path": "/gone", "strip_prefix": true },
    { "base": "http://127.0.0.1:18182", "path": "/limited", "rate_limit": { "requests": 5, "per_seconds": 1 } },
    { "targets": ["http://127.0.0.1:18183", "http://127.0.0.1:18182"], "path": "/flapping", "max_concurrent_requests": 1000,
      "timeouts": { "response_ms": 1000 },
      "circuit_breaker": { "failures": 3, "open_ms": 2000 },
      "retries": { "per_request": 1, "budget_percent": 20 } },
    { "base": "http://127.0.0.1:18182", "path": "/toggle" }
] }
```

| Part and answer | Count |
| --- | --- |
| `auth_200` | 60001 |
| `auth_wrong_401` | 6001 |
| `download_200` | 12001 |
| `flapping_200` | 30001 |
| `gone_0` | 6001 |
| `limited_200` | 3004 |
| `limited_429` | 8997 |
| `steady_200` | 600001 |
| `timeout_504` | 6001 |
| `unmatched_404` | 3001 |
| `upload_200` | 30001 |

First and last sample:

```text
time_s,rss_kb,fds,threads,client_conns,upstream_conns,in_flight,requests_total,responses_5xx,upstream_errors
0,11560,11,21,0,0,0,0,0,0
604,61440,30,22,0,19,0,759153,6001,6099
```

`scripts/check-samples.sh`:

```text
rss_kb: median of the second fifth 59386, median of the last fifth 61282
fds: median of the second fifth 671.5, median of the last fifth 668
threads: median of the second fifth 22, median of the last fifth 22
check samples: no growth
```

This run lasted 10.0 minutes.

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
- The response header values relayed to a client were slices of the upstream read buffer, so each inbound HTTP/2 connection that downloaded large bodies kept about 10 MB alive in its header table; found by the review and fixed in its fix pass. Test: `test_one_http2_connection_of_large_downloads_holds_no_upstream_buffer`.

## Sustained run

The sustained run has not been made. Only the owner can make it, because it needs a real service and at least 7 days.

Command:

```sh
scripts/sustained-run.sh --config-dir <directory> --port 3000 --out <directory>
```

It builds the image from the `Dockerfile` and starts one container from it with `--read-only`, `--cap-drop ALL` and `--security-opt no-new-privileges`, the config directory mounted read-only at `/etc/rapig`, port `3000` published on `--port`, `--metrics-addr 0.0.0.0:9090` published on `127.0.0.1` only, `--restart no`, so a crash is not hidden by a restart, and a stop timeout of 30 seconds. It writes the container's log to `gateway.log` and runs `scripts/sample-gateway.sh --container` every 60 seconds into `samples.csv` until `Ctrl-C`. Then it stops the container with `SIGTERM`, prints its exit code, `OOMKilled` and restart count, runs `scripts/check-samples.sh`, removes the container and keeps the image and the output directory. It exits `1` when the gateway ended by itself, was killed for memory, or exited with a code other than `0`.

What to put in front of what: the gateway in front of one real service that takes real traffic every day, with a config whose endpoints name that service, the way production would run it.

What to watch on `/metrics`, and why:

- `rapig_http_requests_in_flight` returns to its idle level between bursts; a level that only rises is a leak of slots.
- `rapig_http_requests_total` by status: every `5xx` is explained by the service or by `rapig_upstream_errors_total`.
- `rapig_upstream_errors_total` by `error`: `connect`, `timeout`, `failed` and `body` each point at a different part of the path.
- `rapig_http_request_duration_seconds`: the latency the gateway shows to its clients, by status class.

What to watch outside it: `rss_kb`, `threads` and the connections in `samples.csv`; the restart count and `OOMKilled` of the container; `ERROR` lines and `panicked` in `gateway.log`. Inside the container `fds` reads `NA`, because its descriptors are not readable without root.

Pass rule: at least 7 days without a stop, real traffic on every one of those days, the container never restarted or killed, no `panicked` in the log, `scripts/check-samples.sh` exits `0`, and every `502`, `503` and `504` traced to a cause.

| Started | Ended | Commit | Service | Requests | Answers by class | Memory first and last | Verdict |
| --- | --- | --- | --- | --- | --- | --- | --- |
| not run yet | not run yet | not run yet | not run yet | not run yet | not run yet | not run yet | not run yet |

## Known limits

The texts of these limits, for the owner to file as issues, are in `.specs/features/milestone-6-battle-testing/issues.md`.

- A request that meets an upstream connection the upstream is closing gets `502` when the endpoint has no `retries`, and always when the request has a body or a method that is not retried; the pool keeps an idle connection for 90 seconds. Set `retries` and an upstream keep-alive time above 90 seconds. See the README section "Retries".
- An inbound connection has no header read timeout and no idle limit, so a client that sends nothing holds a connection and a descriptor without end.
- The upstream clients read `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` from the environment.
- A client that leaves during its upload counts no upstream error, but is still logged as `Upstream request failed` and counted as a `502`.
- Resident memory of a long run grows with freed memory that glibc keeps in one arena per thread; the heap in use stays level. Setting `MALLOC_ARENA_MAX` bounds it at a cost in throughput, and that choice is the owner's.
- The gateway has no limit on the number of inbound connections, so its memory grows with the connections clients keep open.
- Startup, and a reload that builds every endpoint again, take time in proportion to the number of endpoints, because each endpoint builds its own upstream client.
