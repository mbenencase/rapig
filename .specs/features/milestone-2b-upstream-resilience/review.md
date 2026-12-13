verified_sha: ec60f094c88661336627565e8139f38665f9a6fb
fix_pass_sha: 36975713a8bd2cd46b4c044ddd1eefbfe45aee9c

# Review: Milestone 2B Upstream Resilience

**Verdict:** the work does what the request and the plan ask, with three confirmed problems: one medium, one medium to low, one low. Targets with round robin, the breaker with its single trial, the retries with their budget, the quoted answers and the `## Must never` rows hold on the running binary, except where the findings say otherwise. No request with a body and no request with a method that is not idempotent reached an upstream twice in any probe.

**How it was checked:** the diff `feat/milestone-2a-resilience...HEAD` (commits `19f1506`, `c37e66c`, `7f35aa2`, `ec60f09`) was read against the request, each reply in `## Answers`, the criteria and the `## Must never` rows. `cargo +1.92.0 fmt --all -- --check` and `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings` pass. `grep -rnE '^\s*//' src tests` prints nothing, `Cargo.toml` and `Cargo.lock` are unchanged, and `reqwest::Client::builder` appears once, in `upstream_client` (`src/main.rs:622`). The debug binary was run on `127.0.0.1:18630` against throwaway Python upstreams on `127.0.0.1:18611` to `18614` (answering, closing, refused because nothing listens, silent, slow, switchable). The Milestone 2A tree was exported with `git archive` and built in the scratch directory to compare what an upstream receives. Scripts and logs are in `/tmp/claude-1001/s/310945027494/scratchpad/review-m2b` (`up.py`, `probe.py`). No data was stubbed and no database exists. Every process started was stopped, three gateways left behind by failed test runs included.

**Test runs:** the unit tests (`cargo +1.92.0 test --bin rapig`, 129 tests) passed 20 times in a row without load, 10 times in a row with 40 busy loops on 20 cores, and with `--test-threads=1` both without and with that load. The startup tests (28 tests) are not stable, see Notes.

**Captures:** none. The feature has no screen and the `captures/` directory does not exist, so there is no capture inventory and no `differs` row.

## Findings

### F1 (medium): clients that never finish an upload keep a recovered target ejected for every client

The `## Must never` row "A client ejects a target for every other client by what it does on its own connection: an upload it never finishes" holds while a target is closed, and breaks once a target is open. After `open_ms` the next request is the trial whatever it is (`src/main.rs:226-229`). A trial whose body the gateway never got in full ends at `response_ms` with no verdict, the target goes back to `Open` with its old instant (`src/main.rs:257`), and the next request to arrive is the trial again. While each trial is in flight every other request gets `503`. Clients that loop such uploads win almost every trial, because their other requests get `503` at once and come straight back.

Probe (`probe.py g`): `base` on an upstream that first closes, `response_ms` `300`, `circuit_breaker` with `failures` `1` and `open_ms` `300`. One `GET` gave `502` and opened the target. The upstream was then switched to healthy (it answers `200` as soon as it has the whole body). Eight clients looped `POST` with `Content-Length: 10` and one byte. A separate client sent `GET` every 100 ms for 6 s: 60 of 60 got `503`, none reached the upstream. When the eight clients stopped, the next `GET` got `200`.

Effect: a healthy target stays out for as long as such clients keep coming; with one target the endpoint answers only `503`. The target must first be opened by real failures. Criterion 11 is built as written ("a trial that counts as nothing ... SHALL leave the target free for the next request to be the trial"), so the fix may need a decision from the user, for example giving the trial only to a request whose body is already complete on arrival.

### F2 (medium to low): with an empty retry budget one healthy target gets no requests at all

When an attempt fails, the handler picks the next target first and asks the budget second (`src/main.rs:1048-1049`). A refusal drops the picked target without a call, but the pick has already moved the rotation (`src/main.rs:224`). With targets A (failing), B and C and no breaker, every request that lands on A skips B, so the order becomes A, C, A, C.

Probe (`probe.py i`): `targets` A (closing), B and C (answering), `retries` with `per_request` `1` and `budget_percent` `1`, no `circuit_breaker`, 90 `GET` requests one after the other. Upstream order: `123` seven times, then `13` for the rest. Totals: A 45, B 10, C 45, and 10 `Retrying upstream call` lines, so B received only the ten retries and no request after the budget ran out. From request 21 on every second request got `502`; round robin over three targets would fail one in three.

Effect: load is not spread and the failure rate is higher than the rotation rule of criterion 1 gives. With a breaker the failing target is taken out and the effect ends there.

### F3 (low): a request without a body and without `Content-Length` reaches the upstream with different framing than before

The plan says a config that uses none of the new fields behaves as it does today. A request that arrives with an empty body is now sent with no body (`src/main.rs:955-956`), where Milestone 2A sent an empty stream.

Probe: the same config (`{ "path": "/a", "base": ... }`, no new field) on the Milestone 2A binary and on this one, same `curl` requests, upstream that records what it reads.

| Request from the client | Milestone 2A sent upstream | This build sends upstream |
| --- | --- | --- |
| `POST`, no body, no `Content-Length` | `transfer-encoding: chunked` and `0\r\n\r\n` | no `Content-Length`, no `Transfer-Encoding`, no body |
| `DELETE`, no body | `transfer-encoding: chunked` and `0\r\n\r\n` | no `Content-Length`, no `Transfer-Encoding`, no body |
| `GET`, `HEAD` | no framing header | same |
| `POST` with `Content-Length: 0` | `content-length: 0` | same |
| `PUT` with `Content-Length: 5` | `content-length: 5`, `hello` | same |
| `PUT` chunked with `hello`, and chunked with only the last chunk | chunked, same bytes | same |

Effect: the new form is valid HTTP and is what the client itself sent, but an upstream that answers `411 Length Required` to a `POST` with no length accepted the chunked form before and may refuse this one. The README upgrade note does not mention it.

## Notes

- Never sent twice (criterion 17, `## Must never` rows 1 and 2), probed with `base` (closing), `per_request` `2`, `budget_percent` `100`: `POST` without a body, `POST` with `Content-Length: 0`, `PATCH`, `PUT` with `hello`, `PUT` chunked with and without data, `GET` and `DELETE` with `Content-Length: 5` each reached the upstream once, and `hello` was read four times for four requests. `GET`, `PUT` with `Content-Length: 0`, `DELETE`, `HEAD`, `OPTIONS` and `TRACE` each reached it three times. A method written `get` is not retried: one call.
- Rotation (criteria 1, 5), probed: targets answering, closing, refused, silent with `response_ms` `300` and no breaker gave `200`, `502`, `502`, `504` twice over.
- Breaker and retries together, probed on those four targets with `failures` `2`, `per_request` `3`, endpoint `max_concurrent_requests` `1`: twelve `GET` gave twelve `200`, the closing and the silent target each counted exactly two requests, three `Circuit breaker opened` lines, and six `POST` with a body then all went to the healthy target. `/healthz` and `/readyz` stayed `200`.
- Whole body detection (criterion 8), probed with a silent upstream and `failures` `1`: three requests with `Content-Length: 10` and one byte, and two chunked uploads without the last chunk, gave `504` and no `Circuit breaker opened` line; a complete chunked upload and a complete `Content-Length: 5` upload each opened the target; a chunked body over `max_body_bytes` gave `413` and did not open it. The `503` that followed carried `x-request-id`.
- Single trial under concurrency (criterion 11), probed: one target, 40 requests at the same moment after `open_ms`, upstream answering after 500 ms: 1 `200`, 39 `503`, 1 upstream call, one `Circuit breaker closed` line. With a second healthy target, three rounds: 40 `200`, the recovering target got exactly 1 call and the other 39.
- Slots and shutdown across retries (criterion 21), probed: endpoint limit `1` with a request retried inside `total_ms` `500` (`504` with `total` after 0.5 s, two connections), the next request was admitted, and a `SIGTERM` during the retries let the request finish and exited `0` after 0.17 s with no `Shutdown timeout passed` line.
- A retry due after `total_ms` has passed answers `504` with `total` even when the last attempt failed for another reason (`src/main.rs:1045-1047`). Criterion 19 asks for this. Read, not probed.
- A closing upstream that only ever gets uploads cut before their end never opens, because each such attempt counts as nothing. This is the rule of Landing door 3.
- Startup tests are flaky: `cargo +1.92.0 test --test startup` failed in 5 of 25 runs here (and once in the first five full runs), against 1 of 25 on the Milestone 2A tree; 0 of 3 under CPU load. Failures: `test_busy_address_exits_with_one_error_line` twice (the gateway did bind `0.0.0.0:3000`, the result of the test's own `TcpListener::bind` at `tests/startup.rs:232` is not checked), `test_signal_with_nothing_in_flight_exits_at_once` twice (exit by signal, not `0`, `tests/startup.rs:832`), and "the request did not reach the upstream" at `tests/startup.rs:709` twice. All are tests from Milestone 2A, and `run()` is unchanged by this work. A failed run leaves its gateway process alive.
- The four older tests edited to compile (`test_upstream_url_applies_strip_prefix`, the endpoint match test, two parser tests) keep the same expected values. `test_config_with_a_missing_field_exits_with_one_error_line` moved to a missing `path` as criterion 3 says.
- The 300 ms windows in the new tests did not fail in 30 unit runs, 11 of them under load. Tests that read `captured_logs()` still depend on a process-wide subscriber set by whichever test calls it first; no run failed for it.
- README, `ROADMAP.md` and `.specs/STATE.md` hold the fields, the `target selection` row, the upgrade note, the ticked items and AD-010 to AD-012.
- `AGENTS.md`: no code comment in `src` or `tests`, and the new text is in plain English. No GitHub issue was opened from this review.
