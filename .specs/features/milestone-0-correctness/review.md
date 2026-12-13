verified_sha: 05b4f3a956e29d93b91df38c1a3252d23b426625

# Review: Milestone 0 Correctness

**Verdict:** the work does what the request and the plan ask, with one low-severity gap. All seven unchecked Milestone 0 items are delivered and behave as specified on the running binary. The gap: a request that the HTTP layer rejects before routing (`400`, `414`) gets no `x-request-id` and no log line.

## How it was checked

- Read every commit after `a0e2313` (`e7c7237` to `05b4f3a`) and the one uncommitted change, which only fills the `**Review:**` line of `plan.md`.
- Ran `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings` and `cargo +1.92.0 test`: all pass (22 unit tests, 4 startup tests).
- Ran the built binary from the scratch directory `/tmp/claude-1001/s/960457359304/scratchpad/review` against a throwaway `config.json` and a local Python echo upstream on `127.0.0.1:18081`. The repository `config.json` and its upstreams were not used. Both processes were stopped afterwards.
- There is no screen and the plan cites no captures, so there are no capture tables.

## Findings

### F1 (low): responses the HTTP layer produces carry no `x-request-id` and write no log line

Criterion 4 says the gateway returns `x-request-id` "on responses it produces itself", and the plan's Problem section promises "a client always gets `x-request-id` back". `hyper` answers a malformed request or an oversized URI before the request reaches `app_router`, so the request ID layers in `src/main.rs:105-110` never run.

Probe, against the running binary on `127.0.0.1:3000`:

| Input | Returned |
| --- | --- |
| `GET /echo HTTP/1.1`, `Host: x`, then the line `bad header line` | `HTTP/1.1 400 Bad Request`, headers `connection: close`, `content-length: 0`, `date` only; no `x-request-id`; no log line |
| `GET /<70000 times "a"> HTTP/1.1`, `Host: x` | `HTTP/1.1 414 URI Too Long`, same three headers; no `x-request-id`; no log line |

The four statuses the criterion lists (`404`, `401`, `413`, `502`) all carry the header and a matching `trace_id`. Closing this gap needs a mechanism outside the router, or the plan can narrow criterion 4 to responses from `proxy_handler`.

No `differs` rows: there are no captures.

## Notes

- Criteria 1-5 confirmed live: missing ID gives a UUID v4 seen by upstream, client and log; `abc-123` is kept; 128 bytes kept, 129 bytes, empty and `a b` replaced; upstream `x-request-id: UPSTREAM-B` is not returned, and the client sees exactly one header.
- Criteria 6-8 confirmed live: `Keep-Alive`, `TE`, `Proxy-Authorization`, `Upgrade`, `Connection` and the nominated `X-Secret-Hop` are absent upstream; `Connection: X-REQUEST-ID, x-forwarded-for` does not remove the gateway's values; upstream `Keep-Alive`, `Connection` and `X-Up-Hop` do not reach the client.
- Criterion 9 confirmed: `test_chunked_body_is_limited` keeps its two assertions; live, a chunked body of 10 bytes arrives in full and one of 37 bytes over a 16 byte limit gets `413`.
- Criteria 10-12 confirmed live over a real socket: `X-Forwarded-For: 127.0.0.1`, `X-Forwarded-Proto: http`, `X-Forwarded-Host: gateway.test:3000`; the client's spoofed values, `Forwarded`, `X-Real-IP` and `X-Forwarded-Port` are absent upstream. Criterion 14 holds: upstream `Host` is `127.0.0.1:18081`.
- Criteria 13 and 16-18 rest on the passing tests and the code read; they were not probed separately.
- Criterion 15: no `unwrap(`, `expect(` or `panic!` outside test code in `src/main.rs` or `src/parser.rs`.
- Criteria 19-23 confirmed by `grep` and the diff: no `port` in `Endpoint`, `config.json`, README or fixtures except the test that proves `port` is ignored; a config with `"port": 443` loaded in the live run; no `TraceLayer`, no `trace` feature; `grep -rnE '^\s*//' src` prints nothing; ROADMAP items ticked and Current State updated.
- `reqwest::Client::new()` in `app_router` (`src/main.rs:102`) panics if the TLS backend fails to initialise. It is on the startup path and is not an `unwrap` or `expect` in these files, so criterion 15 holds by its letter; not probed.
- Two inbound `x-request-id` headers are replaced by one generated ID. The plan is silent on this; `AD-001` in `.specs/STATE.md` records it.
- A client header such as `x-forwarded_for` (underscore) or `x-forwarded` (no suffix) passes through, because the filter matches the prefix `x-forwarded-`. The plan asks only for that prefix; some upstream frameworks treat `_` and `-` alike. Not probed.
- A side effect that improves on the old code: repeated upstream response headers (`Set-Cookie: a=1`, `Set-Cookie: b=2`) now both reach the client; the old copy loop kept one.
- Q7 "One branch, one PR": the branch starts from `development` and has one commit per slice, except S1, which has two (`e7c7237`, `15085bb`). No pull request exists yet; pushing was outside this review.
- The `**Review:** sent at 05b4f3a` line in `plan.md` is uncommitted.
