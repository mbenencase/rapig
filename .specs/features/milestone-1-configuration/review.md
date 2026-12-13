verified_sha: 9b7617a86c3505460e421be8b17b3cf5edcef6ff
fix_pass_sha: 96b030bdecb4da7d5ada1345ac155af8d01c83fe

# Review: Milestone 1 Configuration

**Verdict:** the work does what the plan asks, with one confirmed problem. All 28 criteria and the quoted answers hold on the running binary. The method restriction can be bypassed with a dot-segment path when a second endpoint on the same upstream has no `methods`.

**How it was checked:** the diff `8acae3b..HEAD` and the one uncommitted change (the `**Review:**` line of `plan.md`) were read against the request, each reply in `## Answers`, the criteria and the six `## Must never` rows. `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings` and `cargo +1.92.0 test` pass (38 unit tests, 18 startup tests), and `grep -rnE '^\s*//' src tests` prints nothing. The debug binary was run from `/tmp/claude-1001/s/994175986764/scratchpad/review-m1` with a throwaway config and a local Python upstream on `127.0.0.1:18431`, listening on `127.0.0.1:18432`. No data was stubbed and no database exists. Every process started was stopped.

**Captures:** none. The feature has no screen and the `captures/` directory does not exist, so there is no capture inventory and no `differs` row.

## Findings

### F1: A dot-segment path sends an unlisted method to a method-restricted upstream path

Breaks the outcome of Must never row 2 and the README sentence "A request with any other method gets `405` ... and does not reach the upstream".

`match_endpoint` matches the raw request path, and `upstream_url` appends that raw path to `base`. `reqwest` then resolves `..` and `%2e%2e` before it sends. A request that enters through an endpoint without `methods` therefore lands on the upstream path that a restricted endpoint guards.

Probe (`/tmp/claude-1001/s/994175986764/scratchpad/review-m1/run.sh`), config:

```json
{ "endpoints": [
  { "base": "http://127.0.0.1:18431", "path": "/read", "methods": ["GET"] },
  { "base": "http://127.0.0.1:18431", "path": "/any" },
  { "base": "http://127.0.0.1:18431", "path": "/locked", "methods": ["GET","POST"],
    "auth": {"header_name":"x-key","expected_value":"open-sesame"} }
] }
```

| Request | Returned | Upstream received |
| --- | --- | --- |
| `POST /read/1` | `405`, `allow: GET` | nothing |
| `curl -X POST --path-as-is /any/../read/1` | `200`, `upstream saw POST /read/1` | `POST /read/1` |
| `curl -X POST --path-as-is /any/%2e%2e/read/1` | `200`, `upstream saw POST /read/1` | `POST /read/1` |
| `curl -X POST --path-as-is /any/../locked` with no `x-key` | `200`, `upstream saw POST /locked` | `POST /locked` |

Scope: the path handling is not part of this change, and `match_endpoint` and `upstream_url` are untouched in the diff. The last row shows that the same route already bypasses `auth` at `8acae3b`. This milestone adds a second guard with the same hole and documents it as closed. It needs two endpoints that share an upstream host, one of them without `methods`. `AGENTS.md` asks for a GitHub issue for an observed bug; none was opened from this review.

## Notes

- Request, "do the pull on the development branch": the feature branch starts at `8acae3b`, which is the tip of `origin/development` (`git ls-remote` confirms). The local `development` branch still points at `c867f93`, so it was fetched but not fast-forwarded.
- Answer "Do Milestone 1 first": held. No Milestone 2 code or plan is in the diff.
- Answer "Yes, delegate it to a Fable 5.2 agent": the commits carry no trailer that names who built them, so this cannot be confirmed from the repository.
- Q1 "Hand-written": held. `Cargo.toml` is unchanged and parsing uses `std::env::args_os` and `std::env::var_os`.
- Q2, Q3: held on the binary. Empty `RAPIG_LOG_LEVEL=` and `RAPIG_CONFIG=` fall back to defaults, `--listen-addr=` beat `RAPIG_LISTEN_ADDR=127.0.0.1:1`, `--config missing-b.json` beat `RAPIG_CONFIG=missing-a.json`, and `--port 80`, `--config`, `serve`, `--log-level 3`, `--log-level --config c.json` and `RAPIG_LOG_LEVEL=loud` each gave one JSON `ERROR` line that names the item, with exit `1`.
- Q4, Q6: held. One error line listed seven problems across four endpoints, and unknown fields name the field with line and column.
- Q5: held. `POST` and `HEAD` on a `["GET"]` endpoint gave `405` with `allow: GET`, an empty body, `x-request-id` and one `WARN` line; `DELETE` on an endpoint with `auth` gave `405`, not `401`; `POST /nope` gave `404`.
- Criterion 15 and Must never row 6: twelve configs with a secret in a wrong type, a wrong place, a bad escape, a duplicate key, a URL password or a string holding `, expected ` were tried. No error line held the secret.
- Must never row 5: no panic was seen. `rapig --help | head -c 0` exits `0`.
- `"methods": null` loads and forwards every method, the same as leaving the field out. Criterion 22 does not name this case.
- `http:h` (no `//`) and ` http://h` (leading space) are accepted as `base`, because the URL parser is lenient. Both resolve to `http://h/` at request time.
- A flag value that starts with `--` is read as a missing value, so `--config --odd.json` fails; `--config=--odd.json` works.
- `--listen-addr=` and `--config=` with an empty value do not fall back to the default as an empty variable does. They fail with one error line that names the empty value.
- `--listen-addr 127.0.0.1:0` logs `Gateway listening on 127.0.0.1:0`, not the port the system picked. Criterion 2 asks only for the given address.
- `--help` or `--version` wins only when it comes before the bad argument: `--bogus --help` is an error, `--help --bogus` prints help.
- A whitespace-only variable such as `RAPIG_LOG_LEVEL=" "` is not treated as empty and stops the gateway with an invalid log level line.
- Criteria 23, 25, 26 and 28 were read in `README.md` and `ROADMAP.md` and hold. The README example loads through the parser in the test suite.
