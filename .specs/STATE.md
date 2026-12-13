# Project state

## Decisions

| ID | Decision | Rationale | Status | Date |
| --- | --- | --- | --- | --- |
| AD-001 | Every request carries one `x-request-id`: `app_router` keeps a single inbound value that is non-empty, visible ASCII and at most 128 bytes, and replaces anything else, two inbound values included, with a UUID v4. Logs write it as `trace_id`, and every layer added later sits inside the request ID layers so its responses carry the header | clients and upstreams bind to the header (plan `milestone-0-correctness`, Landing door 2); a layer outside the request ID layers would answer without an ID | active | 2026-12-13 |
