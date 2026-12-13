# Issues found in Milestone 6 and not fixed

These are issue texts for the owner to file on GitHub. Nothing here was sent anywhere.

## 1. A request that meets an upstream connection the upstream is closing gets 502

**What happens:** the gateway keeps an idle upstream connection for 90 seconds. When the upstream closes a kept connection at the moment the gateway writes a request to it, the request gets `502` with `Upstream request failed` and `error="failed"`. This happens for every request on an endpoint without `retries`, and always for a request with a body or a method that is not retried.

**What was expected:** a request the upstream never answered on a reused connection is answered like any other request, or at least the cause is easy to avoid.

**What already covers part of it:** `retries` on the endpoint sends an idempotent request without a body again on a new connection, to the same target when it is the only one.

**Steps:** `cargo +1.92.0 test --bin rapig -- tests::failures::test_a_request_on_a_connection_the_upstream_closes_is_sent_once` and `tests::failures::test_retries_send_a_get_again_and_never_a_post_after_a_closed_connection`. By hand: an upstream with a keep-alive time below 90 seconds, a request every few seconds, and `502` answers now and then.

**Seen on:** `44db7c5`. The behavior dates from the first commit. A fix needs a config field or a new default, such as an idle time for the pool, and so a plan of its own.

## 2. An inbound connection has no header read timeout and no idle limit

**What happens:** `axum::serve` 0.8.9 sets no timer on its connection builder, so the 30 second header read timeout of `hyper` 1.10.1 is not armed. A client that opens a connection and sends nothing, or sends half a request head, holds the connection and a file descriptor without end. Many such clients exhaust the descriptors of the gateway.

**What was expected:** a connection that sends no complete request head within a bounded time is closed, and an idle keep-alive connection is closed after a bounded time.

**Steps:** start the gateway, then `for i in $(seq 1000); do exec {fd}<>/dev/tcp/127.0.0.1/3000; done` in one shell, and watch `ls /proc/<pid>/fd | wc -l` grow and stay.

**Seen on:** `44db7c5`; named by the reviews of Milestones 2A and 3.

## 3. The upstream clients read HTTP_PROXY, HTTPS_PROXY and ALL_PROXY from the environment

**What happens:** `upstream_client` builds `reqwest` clients without `.no_proxy()`, so a proxy variable set for other programs in the gateway's environment sends every upstream call, its headers and secrets included, through that proxy. The span exporter already ignores them (AD-022).

**What was expected:** a decision on whether the upstream calls follow the proxy variables, written in the README.

**Steps:** run an echo upstream and a listener on another port, start the gateway with `HTTP_PROXY=http://127.0.0.1:<listener port>`, send a request, and see the listener receive it.

**Seen on:** `44db7c5`; named by the review of Milestone 4. A change may break deployments that rely on it, so it needs the owner's decision.

## 4. A client that leaves during its upload is still answered and logged as an upstream failure

**What happens:** since `44db7c5` such an attempt counts nothing in `rapig_upstream_errors_total` and no failure for the target. The request still ends with the `ERROR` line `Upstream request failed`, and `rapig_http_requests_total` counts a `502` for the endpoint, although the client left and the upstream did nothing wrong.

**What was expected:** a client that leaves is logged at a lower level with its own message, and its request is counted under a status that does not read as an upstream failure.

**Steps:** `cargo +1.92.0 test --bin rapig -- tests::failures::test_a_client_that_leaves_during_its_upload_counts_no_upstream_error`, then read `rapig_http_requests_total` in the test's metrics.

**Seen on:** `44db7c5`. A new log line and a new status are contracts of their own, outside the bound of criterion 41.

## 5. Resident memory of a long run grows with memory glibc keeps, and the fix costs throughput

**What happens:** in the soak of 1800 seconds over plain HTTP on `868280d`, resident memory went from about 54 MB at the first minute to about 72 MB at the end, and the median of the last fifth of the samples was 70984 kB against 62530 kB for the second fifth, above the bound of 10 percent, so the soak fails its rule. The review of the build found that the heap in use stayed level near 23 MB: glibc keeps freed memory in one arena per thread and returns none of it. It is not a leak.

**Measured in the fix pass, at `816ce55`, with the committed scripts:** `MALLOC_ARENA_MAX=2 scripts/soak-test.sh --duration 600` passed (`rss_kb` medians 40244 and 41772), and so did `MALLOC_ARENA_MAX=1` (35404 and 35894). `MALLOC_ARENA_MAX=2 scripts/load-test.sh` passed with a `plain` closed loop of 51700 requests per second, against 61100 for the same commit without the variable, about 15 percent less, so the setting was not put into the scripts or the image.

**What was expected:** a level memory after the warm-up, by the rule of `scripts/check-samples.sh`, without losing throughput.

**Options for the owner:** set `MALLOC_ARENA_MAX` in the image and accept the throughput; keep the default and judge a long soak by the heap in use instead of the resident memory; or use another allocator, which is a new dependency.

**Steps:** `RAPIG_CARGO="cargo +1.92.0" scripts/soak-test.sh --duration 1800`, then the same with `MALLOC_ARENA_MAX=2` in the environment; `scripts/load-test.sh` with and without it.

**Seen on:** `868280d` and `816ce55`.

## 6. The gateway has no limit on the number of inbound connections

**What happens:** `axum::serve` 0.8.9 accepts every connection, and nothing in the gateway bounds how many are open. Memory and descriptors grow with the connections clients keep open; together with issue 2, a client can hold as many idle connections as the descriptor limit allows.

**What was expected:** a limit on open inbound connections, past which new connections wait or are refused.

**Steps:** open 1000 connections to the gateway and keep them open; read `/proc/<pid>/fd` and the resident memory.

**Seen on:** `816ce55`. A limit needs the gateway's own accept loop and a config field or a setting, so a plan of its own.

## 7. Startup time grows with the number of endpoints

**What happens:** each endpoint builds its own `reqwest` client, which is the bulk of the startup. Timed by hand on this machine at `816ce55` with a config of 300 endpoints, the gateway wrote its listening line after about 1.2 s in a release build and 6.5 s in a debug build on an idle machine, and after 4.2 s and 17 s with 40 busy loops. A reload that changes every endpoint builds them all again.

**What was expected:** a startup that does not grow by several milliseconds for every endpoint, for example by sharing the TLS setup between the clients.

**Steps:** write a config with 300 endpoints and time the listening line of `target/release/rapig --config <file>`.

**Seen on:** `816ce55`. `test_sighup_before_the_gateway_listens_leads_to_one_reload` relies on this slow start and now waits 60 s for it.
