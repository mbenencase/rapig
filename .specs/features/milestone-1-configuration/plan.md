# Milestone 1 Configuration

**Approved**: 2026-12-13 - user: "Yes, delegate it to a Fable 5.2 agent."
**Settled mid-build:** none
**Review:** sent at 9b7617a
**Fix pass:** done - F1: a request path with a `.` or `..` segment, written plainly, as `%2e` in either letter case or behind a backslash, now gets `400` before the endpoint is matched, so it can no longer enter through one endpoint and reach the upstream path that another endpoint guards with `methods` or `auth`. The auth half of the bypass existed before this milestone. Two tests hold the probe; the README names the `400`. Notes are not fixed
**Break the plan:** round 1 - critical: 0, high: 3 - H1 a type error from the JSON parser quotes the offending value, so an unquoted or misplaced secret reached the error line: criterion 15 and Must never row 5 now cover parser messages too. H2 a variable that is set but empty replaced the default and stopped the gateway: criterion 1 now treats empty as not set, asked with the names question. H3 a config that still holds `port`, required until Milestone 0, stops loading with no warning, and a binary rollback after a later field is added fails the same way: Must never row 3 is narrowed, criterion 28 adds an upgrade note, door 2 names the rollback cost, asked with the `port` question. Below the bar: `tracing::Level` also parses `1` to `5`, so criterion 6 now rejects digits

## Problem

The five items of ROADMAP Milestone 1 are unchecked, and each one makes the gateway hard to deploy or easy to misconfigure.

- The listen address, the config file path and the log level are constants (`src/main.rs:26`, `src/main.rs:27`, `src/main.rs:50`). An operator who needs another port, another file or quieter logs must edit the source and rebuild.
- A config with a broken upstream URL, a path without a leading `/` or the same path twice loads without complaint (`src/parser.rs:40`). The operator learns about it from a `502` or from a request that reaches the wrong upstream.
- A misspelled field such as `strip_prefx` is ignored (`src/parser.rs:12`). The gateway starts and behaves as if the field was never written.
- Every endpoint forwards every HTTP method (`src/main.rs:302`). An operator cannot expose a read-only endpoint.
- The README documents no config field, so the only reference is `src/parser.rs`.

The evidence is the code itself and `ROADMAP.md`; no incident report exists.

When this ships: an operator starts the gateway with `--listen-addr`, `--config` and `--log-level` or the matching `RAPIG_*` variables; a config with an unknown field, a bad upstream URL, a bad path or a duplicate path stops the gateway at startup with one line that says where the problem is; an endpoint with `methods` answers `405` to every other method; and the README describes every field with an example that a test loads.

## Must never

| Must never | Mechanism | Criterion |
| --- | --- | --- |
| The gateway starts with a config it does not fully understand: an unknown field, an unusable upstream URL, a bad path or a duplicate path | `deny_unknown_fields` on every config struct and one validation function in `src/parser.rs` that every load goes through | 11, 12, 13, 16 |
| A request with a method the endpoint does not list reaches the upstream | method check in `proxy_handler` before the upstream call | 20 |
| A deployment that passes no flag, sets no variable or sets one to an empty string, and has a config with known fields only, changes behavior | the defaults stay `0.0.0.0:3000`, `./config.json` and `info`, and an empty variable counts as not set | 1 |
| An operator learns that `port` or another unknown field now stops the gateway only from a restart loop | upgrade note in the README | 28 |
| A startup failure exits with code `0` or prints a panic (AD-003) | every new failure goes through the same log-and-return path in `main` | 6, 7, 11, 16 |
| A secret from the config is written to the startup error line | validation messages name the field location and the cause, and a parser type error is reported without the value it found | 15 |

## External behavior

None - no third-party system is called. The library behavior relied on is checked in the vendored sources (read 2026-12-13): `serde` `#[serde(deny_unknown_fields)]` reports `unknown field` with line and column through `serde_json`, and a `serde_json` type error quotes the value it found (break round probe on `serde_json` 1.0.150, 2026-12-13), so criterion 15 strips it; `reqwest::Url::parse` accepts `localhost:8000` as a URL with scheme `localhost`, so criterion 11 checks the scheme itself; `tracing::Level` parses the five level names without regard to case and also the digits `1` to `5`, so criterion 6 matches the names itself. Flag parsing is hand-written over `std::env::args` and `std::env::var`, so no new library is relied on.

## Shape

This reuses the startup failure path of AD-003, `reqwest::Url`, which is already in the dependency tree, `tracing::Level::from_str`, and the binary tests in `tests/startup.rs`, instead of a second error path, a URL parser or a flag parsing dependency. Every rule that changes an outcome runs where `cargo test` reaches: config rules in `src/parser.rs` unit tests, the method rule in `src/main.rs` tests through `app_router`, and flag and variable handling in `tests/startup.rs` against the built binary.

1. process start -> `main` (exists) - resolves listen address, config path and log level from flags, then `RAPIG_*` variables, then defaults (door 1); `--help` and `--version` print and exit `0`; a bad flag or level is a startup failure
2. `main` (exists) - starts logging at the resolved level
3. `parser::parse_config_from_file` (exists) - reads the file, rejects unknown fields (door 2), then validates every endpoint and returns every problem in one error
4. `main` (exists) - on any failure in steps 1 to 3 or on bind, logs one error line and exits `1`
5. client request -> `proxy_handler` (exists) - matches the endpoint as today, then checks the method against the endpoint's method list (door 3) and answers `405` with `Allow` when it is not listed
6. `proxy_handler` (exists) - auth, body limit and upstream call as today

```mermaid
sequenceDiagram
    participant O as Operator
    participant M as main
    participant P as parser::parse_config_from_file
    participant C as Client
    participant H as proxy_handler
    O->>M: 1. flags, RAPIG_* variables, defaults
    M->>M: 2. logging at the resolved level
    M->>P: 3. read, reject unknown fields, validate
    P-->>M: config, or every problem in one error
    M-->>O: 4. on failure one error line, exit 1
    C->>H: 5. request, endpoint matched, method checked
    H-->>C: 405 with Allow when not listed
    H->>H: 6. auth, body limit, upstream
```

**Changes underneath**

| Front | What changes |
| --- | --- |
| domain | "a config that loads" narrows: a config with an unknown field, `port` included, stops loading. This supersedes criterion 20 and Must never row 4 of plan `milestone-0-correctness`, whose Out of scope table already hands the `port` migration to this milestone |
| stored data | nothing to migrate - the gateway stores nothing. An operator's own `config.json` with an unknown field must be edited before the upgrade |
| readers | operators read new startup error lines; clients of an endpoint with `methods` see `405` |
| shared code | `parser::parse_config_from_str` and `parser::parse_config_from_file` gain validation and share one error type - callers (`grep -rn "parse_config_from" src tests`): `src/main.rs:53`, seven test call sites in `src/main.rs`, three in `src/parser.rs`. `parser::Endpoint` gains `methods` - readers: `proxy_handler`. The test `test_parse_ignores_port` in `src/parser.rs` changes with the claim it proves. `CONFIG_PATH` and `LISTEN_ADDR` become defaults - readers: `main` only. `tests/startup.rs::run_gateway` gains arguments and variables - callers: the four startup tests |
| conventions | AD-003 holds for every new startup failure. The settings contract and the strict config rule are AD-004 and AD-005 in `.specs/STATE.md` |

Data: none - the gateway persists nothing.

States: none - startup runs once and a request is handled in one pass.

## Surface

| Route | In | Out | Status | Who |
| --- | --- | --- | --- | --- |
| `ANY /<any path>` | unchanged | `Allow` header on `405` | adds `405`; the rest unchanged | anyone |

The command line and the config file are consumed contracts too:

| Setting | Flag | Variable | Default |
| --- | --- | --- | --- |
| listen address | `--listen-addr <addr>` | `RAPIG_LISTEN_ADDR` | `0.0.0.0:3000` |
| config file path | `--config <path>` | `RAPIG_CONFIG` | `./config.json` |
| log level | `--log-level <level>` | `RAPIG_LOG_LEVEL` | `info` |

## Landing

| One-way door | Literal shape | Alternative rejected |
| --- | --- | --- |
| 1. Flag and variable names that deployment scripts bind to | `rapig --listen-addr 0.0.0.0:8080 --config /etc/rapig/config.json --log-level warn`, or `RAPIG_LISTEN_ADDR`, `RAPIG_CONFIG`, `RAPIG_LOG_LEVEL`; a flag beats its variable | unprefixed variables such as `LISTEN_ADDR` - they collide with other software in the same container. `clap` for the parsing - rejected by the user in favor of hand-written parsing with no new dependency |
| 2. Unknown config fields are an error | `#[serde(deny_unknown_fields)]` on `Config`, `Endpoint` and `AuthConfig` | a warning log line - the gateway still starts with a config that does not do what the operator wrote. Accepted cost: a config with a field from a newer version does not load on an older binary, so a binary rollback needs the config rolled back too |
| 3. `methods` in the endpoint schema | `{ "base": "http://users:8000", "path": "/users", "methods": ["GET", "HEAD"] }` | method as part of route matching, with the same path allowed once per method - it changes the duplicate path rule and the routing model for a need nobody stated |

- Nothing else in this change is hard to reverse

## Criteria

### S1: Startup settings come from flags or the environment (P1)

An operator picks the listen address, the config file and the log level without a rebuild.

**Acceptance Criteria**

1. WHEN the gateway starts with no flag and each of the three variables unset or empty THEN the gateway SHALL listen on `0.0.0.0:3000`, read `./config.json` and log at `info`
   - `RAPIG_LOG_LEVEL=`, `RAPIG_CONFIG=` and `RAPIG_LISTEN_ADDR=` all set to an empty string → starts exactly as with none of them set
2. WHEN `--listen-addr <addr>` or `RAPIG_LISTEN_ADDR` is given THEN the gateway SHALL bind that address and name it in the `Gateway listening on` log line
   - `--listen-addr 127.0.0.1:<free port>` → a request to that port is answered, and nothing listens on port `3000`; `--listen-addr=127.0.0.1:<free port>` → the same, because each flag takes its value as the next argument or after `=`
3. WHEN `--config <path>` or `RAPIG_CONFIG` is given THEN the gateway SHALL read that file, and every config error line SHALL name that path
   - `--config other.json` with no such file → the error line names `other.json`, not `./config.json`
4. WHEN `--log-level <level>` or `RAPIG_LOG_LEVEL` is one of `trace`, `debug`, `info`, `warn`, `error` in any letter case THEN the gateway SHALL write only log lines of that level or a more severe one
   - `warn` → no `Gateway listening on` line, and a `404` request still writes its `WARN` line; `WARN` → the same
5. WHEN a flag and its variable are both given THEN the gateway SHALL use the flag
   - `RAPIG_CONFIG=a.json` with `--config b.json` → reads `b.json`
6. IF the log level is not one of the five names THEN the gateway SHALL write one error log line that names the value and exit with code `1`
   - `--log-level loud` → one `ERROR` line holding `loud`, exit `1`, no `panicked at`; `--log-level 3` → rejected the same way
7. IF a flag is unknown or a flag is given without its value THEN the gateway SHALL write one error log line that names the flag and exit with code `1`
   - `--port 80` → names `--port`; `--config` as the last argument → names `--config`; a bare argument `serve` → names `serve`; the same flag given twice → the last one wins
8. WHEN `--help` is given THEN the gateway SHALL print the three flags with their variables and defaults to standard output and exit with code `0` without reading the config or binding
9. WHEN `--version` is given THEN the gateway SHALL print `rapig` and the crate version to standard output and exit with code `0`
10. IF the given listen address cannot be bound THEN the gateway SHALL write one error log line that names that address and the cause, and exit with code `1`
    - `--listen-addr not-an-address` → one `ERROR` line holding `not-an-address`, exit `1`

### S2: A config that cannot work stops the gateway (P1)

An operator reads where the config is wrong before any request is served.

**Acceptance Criteria**

11. IF an endpoint's `base` is not an absolute `http` or `https` URL with a host, or holds a query string or a fragment THEN the gateway SHALL refuse to start with one error log line that names `endpoints[<index>].base` and the cause, and exit with code `1`
    - `localhost:8000`, which parses as scheme `localhost` → rejected; scheme `ftp` with a host → rejected; scheme `http` with no host → rejected; an `http` URL that ends in `?x=1` → rejected; an `http` URL with host `host` and path `/users` → accepted; an `https` URL with host `host` and port `8443` → accepted
12. IF an endpoint's `path` does not start with `/` THEN the gateway SHALL refuse to start and name `endpoints[<index>].path`
    - `todos` → rejected; an empty string → rejected; `/` → accepted
13. IF two endpoints hold the same `path` THEN the gateway SHALL refuse to start and name both indexes
    - `/todos` twice with different `base` → rejected, naming `endpoints[0].path` and `endpoints[1].path`; `/api` and `/api/` → accepted, because they match different requests
14. WHEN a config holds more than one problem THEN the error log line SHALL name every one of them
    - a bad `base` on endpoint 0 and a bad `path` on endpoint 2 → one line that holds `endpoints[0].base` and `endpoints[2].path`
15. The startup error line SHALL NOT hold the value of any `base` or `auth.expected_value`, whether the validator or the JSON parser found the problem
    - a `base` with scheme `ftp`, user `user` and password `hunter2` → the line holds `endpoints[0].base` and not `hunter2`
    - `"expected_value": 123456789` → the line holds the line and column and not `123456789`; `"auth": "let-me-in-123"` → the line does not hold `let-me-in-123`
    - an empty `endpoints` list still loads, and every request gets `404` as today

### S3: Unknown config fields fail loudly (P1)

A typo in the config stops the gateway and names the field.

**Acceptance Criteria**

16. IF the config holds a field the gateway does not read, at the top level, in an endpoint or in `auth` THEN the gateway SHALL refuse to start with one error log line that names the field with its line and column, and exit with code `1`
    - `"strip_prefx": true` in an endpoint → names `strip_prefx`; `"max_body_byte": 1` at the top level → names `max_body_byte`; `"header": "x"` in `auth` → names `header`; `"port": 443` in an endpoint → names `port`
17. The repository's `config.json` SHALL load without error

### S4: An endpoint can be limited to some methods (P1)

A caller that uses a method the endpoint does not list gets `405` and the upstream is not contacted.

**Acceptance Criteria**

18. WHERE an endpoint has `methods`, WHEN a request uses a listed method THEN the gateway SHALL proxy it as today
19. WHERE an endpoint has no `methods` THEN the gateway SHALL forward every method as today
20. IF a request uses a method the matched endpoint does not list THEN the gateway SHALL answer `405` with an empty body and an `Allow` header that holds the endpoint's methods in config order joined by `, `, SHALL NOT contact the upstream, and SHALL write one `WARN` log line with the `trace_id` and `"http.status_code":405`
    - `methods` `["GET", "POST"]` and a `DELETE` → `405`, `Allow: GET, POST`, `x-request-id` present; `methods` `["GET"]` and a `HEAD` → `405`
21. The method check SHALL run after the endpoint is matched and before the auth check
    - an endpoint with `auth` and `methods` `["GET"]`, a `POST` without the auth header → `405`, not `401`; a path that matches no endpoint → `404` for every method
22. IF `methods` is empty, holds a value that is not one of `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `TRACE`, `CONNECT` in upper case, or holds a value twice THEN the gateway SHALL refuse to start and name `endpoints[<index>].methods`
    - `[]` → rejected; `["get"]` → rejected; `["GET", "GET"]` → rejected; `["FETCH"]` → rejected

### S5: The config is documented and the roadmap is current (P2)

A reader of the README can write a working config and command line without opening the source.

**Acceptance Criteria**

23. The README SHALL document, for each of `endpoints`, `max_body_bytes`, `base`, `path`, `strip_prefix`, `methods`, `auth`, `auth.header_name` and `auth.expected_value`: its type, whether it is required, its default and what it does; and SHALL list the three flags with their variables and defaults
24. The README SHALL hold one full example config that uses every field, and a test SHALL load that exact example through the parser
    - the test reads the first `json` code block of `README.md`; removing a field's quote from the example makes it fail
25. The README SHALL replace its stale `Roadmap` checklist with a link to `ROADMAP.md`
26. The file `ROADMAP.md` SHALL show every Milestone 1 item ticked, and its Current State list SHALL name the flags and variables, config validation, unknown field rejection and method restriction
27. The commands `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test` SHALL pass, and `grep -rnE '^\s*//' src tests` SHALL print nothing
28. The README SHALL hold an upgrade note that says a config with `port` or any other unknown field no longer loads, and that an older binary does not load a config that uses a newer field

## Out of scope

| Excluded | Why |
| --- | --- |
| Validating `auth.header_name` as a header name, or a lower bound on `max_body_bytes` | the roadmap names three checks; an invalid header name answers `401` to every request today, which is already closed |
| Config from environment variables alone, or more than one config file | a new capability; the roadmap asks for the three startup settings only |
| Custom HTTP methods such as `PROPFIND` in `methods` | no stated need; an endpoint without `methods` still forwards them |
| Answering `OPTIONS` or CORS preflight at the gateway | Milestone 3 |
| Hot reload of the config | Milestone 5 |
| Trimming a trailing `/` from `base` | existing behavior the roadmap does not name; `http://up/` with `/todos` still builds `http://up//todos` |
| Secrets from the environment and redaction of `gateway.upstream_url` in request logs | Milestone 3 |
| Milestone 2 | planned next, as two plans: 2A timeouts, graceful shutdown, concurrency limits, rate limiter and health check; 2B retries, circuit breaker and multiple targets |

## Assumptions

| Assumption | Chosen default | Rationale | Confirmed? |
| --- | --- | --- | --- |
| Milestone order | Milestone 1 before Milestone 2 | the roadmap finishes each milestone before the next | y |
| Flag parsing | hand-written over `std::env::args` and `std::env::var`; no new dependency; `--flag value` and `--flag=value` both work | the user chose it over `clap` | y |
| Names and precedence | `--listen-addr`, `--config`, `--log-level`; `RAPIG_LISTEN_ADDR`, `RAPIG_CONFIG`, `RAPIG_LOG_LEVEL`; flag, then variable, then default; an empty variable counts as not set | a prefix avoids collisions, the explicit flag is the closest to the operator, and templates often pass empty variables | y |
| Usage errors | one JSON error log line and exit code `1`, as AD-003; `--help` and `--version` print plain text and exit `0` | one failure shape for every startup problem | y |
| `port` once unknown fields are rejected | an error that names `port`, with an upgrade note in the README | the field has done nothing since Milestone 0, and an exception keeps one silent field alive | y |
| Method restriction model | a filter on the matched endpoint: `405` with `Allow`, checked before auth | the simplest model that delivers the roadmap line; `405` before `401` costs no upstream or secret comparison | y |
| Validation report | every problem in one error line | the operator fixes the file in one pass | y |
| Must never list | the six rows above | drawn from the roadmap items and AD-003 | y |
| README roadmap section | replace the stale checklist with a link to `ROADMAP.md` | it contradicts `ROADMAP.md` today | y |
| Delivery | one branch `feat/milestone-1-configuration` from `development`, one commit per slice, one pull request | the slices share `main` and `src/parser.rs` | y |

**Open questions:** none - all resolved or logged above.

## Answers

- Q0 Milestone 1 not done, proceed with Milestone 2 first: "Do Milestone 1 first" - this plan / Assumptions
- Q0b how to cut Milestone 2: "Two plans (Recommended)" - Out of scope (Milestone 2)
- Q1 flag parsing, `clap` or hand-written: "Hand-written" - criteria 2, 7, 8, 9 / Assumptions / Landing door 1
- Q2 names, precedence and empty variables: "Accept (Recommended)" - criteria 1, 2, 3, 4, 5 / AD-004 / Assumptions
- Q3 how a bad flag is reported: "JSON line, exit 1 (Recommended)" - criteria 6, 7, 8, 9 / Assumptions
- Q4 strict config, `port` and rollback: "Reject all, with upgrade note (Recommended)" - criteria 16, 28 / AD-005 / Assumptions
- Q5 method restriction model: "Filter, 405 before auth (Recommended)" - criteria 18, 19, 20, 21, 22 / Assumptions
- Q6 several config problems: "Every problem, one line (Recommended)" - criteria 14, 15 / Assumptions
- Q7 what must never happen: "That list (Recommended)" - Must never rows 1 to 6, criteria 1, 6, 7, 11, 12, 13, 15, 16, 20, 28
- Q8 housekeeping, all three selected: "One branch, one PR, Test loads the README example, README roadmap becomes a link" - criteria 24, 25 / Assumptions

## Differences from the source

None - the product matches the source

## Sources

- `ROADMAP.md`, section "Milestone 1: Configuration" - binding - the five unchecked items this plan delivers
- `AGENTS.md` - binding - no code comments, Plain English, branch naming, branch from `development`
- `.specs/STATE.md` AD-003 - binding - the shape of a startup failure
- `.specs/features/milestone-0-correctness/plan.md`, Out of scope row "Rejecting unknown config fields" - binding - hands the `port` migration to this milestone
- RFC 9110 section 15.5.6 - binding - `405` carries an `Allow` header
