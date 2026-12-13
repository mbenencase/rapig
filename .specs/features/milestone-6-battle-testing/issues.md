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

## 5. test_sighup_before_the_gateway_listens_leads_to_one_reload fails when every CPU is busy

**What happens:** with 20 busy loops on this 20 CPU machine, `cargo +1.92.0 test` fails this test at `tests/startup.rs` in `wait_for_line`: the gateway with 300 endpoints does not write its reload line within 5 seconds. It passes on an idle machine.

**What was expected:** a test that holds under load, with a wider time limit.

**Steps:** `for i in $(seq 20); do timeout 120 sh -c 'while :; do :; done' & done; cargo +1.92.0 test --test startup`.

**Seen on:** `c792cfa` (before this milestone) and `44db7c5`.

## 6. Inbound HTTP/2 connections hold about 1.3 MB of memory each

**What happens:** in the soak of 600 seconds over TLS on `868280d`, `k6` held about 640 client connections over HTTP/2 while it downloaded 1048576 byte bodies 20 times a second and uploaded 65536 byte bodies 50 times a second. The gateway's resident memory rose to about 840 MB, stayed near it from the fourth minute, and was still about 710 MB once the load had ended. A diagnostic run of the same script for 150 seconds over TLS with `GODEBUG=http2client=0`, so over HTTP/1.1 with the same number of connections, stayed near 56 MB and passed every check.

**What was expected:** memory per connection close to that of HTTP/1.1, and bounded by a setting.

**Steps:** `RAPIG_CARGO="cargo +1.92.0" scripts/soak-test.sh --duration 600 --tls`, then read `samples.csv`; for the comparison, the same command with `GODEBUG=http2client=0` in the environment. The output of the run is in `docs/battle-testing.md` under `## Soak test`.

**Seen on:** `868280d`. A likely cause is the flow control windows and send buffers of the `hyper` HTTP/2 server, which `axum::serve` 0.8.9 does not let the gateway set; a fix needs its own connection builder, beyond the bound of criterion 41. Not confirmed with a heap profile.

## 7. Resident memory kept growing through the 30 minute soak over plain HTTP

**What happens:** in the soak of 1800 seconds over plain HTTP on `868280d`, resident memory went from about 54 MB at the first minute to about 72 MB at the end, slowly and with dips, and the median of the last fifth of the samples was 70984 kB against 62530 kB for the second fifth, above the bound of 10 percent. Descriptors and threads stayed level. Whether this is a leak or the allocator settling under the mix of 1 MB and 64 kB bodies was not found.

**What was expected:** a level memory after the warm-up, by the rule of `scripts/check-samples.sh`.

**Steps:** `RAPIG_CARGO="cargo +1.92.0" scripts/soak-test.sh --duration 1800`, or longer, then read `samples.csv`. A heap profile, and a run with `MALLOC_ARENA_MAX=2` to tell the allocator from a leak, are the next steps.

**Seen on:** `868280d`.
