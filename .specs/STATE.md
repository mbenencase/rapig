# Project state

## Decisions

| ID | Decision | Rationale | Status | Date |
| --- | --- | --- | --- | --- |
| AD-001 | Every request carries one `x-request-id`: `app_router` keeps a single inbound value that is non-empty, visible ASCII and at most 128 bytes, and replaces anything else, two inbound values included, with a UUID v4. Logs write it as `trace_id`, and every layer added later sits inside the request ID layers so its responses carry the header | clients and upstreams bind to the header (plan `milestone-0-correctness`, Landing door 2); a layer outside the request ID layers would answer without an ID | active | 2026-12-13 |
| AD-002 | `proxy_handler` builds the upstream headers in a fixed order: drop hop-by-hop and `Connection`-nominated headers, then set `x-request-id`, then drop the client's `Forwarded`, `X-Real-IP` and `X-Forwarded-*` and set the gateway's own `X-Forwarded-For`, `X-Forwarded-Proto` and `X-Forwarded-Host`. A header the gateway adds later is set after the filter, and no client forwarding header is trusted until a trusted proxy list exists | a header set before the filter can be nominated away by `Connection`, and a trusted one lets a client spoof its address (plan `milestone-0-correctness`, criteria 7, 11, 12) | active | 2026-12-13 |
| AD-003 | A startup failure is one JSON `ERROR` log line through `tracing` that names what failed and the cause, and `main` returns `ExitCode::FAILURE` (exit code `1`). The startup path holds no `unwrap`, `expect` or panic | an operator reads a cause on the same stream and in the same shape as every other gateway log (plan `milestone-0-correctness`, Q5, criteria 15-18) | active | 2026-12-13 |
