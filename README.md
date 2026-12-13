# RAPIG

![](https://img.shields.io/badge/Rust-000000?logo=rust&logoColor=white)

Rust API Gateway

![](./assets/RAPIG.png)

## Overview

The project's goal is to provide a production-ready API Gateway written in Rust similar to other tools available.

## Running

```sh
rapig --listen-addr 0.0.0.0:8080 --config /etc/rapig/config.json --log-level warn
```

Each startup setting is read from its flag, then from its environment variable, then from its default. A variable set to an empty string counts as not set.

| Setting | Flag | Variable | Default |
| --- | --- | --- | --- |
| Listen address | `--listen-addr <addr>` | `RAPIG_LISTEN_ADDR` | `0.0.0.0:3000` |
| Config file path | `--config <path>` | `RAPIG_CONFIG` | `./config.json` |
| Log level | `--log-level <level>` | `RAPIG_LOG_LEVEL` | `info` |

A flag takes its value as the next argument or after `=`, so `--config=/etc/rapig/config.json` works too. When a flag is given twice, the last one wins. The log level is one of `trace`, `debug`, `info`, `warn` or `error`, in any letter case.

`--help` prints the settings and `--version` prints the version. Both exit with code `0`.

A startup problem, such as an unknown flag, a config that does not load or a listen address that cannot be bound, is written as one JSON `ERROR` log line and the gateway exits with code `1`.

## Configuration

The config file is a JSON document. This example uses every field:

```json
{
    "max_body_bytes": 1048576,
    "endpoints": [
        {
            "base": "https://jsonplaceholder.typicode.com",
            "path": "/todos",
            "methods": ["GET", "HEAD"]
        },
        {
            "base": "https://jsonplaceholder.typicode.com/users",
            "path": "/secure-users",
            "strip_prefix": true,
            "auth": {
                "header_name": "my-auth-header",
                "expected_value": "let-me-in-123"
            }
        }
    ]
}
```

Top-level fields:

| Field | Type | Required | Default | What it does |
| --- | --- | --- | --- | --- |
| `endpoints` | list of endpoints | yes | none | The routes the gateway serves. A request goes to the endpoint with the longest `path` that matches the request path on segment boundaries. A request that matches no endpoint gets `404`. A request path that holds a `.` or `..` segment, also when written as `%2e`, gets `400`, so a request cannot leave the endpoint it matched. The list may be empty. |
| `max_body_bytes` | integer | no | `10485760` (10 MiB) | The largest request body the gateway forwards. A larger body gets `413`. |

Endpoint fields:

| Field | Type | Required | Default | What it does |
| --- | --- | --- | --- | --- |
| `base` | string | yes | none | The upstream URL the request is forwarded to. It must be an absolute `http` or `https` URL with a host and without a query string or a fragment. The request path is appended to it. |
| `path` | string | yes | none | The path prefix this endpoint serves. It must start with `/`, and two endpoints cannot hold the same `path`. |
| `strip_prefix` | boolean | no | `false` | When `true`, `path` is removed from the request path before it is appended to `base`. |
| `methods` | list of strings | no | every method is forwarded | The HTTP methods this endpoint accepts. Each value is one of `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `TRACE` or `CONNECT` in upper case, the list cannot be empty and no value may appear twice. A request with any other method gets `405` with an `Allow` header and does not reach the upstream. The method is checked before `auth`. |
| `auth` | object | no | no authentication | Requires a header on every request to this endpoint. A request without the right header gets `401`. |
| `auth.header_name` | string | yes, inside `auth` | none | The name of the request header that carries the secret. |
| `auth.expected_value` | string | yes, inside `auth` | none | The value the header must hold. |

The config is checked at startup. An unknown field, a `base` that is not a usable URL, a `path` without a leading `/`, a duplicate `path` or a bad `methods` list stops the gateway with one error log line that names every problem by its location, such as `endpoints[0].base`. The line never holds the value of `base` or of `auth.expected_value`.

### Upgrade note

The config is now strict. A config that holds `port` or any other field the gateway does not read no longer loads: the gateway names the field and exits. Remove `port` from every endpoint before you upgrade.

The same rule applies when you go back to an older version: an older binary does not load a config that uses a field added in a newer version, so roll the config back together with the binary.

## Roadmap

See [ROADMAP.md](./ROADMAP.md).
