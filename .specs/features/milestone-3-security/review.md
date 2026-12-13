verified_sha: 9816f850e9ac1e77ddde6b338863ca5bd74db15f
fix_pass_sha: 19f3589b1961d8769a40b86dba9695f69e2f5709

# Review: Milestone 3 Security

**Verdict:** the seven roadmap items are built and most of what the plan asks holds on the running binary, but the work is not ready for release as it stands: 4 confirmed problems, one high, one medium, two low. The high one breaks a `## Must never` row: the `auth` of a nested endpoint is skipped when the endpoint path holds a character the canonical form does not decode. Secrets from variables and files, the constant-time comparison, the log rule, the size and framing limits, JWT, CORS and TLS held in every probe.

**How it was checked:** the diff `feat/milestone-2b-upstream-resilience...HEAD` (commits `669cd92`, `54df92f`, `e5f9014`, `ab2f12b`, `59f1987`, `f926eb3`, `9816f85`) was read against the request, the 52 criteria, the `## Answers` and the `## Must never` rows. `cargo +1.92.0 fmt --all -- --check` and `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings` pass. `grep -rnE '^\s*//' src tests` prints nothing. `Cargo.toml` gained exactly `aws-lc-rs`, `jsonwebtoken`, `tokio-rustls` and the feature `cors`. The debug binary was run on `127.0.0.1:18700` (plain) and `127.0.0.1:18701` (TLS with the fixture pair) at `--log-level trace`, against throwaway Python upstreams on `127.0.0.1:18711` (A, echoes the request), `18712` (B, a second host the config never names) and `18713` (C, answers after 1.5 s). Requests were written as raw bytes over TCP, with `curl` over TLS for HTTP/1.1 and HTTP/2, and tokens were signed with the fixture keys through `openssl`. Scripts, configs and logs are in `/tmp/claude-1001/s/310945027494/scratchpad/review-m3` (`up.py`, `raw.py`, `jwt.py`, `p1.py` to `p6.py`, `c1.json` to `c4.json`). No data was stubbed and no database exists. Every process started was stopped.

**Test runs:** `cargo +1.92.0 test` (184 unit tests, 42 startup tests) passed 11 times in a row without load, 3 times with `--test-threads=1`, 6 times with 40 busy loops running, and once with both. No run failed.

**Captures:** none. The feature has no screen and the `captures/` directory does not exist, so there is no capture inventory and no `differs` row.

## Findings

### F1 (high): the `auth` of a nested endpoint is skipped when its path holds a character the canonical form does not decode

The canonical form decodes only escapes of letters, digits, `-`, `.`, `_`, `~`, `/` and `\` (`src/parser.rs:367-370`), and every other escape keeps its bytes and its letter case. The endpoint is then matched by plain string comparison (`src/main.rs:1157`, `:1169`). So an endpoint path that holds any other character, written raw or as an escape, has more than one spelling that an upstream reads as the same path, and only one of them matches. The others fall through to a shorter endpoint or a `/` catch-all. This is the `## Must never` row "The `auth`, `jwt`, `methods` or `rate_limit` of an endpoint is skipped because the request wrote the endpoint's prefix in another form".

Probe (`p1.py`, `c1.json`): `/api` open, and four endpoints behind `auth` on the same upstream: `/api/v1:admin`, `/api/a%2Ab`, `/api/my%20files`, `/api/caf%C3%A9`. Every request was sent without the secret.

| Request | Answer | Upstream received |
| --- | --- | --- |
| `/api/v1:admin/x` | `401` | nothing |
| `/api/v1%3Aadmin/x` and `/api/v1%3aadmin/x` | `200` | the path as written, which decodes to `/api/v1:admin/x` |
| `/api/a%2Ab/x` | `401` | nothing |
| `/api/a%2ab/x` (lower case escape) | `200` | `/api/a%2ab/x` |
| `/api/a*b/x` | `200` | `/api/a*b/x` |
| `/api/caf%C3%A9/x` | `401` | nothing |
| `/api/caf%c3%a9/x` | `200` | `/api/caf%c3%a9/x` |
| `/api/caf` followed by the raw bytes `0xC3 0xA9` and `/x` | `200` | `/api/caf%C3%A9/x`, byte for byte the protected path |

Effect: any endpoint whose `path` holds `:`, `@`, `!`, `$`, `&`, `'`, `(`, `)`, `*`, `+`, `,`, `=`, a space as `%20`, or any non-ASCII character can be reached without its `auth`, `jwt`, `methods` or `rate_limit` through a public parent. Endpoint paths made only of letters, digits, `-`, `.`, `_`, `~` and `/` are not affected: every form tried against `/api/admin` got `401` (see Notes). The fix needs a rule for the remaining escapes, for example decoding every escape of a printable ASCII character for the comparison and comparing the rest in one letter case, or refusing an endpoint `path` that holds such a character; which one is a product decision.

### F2 (medium): `strip_prefix` on an endpoint path that ends in `/` lets a request choose the upstream host and port

`upstream_url` joins the target and what is left of the path as text (`src/main.rs:1042-1053`). An endpoint path that ends in `/` matches any rest (`src/main.rs:1067-1071`), so the rest need not start with `/`, and when the target does not end in `/` the rest lands in the authority of the URL. The same code was in Milestone 2B; this milestone is the one that owns input sanitization and it kept the rule.

Probe (`p1.py`, `p6.py`, `c4.json`): `{ "base": "http://127.0.0.1:18711", "path": "/s/", "strip_prefix": true }`. `GET /s/@127.0.0.1:18712/pwn` was answered `200` by upstream B on port `18712`, which no config names; B received `GET /pwn` with `authorization: Basic MTI3LjAuMC4xOjE4NzEx`, the configured host and port as user information. The same with `"path": "/"`: `GET /@127.0.0.1:18712/pwn2` reached B. The log line shows `gateway.upstream_url` as `http://127.0.0.1:18712/pwn`. With `"base": "http://127.0.0.1:18711/"` (trailing `/`) the same request went to A as `/@127.0.0.1:18712/pwn3`, so that form is safe.

Effect: a client can make the gateway call any host and port it can reach. The exposure is limited because ordinary requests on such an endpoint already fail: `GET /s/x` builds `http://127.0.0.1:18711x` and gets `502`, so an operator would see the config does not work, yet the gateway accepts it and `/s//x` and the `@` form go through. Refusing at startup an endpoint with `strip_prefix` whose `path` ends in `/`, or always putting a `/` between the target and the rest, would close it.

### F3 (low): a secret file that is a named pipe hangs the start without a log line

`read_secret_file` opens the path and reads up to 65537 bytes (`src/parser.rs:183-188`). Opening a FIFO with no writer blocks, so the bound never applies. The `## Must never` row "A config value makes the gateway panic, hang or read without bound at startup" names `/dev/zero`, which is handled.

Probe: `mkfifo fifo`, `"expected_value_file": "fifo"`, gateway started under `timeout 5`: no output, killed by the timeout (exit `124`). `/dev/zero`, a directory, an empty file and a missing file each exited `1` with one line.

### F4 (low): the upstream does not always receive the path as the client wrote it

Criterion 52 says the upstream receives the path as written. The URL is parsed again by `reqwest` when the call is built (`src/main.rs:1453-1457`), which rewrites a raw `\` to `/` and percent-encodes raw bytes above `0x7f`.

Probe (`p6.py`, `p1.py`): `GET /open/a\b` reached the upstream as `/open/a/b`; `/api/caf` with raw `0xC3 0xA9` reached it as `/api/caf%C3%A9/x`. The canonical form reads `\` as `/` too, so no check was skipped by the backslash in any probe; the second case is one row of F1.

## Notes

- Canonical matching on `/api` open and `/api/admin` behind `auth`, without the secret: `/api/%61dmin/x`, `/api/admin;v=1/x`, `/api/admin%2fx`, `/api//admin/x`, `/api/admin%5Cx`, `/api\admin/x`, `/api/;/admin/x`, `/api;/admin`, `//api/admin`, `/%2fapi/admin`, `/api/admin/`, `/api/admin?x`, `/api/admin%2f` and the absolute form `http://evil/api/%61dmin/x` each got `401`. `/api/admin%`, `/api/%u0061dmin`, `/api%2f%2e%2e%2fapi/admin` and `/api/x/..;/admin` got `400`.
- Proxied through `/api` without `auth`, each a different path for an upstream that follows RFC 3986: `/api/admin%3bv/x`, `/api/admin%00/x`, `/api/admin%20`, `/api/admin./x`, `/api/admin%2e/x`, `/api/ADMIN/x`, `/api/%2561dmin/x`, `/api/x/%2e%2e%3b/admin`. An upstream that ignores letter case, trims a trailing dot or space, cuts at NUL, decodes twice, or decodes `%3b` before it cuts path parameters would read some of them as the protected path. The README covers double encoding only.
- `strip_prefix` on `/sp/admin` behind `auth` beside `/sp`: `/sp/%61dmin/x`, `/sp//admin/x`, `/sp/admin;v/x` and `/sp/admin%2fx` each got `400`.
- `OPTIONS *` and `CONNECT 127.0.0.1:1` got `404`.
- Criteria 10 and 11: the `502` line holds `gateway.upstream_url` in its cleaned form and `"error":"error sending request"`. With `base` holding `user:<marker>@` and a request with `?token=<marker>`, on a closed port and on a live upstream, neither marker was in any line. The two criteria do not conflict as built.
- Logs at `trace`, plain and TLS, HTTP/1.1 and HTTP/2: markers for the secret from a variable, from a file, the plain one, the `HS256` key, wrong header values, a bearer token, a cookie, query strings and URL user information appeared in no line; no line held `eyJ`, the base64 of the upstream credentials or a line of `tls-key.pem`.
- Startup errors held no secret for: a missing or empty variable, a value with a leading space, a file with two line feeds, a file that is only a line feed, an empty file, a directory, a type error, a duplicate key, a syntax error next to the secret, a short `HS256` key, a private key as `key_file`, and five wrong TLS file pairs. Each exited `1` with one line. An unknown field name is printed, as before.
- Header `auth`: only the first value of the header is compared. First right and second wrong passes; first wrong and second right gets `401`. A file secret passes with one trailing line ending removed.
- JWT on the binary: `401` for `HS256` signed with the RSA public key PEM (whole and trimmed), `alg` `none` in four letter cases with and without the last dot, an `ES256` token on the `RS256` endpoint, a header that says `ES256` over an RSA signature, an embedded `jwk`, a swapped payload, a cut signature, no `exp`, `exp` as a string, `exp` 120 s ago, `nbf` 120 s ahead, a wrong or missing `iss`, a wrong or missing `aud`, `aud` with no audience configured, a second `Authorization` header in either order, a comma-joined value, two spaces or a tab after `Bearer`. `200` for valid `RS256`, `ES256` and `HS256` tokens, `bearer` in lower case, `exp` 30 s ago and `aud` as a list.
- A token with `exp` of `99999999999` is accepted: there is no upper bound on the lifetime. The plan asks for none.
- A token whose `iss` is a list that holds the issuer is accepted (`"iss": ["https://issuer.example"]` got `200`). RFC 7519 says `iss` is a string; `jsonwebtoken` allows the list.
- CORS: four preflights on an endpoint with `methods`, `auth` and `rate_limit` got `200` and used no rate limit token; the upstream saw none. Origins `https://evil.example`, `null`, an upper case form and two `Origin` headers got no `access-control-allow-origin`. `405`, `401` and `429` carried the CORS headers; the order method, rate limit, `auth` held. An upstream `access-control-allow-origin: *` was removed. With an endpoint limit of `1` held by a slow request, `OPTIONS` got `200` and a `GET` got `503`.
- Limits: a target of 8192 bytes passed and 8193 got `414`, also by query length; two such requests used no rate limit token. Headers of 17000 bytes got `431`. `Content-Length` then `Transfer-Encoding` got `400`; the other order was proxied; two `Host` headers got `400`. `/healthz` with 9000 bytes of query and 20000 bytes of headers got `200`.
- TLS: HTTP/2 and HTTP/1.1 by ALPN, TLS 1.1 refused. `X-Forwarded-Proto` was `https` over both, also when the client sent `http`. With 300 silent connections and one half-sent record open, five requests each took 0.07 s; the silent ones were closed at about 10 s with `DEBUG` lines only. Plain HTTP to the TLS port got a TLS alert. `SIGTERM` with a stalled handshake, an idle keep-alive connection and a request in flight: the request got its `200` after 1.1 s, the process ended 0.1 s later and the port refused connections.
- Pending handshakes, open connections and header read time have no limit; the plan lists this as out of scope.
- The upstream client follows redirects (`reqwest` default), so an upstream `3xx` with `Location` is followed by the gateway and not relayed. This predates the milestone. Read, not probed.
- A `base` with user information makes `reqwest` send `Authorization: Basic` to the upstream. Read in the upstream log of the probes.
- `tests/fixtures/` holds three private keys, all named in its README as public test keys; the diff holds no other key, token or secret pattern.
- `ROADMAP.md` shows the seven items ticked and `.specs/STATE.md` holds AD-013 to AD-018.
- `AGENTS.md`: no code comment in `src` or `tests`, and the new text is in plain English. No GitHub issue was opened from this review.
