use serde::Deserialize;

#[derive(Debug, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    pub header_name: String,
    pub expected_value: String,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub base: Option<String>,
    pub targets: Option<Vec<String>>,
    pub path: String,

    #[serde(default)]
    pub strip_prefix: bool,

    pub methods: Option<Vec<String>>,

    pub auth: Option<AuthConfig>,

    #[serde(default)]
    pub timeouts: Timeouts,

    pub max_concurrent_requests: Option<usize>,

    pub rate_limit: Option<RateLimit>,

    pub circuit_breaker: Option<CircuitBreaker>,

    pub retries: Option<Retries>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Retries {
    pub per_request: u64,
    pub budget_percent: u64,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CircuitBreaker {
    pub failures: u64,
    pub open_ms: u64,
}

impl Endpoint {
    pub fn targets(&self) -> &[String] {
        match (&self.targets, &self.base) {
            (Some(targets), _) => targets,
            (None, Some(base)) => std::slice::from_ref(base),
            (None, None) => &[],
        }
    }
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RateLimit {
    pub requests: u64,
    pub per_seconds: u64,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Timeouts {
    pub connect_ms: u64,
    pub response_ms: u64,
    pub total_ms: u64,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect_ms: 5000,
            response_ms: 30000,
            total_ms: 60000,
        }
    }
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub endpoints: Vec<Endpoint>,

    #[serde(default = "default_max_body_bytes")]
    pub max_body_bytes: usize,

    pub max_concurrent_requests: Option<usize>,
}

const METHODS: [&str; 9] = [
    "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "CONNECT",
];

const GATEWAY_PATHS: [&str; 2] = ["/healthz", "/readyz"];
const MAX_CONCURRENT_REQUESTS: usize = 1_000_000;
const MAX_RATE_LIMIT_REQUESTS: u64 = 1_000_000;
const MAX_RATE_LIMIT_PER_SECONDS: u64 = 86_400;
const MAX_BREAKER_FAILURES: u64 = 1000;
const MAX_BREAKER_OPEN_MS: u64 = 86_400_000;
const MAX_RETRIES_PER_REQUEST: u64 = 10;
const MAX_RETRY_BUDGET_PERCENT: u64 = 100;

fn concurrency_problem(limit: Option<usize>) -> Option<String> {
    limit
        .filter(|limit| !(1..=MAX_CONCURRENT_REQUESTS).contains(limit))
        .map(|_| format!("must be from 1 to {MAX_CONCURRENT_REQUESTS}"))
}

fn default_max_body_bytes() -> usize {
    10 * 1024 * 1024
}

fn describe_parse_error(error: serde_json::Error) -> String {
    let message = error.to_string();
    for kind in ["invalid type", "invalid value", "invalid length"] {
        if let Some(rest) = message.strip_prefix(kind) {
            return match rest.rfind(", expected ") {
                Some(expected) => format!("{kind}{}", &rest[expected..]),
                None => format!("{kind} at line {} column {}", error.line(), error.column()),
            };
        }
    }
    message
}

fn base_problem(base: &str) -> Option<String> {
    let url = match reqwest::Url::parse(base) {
        Ok(url) => url,
        Err(e) => return Some(format!("is not an absolute URL: {e}")),
    };
    if !matches!(url.scheme(), "http" | "https") {
        Some("must use the http or https scheme".to_string())
    } else if url.host_str().is_none_or(str::is_empty) {
        Some("must have a host".to_string())
    } else if url.query().is_some() {
        Some("must not hold a query string".to_string())
    } else if url.fragment().is_some() {
        Some("must not hold a fragment".to_string())
    } else {
        None
    }
}

fn targets_problems(index: usize, targets: &[String]) -> Vec<String> {
    if targets.is_empty() {
        return vec![format!("endpoints[{index}].targets must not be empty")];
    }
    let mut problems = Vec::new();
    for (position, target) in targets.iter().enumerate() {
        if let Some(cause) = base_problem(target) {
            problems.push(format!("endpoints[{index}].targets[{position}] {cause}"));
        }
        if let Some(earlier) = targets[..position].iter().position(|t| t == target) {
            problems.push(format!(
                "endpoints[{index}].targets[{earlier}] and endpoints[{index}].targets[{position}] are the same"
            ));
        }
    }
    problems
}

fn methods_problem(methods: &[String]) -> Option<String> {
    if methods.is_empty() {
        Some("must not be empty".to_string())
    } else if methods.iter().any(|m| !METHODS.contains(&m.as_str())) {
        Some(format!("must hold only {}", METHODS.join(", ")))
    } else if (1..methods.len()).any(|i| methods[..i].contains(&methods[i])) {
        Some("must not hold a method twice".to_string())
    } else {
        None
    }
}

fn validate(config: &Config) -> Result<(), String> {
    let mut problems = Vec::new();
    if let Some(cause) = concurrency_problem(config.max_concurrent_requests) {
        problems.push(format!("max_concurrent_requests {cause}"));
    }
    for (index, endpoint) in config.endpoints.iter().enumerate() {
        match (&endpoint.base, &endpoint.targets) {
            (Some(base), None) => {
                if let Some(cause) = base_problem(base) {
                    problems.push(format!("endpoints[{index}].base {cause}"));
                }
            }
            (None, Some(targets)) => problems.extend(targets_problems(index, targets)),
            _ => problems.push(format!(
                "endpoints[{index}] must hold exactly one of `base` and `targets`"
            )),
        }
        if !endpoint.path.starts_with('/') {
            problems.push(format!("endpoints[{index}].path must start with `/`"));
        }
        if GATEWAY_PATHS.contains(&endpoint.path.as_str()) {
            problems.push(format!(
                "endpoints[{index}].path is kept for the gateway's own health route"
            ));
        }
        if let Some(cause) = endpoint.methods.as_deref().and_then(methods_problem) {
            problems.push(format!("endpoints[{index}].methods {cause}"));
        }
        if let Some(cause) = concurrency_problem(endpoint.max_concurrent_requests) {
            problems.push(format!(
                "endpoints[{index}].max_concurrent_requests {cause}"
            ));
        }
        if let Some(rate_limit) = &endpoint.rate_limit {
            for (field, value, max) in [
                ("requests", rate_limit.requests, MAX_RATE_LIMIT_REQUESTS),
                (
                    "per_seconds",
                    rate_limit.per_seconds,
                    MAX_RATE_LIMIT_PER_SECONDS,
                ),
            ] {
                if !(1..=max).contains(&value) {
                    problems.push(format!(
                        "endpoints[{index}].rate_limit.{field} must be from 1 to {max}"
                    ));
                }
            }
        }
        if let Some(breaker) = &endpoint.circuit_breaker {
            for (field, value, max) in [
                ("failures", breaker.failures, MAX_BREAKER_FAILURES),
                ("open_ms", breaker.open_ms, MAX_BREAKER_OPEN_MS),
            ] {
                if !(1..=max).contains(&value) {
                    problems.push(format!(
                        "endpoints[{index}].circuit_breaker.{field} must be from 1 to {max}"
                    ));
                }
            }
        }
        if let Some(retries) = &endpoint.retries {
            for (field, value, max) in [
                ("per_request", retries.per_request, MAX_RETRIES_PER_REQUEST),
                (
                    "budget_percent",
                    retries.budget_percent,
                    MAX_RETRY_BUDGET_PERCENT,
                ),
            ] {
                if !(1..=max).contains(&value) {
                    problems.push(format!(
                        "endpoints[{index}].retries.{field} must be from 1 to {max}"
                    ));
                }
            }
        }
        let timeouts = &endpoint.timeouts;
        for (field, value) in [
            ("connect_ms", timeouts.connect_ms),
            ("response_ms", timeouts.response_ms),
            ("total_ms", timeouts.total_ms),
        ] {
            if value == 0 {
                problems.push(format!(
                    "endpoints[{index}].timeouts.{field} must be at least 1"
                ));
            }
        }
        let same_path = config.endpoints[..index]
            .iter()
            .position(|earlier| earlier.path == endpoint.path);
        if let Some(earlier) = same_path {
            problems.push(format!(
                "endpoints[{earlier}].path and endpoints[{index}].path are the same"
            ));
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

pub fn parse_config_from_str(json_str: &str) -> Result<Config, String> {
    let config = serde_json::from_str(json_str).map_err(describe_parse_error)?;
    validate(&config)?;
    Ok(config)
}

pub fn parse_config_from_file(file_path: &str) -> Result<Config, String> {
    let raw = std::fs::read_to_string(file_path).map_err(|e| e.to_string())?;
    parse_config_from_str(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_valid_config() {
        let raw_json = r#"
        {
            "endpoints": [
                { "base": "http://localhost:8000", "path": "/api/v1/users" },
                { "base": "http://localhost:8001", "path": "/api/v1/payments" }
            ]
        }
        "#;

        let config = parse_config_from_str(raw_json).expect("Failed to parse a valid JSON");

        assert_eq!(config.endpoints.len(), 2);
        assert_eq!(
            config.endpoints[0].base.as_deref(),
            Some("http://localhost:8000")
        );
        assert_eq!(config.endpoints[0].path, "/api/v1/users");
        assert_eq!(config.max_body_bytes, 10 * 1024 * 1024);
    }

    #[test]
    fn test_parse_missing_field() {
        let raw_json = r#"
        {
            "endpoints": [
                { "path": "/api/v1/users" }
            ]
        }
        "#;

        let result = parse_config_from_str(raw_json);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_rejects_port() {
        for port in ["443", "\"443\""] {
            let raw_json = format!(
                "{{ \"endpoints\": [\n{{ \"base\": \"https://host:8443\", \"path\": \"/todos\" }},\n{{ \"base\": \"https://host:8443\", \"path\": \"/users\", \"port\": {port} }}\n] }}"
            );

            let error = parse_config_from_str(&raw_json).expect_err("port must not load");

            assert!(error.contains("unknown field `port`"), "{error}");
            assert!(error.contains("line 3 column 55"), "{error}");
        }
    }

    #[test]
    fn test_unknown_fields_are_rejected_at_every_level() {
        let cases = [
            (
                "{ \"endpoints\": [\n{ \"base\": \"http://a\", \"path\": \"/a\",\n  \"strip_prefx\": true }\n] }",
                "unknown field `strip_prefx`",
                "line 3 column 15",
            ),
            (
                "{ \"endpoints\": [],\n\"max_body_byte\": 1 }",
                "unknown field `max_body_byte`",
                "line 2 column 15",
            ),
            (
                "{ \"endpoints\": [\n{ \"base\": \"http://a\", \"path\": \"/a\", \"auth\": {\n\"header_name\": \"x-key\", \"expected_value\": \"open\",\n\"header\": \"x\" } }\n] }",
                "unknown field `header`",
                "line 4 column 8",
            ),
        ];

        for (raw_json, field, position) in cases {
            let error = parse_config_from_str(raw_json).expect_err("the config must not load");

            assert!(error.contains(field), "{error}");
            assert!(error.contains(position), "{error}");
        }
    }

    #[test]
    fn test_repository_config_loads() {
        let config = parse_config_from_file(concat!(env!("CARGO_MANIFEST_DIR"), "/config.json"))
            .expect("the repository config.json must load");

        assert_eq!(config.endpoints.len(), 2);
    }

    fn problems_of(endpoints: &str) -> String {
        parse_config_from_str(&format!(r#"{{ "endpoints": [{endpoints}] }}"#))
            .expect_err("the config must not load")
    }

    #[test]
    fn test_base_must_be_an_http_url_with_a_host() {
        let rejected = [
            "localhost:8000",
            "ftp://host",
            "http://",
            "https://",
            "http://host?x=1",
            "http://host/users?",
            "http://host#top",
            "/users",
            "host",
            "",
        ];
        for base in rejected {
            let problems = problems_of(&format!(r#"{{ "base": "{base}", "path": "/a" }}"#));
            assert!(
                problems.starts_with("endpoints[0].base "),
                "{base}: {problems}"
            );
            assert!(problems.len() > "endpoints[0].base ".len(), "{problems}");
        }

        let accepted = [
            "http://host/users",
            "https://host:8443",
            "HTTP://host",
            "http://127.0.0.1:8000",
            "http://[::1]:8000/",
        ];
        for base in accepted {
            let raw = format!(r#"{{ "endpoints": [{{ "base": "{base}", "path": "/a" }}] }}"#);
            let config = parse_config_from_str(&raw).unwrap_or_else(|e| panic!("{base}: {e}"));
            assert_eq!(config.endpoints[0].base.as_deref(), Some(base));
        }
    }

    #[test]
    fn test_base_problem_names_the_endpoint_index() {
        let problems = problems_of(
            r#"{ "base": "http://host", "path": "/a" }, { "base": "ftp://host", "path": "/b" }"#,
        );

        assert!(problems.contains("endpoints[1].base"), "{problems}");
        assert!(!problems.contains("endpoints[0]"), "{problems}");
    }

    #[test]
    fn test_path_must_start_with_a_slash() {
        for path in ["todos", "", " /todos", "todos/"] {
            let problems = problems_of(&format!(
                r#"{{ "base": "http://a", "path": "/ok" }}, {{ "base": "http://a", "path": "{path}" }}"#
            ));
            assert!(problems.contains("endpoints[1].path"), "{path}: {problems}");
            assert!(!problems.contains("endpoints[0]"), "{path}: {problems}");
        }

        let config =
            parse_config_from_str(r#"{ "endpoints": [{ "base": "http://a", "path": "/" }] }"#)
                .unwrap();
        assert_eq!(config.endpoints[0].path, "/");
    }

    #[test]
    fn test_duplicate_paths_are_rejected() {
        let problems = problems_of(
            r#"{ "base": "http://a", "path": "/todos" }, { "base": "http://b", "path": "/todos" }"#,
        );
        assert!(problems.contains("endpoints[0].path"), "{problems}");
        assert!(problems.contains("endpoints[1].path"), "{problems}");

        let problems = problems_of(
            r#"{ "base": "http://a", "path": "/a" }, { "base": "http://a", "path": "/b" },
               { "base": "http://a", "path": "/c" }, { "base": "http://a", "path": "/b" }"#,
        );
        assert!(problems.contains("endpoints[1].path"), "{problems}");
        assert!(problems.contains("endpoints[3].path"), "{problems}");
        assert!(!problems.contains("endpoints[0]"), "{problems}");
        assert!(!problems.contains("endpoints[2]"), "{problems}");

        let raw = r#"{ "endpoints": [
            { "base": "http://a", "path": "/api" }, { "base": "http://a", "path": "/api/" },
            { "base": "http://a", "path": "/API" }
        ] }"#;
        assert_eq!(parse_config_from_str(raw).unwrap().endpoints.len(), 3);
    }

    #[test]
    fn test_every_problem_is_reported_at_once() {
        let problems = problems_of(
            r#"{ "base": "localhost:8000", "path": "/a" }, { "base": "http://a", "path": "/b" },
               { "base": "http://a", "path": "c" }, { "base": "ftp://a", "path": "/a" }"#,
        );

        assert!(!problems.contains('\n'), "{problems}");
        for part in [
            "endpoints[0].base",
            "endpoints[2].path",
            "endpoints[3].base",
            "endpoints[0].path and endpoints[3].path",
        ] {
            assert!(problems.contains(part), "{part} is missing in {problems}");
        }
        assert!(!problems.contains("endpoints[1]"), "{problems}");
    }

    #[test]
    fn test_problems_do_not_hold_base_or_secret_values() {
        let problems = problems_of(
            r#"{ "base": "ftp://user:hunter2@host", "path": "/a" },
               { "base": "http://user:hunter3@host?token=hunter4", "path": "/b" },
               { "base": "hunter5", "path": "/c" },
               { "base": "http://hunter6 host", "path": "/d",
                 "auth": { "header_name": "x-key", "expected_value": "hunter7" } }"#,
        );

        for index in 0..4 {
            let named = format!("endpoints[{index}].base");
            assert!(problems.contains(&named), "{problems}");
        }
        assert!(!problems.contains("hunter"), "{problems}");
        assert!(!problems.contains("user"), "{problems}");
    }

    #[test]
    fn test_type_errors_do_not_hold_the_value_found() {
        let cases = [
            (r#""expected_value": 123456789"#, "123456789"),
            (r#""expected_value": 1234.56789"#, "1234.56789"),
            (r#""expected_value": true, "x": "s3cret""#, "s3cret"),
        ];
        for (field, secret) in cases {
            let raw = format!(
                "{{ \"endpoints\": [\n{{ \"base\": \"http://a\", \"path\": \"/a\",\n\"auth\": {{ \"header_name\": \"x-key\", {field} }} }}\n] }}"
            );
            let error = parse_config_from_str(&raw).expect_err("the config must not load");
            assert!(error.contains("expected a string"), "{error}");
            assert!(error.contains("line 3 column"), "{error}");
            assert!(!error.contains(secret), "{error}");
        }

        let cases = [
            (r#""auth": "let-me-in-123""#, "let-me-in-123"),
            (r#""auth": "open, expected sesame""#, "sesame"),
            (r#""auth": "open\", expected \"sesame""#, "sesame"),
            (r#""auth": ["let-me-in-123"]"#, "let-me-in-123"),
            (r#""auth": 123456789"#, "123456789"),
            (r#""base": 123456789"#, "123456789"),
            (r#""base": ["http://hunter2"]"#, "hunter2"),
        ];
        for (field, secret) in cases {
            let raw = format!(
                "{{ \"endpoints\": [\n{{ \"path\": \"/a\", \"base\": \"http://a\",\n{field} }}\n] }}"
            );
            let error = parse_config_from_str(&raw).expect_err("the config must not load");
            assert!(error.contains("line 3 column"), "{field}: {error}");
            assert!(!error.contains(secret), "{field}: {error}");
            assert!(!error.contains("open"), "{field}: {error}");
        }

        let raw = r#"{ "endpoints": [], "max_body_bytes": -123456789 }"#;
        let error = parse_config_from_str(raw).expect_err("the config must not load");
        assert!(error.contains("line 1 column"), "{error}");
        assert!(!error.contains("123456789"), "{error}");
    }

    #[test]
    fn test_methods_must_be_distinct_known_upper_case_methods() {
        let rejected = [
            "[]",
            r#"["get"]"#,
            r#"["Get"]"#,
            r#"["GET", "GET"]"#,
            r#"["GET", "POST", "GET"]"#,
            r#"["FETCH"]"#,
            r#"["GET", "PROPFIND"]"#,
            r#"["GET "]"#,
            r#"[""]"#,
        ];
        for methods in rejected {
            let problems = problems_of(&format!(
                r#"{{ "base": "http://a", "path": "/a" }},
                   {{ "base": "http://a", "path": "/b", "methods": {methods} }}"#
            ));
            assert!(
                problems.starts_with("endpoints[1].methods "),
                "{methods}: {problems}"
            );
        }

        let raw = r#"{ "endpoints": [
            { "base": "http://a", "path": "/a", "methods":
              ["TRACE", "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT"] },
            { "base": "http://a", "path": "/b", "methods": ["GET"] },
            { "base": "http://a", "path": "/c" }
        ] }"#;
        let config = parse_config_from_str(raw).unwrap();
        assert_eq!(config.endpoints[0].methods.as_ref().unwrap().len(), 9);
        assert_eq!(config.endpoints[0].methods.as_ref().unwrap()[0], "TRACE");
        assert_eq!(config.endpoints[2].methods, None);
    }

    #[test]
    fn test_readme_example_loads_and_uses_every_field() {
        let readme = include_str!("../README.md");
        let (_, after_fence) = readme
            .split_once("```json\n")
            .expect("the README must hold a json code block");
        let (example, _) = after_fence
            .split_once("```")
            .expect("the json code block must be closed");

        let config = parse_config_from_str(example).expect("the README example must load");

        for field in [
            "endpoints",
            "max_body_bytes",
            "base",
            "targets",
            "path",
            "strip_prefix",
            "methods",
            "auth",
            "header_name",
            "expected_value",
            "timeouts",
            "connect_ms",
            "response_ms",
            "total_ms",
            "max_concurrent_requests",
            "rate_limit",
            "requests",
            "per_seconds",
            "circuit_breaker",
            "failures",
            "open_ms",
            "retries",
            "per_request",
            "budget_percent",
        ] {
            assert!(example.contains(&format!("\"{field}\":")), "{field}");
        }
        assert_eq!(
            config.endpoints[0].targets(),
            ["http://todos-1:8000", "http://todos-2:8000"]
        );
        assert_eq!(
            config.endpoints[1].targets(),
            ["https://jsonplaceholder.typicode.com/users"]
        );
        assert_eq!(
            config.endpoints[0].circuit_breaker,
            Some(CircuitBreaker {
                failures: 5,
                open_ms: 30000
            })
        );
        assert_eq!(
            config.endpoints[0].retries,
            Some(Retries {
                per_request: 2,
                budget_percent: 20
            })
        );
        assert_eq!(config.max_body_bytes, 1048576);
        assert_eq!(config.max_concurrent_requests, Some(1000));
        assert_eq!(config.endpoints[1].max_concurrent_requests, Some(100));
        assert_eq!(
            config.endpoints[1].rate_limit,
            Some(RateLimit {
                requests: 100,
                per_seconds: 60
            })
        );
        assert_eq!(
            config.endpoints[0].methods,
            Some(vec!["GET".to_string(), "HEAD".to_string()])
        );
        assert!(config.endpoints[1].strip_prefix);
        assert!(config.endpoints[1].auth.is_some());
        assert_eq!(
            config.endpoints[1].timeouts,
            Timeouts {
                connect_ms: 2000,
                response_ms: 10000,
                total_ms: 30000
            }
        );
    }

    fn timeouts_of(timeouts: &str) -> (u64, u64, u64) {
        let raw =
            format!(r#"{{ "endpoints": [{{ "base": "http://a", "path": "/a"{timeouts} }}] }}"#);
        let config = parse_config_from_str(&raw).unwrap_or_else(|e| panic!("{timeouts}: {e}"));
        let loaded = &config.endpoints[0].timeouts;
        (loaded.connect_ms, loaded.response_ms, loaded.total_ms)
    }

    #[test]
    fn test_missing_timeouts_get_the_defaults() {
        assert_eq!(timeouts_of(""), (5000, 30000, 60000));
        assert_eq!(timeouts_of(r#", "timeouts": {}"#), (5000, 30000, 60000));
        assert_eq!(
            timeouts_of(r#", "timeouts": { "total_ms": 100 }"#),
            (5000, 30000, 100)
        );
        assert_eq!(
            timeouts_of(r#", "timeouts": { "connect_ms": 1, "response_ms": 2, "total_ms": 3 }"#),
            (1, 2, 3)
        );
        assert_eq!(
            timeouts_of(r#", "timeouts": { "total_ms": 18446744073709551615 }"#),
            (5000, 30000, u64::MAX)
        );
    }

    #[test]
    fn test_zero_timeouts_are_named() {
        for field in ["connect_ms", "response_ms", "total_ms"] {
            let problems = problems_of(&format!(
                r#"{{ "base": "http://a", "path": "/a" }},
                   {{ "base": "http://a", "path": "/b", "timeouts": {{ "{field}": 0 }} }}"#
            ));
            assert_eq!(
                problems,
                format!("endpoints[1].timeouts.{field} must be at least 1")
            );
        }
    }

    #[test]
    fn test_timeouts_that_are_not_whole_milliseconds_do_not_load() {
        for value in ["-1", "1.5", "\"5s\""] {
            let raw = format!(
                "{{ \"endpoints\": [\n{{ \"base\": \"http://a\", \"path\": \"/a\",\n\"timeouts\": {{ \"connect_ms\": {value} }} }}\n] }}"
            );
            let error = parse_config_from_str(&raw).expect_err("the config must not load");
            assert!(error.contains("line 3 column"), "{value}: {error}");
            assert!(!error.contains(value.trim_matches('"')), "{value}: {error}");
        }

        let raw = r#"{ "endpoints": [{ "base": "http://a", "path": "/a", "timeouts": { "connect": 5 } }] }"#;
        let error = parse_config_from_str(raw).expect_err("the config must not load");
        assert!(error.contains("unknown field `connect`"), "{error}");
    }

    #[test]
    fn test_concurrency_limits_must_be_in_range() {
        let raw = r#"{ "max_concurrent_requests": 0, "endpoints": [] }"#;
        let problems = parse_config_from_str(raw).expect_err("the config must not load");
        assert_eq!(
            problems,
            "max_concurrent_requests must be from 1 to 1000000"
        );

        let raw = r#"{ "max_concurrent_requests": 1000001, "endpoints": [] }"#;
        let problems = parse_config_from_str(raw).expect_err("the config must not load");
        assert_eq!(
            problems,
            "max_concurrent_requests must be from 1 to 1000000"
        );

        for value in [0, 1000001] {
            let problems = problems_of(&format!(
                r#"{{ "base": "http://a", "path": "/a" }}, {{ "base": "http://a", "path": "/b" }},
                   {{ "base": "http://a", "path": "/c", "max_concurrent_requests": {value} }}"#
            ));
            assert_eq!(
                problems,
                "endpoints[2].max_concurrent_requests must be from 1 to 1000000"
            );
        }

        for value in [1, 1000000] {
            let raw = format!(
                r#"{{ "max_concurrent_requests": {value}, "endpoints": [
                    {{ "base": "http://a", "path": "/a", "max_concurrent_requests": {value} }}
                ] }}"#
            );
            let config = parse_config_from_str(&raw).unwrap();
            assert_eq!(config.max_concurrent_requests, Some(value));
            assert_eq!(config.endpoints[0].max_concurrent_requests, Some(value));
        }

        let config =
            parse_config_from_str(r#"{ "endpoints": [{ "base": "http://a", "path": "/a" }] }"#)
                .unwrap();
        assert_eq!(config.max_concurrent_requests, None);
        assert_eq!(config.endpoints[0].max_concurrent_requests, None);
    }

    #[test]
    fn test_rate_limit_must_be_in_range() {
        let cases = [
            (
                r#""requests": 0, "per_seconds": 1"#,
                "rate_limit.requests must be from 1 to 1000000",
            ),
            (
                r#""requests": 1000001, "per_seconds": 1"#,
                "rate_limit.requests must be from 1 to 1000000",
            ),
            (
                r#""requests": 1, "per_seconds": 0"#,
                "rate_limit.per_seconds must be from 1 to 86400",
            ),
            (
                r#""requests": 1, "per_seconds": 86401"#,
                "rate_limit.per_seconds must be from 1 to 86400",
            ),
        ];
        for (rate_limit, problem) in cases {
            let problems = problems_of(&format!(
                r#"{{ "base": "http://a", "path": "/a" }},
                   {{ "base": "http://a", "path": "/b", "rate_limit": {{ {rate_limit} }} }}"#
            ));
            assert_eq!(problems, format!("endpoints[1].{problem}"));
        }

        for (requests, per_seconds) in [(1, 1), (1000000, 86400)] {
            let raw = format!(
                r#"{{ "endpoints": [{{ "base": "http://a", "path": "/a",
                     "rate_limit": {{ "requests": {requests}, "per_seconds": {per_seconds} }} }}] }}"#
            );
            let config = parse_config_from_str(&raw).unwrap();
            assert_eq!(
                config.endpoints[0].rate_limit,
                Some(RateLimit {
                    requests,
                    per_seconds
                })
            );
        }
    }

    #[test]
    fn test_rate_limit_needs_both_fields_and_no_other() {
        let raw = "{ \"endpoints\": [\n{ \"base\": \"http://a\", \"path\": \"/a\",\n\"rate_limit\": { \"requests\": 5 } }\n] }";
        let error = parse_config_from_str(raw).expect_err("the config must not load");
        assert!(error.contains("missing field `per_seconds`"), "{error}");
        assert!(error.contains("line 3 column"), "{error}");

        let raw = r#"{ "endpoints": [{ "base": "http://a", "path": "/a",
            "rate_limit": { "requests": 5, "per_seconds": 1, "burst": 9 } }] }"#;
        let error = parse_config_from_str(raw).expect_err("the config must not load");
        assert!(error.contains("unknown field `burst`"), "{error}");
    }

    #[test]
    fn test_health_paths_are_kept_for_the_gateway() {
        for path in ["/readyz", "/healthz"] {
            let problems = problems_of(&format!(r#"{{ "base": "http://a", "path": "{path}" }}"#));
            assert_eq!(
                problems,
                "endpoints[0].path is kept for the gateway's own health route"
            );
        }

        for path in ["/healthz/", "/health", "/readyz/x", "/HEALTHZ"] {
            let raw = format!(r#"{{ "endpoints": [{{ "base": "http://a", "path": "{path}" }}] }}"#);
            assert!(parse_config_from_str(&raw).is_ok(), "{path}");
        }
    }

    #[test]
    fn test_readme_lists_every_gateway_answer_in_check_order() {
        let readme = include_str!("../README.md");
        let (_, answers) = readme
            .split_once("## Gateway answers")
            .expect("the README must hold the gateway answers");
        let rows: Vec<&str> = answers
            .lines()
            .take_while(|line| !line.starts_with("## "))
            .filter(|line| line.starts_with("| "))
            .collect();

        let checks = [
            ("path", "400"),
            ("endpoint match", "404"),
            ("method", "405"),
            ("rate limit", "429"),
            ("auth", "401"),
            ("concurrency limits", "503"),
            ("body size", "413"),
            ("target selection", "503"),
            ("upstream", "502"),
            ("upstream", "504"),
        ];
        assert_eq!(rows.len(), checks.len() + 2, "{rows:?}");
        for (row, (check, status)) in rows[2..].iter().zip(checks) {
            assert!(row.contains(&format!("| {check} | `{status}` |")), "{row}");
        }
    }

    #[test]
    fn test_endpoint_holds_exactly_one_of_base_and_targets() {
        let problems = problems_of(r#"{ "path": "/a" }"#);
        assert_eq!(
            problems,
            "endpoints[0] must hold exactly one of `base` and `targets`"
        );
        assert!(!problems.contains("missing field"), "{problems}");

        let problems = problems_of(
            r#"{ "base": "http://a", "path": "/a" },
               { "path": "/b", "base": "http://a", "targets": ["http://b"] }"#,
        );
        assert_eq!(
            problems,
            "endpoints[1] must hold exactly one of `base` and `targets`"
        );

        let raw = "{ \"endpoints\": [\n{ \"base\": \"http://a\" }\n] }";
        let error = parse_config_from_str(raw).expect_err("the config must not load");
        assert!(error.contains("missing field `path`"), "{error}");
        assert!(error.contains("line 2 column"), "{error}");
    }

    #[test]
    fn test_targets_must_be_distinct_usable_urls() {
        let cases = [
            (r#"[]"#, "endpoints[0].targets must not be empty"),
            (
                r#"["http://a", "ftp://b"]"#,
                "endpoints[0].targets[1] must use the http or https scheme",
            ),
            (
                r#"["http://a", "http://a"]"#,
                "endpoints[0].targets[0] and endpoints[0].targets[1] are the same",
            ),
            (
                r#"["http://user:hunter2@host?x=1"]"#,
                "endpoints[0].targets[0] must not hold a query string",
            ),
        ];
        for (targets, problem) in cases {
            let problems = problems_of(&format!(r#"{{ "path": "/a", "targets": {targets} }}"#));
            assert_eq!(problems, problem, "{targets}");
            assert!(!problems.contains("hunter2"), "{problems}");
        }

        for targets in [r#""http://hunter2""#, "[5]"] {
            let raw = format!(
                "{{ \"endpoints\": [\n{{ \"path\": \"/a\",\n\"targets\": {targets} }}\n] }}"
            );
            let error = parse_config_from_str(&raw).expect_err("the config must not load");
            assert!(error.contains("invalid type"), "{targets}: {error}");
            assert!(error.contains("line 3 column"), "{targets}: {error}");
            assert!(!error.contains("hunter2"), "{error}");
            assert!(!error.contains("`5`"), "{error}");
        }

        let raw = r#"{ "endpoints": [
            { "path": "/a", "targets": ["http://a", "http://a/"] },
            { "path": "/b", "base": "http://b" }
        ] }"#;
        let config = parse_config_from_str(raw).unwrap();
        assert_eq!(config.endpoints[0].targets(), ["http://a", "http://a/"]);
        assert_eq!(config.endpoints[1].targets(), ["http://b"]);
    }

    #[test]
    fn test_circuit_breaker_must_be_in_range() {
        let cases = [
            (
                r#""failures": 0, "open_ms": 1"#,
                "circuit_breaker.failures must be from 1 to 1000",
            ),
            (
                r#""failures": 1001, "open_ms": 1"#,
                "circuit_breaker.failures must be from 1 to 1000",
            ),
            (
                r#""failures": 1, "open_ms": 0"#,
                "circuit_breaker.open_ms must be from 1 to 86400000",
            ),
            (
                r#""failures": 1, "open_ms": 86400001"#,
                "circuit_breaker.open_ms must be from 1 to 86400000",
            ),
        ];
        for (breaker, problem) in cases {
            let problems = problems_of(&format!(
                r#"{{ "base": "http://a", "path": "/a" }}, {{ "base": "http://a", "path": "/b" }},
                   {{ "base": "http://a", "path": "/c", "circuit_breaker": {{ {breaker} }} }}"#
            ));
            assert_eq!(problems, format!("endpoints[2].{problem}"));
        }

        for (failures, open_ms) in [(1, 1), (1000, 86400000)] {
            let raw = format!(
                r#"{{ "endpoints": [{{ "base": "http://a", "path": "/a",
                     "circuit_breaker": {{ "failures": {failures}, "open_ms": {open_ms} }} }}] }}"#
            );
            let config = parse_config_from_str(&raw).unwrap();
            assert_eq!(
                config.endpoints[0].circuit_breaker,
                Some(CircuitBreaker { failures, open_ms })
            );
        }

        let raw = r#"{ "endpoints": [{ "base": "http://a", "path": "/a" }] }"#;
        assert_eq!(
            parse_config_from_str(raw).unwrap().endpoints[0].circuit_breaker,
            None
        );
    }

    #[test]
    fn test_circuit_breaker_needs_both_fields_and_no_other() {
        let raw = "{ \"endpoints\": [\n{ \"base\": \"http://a\", \"path\": \"/a\",\n\"circuit_breaker\": { \"failures\": 5 } }\n] }";
        let error = parse_config_from_str(raw).expect_err("the config must not load");
        assert!(error.contains("missing field `open_ms`"), "{error}");
        assert!(error.contains("line 3 column"), "{error}");

        let raw = r#"{ "endpoints": [{ "base": "http://a", "path": "/a",
            "circuit_breaker": { "failures": 5, "open_ms": 1, "half_open": 2 } }] }"#;
        let error = parse_config_from_str(raw).expect_err("the config must not load");
        assert!(error.contains("unknown field `half_open`"), "{error}");
    }

    #[test]
    fn test_retries_must_be_in_range() {
        let cases = [
            (
                r#""per_request": 0, "budget_percent": 1"#,
                "retries.per_request must be from 1 to 10",
            ),
            (
                r#""per_request": 11, "budget_percent": 1"#,
                "retries.per_request must be from 1 to 10",
            ),
            (
                r#""per_request": 1, "budget_percent": 0"#,
                "retries.budget_percent must be from 1 to 100",
            ),
            (
                r#""per_request": 1, "budget_percent": 101"#,
                "retries.budget_percent must be from 1 to 100",
            ),
        ];
        for (retries, problem) in cases {
            let problems = problems_of(&format!(
                r#"{{ "base": "http://a", "path": "/a" }},
                   {{ "base": "http://a", "path": "/b", "retries": {{ {retries} }} }}"#
            ));
            assert_eq!(problems, format!("endpoints[1].{problem}"));
        }

        for (per_request, budget_percent) in [(1, 1), (10, 100)] {
            let raw = format!(
                r#"{{ "endpoints": [{{ "base": "http://a", "path": "/a",
                     "retries": {{ "per_request": {per_request}, "budget_percent": {budget_percent} }} }}] }}"#
            );
            let config = parse_config_from_str(&raw).unwrap();
            assert_eq!(
                config.endpoints[0].retries,
                Some(Retries {
                    per_request,
                    budget_percent
                })
            );
        }

        let raw = r#"{ "endpoints": [{ "base": "http://a", "path": "/a" }] }"#;
        assert_eq!(
            parse_config_from_str(raw).unwrap().endpoints[0].retries,
            None
        );
    }

    #[test]
    fn test_retries_need_both_fields_and_no_other() {
        let raw = "{ \"endpoints\": [\n{ \"base\": \"http://a\", \"path\": \"/a\",\n\"retries\": { \"per_request\": 2 } }\n] }";
        let error = parse_config_from_str(raw).expect_err("the config must not load");
        assert!(error.contains("missing field `budget_percent`"), "{error}");
        assert!(error.contains("line 3 column"), "{error}");

        let raw = r#"{ "endpoints": [{ "base": "http://a", "path": "/a",
            "retries": { "per_request": 2, "budget_percent": 20, "backoff_ms": 5 } }] }"#;
        let error = parse_config_from_str(raw).expect_err("the config must not load");
        assert!(error.contains("unknown field `backoff_ms`"), "{error}");
    }

    #[test]
    fn test_empty_endpoints_list_loads() {
        let config = parse_config_from_str(r#"{ "endpoints": [] }"#).unwrap();

        assert!(config.endpoints.is_empty());
    }
}
