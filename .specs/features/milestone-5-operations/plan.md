# Milestone 5 Operations

**Approved**: 2026-12-13 - user: "Start working on it and follow all the recommended."
**Settled mid-build:** none
**Review:** not sent yet
**Fix pass:** not made yet
**Break the plan:** round 1 - pending - the orchestrator runs it with a fresh agent after this file is committed, and no finding is recorded yet

## Problem

The five items of ROADMAP Milestone 5 are unchecked. Together they leave an operator without a supported way to package, change, release and check the gateway.

- There is no container image and no file to build one from. The repository holds no `Dockerfile` and no `.dockerignore`, so every operator writes their own, and nothing says which user the gateway runs as, which base image holds the libraries it links (`libgcc_s`, `libm`, `libc`) and the CA certificates its HTTPS upstream calls need, or how `SIGTERM` reaches it.
- A config change needs a restart. `run` reads the config file once (`src/main.rs:836`), builds one `AppState` (`src/main.rs:1082`) and never reads the file again, and a secret or key file is "read once, when the gateway starts" (`README.md`, section "Secrets"). A restart closes the listener and cuts every request that outlives the shutdown timeout. `SIGHUP`, the signal operators send for a reload, has no handler: on a host it kills the gateway at once with status `129` and no log line, and in a container, where the gateway is process `1`, it does nothing. Both were seen on 2026-12-13.
- There is no release workflow. Nothing builds a binary or an image from a tag, so a release would be built by hand on somebody's machine.
- CI runs only on pull requests (`.github/workflows/ci.yml:3-5`). A commit that reaches `development` is never checked as it stands there, and the workflow gives a write token (`contents: write`, `pull-requests: write`) to the job that runs the code of the pull request.
- Nothing checks the dependencies. `cargo audit` 0.23.0 on the `Cargo.lock` of this branch, run on 2026-12-13, reports 19 known vulnerabilities in 8 crates (`h2`, `quinn-proto`, `quinn-udp`, `rustls`, `rustls-webpki`, `serde_json`, `url`, `webpki-root-certs`), each with a patched version, and nobody was told.

The evidence is the code, the two observations of `SIGHUP`, the audit output and the five unchecked lines in `ROADMAP.md`; no incident report exists.

When this ships: an operator builds or pulls a small image that runs the gateway as a user that is not root, with no shell inside, mounts the config and stops it with `SIGTERM`; changes the config file or a secret file, or sends `SIGHUP`, and the gateway takes the new config for new requests without closing a connection or cutting a request, or keeps the running config and says why in one error line; a pushed version tag builds, checks and publishes one binary archive with its checksum and one image; every push to `development` runs the checks; and a pull request is not merged by itself while the lock file holds a crate with a known vulnerability.

## Must never

| Must never | Mechanism | Criterion |
| --- | --- | --- |
| A new config that is not valid replaces the running one, in whole or in part | the reload reads, validates and builds the complete new state first, and makes one swap only when every step succeeded; a failure leaves the running state untouched | 4 |
| A reload closes a connection, refuses a connection or fails a request in flight | the listeners and the router are never rebuilt; the handler takes the current state once per request, and a request keeps the state it started with until its body ends | 2, 3 |
| The gateway exits, stops serving or stops reloading because of `SIGHUP`, a bad file or a failed reload | a `SIGHUP` handler is installed before the listening line; every reload failure is a value that becomes one error line; the reload path holds no `unwrap`, `expect` or panic | 1, 4 |
| A secret, a token or a URL with user information is written by a reload log line (AD-014) | the reload error is the text the parser already writes at startup, which names fields, variables and paths and never a value | 5 |
| A file that is still being written is loaded, or a secret file read halfway becomes the expected secret | a change found by the poll is loaded only when two polls in a row read the same bytes | 18, 19 |
| A file that stays invalid fills the log with one error line per poll | the same bytes are never attempted twice by the poll | 18 |
| A client gets a fresh rate limit, a tripped circuit breaker closes, or a full concurrency limit empties each time the operator reloads | the runtime state of an endpoint whose upstream and limit settings did not change is kept as one unit across the reload | 11 |
| Reloads leak memory, tasks, upstream connections or metric series | the replaced state is owned only by the requests that started on it and is freed with the last of them; no task is started per reload; the series of a removed endpoint are removed and cannot come back | 14, 15 |
| Two reloads run at once and the older file wins | one task makes every reload attempt, one after another | 8 |
| Reading a file for a reload delays requests, or a named pipe at the config path hangs the gateway | file reads run off the async workers, and the regular file check of AD-013 runs before a file is opened | 21 |
| `SIGHUP` during the drain reloads the config, shortens or ends the drain, or kills the gateway | the reload task is stopped at the shutdown signal, the handler stays installed, and only `SIGTERM` and `SIGINT` count as the second signal | 9 |
| The TLS key, the listen address or another startup setting changes without a restart, behind the operator's back | a reload reads only the config file and the secret and key files the config names | 7 |
| The image runs the gateway as root, holds a shell, or holds a config, a secret or the repository | `USER 65532:65532`, a distroless final stage, a `.dockerignore` that lets only `Cargo.toml`, `Cargo.lock` and `src/` into the build | 23, 24, 25 |
| `SIGTERM` from the container runtime does not reach the gateway, so every stop ends in a kill | `ENTRYPOINT` in exec form, so the gateway is process `1`, and `STOPSIGNAL SIGTERM` | 23, 25 |
| A push to `development` runs the auto-merge step without a pull request | the `auto-merge` job runs only when `github.event_name == 'pull_request'` | 28 |
| The job that runs the code of a pull request holds a token that can write | the workflow permission is `contents: read`, and only the `auto-merge` job, which runs no repository code, holds the two write permissions | 28 |
| A pull request is merged by itself while the lock file holds a crate with a known vulnerability | `auto-merge` needs the `audit` job, which fails on a vulnerability | 28, 29 |
| A dependency update made for the audit removes a security check without anyone noticing | only the crates with an advisory are updated, `hyper` stays at `1.10.1`, and `test_ambiguous_framing_gets_400_without_an_upstream_call` fails when it moves | 31 |
| The release workflow runs on a branch, a pull request or by hand | its only trigger is a pushed tag that starts with `v`, and each job also checks `github.ref_type == 'tag'` | 34 |
| A release is published from a commit that is on neither `development` nor `main`, from a commit whose tests fail or whose lock file has a known vulnerability, or under a tag that differs from the crate version | the `verify` job checks all four before `publish` starts | 36 |
| A tag is released twice and the published image is replaced | `verify` fails when the release exists already; only the version tag is pushed, never `latest` | 36, 37 |
| An action nobody reviewed receives the release token | both workflows use only the three actions the repository already uses; the image and the release are made with `docker` and `gh` | 30, 38 |

## External behavior

The only third-party systems this work writes to are GitHub Releases and the GitHub Container Registry, and only from the release workflow on a pushed tag; nothing is pushed during the build of this plan. The rows below are library, tool and platform behavior the plan relies on. `sandbox` rows were run on 2026-12-13 outside the repository, under `/tmp/claude-1001/s/310945027494/scratchpad`: a copy of `HEAD` (`a622974`) in `m5repo`, a probe crate `m5probe` with this `Cargo.toml` and `Cargo.lock`, Docker 29.5.2, and tools installed into `m5tools`, with the network up and `cargo +1.92.0`. The scratch directory may be gone when the build starts; each row says what was run so the builder can run it again.

| Behavior relied on | Verified by | Evidence |
| --- | --- | --- |
| Today `SIGHUP` kills the gateway on a host and is ignored in a container | sandbox | 2026-12-13: the debug binary of `HEAD`, `kill -HUP` after the listening line: the shell reported `Hangup`, status `129`, no log line. The same binary as process `1` of a container, `docker kill -s HUP`: still running, no log line |
| With a `tokio` handler for `SIGHUP` the process survives the signal; signals that arrive while nobody waits are coalesced into one wake-up; and the default action does not come back when the `Signal` value is dropped | sandbox | 2026-12-13 probe: one `SIGHUP` received; 100 sent in a row gave 1 wake-up; after `drop` one more `SIGHUP` left the process alive. `tokio-1.52.4/src/signal/unix.rs:312-317` (coalescing) and `:344` ("the default platform behavior will NOT be reset") |
| Dropping the last clone of a `reqwest::Client` closes its idle pooled connections at once and leaves no task behind | sandbox | 2026-12-13 probe: a server answered one keep-alive request; the connection stayed open for 500 ms while the client lived; after `drop(client)` the server read end of stream within 1 ms. Building and dropping 200 clients left `Handle::current().metrics().num_alive_tasks()` at `0`, as before |
| `tokio::runtime::RuntimeMetrics::num_alive_tasks` is a stable method | doc | `tokio-1.52.4/src/runtime/metrics/runtime.rs:74`, used by the probe above without an unstable flag |
| `prometheus` 0.14.0 can list the label sets that exist and remove one: `Registry::gather()` gives each series with its label values, `MetricVec::remove_label_values` removes one series and returns an error for one that does not exist, and a handle taken before the removal keeps working without bringing the series back | sandbox | 2026-12-13 probe: series for `/old` and `/keep` in a counter and a gauge; the three `/old` label sets were found through `gather()` and removed; a held gauge handle was then decremented; the encoded text held only the `/keep` lines. `prometheus-0.14.0/src/vec.rs:321` |
| Reading a path returns the new bytes after the file was replaced by a rename, and after the `..data` symlink of a Kubernetes ConfigMap layout was swapped; `std::fs::metadata`, which `parser::regular_file` uses, follows the two symlinks and reports a regular file | sandbox | 2026-12-13 probe: `write` then `rename` over the path gave the new content and a new inode; `config.json -> ..data/config.json`, `..data -> ..v1`, then a rename of a new symlink over `..data` gave `v2`; `metadata().is_file()` was `true` and `symlink_metadata().is_file()` was `false` |
| File metadata cannot be trusted to show a change: a rewrite in place with the same length can leave inode, size and modification time equal to the nanosecond | sandbox | 2026-12-13 probe on ext4: `aaaa` rewritten to `bbbb` at once: all four equal. This is why Q4 compares the bytes and not the metadata |
| The `notify` crate, the alternative to a poll, adds 9 packages to the lock file | sandbox | 2026-12-13: `cargo +1.92.0 add notify` in the probe: `inotify`, `inotify-sys`, `kqueue`, `kqueue-sys`, `notify` 9.0.0, `notify-types`, `objc2-core-foundation`, `objc2-core-services`, `xxhash-rust`; 222 packages before, 231 after |
| The crate builds in `rust:1.92.0-bookworm` with nothing installed on top, although `aws-lc-sys` 0.42.0 depends on the `cmake` crate: the image holds `gcc`, `make` and `perl` and no `cmake`, and the build passed | sandbox | 2026-12-13: `docker build` of the Dockerfile of Landing door 4 in `m5repo`: `cargo build --release --locked` finished in 48 s; `which cmake` in the image printed nothing. Index digest `sha256:e90e846de4124376164ddfbaab4b0774c7bdeef5e738866295e5a90a34a307a2` |
| The release binary built there links `libgcc_s.so.1`, `libm.so.6` and `libc.so.6` and needs no symbol above `GLIBC_2.34`; `gcr.io/distroless/cc-debian12:nonroot` holds those libraries, the CA certificates and no shell | sandbox | 2026-12-13: `ldd` and `objdump -T` on the binary copied out of the image; it ran on the host with glibc 2.35. The image is 35.8 MB, the binary 11.5 MB. `docker run --entrypoint /bin/sh` failed with `no such file or directory`. Index digest `sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f`. The base image sets `SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt` |
| The image runs the gateway as user `65532`, serves with a read-only root file system and no capability, reaches an HTTPS upstream, and exits with code `0` on `docker stop` | sandbox | 2026-12-13: `docker run --read-only --cap-drop ALL --security-opt no-new-privileges` with `config.json` mounted read-only at `/etc/rapig/config.json`: `/healthz` gave `200`, `/todos/1` gave `200` from `https://jsonplaceholder.typicode.com`, `docker top` showed UID `65532`, `docker stop` returned in 0.3 s with exit code `0` and the `Shutdown signal received` line. A draft of `scripts/check-container.sh` passed every step but the reload step, which needs S1 |
| A static `musl` build also works: `rust:1.92.0-alpine` with `musl-dev`, `gcc` and `make` builds it in 112 s, and it runs on `scratch` with a copied CA file, 12.1 MB | sandbox | 2026-12-13: built and run the same way, `/healthz` `200`, HTTPS upstream `200`, exit code `0`. Not taken, see Q9: no test of this repository ever runs a `musl` build |
| `cargo-audit` 0.23.0 installs with `cargo install cargo-audit --locked --version 0.23.0` on Rust 1.92.0; it reads `Cargo.lock`, fetches the RustSec advisory database at each run, exits `1` for a vulnerability and `0` when only warnings are left (`unsound`, `yanked`, `unmaintained`) | sandbox | 2026-12-13: on the lock file of `HEAD`: `error: 19 vulnerabilities found!`, exit `1`, plus the warnings `tokio` 1.52.4 unsound (RUSTSEC-2026-0386) and `chacha20` 0.10.1 and `pin-project-lite` 0.2.17 yanked. With the vulnerabilities gone and the two warnings left, exit `0` |
| The three update commands of criterion 31 leave no vulnerability and no warning, keep `hyper` at `1.10.1`, and the crate still passes `clippy` and all tests | sandbox | 2026-12-13 in a copy: after the commands, `cargo audit` printed no advisory and exited `0`; `h2` 0.4.21, `quinn-proto` 0.11.19, `quinn-udp` 0.5.16, `rustls` 0.23.49, `rustls-webpki` 0.103.17, `serde_json` 1.0.157, `url` 2.5.9, `webpki-root-certs` 1.0.12, `tokio` 1.54.2, `chacha20` 0.10.2; 229 and 56 tests passed. The package count went from 222 to 223 |
| A plain `cargo update` breaks a security check: it moves `hyper` from 1.10.1 to 1.13.1, after which a request with both `Content-Length` and `Transfer-Encoding` is proxied with `200` instead of refused with `400` | sandbox | 2026-12-13: `cargo +1.92.0 update` in a copy: `test_ambiguous_framing_gets_400_without_an_upstream_call` failed with `upstream saw POST`; `cargo +1.92.0 update -p hyper` alone on the good lock file gave the same failure. Every other test passed |
| `cargo-deny`, the alternative, needs a config file before it passes anything: without one it fails `licenses` for every crate, and its current version does not install on Rust 1.92.0 | sandbox | 2026-12-13: `cargo-deny` 0.22.3 "requires rustc 1.95.0 or newer"; 0.21.0 installed and `cargo deny check` printed `advisories FAILED, bans ok, licenses FAILED, sources ok` |
| `actionlint` 1.7.12 accepts the two workflow files of Landing doors 5 and 6 and refuses a wrong permission value and a `needs` that names no job | sandbox | 2026-12-13: the release binary from `github.com/rhysd/actionlint`, exit `0` on both drafts; with `contents: reed` and `needs: [ci, audits]` it printed both errors and exited `1`. `shellcheck` is not installed here, so the shell inside `run` was not linted. The image `rhysd/actionlint:1.7.12` exists |
| `yaml-rust2` 0.13.2 without default features parses a workflow file with `on` as a string key, refuses a duplicate key and an unclosed list, adds 4 packages (`arraydeque`, `foldhash`, `hashlink`, `yaml-rust2`) and has no advisory | sandbox | 2026-12-13: a test in the probe indexed `doc["on"]["push"]["branches"][0]` and read `development`; `a: 1` twice gave `duplicated key in mapping`. `serde_yaml_ng` 0.10.0 was tried first and brings `unsafe-libyaml`, which has the advisory RUSTSEC-2024-0449. PyYAML reads `on` as `true`, so it is not used for the checks |
| The shell of the release steps does what the plan says | sandbox | 2026-12-13 with `GITHUB_REPOSITORY=Owner/Rapig` and `GITHUB_REF_NAME=v0.1.0`: the tag check passed and refused `v0.0.1`; the image name became `ghcr.io/owner/rapig:0.1.0`; `docker build` with the three labels, `docker create`, `docker cp`, `tar`, `sha256sum` and `sha256sum -c` passed; the archive held `rapig` and `README.md`; the copied binary printed `rapig 0.1.0`. In a throwaway git repository, `git branch -r --contains` accepted a commit on `origin/development` and refused one that is only on `origin/feat/x`. `docker push` and `gh release create` were not run |
| A workflow whose `on.push` holds only `tags` does not run for a push to a branch; `permissions: {}` turns every permission of the token off; a permission block at job level leaves every scope it does not name at `none`; `fetch-depth: 0` fetches all branches and tags | doc | read on 2026-12-13: https://docs.github.com/en/actions/writing-workflows/workflow-syntax-for-github-actions ("If you define only `tags`/`tags-ignore` or only `branches`/`branches-ignore`, the workflow won't run for events affecting the undefined Git ref", "to disable permissions for all of the available permissions", "all of those that are not specified are set to `none`") and https://github.com/actions/checkout ("Set `fetch-depth: 0` to fetch all history for all branches and tags") |
| A workflow can push an image to `ghcr.io` with its own token when the job holds `packages: write`, logging in as `github.actor`; the label `org.opencontainers.image.source` ties the package to the repository | doc | read on 2026-12-13: https://docs.github.com/en/packages/managing-github-packages-using-github-actions-workflows/publishing-and-installing-a-package-with-github-actions and https://docs.github.com/en/packages/working-with-a-github-packages-registry/working-with-the-container-registry. The second page also says the registry "only supports authentication using a personal access token (classic)", which the first page contradicts for workflows; this cannot be settled without a real run, which this milestone does not make, and the README says so (criterion 39) |
| `gh release create` has `--verify-tag`, which stops when the tag is not in the remote repository, and `--generate-notes` | sandbox | 2026-12-13: `gh release create --help` of `gh` 2.93.0 |

Not verified, and not verifiable before a tag is pushed: a real run of either workflow on GitHub. Criteria 27 to 38 are therefore held to the structure of the files, to `actionlint` and to the local runs above.

## Shape

This reuses the config loader and its one validation function (`parser::parse_config`, AD-005), the secret sources of AD-013 (`parser::Sources`), the state builder inside `gateway_routers`, the signal handling and the shutdown `select!` of `run`, the one `prometheus` registry of AD-020, the binary test helpers of `tests/startup.rs`, the three actions `ci.yml` already uses, and `docker` and `gh`, which the hosted runner holds; it adds no dependency to the gateway and one development dependency, `yaml-rust2`, for the workflow tests. Every rule that changes an outcome runs where `cargo test` reaches: what a reload swaps, keeps and removes through the router in `src/main.rs` tests, in process and over real connections; when the poll loads a change as a unit-tested step function that takes readings and returns a decision; the signals, the files and the log lines through the binary with the helpers of `tests/startup.rs`; and the structure of the Dockerfile, the `.dockerignore` and the two workflow files in integration tests that read the files. What `cargo test` cannot reach, a Docker build and a run on GitHub, is checked by two scripts that are run by hand and by `actionlint`.

The default `stable` toolchain on the development machine is Rust 1.81 and cannot build this edition 2024 crate. Every cargo command in the build is run as `cargo +1.92.0 ...`: `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings`, `cargo +1.92.0 test`. The workflow files keep `dtolnay/rust-toolchain@stable`, as today.

`src/main.rs` is not split in this milestone. New code, such as the reload task and the poll step, may live in new modules; where is the builder's choice. In-process tests give the poll a short interval; the production value is a constant. A test that changes a file and then sends `SIGHUP` sends the signal right after the write, so the poll of S3 cannot get there first.

1. process start -> `resolve_settings` (exists) - unchanged: no setting is added
2. `run` (exists) -> `config loader` (new, over `parser::parse_config` (exists)) - reads the config file and every secret and key file it names, and returns the config or the error together with a digest of the bytes it read; the startup read is the first reading the poll compares with
3. `run` (exists) -> `gateway_routers` (exists) -> `state builder` (new, from the body of `gateway_routers`) - builds the routes of the config; at a reload it takes over the runtime state of each endpoint whose upstream and limit settings are unchanged, and the global slots when the global limit is unchanged
4. `run` (exists) - binds, writes the listening line and starts the `reload task` (new): one task that waits for `SIGHUP` and for the 2 second tick
5. operator -> `SIGHUP` -> `reload task` (new) - one load attempt now
6. tick -> `reload task` (new) -> `poll step` (new) - reads through the `config loader`, off the async workers, and attempts a load only when the reading differs from the last attempt and equals the previous poll
7. `reload task` (new) - on success swaps the `shared state` (new) in one step, removes the metric series of endpoints that are gone through `metrics::Metrics` (exists) and writes `Config reloaded`; on failure changes nothing and writes `Config reload failed; the running config is kept`
8. client request -> request ID layers (exists) -> `proxy_handler` (exists) - takes the current state from the `shared state` (new) once, and the request keeps it until its response body ends
9. `route_request` (exists) and `endpoint_handler` (exists) - unchanged checks in the order of AD-007 and AD-015, on the state the request holds
10. shutdown signal -> `run` (exists) - stops the `reload task` first, then drains as today; a later `SIGHUP` does nothing
11. developer -> `docker build` -> `Dockerfile` (door 4) - builds the binary in a pinned Rust image and copies it into a pinned distroless image
12. push or pull request -> `.github/workflows/ci.yml` (exists, door 5) - `ci` and `audit` run; `auto-merge` runs for a pull request only
13. tag push -> `.github/workflows/release.yml` (door 6) - `verify`, then `publish`: image built from the `Dockerfile`, binary taken out of it, image pushed, release created
14. out: the relayed response on the state the request started with, one log line per reload attempt, an image, an archive with its checksum; nothing is persisted by the gateway

```mermaid
sequenceDiagram
    participant O as Operator
    participant RS as resolve_settings
    participant R as run
    participant L as config loader
    participant PC as parser::parse_config
    participant B as state builder
    participant GR as gateway_routers
    participant M as metrics::Metrics
    participant T as reload task
    participant P as poll step
    participant S as shared state
    participant C as Client
    participant H as proxy_handler
    participant RR as route_request
    participant E as endpoint_handler
    participant U as Upstream target
    O->>RS: 1. flags and variables, unchanged
    RS->>R: 1. settings
    R->>L: 2. startup read, config and digest
    L->>PC: 2. the same validation at startup and at a reload
    R->>GR: 3. routers and reload handle
    GR->>B: 3. first state
    R->>T: 4. started after the listening line
    O->>T: 5. SIGHUP
    T->>P: 6. tick every 2 s, reading from the config loader
    P-->>T: 6. attempt, or wait for a second equal reading
    T->>B: 7. new state, taking over unchanged runtime state
    T->>S: 7. one swap, or nothing on failure, and one log line
    T->>M: 7. series of removed endpoints removed
    C->>H: 8. request, current state taken once
    H->>S: 8. read
    H->>RR: 9. checks in today's order, on that state
    RR->>E: 9. matched request
    E->>U: 9. upstream call on that state
    U-->>E: response
    E-->>H: answer
    H-->>C: response, also when the state was replaced meanwhile
    O->>R: 10. SIGTERM, reload task stopped, drain as today
```

```mermaid
flowchart LR
    D[11. Dockerfile] --> I[image]
    PR[12. pull request to development] --> W[12. ci.yml: ci and audit]
    PU[12. push to development] --> W
    W --> AM[12. ci.yml: auto-merge, for a pull request only]
    TG[13. tag v*] --> V[13. release.yml: verify]
    V --> PB[13. release.yml: publish]
    D --> PB
    PB --> G[14. image in the registry, version tag]
    PB --> RL[14. release with the archive and SHA256SUMS]
```

**Changes underneath**

| Front | What changes |
| --- | --- |
| domain | "The config" meant the file as read at startup and now means the last file that loaded, at startup or at a reload - `proxy_handler`, `route_request` and `endpoint_handler` read it through `state.config`. "Read once at startup" for a secret or key file (AD-013, README "Secrets") becomes "read at startup and at every reload". "`SIGHUP`" meant the end of the process on a host and now means a reload. "CI" meant a run for a pull request and now also a run for a push to `development`. "The lock file" becomes something CI judges |
| stored data | nothing to migrate - the gateway stores nothing; a replaced state lives in memory until its last request ends |
| readers | operators' log queries see two new lines, `Config reloaded` and `Config reload failed; the running config is kept`; Prometheus sees the series of a removed endpoint disappear; process supervisors that send `SIGHUP` to stop a service must send `SIGTERM`; the auto-merge of a pull request now waits for `audit` - criteria 1, 4, 10, 14, 28 |
| shared code | `gateway_routers` (`src/main.rs:1031`) - callers (`grep -n "gateway_routers(" src`): `run` at `src/main.rs:860`, `app_router` at `:1028`, and `src/tests/observability.rs:4` and `:10`; it keeps returning the two routers for those callers, and a second constructor that also returns the reload handle is used by `run` and the new tests. `app_router` (`src/main.rs:1027`) keeps its signature - its 20 call sites in the tests of `src/main.rs` do not change. `AppState` (`src/main.rs:85`) is read at `:402`, `:1279`, `:1280`, `:1281`, `:1358`, `:1385`, `:1409`, `:1416`, `:1523`, `:1527` and `:1718` (`grep -n "state\.\(config\|routes\|global_limit\|metrics\|exporter\)" src/main.rs`); each keeps reading the state its request holds, and only the first read in `proxy_handler` (`:1256`) changes, from the router state to the current state. `PendingTrial` (`:390`) holds the state of its request, which is what keeps the trial of a kept endpoint valid. `Route` (`:238`) is split by the builder into what is rebuilt at every reload (`auth`, `cors`) and what is kept (`client`, `limit`, `limiter`, `targets`, `budget`, `in_flight`). `Signals` (`:769`, `:793`) gains `SIGHUP` on Unix and nothing on Windows - `next()` keeps returning only `SIGTERM`, `SIGINT` or `Ctrl-C`, so the second-signal branch at `:966` and the flush branch at `:977` never see `SIGHUP`. `parser::parse_config_from_file` (`src/parser.rs:684`) - callers: `run` at `src/main.rs:836` and the test at `src/parser.rs:774`; `run` moves to the `config loader`, which uses the same `parse_config` and the same `regular_file` check. `metrics::Metrics` (`src/metrics.rs:19`) gains the removal of the series of a path and the refusal of an observation for a path that is not configured - `observe` is called at `src/main.rs:1280` and `upstream_error` at `:1718`. `parser::Endpoint` and the structs under it (`src/parser.rs:62-150`) may gain `PartialEq`. `spawn_gateway` (`tests/startup.rs:83`) does not change: no variable is added. `.github/workflows/ci.yml` changes its triggers, its permissions, the `needs` and the `if` of `auto-merge`, and gains the `audit` job; the six steps of the `ci` job and the step of `auto-merge` do not change. `Cargo.lock` changes for the ten crates of criterion 31 and for `yaml-rust2`. `Cargo.toml` gains `[dev-dependencies]`. The source list of `test_roadmap_decisions_and_dependencies_name_the_observability_work` (`src/parser.rs:1372-1384`) gains every new source file |
| conventions | AD-013 is superseded by AD-027, which repeats it and changes only when a variable or a file is read. AD-003 holds: a reload failure is not a startup failure, it is one JSON `ERROR` line and the gateway goes on. AD-004 holds and is not used: no startup setting is added. AD-005 holds: the reload goes through the same validation and reports every problem in one line. AD-009 holds and is extended: the upstream client of an endpoint is built at startup and at a reload, where a failure fails the reload. AD-011 and AD-012 hold: breaker state, rotation and retry budget are part of the runtime state a reload keeps or starts fresh. AD-014 holds for the two new lines. AD-018 holds: the TLS files stay startup settings. AD-020 holds and is extended: the registry outlives a reload, and a request for an endpoint that a reload removed is the one case that is not observed. Five new decisions are written to `.specs/STATE.md` by criterion 41 |

Data: none - the gateway persists nothing; the running config, the runtime state and the last readings of the poll are kept in memory only.

A config state moves through these states:

```mermaid
stateDiagram-v2
    [*] --> Current : the startup read loads
    Current --> Current : a reload fails, nothing changes
    Current --> Replaced : a reload succeeds and another state becomes current
    Replaced --> Freed : the last request that started on it ends
    Current --> Freed : the gateway exits
    Freed --> [*]
```

The poll moves through these states for the bytes on disk:

```mermaid
stateDiagram-v2
    [*] --> Same : the reading equals the last attempt
    Same --> Seen : a poll reads other bytes
    Seen --> Seen : the next poll reads yet other bytes
    Seen --> Same : the next poll reads the bytes of the last attempt again
    Seen --> Same : the next poll reads the same bytes, one attempt is made, loaded or failed
    Same --> Same : SIGHUP, one attempt with the bytes read now
    Seen --> Same : SIGHUP, one attempt with the bytes read now
```

## Surface

No route is added and no route changes. The contracts below are consumed outside the gateway.

| Route | In | Out | Status | Who |
| --- | --- | --- | --- | --- |
| `ANY /<any proxied path>` | unchanged | unchanged, from the config that was current when the request arrived | unchanged, such as `404` and `502`; no status is added | anyone; on an endpoint with `auth`, a caller without the secret or a valid token gets `401` |

The signal is a consumed contract: `SIGHUP` to the gateway process, on Unix, makes one reload attempt. `SIGTERM` and `SIGINT` are unchanged.

The reload log lines are a consumed contract:

| Line | Level | Fields |
| --- | --- | --- |
| `Config reloaded` | `INFO` | `gateway.config_path`, `gateway.reload_trigger` (`SIGHUP` or `file change`), `gateway.endpoints` (the number of endpoints now in use) |
| `Config reload failed; the running config is kept` | `ERROR` | `gateway.config_path`, `gateway.reload_trigger`, `error` (the text a startup with the same file would write) |

The image is a consumed contract: user `65532:65532`, entry point `/usr/local/bin/rapig`, `RAPIG_CONFIG=/etc/rapig/config.json`, port `3000`, stop signal `SIGTERM`, no shell, no health check command.

The release is a consumed contract: for a tag `v<version>`, the image `ghcr.io/<owner>/<repository in lowercase>:<version>` for `linux/amd64`, and a GitHub release named after the tag with `rapig-v<version>-x86_64-unknown-linux-gnu.tar.gz`, which holds one directory of that name with `rapig` and `README.md`, and `SHA256SUMS`.

## Landing

| One-way door | Literal shape | Alternative rejected |
| --- | --- | --- |
| 1. What a reload is: a signal and two log lines operators bind to, and a rule about what changes without a restart | `kill -HUP <pid>` makes one attempt. An attempt reads the config file at the config path and every `expected_value_file` and `key_file` it names, validates as at startup, builds the complete state and swaps it in one step; a request keeps the state it started with. `Config reloaded` or `Config reload failed; the running config is kept`, with the fields of the Surface table. The listen address, the TLS files, the metrics address, the OTLP endpoint, the log level, the shutdown timeout and the config path are startup settings and need a restart. No new dependency: the shared state is a lock from `std` or a `tokio::sync::watch` channel around an `Arc` | An admin route that triggers a reload - an admin API is out of scope for `v0.0.1` and a route needs `auth` of its own. Reloading the TLS certificate with the config - it is a startup setting by AD-018 and the roadmap line says "the config"; left for a later milestone. The `arc-swap` crate - a dependency for one pointer that is read once per request. Applying the valid endpoints of a file and skipping the broken ones - the operator would run a config that exists in no file. Exiting on a failed reload - a typo would take the gateway down |
| 2. What happens to runtime state at a reload: behavior clients and dashboards see | The runtime state of an endpoint is one unit: its upstream client with its connections, its concurrency slots, its rate limit buckets, the breaker state of its targets, its rotation position and its retry budget. It is kept when the old config holds an endpoint with the same `path` whose target list (`base` or `targets`, same URLs in the same order), `timeouts`, `max_concurrent_requests`, `rate_limit`, `circuit_breaker` and `retries` are all equal; otherwise the endpoint starts fresh. `strip_prefix`, `methods`, `auth` and `cors` are taken from the new config and never reset it. The global slots are kept when the global `max_concurrent_requests` is equal. Requests in flight on replaced state end on it and are not counted against fresh slots. The metric series of a path that is no longer configured are removed, and a request still in flight for it is not observed when it ends | Everything fresh at every reload - every reload would hand each client a full rate limit, close every open breaker and empty every concurrency limit while its requests still run. Keeping each piece by its own setting - six rules to document and test instead of one, for the gain of keeping buckets when only a timeout changed. Resizing a semaphore in place - `forget_permits` cannot take back a slot that is in use, so a lowered limit would stay high. Keeping the series of a removed endpoint until a restart - the series of every path ever configured would stay in memory and in every scrape |
| 3. How a file change is found: a pattern the codebase does not have, and a delay operators plan with | Every 2 seconds the gateway reads the config file and the secret and key files the file on disk names and compares a SHA-256 digest of those bytes, and of each read failure, with the digest of the last attempt. A new reading is loaded when the next poll reads the same bytes, so a change is live between 2 and 4 seconds after the last write. The same bytes are never attempted twice by the poll; `SIGHUP` always attempts. Always on, no setting; `2` seconds is a constant. No new dependency | The `notify` crate - 9 packages, and a watch on the file itself is lost when an editor or a ConfigMap update replaces the file, so it needs directory watches and a debounce of its own on top. A poll of the file metadata - the probe showed a rewrite that changes neither inode, size nor modification time. Loading at the first changed reading - a file caught halfway through a write would be loaded or would write an error line. A flag to turn the watch on - a knob the roadmap line does not name. Watching only the config file - a rotated secret would stay accepted until someone remembers `SIGHUP` |
| 4. The image: a contract deployments bind to, and two new files | `Dockerfile`:<br>`FROM rust:1.92.0-bookworm@sha256:e90e846de4124376164ddfbaab4b0774c7bdeef5e738866295e5a90a34a307a2 AS build`<br>`WORKDIR /build`<br>`COPY Cargo.toml Cargo.lock ./`<br>`COPY src ./src`<br>`RUN cargo build --release --locked`<br>`FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f`<br>`COPY --from=build /build/target/release/rapig /usr/local/bin/rapig`<br>`ENV RAPIG_CONFIG=/etc/rapig/config.json`<br>`USER 65532:65532`<br>`EXPOSE 3000`<br>`STOPSIGNAL SIGTERM`<br>`ENTRYPOINT ["/usr/local/bin/rapig"]`<br>`.dockerignore`: `*`, `!Cargo.toml`, `!Cargo.lock`, `!src/` | A static `musl` binary on `scratch` - 12 MB instead of 36 MB and it worked in the probe, but it is a build for a C library no test of this repository runs on, and `scratch` needs the CA file copied by hand. `debian:bookworm-slim` - it holds a shell and a package manager. A `HEALTHCHECK` - the image holds no program that could make the request, see Q10. `CMD ["--config", ...]` - an operator who passes one flag would lose the config path; the variable stays. Tags without digests - the same Dockerfile would build from other bytes next month. A config baked into the image - a config holds routes and often secrets |
| 5. CI: when it runs, what its token may do, and what blocks the auto-merge | `.github/workflows/ci.yml`: `on` is `pull_request` and `push`, each with `branches: [development]`; `permissions` is `contents: read`; the `ci` job as today; a job `audit` with the steps `actions/checkout@v4`, `dtolnay/rust-toolchain@stable`, `Swatinem/rust-cache@v2`, `cargo install cargo-audit --locked --version 0.23.0`, `cargo audit`; `auto-merge` with `needs: [ci, audit]`, `if: github.event_name == 'pull_request' && github.event.pull_request.base.ref == 'development'`, `permissions` of `contents: write` and `pull-requests: write`, and its step as today. `Cargo.toml`: `[dev-dependencies]` with `yaml-rust2 = { version = "0.13.2", default-features = false }` | `cargo deny` - it also judges licenses, bans and sources, which needs a config file and a license list nobody has decided, and its current version needs a newer Rust. An audit that only reports - a pull request would be merged by itself with a known vulnerability in the lock file. `--deny warnings` - a yanked or unmaintained crate deep in the tree would block every pull request. An action that installs or runs the audit - one more third party in the job. A plain `cargo update` - it moves `hyper` and removes the framing check. An ignore list for the 19 advisories - each has a patched version |
| 6. The release: a trigger, names and a registry that users and scripts bind to | `.github/workflows/release.yml`: `on.push.tags: ['v*']` and nothing else; `permissions: {}`; `concurrency` with the group `release-${{ github.ref }}` and `cancel-in-progress: false`; a job `verify` (`contents: read`) and a job `publish` (`needs: verify`, `contents: write`, `packages: write`), each with `if: github.ref_type == 'tag'`. `verify` checks that the tag equals `v` plus the `version` of `Cargo.toml`, that the commit is on `origin/development` or `origin/main`, and that the tag has no release, then runs `cargo test --locked` and `cargo audit`. `publish` builds the image from the `Dockerfile` as `ghcr.io/${GITHUB_REPOSITORY,,}:${GITHUB_REF_NAME#v}` with the labels `org.opencontainers.image.source`, `.revision` and `.version`, copies `/usr/local/bin/rapig` out of it, makes `rapig-<tag>-x86_64-unknown-linux-gnu.tar.gz` and `SHA256SUMS`, checks that the copied binary prints `rapig <version>`, pushes the image, and last runs `gh release create "$GITHUB_REF_NAME" --verify-tag --title "$GITHUB_REF_NAME" --generate-notes` with the two files | A second build of the binary on the runner - two builds of one release that can differ, and a runner toolchain that is not pinned. `aarch64` or `musl` targets, or a multi-platform image - nothing here could build and run them, see Q15. The `latest` image tag - a tag that moves under deployments. `docker/build-push-action`, `docker/login-action`, `softprops/action-gh-release` - three more third parties holding the release token, for what `docker` and `gh` do in four commands. `workflow_dispatch` - a release from a branch by a click. Creating the release before the push - a release page whose image does not exist |

- Nothing else in this change is hard to reverse

## Criteria

Each slice is built end to end and committed on its own, and at each commit the three cargo commands of criterion 42 pass. Each slice updates the README for what it adds. A time bound in an example is what the test asserts. "Through the binary" means a test in `tests/startup.rs` that starts the real gateway with its helpers (`serving_gateway`, `send_signal`, `exit_within`, `request_in_flight`, `upstream`, `echo_upstream`, `get`, `socket_count`); "over a real connection" means a test that serves the router on a local port; every other example is an in-process test through the router or a unit test. "A reload" in an in-process example means one call of the reload handle with a config text, which runs the same code as an attempt of the reload task after the files were read. "The metrics" means the body of `GET /metrics` on the metrics router that shares the registry. "The echo upstream", "the gated upstream" and "the counting upstream" are the mock upstreams the tests of `src/main.rs` already use. "A structure test" is an integration test that reads a file of the repository with `include_str!` and needs neither Docker nor the network; for a workflow file it parses the file with `yaml-rust2` and compares values, not text. Marker values such as `hunter7` are made up for the tests. A URL in an example is written between single quotes.

### S1: `SIGHUP` loads a new config without a restart (P1)

An operator edits the config, sends `SIGHUP`, and new requests follow the new config while running requests and open connections are left alone; a config that does not load changes nothing.

**Acceptance Criteria**

1. WHEN the gateway receives `SIGHUP` after it wrote the `Gateway listening on` line THEN the gateway SHALL read the config file at the config path again, validate it as at startup, build the complete new state, use that state for every request that reaches `proxy_handler` from then on, write one `INFO` log line `Config reloaded` with `gateway.config_path`, `"gateway.reload_trigger":"SIGHUP"` and the number of endpoints as `gateway.endpoints`, and go on running
   - through the binary: a config with the endpoint `/a` to the echo upstream; the file is rewritten with the endpoint `/b` only, `SIGHUP` → within 5 s one `Config reloaded` line with `"gateway.reload_trigger":"SIGHUP"` and `"gateway.endpoints":1`; then `GET /b` → `200` and `GET /a` → `404`
   - a reload that changes `max_body_bytes` from the default to `10` → a body of 11 bytes gets `413` afterwards and got `200` before
   - a reload to `{ "endpoints": [] }` → `"gateway.endpoints":0`, every path `404`, `/healthz` `200`
   - `SIGHUP` with an unchanged file → one `Config reloaded` line, and the gateway answers as before
   - the process is alive 1 s after each signal, and its exit code after a later `SIGTERM` is `0`
2. WHEN a reload succeeds THEN every request that reached `proxy_handler` before it SHALL finish on the config it started with: its upstream, its limits, its timeouts and its response body are those of the old config, and no such request is failed, cut or answered by the new config
   - through the binary: a request in flight to an upstream that answers after 1 s on `/up`; the file is rewritten without `/up`, `SIGHUP`, `Config reloaded` is seen → the client reads `200` and `slow ok`, and a new `GET /up` gets `404`
   - the gated upstream holds a request; a reload points the endpoint at the echo upstream; the gate opens → the held request gets the answer of the gated upstream
   - an upstream that sent its headers and half of its body; a reload removes the endpoint → the client reads the whole body
   - a request whose upload is half sent; a reload removes the endpoint → the upstream receives the whole body and the client gets its answer
3. WHEN a reload succeeds THEN the gateway SHALL keep every listener and every open client connection: no connection is closed or reset, no new connection is refused, and the next request on an open connection is answered by the new config
   - over a real connection: one HTTP/1.1 keep-alive connection sends `GET /a` and reads the answer of upstream A; a reload points `/a` at upstream B; a second `GET /a` on the same connection reads the answer of upstream B, and the connection was never closed
   - through the binary: 20 `SIGHUP` in 2 s while a client makes 100 new connections with one `GET /healthz` each → 100 answers of `200`, and `socket_count` is the same before and after
   - through the binary with `--metrics-addr`: after a reload `GET /metrics` on the metrics address gets `200`
4. IF a reload attempt cannot load the file or build the state THEN the gateway SHALL keep using the running config for every request, unchanged in every part, write one `ERROR` log line `Config reload failed; the running config is kept` with `gateway.config_path`, `gateway.reload_trigger` and, as `error`, the text a startup with the same file writes, SHALL NOT exit, and SHALL load the next valid file
   - through the binary, each followed by `SIGHUP`, each giving exactly one such line, an unchanged answer for `GET /a`, and a live process: the file removed; a directory at its place; `not json`; an unknown field `"port": 1`; `"path": "a"`; `/a` twice; an `expected_value_env` that names a variable that is not set; an `expected_value_file` that names a missing file, an empty file and a file of 65537 bytes; a `key_file` that holds a private key
   - a file with two problems → one line whose `error` holds both, as at startup (AD-005)
   - a file whose first endpoint `/new` is valid and whose second is not → `GET /new` gets `404`: nothing of the file is in use
   - after each failed case the file is rewritten in a valid form, `SIGHUP` → `Config reloaded`, and the new routes answer
   - an endpoint with `auth` and `expected_value_file`: the secret file is removed, `SIGHUP` → the line names the field and the path, and a request with the old secret still gets `200`
   - the production code of the reload path holds no `unwrap(`, no `expect(` and no `panic!`
5. The two reload log lines SHALL hold no secret, no token, no key and no URL user information, at any log level (AD-014)
   - through the binary at `--log-level trace` with the marker config of `test_trace_logs_hold_no_secret_header_value_or_query`: `SIGHUP` with the file unchanged, then with the file made invalid by a second endpoint with the same path, then with an `expected_value_file` whose content is the marker `hunter7` followed by a line feed and a second line, which is not a valid secret → three reload lines, and `assert_no_marker` passes on the whole output, which also does not hold `hunter7`
6. WHEN a reload succeeds THEN the gateway SHALL use the secrets and keys as they are at that moment: every `expected_value_file` and `key_file` is read again, and every `expected_value_env` and `key_env` is read again from the gateway's own environment
   - through the binary: `expected_value_file` holds `first`; a request with `first` gets `200`; the file is rewritten to `second`, `SIGHUP` → `second` gets `200` and `first` gets `401`
   - a JWT endpoint with `key_file`: the public key file is replaced by another key, `SIGHUP` → a token signed for the first key gets `401`
   - `expected_value_env`: the secret is the same before and after a reload, because the environment of a running process does not change
7. The gateway SHALL NOT read or change a startup setting at a reload: the listen address, the TLS certificate and key, the metrics address, the OTLP endpoint, the log level, the shutdown timeout and the config path stay as they were resolved at startup
   - through the binary with the TLS settings of Milestone 3: the certificate file and the key file are overwritten with `garbage`, `SIGHUP` → `Config reloaded`, and a new HTTPS connection is still served with the original certificate
   - `--help` and the startup settings table of the README do not change
8. The gateway SHALL make reload attempts one at a time, in one task, and signals that arrive while an attempt runs SHALL lead to at most one further attempt, so the last attempt always read the file as it is after the last signal
   - through the binary: the file holds `/x`; 20 `SIGHUP` in a row; the file is rewritten with `/y`; one `SIGHUP`; after the last `Config reloaded` line and 500 ms without another → `GET /y` gets `200`, `GET /x` gets `404`, and the output holds between 2 and 21 `Config reloaded` lines
   - in process: 50 reloads started from 50 tasks at once, alternating two configs → each call returns, and the state in use afterwards is the state of one of the two configs, complete
9. WHILE the gateway is shutting down, from the `Shutdown signal received` line on, `SIGHUP` SHALL do nothing: no reload attempt, no reload log line, no change to the drain, the flush or the exit code; and a `SIGHUP` SHALL never count as the second signal that ends the drain
   - through the binary with `--shutdown-timeout 20`: a request in flight to an upstream that answers after 1 s, `SIGTERM`, the config file is rewritten, three `SIGHUP` 100 ms apart → the client reads `200` and `slow ok`, the exit code is `0`, the exit comes at least 500 ms after the first signal, and no reload line follows the `Shutdown signal received` line
   - the shutdown tests of `tests/startup.rs` pass without a change
10. The README SHALL hold a section "Reloading the config" that says `SIGHUP` makes one reload attempt; what an attempt reads, the secret and key files included; that new requests use the new config while requests in flight end on the old one and no connection is closed; that a file that does not load changes nothing, with the two log lines and their fields; which settings are startup settings and need a restart, the TLS files among them; that `SIGHUP` during a shutdown does nothing; that there is no `SIGHUP` on Windows; and that whoever can write the config file or a secret file changes the routing and the secrets of the running gateway, so both must be writable by the operator only. The section "Secrets" SHALL say a variable or a file is read at startup and at each reload instead of "read once". The upgrade note SHALL say that `SIGHUP` no longer ends the gateway: a supervisor that used it to stop the gateway must send `SIGTERM`, and a gateway started from a terminal keeps running when the terminal closes
    - a test beside the README tests of `src/parser.rs` asserts that the README holds `Reloading the config`, `SIGHUP`, `Config reloaded` and `Config reload failed; the running config is kept`, and no longer holds `read once, when the gateway starts`

### S2: A reload keeps what did not change, and leaves nothing behind (P1)

An operator reloads as often as they like: clients keep their rate limits, tripped breakers stay tripped, and memory, connections and metric series do not grow.

**Acceptance Criteria**

11. WHEN a reload succeeds THEN an endpoint of the new config SHALL keep its runtime state, which is its upstream client with its open connections, its concurrency slots, its rate limit buckets, the breaker state of each target, its rotation position and its retry budget, when the old config holds an endpoint with the same `path` and with an equal target list, `timeouts`, `max_concurrent_requests`, `rate_limit`, `circuit_breaker` and `retries`; a change to `strip_prefix`, `methods`, `auth` or `cors`, to another endpoint, to the order of the endpoints or to `max_body_bytes` SHALL NOT reset it, and `base` with one URL equals `targets` with that one URL
    - `rate_limit` of 1 request per 60 s: one request gets `200`; a reload with the same file → the next request of that client gets `429`; a reload that only adds `methods` → still `429`
    - `circuit_breaker` with `failures` `1` and `open_ms` `60000` on a closed port: one request opens it; a reload with the same file → the next request gets `503` and the log holds no second `Circuit breaker opened` line
    - `max_concurrent_requests` `1` and the gated upstream holding one request: a reload with the same file → a second request gets `503`; after the gate opens a third gets `200`
    - `targets` A and B: one request goes to A; a reload; the next goes to B
    - the counting upstream counts accepted connections: one request, a reload with the same file, one request → one connection
    - a retry budget emptied by failed attempts; a reload → the next failed attempt is not retried
    - two endpoints written in the other order in the new file → both keep their state; `"base": "<url>"` rewritten as `"targets": ["<url>"]` → state kept
12. WHEN a reload succeeds THEN an endpoint whose target list, `timeouts`, `max_concurrent_requests`, `rate_limit`, `circuit_breaker` or `retries` changed, and an endpoint whose `path` the old config did not hold, SHALL start with fresh runtime state: full rate limit buckets, every target closed, the rotation at the first target, a full retry budget, every slot free and a new upstream client; the requests in flight on the replaced state SHALL end on it and SHALL NOT take a fresh slot
    - `rate_limit` changed from 1 to 2 requests per 60 s after the client used its one → the next two requests get `200` and the third `429`
    - `max_concurrent_requests` changed from `1` to `2` while the gated upstream holds one request → two more requests are admitted and a fourth gets `503`; the README names this bound, the old requests in flight plus the new limit
    - an open breaker; a reload that changes `open_ms` → the next request is sent to the target
    - `connect_ms` changed: a request before and one after → the counting upstream counts two connections, and it sees the first one closed by the gateway within 2 s of the reload
    - an endpoint removed by one reload and added again by the next → fresh state
    - the order of `targets` changed → fresh state, and the first request goes to the target now listed first
13. WHEN a reload succeeds THEN the gateway SHALL keep the global concurrency slots in use when the global `max_concurrent_requests` is equal in both configs, and SHALL start with all global slots free when it changed, was added or was removed
    - global limit `1`, the gated upstream holds one request; a reload with the same file → a second request gets `503`
    - a reload that changes the limit to `2` → two more requests are admitted and the next gets `503`; a reload that removes the limit → no request gets `503` for the global limit
14. WHEN a reload succeeds THEN the metrics SHALL keep every series whose `endpoint` label is a path the new config holds, with its value; SHALL hold `rapig_http_requests_in_flight` with `0` for each path that is new; SHALL hold no series, in any of the four families, whose `endpoint` label is a path the new config does not hold; SHALL keep the `unmatched` series; and a request or an upstream attempt that ends for a path that is no longer configured SHALL NOT be observed
    - `/a` answered two requests; a reload with the same file; one more request → `rapig_http_requests_total{endpoint="/a",status="200"} 3`
    - a reload adds `/b` → `rapig_http_requests_in_flight{endpoint="/b"} 0` before any request
    - `/old` answered `200` and `502` and had an upstream error; a reload removes `/old` → the metrics hold no line with `endpoint="/old"`, and `rapig_http_requests_total{endpoint="unmatched",...}` is unchanged
    - the gated upstream holds a request on `/old`; a reload removes `/old`; the gate opens and the request gets `200` → the metrics still hold no line with `endpoint="/old"`; the same for a held request that ends with an upstream error
    - 100 reloads, each with one endpoint `/p<n>` and one request to it → the metrics hold lines for `/p99` and `unmatched` only
    - `/old` removed and added again later → its counters start at `1` with the first request
15. WHEN the last request that started before a reload has ended THEN the gateway SHALL hold nothing of the replaced state: its memory is freed, the idle connections of a replaced upstream client are closed, and no task was started for the reload
    - in process: 200 reloads that alternate two configs differing in `connect_ms`, with one proxied request between each; the test keeps a weak reference to each state it saw → within 2 s every weak reference but the one to the current state is dead, and `Handle::current().metrics().num_alive_tasks()` is what it was before the 200 reloads
    - the gated upstream holds a request across a reload → the weak reference to its state is alive; the gate opens and the body is read → dead within 2 s
    - through the binary: 100 `SIGHUP` with the file alternating between two valid forms, one request after each tenth → the number of entries in `/proc/<pid>/fd` after the last reload and 2 s of quiet is at most 4 above the number before the first, `socket_count` is unchanged, and `GET /healthz` gets `200`
16. The README section "Reloading the config" SHALL say what the runtime state of an endpoint is, the one rule that keeps it and the settings that reset it, that `strip_prefix`, `methods`, `auth` and `cors` never reset it, the rule for the global limit, that requests in flight on replaced state are not counted against the new limit, so for as long as they run an endpoint can hold its old requests plus its new limit, and that the metric series of a removed endpoint disappear at the reload and a request still running for it is not counted
    - the README test of criterion 10 also asserts `runtime state`

### S3: A changed file is loaded by itself (P1)

An operator who replaces the config file, or whose orchestrator swaps a mounted config or secret, gets the new config within seconds and sends no signal.

**Acceptance Criteria**

17. WHILE the gateway runs, every 2 seconds it SHALL read the config file and every secret and key file that file names, and WHEN that reading differs from the reading of the last load attempt, which is the startup read or the last reload attempt, and equals the reading of the poll before it THEN the gateway SHALL make one reload attempt with `"gateway.reload_trigger":"file change"`, under the rules of criteria 1 to 7; a reading is the bytes of each file, or the fact that it could not be read
    - the poll step as a unit, with readings named by letters and `A` as the reading of the last attempt: `A`, `A` → no attempt; `B` → no attempt; `B`, `B` → one attempt at the second `B`, and a third `B` → none; `B`, `C`, `C` → one attempt, at the second `C`, with `C`; `B`, `A` → no attempt; `B`, `B` whose attempt fails, then `B` → no second attempt, then `C`, `C` → one attempt
    - through the binary: the config file is rewritten in place with other routes → within 10 s exactly one `Config reloaded` line with `"gateway.reload_trigger":"file change"`, the new routes answer, and no further reload line follows in the next 5 s
    - a new file is written beside the config and renamed over it → the same
    - the config path is a symlink `config.json -> ..data/config.json` with `..data -> ..v1`, and a new symlink to `..v2` is renamed over `..data`, as a Kubernetes ConfigMap update does → the same
    - an in-place rewrite that changes `/a` into `/b` and nothing else, so the length is the same → the same
    - a rewrite made at once after the `Gateway listening on` line → loaded: the startup read is the first reading
    - the modification time of the file is changed and its bytes are not → no reload line within 6 s
    - the production interval is the constant `2` seconds, and no flag, variable or config field changes it or turns the poll off
18. IF the bytes on disk do not load THEN the gateway SHALL write the `Config reload failed; the running config is kept` line once for those bytes and SHALL NOT attempt the same bytes again from the poll; a file that is caught while it is being written SHALL NOT be attempted at all
    - through the binary: the first half of a new valid config is written, and 300 ms later the whole → exactly one `Config reloaded` line and no `Config reload failed` line within 10 s
    - the file is rewritten as `not json` and left so → exactly one `Config reload failed` line with `"gateway.reload_trigger":"file change"` within 10 s and none in the 6 s after it, and requests are answered by the old config; then the file is rewritten in a valid form → `Config reloaded` within 10 s
    - the file is removed and written again 300 ms later with the same bytes → no reload line
19. The poll SHALL treat the secret and key files as part of what it reads: a change to the bytes of an `expected_value_file` or a `key_file` that the config on disk names SHALL lead to a reload attempt although the config file did not change; a file that only an older config named, a variable, and the TLS files SHALL NOT
    - through the binary: `expected_value_file` holds `first`; the secret file is rewritten to `second` and the config file is not touched → within 10 s `Config reloaded` with `file change`; then `second` gets `200` and `first` gets `401`
    - the secret file is removed → within 10 s one `Config reload failed` line that names the field and the path, `first` still gets `200`, and no second line in the next 6 s; the file is written again with `second` → `Config reloaded`
    - a JWT `key_file` replaced by another public key → a reload, and a token for the first key gets `401`
    - the config is changed to name another secret file and loaded; the first secret file is then rewritten → no reload line within 6 s
    - with the TLS settings: the certificate file is rewritten → no reload line within 6 s
20. WHEN `SIGHUP` arrives THEN the gateway SHALL make its attempt at once with the bytes on disk at that moment, without waiting for a second equal reading, and the poll SHALL NOT attempt those same bytes again
    - through the binary: the file is rewritten in a valid form and `SIGHUP` is sent at once → exactly one `Config reloaded` line within 6 s, with `"gateway.reload_trigger":"SIGHUP"`
    - the file is rewritten as `not json` and `SIGHUP` is sent at once → exactly one `Config reload failed` line within 6 s; a second `SIGHUP` → a second line, because a signal always attempts
21. The poll and the reload SHALL NOT delay a request: files are read off the async worker threads, a path that is not a regular file is refused before it is opened (AD-013), and the poll ends at the shutdown signal
    - through the binary, on Unix: the config file is replaced by a named pipe that nobody writes to → within 10 s one `Config reload failed` line whose `error` says it is not a regular file; during those 10 s every `GET /healthz`, one each 200 ms, is answered within 1 s; `SIGTERM` → exit code `0` within 2 s
    - the same with the `expected_value_file` replaced by a named pipe
    - through the binary: `SIGTERM` with a request in flight for 5 s, and the config file rewritten 500 ms after the signal → no reload line (with criterion 9)
22. The README section "Reloading the config" SHALL say that the gateway also reloads by itself when the bytes of the config file or of a secret or key file it names change; that it looks every 2 seconds and loads a change once two looks in a row read the same bytes, so a change is live 2 to 4 seconds after the last write; that this makes a replace by rename, a Kubernetes ConfigMap or Secret update and an edit in place all work; that a file that does not load is reported once and not tried again until its bytes change or `SIGHUP` arrives; that `SIGHUP` loads at once, so it must not be sent while a file is being written; that the TLS files and variables are not watched; and that the watch is always on, so a config must be edited in a copy and moved into place when a half-made edit that happens to be valid must not go live
    - the README test of criterion 10 also asserts `file change` and `2 seconds`

### S4: The gateway runs from a small image as a user that is not root (P1)

An operator builds the image with one command, mounts a config and runs the gateway with no root user and no shell inside.

**Acceptance Criteria**

23. The repository SHALL hold a `Dockerfile` with the content of Landing door 4: two stages; each `FROM` names its image by tag and by `@sha256:` with 64 hexadecimal characters; the first stage is `rust:1.92.0-bookworm` and runs `cargo build --release --locked`; the last stage is `gcr.io/distroless/cc-debian12:nonroot`, copies only `/usr/local/bin/rapig` from the first, sets `ENV RAPIG_CONFIG=/etc/rapig/config.json`, `USER 65532:65532`, `EXPOSE 3000`, `STOPSIGNAL SIGTERM` and `ENTRYPOINT ["/usr/local/bin/rapig"]` in exec form; and the file holds no `CMD`, no `HEALTHCHECK`, no `SHELL`, no `ADD`, no `:latest`, no `config.json` and no line that starts with `#`
    - a structure test asserts each of these on the text of the file: exactly two lines start with `FROM `, both match `@sha256:[0-9a-f]{64}`, the last `USER` line is `USER 65532:65532`, the `ENTRYPOINT` line is a JSON array, and each forbidden word is absent
24. The repository SHALL hold a `.dockerignore` that lets only `Cargo.toml`, `Cargo.lock` and `src/` into the build context: its lines are `*`, `!Cargo.toml`, `!Cargo.lock` and `!src/`
    - a structure test asserts the four lines and no other
25. WHEN a developer runs `scripts/check-container.sh` on a machine with Docker and `curl` THEN the script SHALL build the image from the repository, exit with code `0` only when every check below passed, and remove the container, the image tag and its temporary directory on every exit: the image user is `65532:65532`; `--version` prints `rapig` and the `version` of `Cargo.toml`; starting the image with `/bin/sh` as entry point fails; with a config directory mounted read-only at `/etc/rapig`, `--read-only`, `--cap-drop ALL` and `--security-opt no-new-privileges`, `GET /healthz` on the published port gets `200` within 5 s and the process runs as UID `65532`; `docker kill --signal HUP` leads to a `Config reloaded` line within 5 s; and `docker stop` ends within 5 s with the exit code `0`
    - the builder runs the script before the slice commit and it prints `container check passed`; the planner's draft of it passed every check but the reload check on 2026-12-13, before S1 existed
    - the script is not run by `cargo test`; a structure test asserts that the file exists, starts with `#!/usr/bin/env bash`, holds `set -euo pipefail` and holds no other line that starts with `#`
26. The README SHALL hold a section "Running in a container" with the build command, a run command that mounts the config read-only at `/etc/rapig/config.json` and publishes port `3000`, and that says: the image holds the gateway, its libraries and CA certificates, and no shell; the gateway runs as UID and GID `65532`, so the config, the secret files and the TLS files must be readable by that user, and a port below `1024` cannot be bound; `RAPIG_CONFIG` is set to `/etc/rapig/config.json` and every other setting is a flag after the image name or a variable; mount the directory and not the single file when the file will be replaced, so a reload sees the new file; the image has no health check command, and the orchestrator probes `/healthz` and `/readyz` over HTTP, with a Kubernetes probe example; `docker stop` waits 10 seconds by default, which is shorter than the default shutdown timeout of 25, so give `--time 30` or lower `--shutdown-timeout`; `docker kill --signal HUP` reloads; the image also runs with a read-only root file system and without capabilities; and how to run `scripts/check-container.sh`
    - a test beside the README tests asserts that the README holds `Running in a container`, `65532`, `/etc/rapig/config.json`, `docker build` and `scripts/check-container.sh`

### S5: CI checks every push to `development` and the dependencies (P1)

A maintainer sees the checks run on `development` itself, and a pull request waits while the lock file holds a crate with a known vulnerability.

**Acceptance Criteria**

27. The workflow `.github/workflows/ci.yml` SHALL run for a pull request to `development` and for a push to `development`, and for nothing else
    - a structure test: the keys of `on` are exactly `pull_request` and `push`; `on.pull_request.branches` and `on.push.branches` are each the list of one string `development`; `on.push` holds no `tags`
28. The workflow SHALL give its token `contents: read` and nothing else, except in the `auto-merge` job, which SHALL hold `contents: write` and `pull-requests: write`, SHALL need both `ci` and `audit`, SHALL run only when `github.event_name == 'pull_request' && github.event.pull_request.base.ref == 'development'`, and SHALL keep its one step as it is today
    - a structure test: the top `permissions` is the map of `contents` to `read`; the jobs `ci` and `audit` hold no `permissions` key; `jobs.auto-merge.permissions` is exactly the two write entries; `jobs.auto-merge.needs` is the list `ci`, `audit`; `jobs.auto-merge.if` equals that expression; the step runs `gh pr merge --auto --squash "$PR_URL"` with the `env` entries `PR_URL` and `GH_TOKEN` it has at `a622974`
29. The workflow SHALL hold a job `audit` that checks out the repository, installs `cargo-audit` with `cargo install cargo-audit --locked --version 0.23.0` and runs `cargo audit`, with no `--ignore`, no `--deny` and no `continue-on-error`, so the job fails when the lock file holds a crate with a known vulnerability and passes when only warnings are left; and the repository SHALL hold no file that makes the audit ignore an advisory
    - a structure test: the `run` values of the job, in order, are those two commands; no step and no job of the file holds `continue-on-error`; `.cargo/audit.toml` and `audit.toml` do not exist
    - what a new advisory does: from the day it is published the `audit` job fails on every pull request and every push, whatever they change, and no pull request is merged by itself until the crate is updated on `development`; the README says so (criterion 33)
30. The six steps of the `ci` job SHALL stay as they are at `a622974`, and every `uses` in `.github/workflows/` SHALL be one of `actions/checkout@v4`, `dtolnay/rust-toolchain@stable` and `Swatinem/rust-cache@v2`
    - a structure test compares the names, `uses`, `with` and `run` values of the `ci` steps with the six of today, and collects every `uses` value of every workflow file in the directory
31. The file `Cargo.lock` SHALL hold no crate version for which `cargo audit` 0.23.0 reports a vulnerability or a warning on the day of the slice commit, reached by updating only the crates that need it, and SHALL keep `hyper` at `1.10.1`
    - the builder runs, in this order, `cargo +1.92.0 update -p h2 -p quinn-proto -p quinn-udp -p rustls -p rustls-webpki -p serde_json -p url -p webpki-root-certs`, `cargo +1.92.0 update --recursive rustls rustls-webpki url` and `cargo +1.92.0 update -p tokio -p chacha20`, then `cargo audit`, which exits `0` and prints no advisory; when the advisory database has moved since 2026-12-13, the builder updates only the further crates it names, never `hyper`, and never with a plain `cargo update`; an advisory that can only be closed by moving `hyper` stops the slice and is a question for the user
    - a structure test asserts that `Cargo.lock` holds `name = "hyper"` followed by `version = "1.10.1"`
    - `test_ambiguous_framing_gets_400_without_an_upstream_call` passes, and so does every other test
    - `Cargo.toml` changes only by the `[dev-dependencies]` section of criterion 32
32. Each file in `.github/workflows/` SHALL be one valid YAML document without a duplicate key, SHALL hold no line that starts with `#` after optional spaces, and SHALL pass `actionlint` 1.7.12; `scripts/check-workflows.sh` SHALL run `actionlint` on the directory, using the `actionlint` on the path or, when there is none, the image `rhysd/actionlint:1.7.12`, and exit with its code
    - a structure test parses every workflow file of the directory with `yaml-rust2` (`[dev-dependencies]`, `yaml-rust2 = { version = "0.13.2", default-features = false }`) and gets exactly one document each
    - the builder runs `scripts/check-workflows.sh` before the slice commit and it exits `0`; the script is not run by `cargo test`, and the structure test of criterion 25 covers its first lines too
33. The README SHALL hold a section "Development" that names the three check commands; says CI runs them for every pull request to `development` and every push to it; says the `audit` job runs `cargo audit` against the RustSec advisory database, fails on a known vulnerability and only prints warnings such as a yanked or unmaintained crate; says that a new advisory therefore fails the job on every pull request from the day it is published and that no pull request is merged by itself until the crate is updated; says to update one crate at a time with `cargo update -p <crate>` and run the tests, and never a plain `cargo update`, because `hyper` 1.13 lets a request with both `Content-Length` and `Transfer-Encoding` through and is held at `1.10.1` until the check is rebuilt for it; and names `scripts/check-workflows.sh`
    - a test beside the README tests asserts that the README holds `## Development`, `cargo audit`, `cargo update -p` and `scripts/check-workflows.sh`

### S6: A version tag publishes a binary and an image (P1)

A maintainer pushes a tag and gets a GitHub release with a checked binary archive and an image in the registry, and nothing else can start that.

**Acceptance Criteria**

34. The release workflow of Landing door 6 SHALL run only for a pushed tag whose name starts with `v`: its `on` holds only `push`, which holds only `tags` with the one pattern `v*`, and each of its jobs SHALL carry `if: github.ref_type == 'tag'`
    - a structure test: the keys of `on` are exactly `push`; the keys of `on.push` are exactly `tags`; the list is the one string `v*`; the file holds no `workflow_dispatch`, `pull_request`, `schedule` or `branches`; every job has that `if`
35. The workflow SHALL give its token nothing by default and each job only what it uses: the top `permissions` is the empty map, `verify` holds `contents: read`, and `publish` holds `contents: write` and `packages: write`; and the workflow SHALL run one release of a tag at a time without cancelling one that runs
    - a structure test asserts the three permission maps exactly, that the file holds no `id-token`, no `secrets.` and no `pull-requests`, and that `concurrency.group` is `release-${{ github.ref }}` with `cancel-in-progress` `false`
36. The job `verify` SHALL stop the release, before anything is built or published, IF the tag differs from `v` followed by the `version` of `Cargo.toml`, IF the tagged commit is on neither `origin/development` nor `origin/main`, IF a release of the tag exists already, IF `cargo test --locked` fails or IF `cargo audit` fails; and `publish` SHALL need `verify`
    - a structure test: `verify` checks out with `fetch-depth` `0`; its `run` values hold, in this order, `test "$GITHUB_REF_NAME" = "v$version"`, `git branch -r --contains "$GITHUB_SHA"` with `grep -qxE 'origin/(development|main)'`, `gh release view "$GITHUB_REF_NAME"`, `cargo test --locked`, `cargo install cargo-audit --locked --version 0.23.0` and `cargo audit`; `jobs.publish.needs` is `verify`
    - run by hand as on 2026-12-13: with `version = "0.1.0"`, the tag `v0.1.0` passes and `v0.0.1` fails; in a throwaway repository a commit on `origin/development` passes and a commit only on `origin/feat/x` fails
37. The job `publish` SHALL, in this order, build the image from the `Dockerfile` of the repository as `ghcr.io/<owner>/<repository>` in lowercase with the version without `v` as its only tag and with the labels `org.opencontainers.image.source`, `org.opencontainers.image.revision` and `org.opencontainers.image.version`; copy `/usr/local/bin/rapig` out of that image; pack it with `README.md` in a directory `rapig-<tag>-x86_64-unknown-linux-gnu` into `rapig-<tag>-x86_64-unknown-linux-gnu.tar.gz`; write `SHA256SUMS` for the archive; stop IF the copied binary does not print `rapig <version>`; push the image; and last create the GitHub release of the tag with `--verify-tag`, the tag as title, generated notes and the two files
    - a structure test: the `run` values of the job hold `docker build`, the three labels, `${GITHUB_REPOSITORY,,}`, `${GITHUB_REF_NAME#v}`, `docker create`, `docker cp`, `sha256sum`, `docker push` and `gh release create "$GITHUB_REF_NAME"` with `--verify-tag` and `--generate-notes`; `docker push` comes after the `--version` check and before `gh release create`; the file holds neither `latest` nor `--platform`
    - run by hand as on 2026-12-13 with `GITHUB_REPOSITORY=Owner/Rapig` and `GITHUB_REF_NAME=v0.1.0`, every command but `docker push` and `gh release create`: the image is `ghcr.io/owner/rapig:0.1.0`, `sha256sum -c SHA256SUMS` passes, and the archive holds `rapig` and `README.md`
38. The workflow SHALL use no action beyond the three of criterion 30 and no secret but its own token, and SHALL pass the checks of criterion 32
    - the structure tests of criteria 30 and 32 cover the new file because they read every file of the directory; `GH_TOKEN` is `${{ github.token }}` wherever it is set
    - the builder runs `scripts/check-workflows.sh` before the slice commit and it exits `0`
39. The README SHALL hold a section "Releases" that says no release exists yet and the first one, `v0.0.1`, comes after Milestone 6; how one is made: set `version` in `Cargo.toml`, merge to `development`, tag that commit `v<version>` and push the tag; what the workflow refuses: a tag that differs from the crate version, a commit that is on neither `development` nor `main`, a tag that has a release, failing tests and a failing audit; what it publishes: the archive for `x86_64-unknown-linux-gnu`, which needs glibc 2.34 or newer and is the same binary as in the image, `SHA256SUMS` with the command to check it, and the image `ghcr.io/mbenencase/rapig:<version>` for `linux/amd64`; that there is no `latest` tag and no other platform yet; and that the workflow has not run on GitHub yet, so the first release is the first real test of the push to the registry, and a new package there starts private
    - a test beside the README tests asserts that the README holds `## Releases`, `SHA256SUMS`, `ghcr.io/mbenencase/rapig` and `x86_64-unknown-linux-gnu`

### S7: The documents and the decisions are current (P2)

A reader of the roadmap and the decisions log finds what the gateway and its repository now do.

**Acceptance Criteria**

40. The file `ROADMAP.md` SHALL show every Milestone 5 item ticked, and its Current State list SHALL name the container image with its base and its user, the reload on `SIGHUP` and on a file change with the rule for a file that does not load, the release workflow with what a tag publishes, and SHALL replace the line about CI with one that names pull requests and pushes to `development` and the `cargo audit` job
    - a test beside the roadmap test of `src/parser.rs` asserts that the current state holds `SIGHUP`, `Dockerfile`, `cargo audit` and `release`, and that the Milestone 5 section holds five `- [x]` and no `- [ ]`
41. The file `.specs/STATE.md` SHALL hold five new `active` rows dated the day they are written, and the row AD-013 SHALL read `superseded by AD-027`: AD-023, a reload is one attempt that reads the config file and the secret and key files it names, validates as at startup, builds the complete state and swaps it in one step, or changes nothing and writes one error line; a request keeps the state it started with; every startup setting, the TLS files included, needs a restart; one task makes every attempt, `SIGHUP` triggers one and does nothing during a shutdown; the runtime state of an endpoint is one unit that is kept when its `path`, target list, `timeouts`, `max_concurrent_requests`, `rate_limit`, `circuit_breaker` and `retries` are equal and starts fresh otherwise, and the metric series of a removed path are removed and not observed again; a setting or a piece of per-endpoint state added later says on which side of that rule it falls. AD-024, a file change is found by reading the bytes every 2 seconds and is loaded when two polls in a row agree, the same bytes are not attempted twice by the poll, the watch is always on and covers the secret and key files, and no file watching crate is used. AD-025, the image is the `Dockerfile` of Landing door 4: a glibc build in a Rust image pinned by digest, a distroless `cc` final stage pinned by digest, user `65532:65532`, exec form entry point, `SIGTERM`, `RAPIG_CONFIG=/etc/rapig/config.json`, no shell, no health check command, no config inside, and a `.dockerignore` that is an allow list. AD-026, CI runs for pull requests and pushes to `development` with a read token, `auto-merge` needs `ci` and `audit`, `cargo audit` fails on a vulnerability and has no ignore list, a dependency is updated one crate at a time with the tests run, `hyper` stays at `1.10.1` until the framing check of AD-015 is rebuilt for a newer one, workflow files use only the three actions named and are checked by structure tests and `actionlint`, no source, Dockerfile, workflow or script holds a comment line, and the release runs only for a tag that equals `v` plus the crate version on a commit of `development` or `main`, once per tag, takes the binary out of the image it publishes, and pushes the version tag only. AD-027, AD-013 word for word except that a variable and a file are read at startup and at every reload
    - a test beside the roadmap test asserts that the rows AD-023 to AD-027 are `active` and that AD-013 is `superseded by AD-027`
42. The commands `cargo +1.92.0 fmt --all -- --check`, `cargo +1.92.0 clippy --all-targets --all-features -- -D warnings` and `cargo +1.92.0 test` SHALL pass at every slice commit; `grep -rnE '^\s*//' src tests` SHALL print nothing, and every new source file SHALL be in the list of the comment test of `src/parser.rs`; `git diff a622974 -- Cargo.toml` SHALL show exactly one addition, the `[dev-dependencies]` section with `yaml-rust2`; `Cargo.lock` SHALL hold no `notify` and no `arc-swap`; and no test SHALL need Docker or the network

## Out of scope

| Excluded | Why |
| --- | --- |
| Reloading the TLS certificate and key, or any other startup setting, without a restart | AD-018 makes them startup settings and the roadmap line says "the config"; certificate rotation without a restart is a feature of its own |
| A route, a flag or a file that triggers or reports a reload; a metric for reloads | an admin API is out of scope for `v0.0.1` in `ROADMAP.md`, and the roadmap line names the signal and the file; the two log lines report the outcome |
| A setting for the poll interval, or one that turns the watch off | knobs the roadmap line does not name, see Q5 |
| `SIGHUP` on Windows | the platform has no such signal; the file change works there |
| Keeping part of the runtime state of an endpoint whose settings changed, or counting requests in flight against a changed limit | see Landing door 2 and Q2; the bound is named in the README |
| A health check command in the image, or a flag of the binary that probes itself | see Q10; the orchestrator probes `/healthz` over HTTP |
| An image or a binary for `aarch64`, a `musl` binary, Windows or macOS binaries | nothing on the build machine can build and run them, see Q15; a later row in the workflow adds one |
| The `latest` image tag, image signing, a software bill of materials, build provenance | none is named by the roadmap line; each needs a decision of its own |
| License, ban and source checks of dependencies | `cargo deny` territory, see Q11 |
| A scheduled audit run, or an issue opened by the audit | the job runs on every pull request and every push; a schedule is one more trigger nobody asked for |
| Making the framing check work on `hyper` 1.13 | a change to the request path that needs its own plan; `hyper` is held and the README and AD-026 say why. The builder reports it so an issue can be opened, as `AGENTS.md` asks |
| Changing the crate version to `0.0.1` | see Q17; it is set when the release is made, after Milestone 6 |
| Pushing a branch, a tag or an image, creating `main`, or branch and tag protection rules | nothing in this work is pushed; repository settings are not files of the repository |
| Running `actionlint` or the container check in CI | each needs a tool or an image fetched in the job; they stay manual scripts for now |
| Splitting `src/main.rs` into modules | as in Milestones 3 and 4; new code may go into new modules |

## Assumptions

| Assumption | Chosen default | Rationale | Confirmed? |
| --- | --- | --- | --- |
| What a reload swaps | the whole config, with the secret and key files read again, in one step; every startup setting needs a restart | one state per request is what keeps a request consistent, and startup settings are bound sockets and a logger | y |
| Runtime state at a reload | kept as one unit per endpoint when its path, targets, timeouts, limits, breaker and retry settings are equal; fresh otherwise; global slots kept when the global limit is equal | a reload must not hand out fresh limits, and one rule is what can be documented and tested | y |
| Metric series of a removed endpoint | removed at the reload, and a late request for it is not observed | a long-running gateway must not collect the series of every path it ever had | y |
| How a file change is found | a poll of the bytes every 2 seconds, loaded when two polls agree, no new dependency | metadata does not show every change, and a watcher crate adds 9 packages and still needs a debounce | y |
| Whether the watch can be turned off | always on, no setting | the roadmap line names the behavior and no knob | y |
| Secret and key files | watched with the config; TLS files and variables are not | a rotated secret must not stay accepted until someone sends a signal | y |
| Reload outcome | one `INFO` or one `ERROR` line per attempt, the running config kept on failure, the same bytes not retried by the poll | an operator reads the cause where every other gateway log is | y |
| `SIGHUP` | reloads; does nothing during a shutdown; no longer ends the gateway | the signal operators and container runtimes use for a reload | y |
| The image | a glibc build on `distroless/cc-debian12:nonroot`, both images pinned by digest, UID `65532`, no shell | the artifact that ships is built for the C library the tests run on, with CA certificates and a user in place | y |
| Health check in the image | none; the orchestrator probes `/healthz` | the image holds no program that could make the request, and a flag would be a new setting | y |
| The audit tool | `cargo audit` 0.23.0, vulnerabilities fail, warnings print | it needs no config and no license decision | y |
| What a new advisory does to pull requests | the `audit` job fails everywhere and `auto-merge` waits for it | the safer of the two: nothing merges by itself with a known vulnerability | y |
| How the lock file gets clean | the three targeted update commands, `hyper` held at `1.10.1` | a plain update removes the framing check, as the probe showed | y |
| How workflow files are checked | structure tests with `yaml-rust2` as a development dependency, plus `actionlint` by script | a workflow cannot run locally, and a parser is what makes the tests assert values instead of text | y |
| Release targets | `x86_64-unknown-linux-gnu` and `linux/amd64`, the binary taken out of the image | the one target that was built and run here; one build for both artifacts | y |
| Release guards | tag equals crate version, commit on `development` or `main`, once per tag, tests and audit first, version tag only | a release cannot be taken back once someone pulled it | y |
| Crate version | stays `0.1.0` until the release is made | the release is Milestone 6 work | y |
| Actions | only the three already used, by major tag; `docker` and `gh` do the rest | the repository pins by major tag today, and each new action is a third party with the token | y |
| Must never list | the twenty-two rows above | drawn from the five roadmap items, the orchestrating request and AD-001 to AD-022 | y |
| Dependencies and delivery | no new dependency of the gateway, one development dependency; `src/main.rs` not split; this branch, `feat/milestone-5-operations`, stacked on Milestone 4; one commit per slice; README updated in each slice; five decisions, AD-013 superseded by AD-027; nothing pushed | the slices share `run` and the state; the decisions later milestones must follow are written when the code exists | y |

**Open questions:** none - all resolved or logged above.

## Answers

The user was not available for questions during planning. Their standing instruction is quoted on each line, and each question records the recommended option, which that instruction selects.

- Q1 what a reload swaps. Options: A, the whole config with the secret and key files read again, in one step, while the listen address, the TLS files, the metrics address, the OTLP endpoint, the log level, the shutdown timeout and the config path stay startup settings (recommended); B, also the TLS certificate and key. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 1, 2, 3, 6, 7 / Assumptions / Out of scope / AD-023, AD-027
- Q2 what happens to the runtime state of an endpoint. Options: A, kept as one unit when its path, target list, timeouts, concurrency limit, rate limit, breaker and retry settings are equal, fresh otherwise, global slots kept when the global limit is equal (recommended); B, everything fresh at every reload, which hands out fresh limits each time; C, each piece kept by its own setting. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 11, 12, 13, 15, 16 / Assumptions / AD-023
- Q3 what happens to the metric series of an endpoint that a reload removes. Options: A, they are removed, and a request still in flight for it is not observed (recommended); B, they stay until a restart. Reply: "Start working on it and follow all the recommended." - option A taken - criterion 14 / Assumptions / AD-023
- Q4 how a file change is found. Options: A, a poll that reads the bytes every 2 seconds and loads a change when two polls agree, with no new dependency (recommended); B, the `notify` crate, 9 packages; C, a poll of the file metadata, which misses some rewrites. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 17, 18, 21, 42 / Assumptions / AD-024
- Q5 whether the file watch can be turned off. Options: A, always on, no setting (recommended); B, on only with a new flag. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 17, 22 / Assumptions / Out of scope / AD-024
- Q6 whether secret and key files are watched. Options: A, yes, every `expected_value_file` and `key_file` the config on disk names, and not the TLS files (recommended, the safer one: a rotated secret stops being accepted by itself); B, only the config file, and a secret change needs `SIGHUP`. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 19, 22 / Assumptions / AD-024
- Q7 what a reload attempt reports. Options: A, one `INFO` line `Config reloaded` or one `ERROR` line `Config reload failed; the running config is kept` with the startup error text, the gateway goes on, and the poll does not try the same bytes again (recommended); B, exit on a failed reload. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 1, 4, 5, 18, 20 / Assumptions / AD-023
- Q8 what `SIGHUP` does at the edges. Options: A, it reloads at once, does nothing during a shutdown, never counts as the second signal, and no longer ends the gateway, with an upgrade note (recommended); B, a reload during the drain is allowed. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 8, 9, 10, 20 / Assumptions / AD-023
- Q9 which base the image has. Options: A, a glibc build in `rust:1.92.0-bookworm` copied into `gcr.io/distroless/cc-debian12:nonroot`, both pinned by digest, 36 MB (recommended); B, a static `musl` build on `scratch`, 12 MB, a C library no test here runs on; C, `debian:bookworm-slim`, with a shell. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 23, 24, 25, 26 / Assumptions / AD-025
- Q10 how the container is health checked without a shell. Options: A, no health check in the image, the orchestrator probes `/healthz` and `/readyz` over HTTP (recommended); B, a new flag that makes the binary probe itself, for a `HEALTHCHECK` line. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 23, 26 / Assumptions / Out of scope / AD-025
- Q11 which tool audits the dependencies. Options: A, `cargo audit` 0.23.0, which checks `Cargo.lock` against the RustSec advisories and needs no config (recommended); B, `cargo deny`, which also checks licenses, bans and sources, needs a config and a license list, and whose current version needs Rust 1.95. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 29, 33 / Assumptions / Out of scope / AD-026
- Q12 what a new advisory does to unrelated pull requests. Options: A, the `audit` job fails for a vulnerability on every pull request and push, and `auto-merge` needs it, so nothing is merged by itself until the crate is updated; warnings only print (recommended, the safer one); B, the job only reports and `auto-merge` needs `ci` alone. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 28, 29, 33 / Assumptions / AD-026
- Q13 how the 19 vulnerabilities in the lock file are closed. Options: A, three targeted update commands that leave `hyper` at `1.10.1` (recommended); B, a plain `cargo update` and a rebuilt framing check for `hyper` 1.13 in this milestone; C, an ignore list. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 31, 33 / Assumptions / Out of scope / AD-026
- Q14 how workflow files are checked without running them. Options: A, structure tests that parse them with `yaml-rust2`, a development dependency of 4 packages, plus `actionlint` 1.7.12 through a script run by hand (recommended); B, text comparison only, with no parser. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 27, 28, 30, 32, 34, 35, 42 / Assumptions / AD-026
- Q15 what a release builds. Options: A, one archive for `x86_64-unknown-linux-gnu` and one image for `linux/amd64`, with the binary taken out of the image (recommended: the one target built and run on this machine); B, `aarch64` as well; C, a static `musl` binary. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 37, 39 / Assumptions / Out of scope / AD-026
- Q16 what guards a release. Options: A, the tag must equal `v` plus the crate version, the commit must be on `development` or `main`, the tag must have no release, tests and audit run first, and only the version tag is pushed, never `latest` (recommended); B, any `v` tag on any commit, with `latest`. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 34, 36, 37 / Assumptions / AD-026
- Q17 the crate version. Options: A, it stays `0.1.0` and is set to `0.0.1` when the first release is made after Milestone 6 (recommended); B, set it to `0.0.1` now. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 36, 39 / Assumptions / Out of scope
- Q18 which actions the workflows use. Options: A, only `actions/checkout@v4`, `dtolnay/rust-toolchain@stable` and `Swatinem/rust-cache@v2`, pinned by major tag as today, with `docker` and `gh` for the image and the release (recommended); B, the Docker actions and a release action. Reply: "Start working on it and follow all the recommended." - option A taken - criteria 30, 35, 38 / Assumptions / AD-026
- Q19 what must never happen, with the twenty-two rows of Must never as the recommended list. Reply: "Start working on it and follow all the recommended." - that list taken - criteria 1, 2, 3, 4, 5, 7, 8, 9, 11, 14, 15, 18, 19, 21, 23, 24, 25, 28, 29, 30, 31, 34, 36, 37, 38 / Assumptions
- Q20 housekeeping. Options: A, no new dependency of the gateway and one development dependency, `src/main.rs` not split, this branch, one commit per slice, README updated in each slice, five decisions written to `.specs/STATE.md` with AD-013 superseded, nothing pushed (recommended). Reply: "Start working on it and follow all the recommended." - option A taken - criteria 10, 16, 22, 26, 33, 39, 40, 41, 42 / Assumptions

## Differences from the source

None - the product matches the source

## Sources

- `ROADMAP.md`, section "Milestone 5: Operations", the five unchecked items - binding - what this plan delivers
- `AGENTS.md` - binding - no code comments, Plain English, branch naming, `main` does not exist yet and `v0.0.1` comes after the battle test
- `.specs/STATE.md` AD-001 to AD-022 - binding - startup failure shape, settings precedence, strict config, order of checks, clients, targets, breaker, retries, secrets, the log rule, TLS, metrics and tracing
- The orchestrating request for this plan - binding - smallest design per roadmap line, no knob the roadmap does not name, what a reload must decide, the container rules, the CI and release rules, nothing pushed, third-party behavior verified, `cargo +1.92.0` for every cargo command, tests without Docker or the network
- `.github/workflows/ci.yml` at `a622974` - binding - the steps of `ci` and `auto-merge` that must keep working, and how the repository pins actions
- GitHub Actions workflow syntax, https://docs.github.com/en/actions/writing-workflows/workflow-syntax-for-github-actions - binding - triggers, filters and permissions
- RustSec advisory database through `cargo audit` 0.23.0, as fetched on 2026-12-13 - binding - the 19 advisories criterion 31 closes
