use serde::{Deserialize, Deserializer};
use std::ffi::OsString;
use std::io::Read;

#[derive(Clone)]
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|value| Secret(value.into_bytes()))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    pub header_name: Option<String>,
    pub expected_value: Option<Secret>,
    pub expected_value_env: Option<String>,
    pub expected_value_file: Option<String>,
    pub jwt: Option<JwtConfig>,
    #[serde(skip)]
    pub secret: Option<Secret>,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
pub enum JwtAlgorithm {
    #[serde(rename = "HS256")]
    Hs256,
    #[serde(rename = "RS256")]
    Rs256,
    #[serde(rename = "ES256")]
    Es256,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JwtConfig {
    pub algorithm: JwtAlgorithm,
    pub key_env: Option<String>,
    pub key_file: Option<String>,
    pub issuer: Option<String>,
    pub audience: Option<String>,
    #[serde(skip)]
    pub key: Option<Secret>,
}

#[derive(Debug, Deserialize)]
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

    pub cors: Option<Cors>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cors {
    pub allow_origins: Vec<String>,
    pub allow_methods: Vec<String>,
    #[serde(default)]
    pub allow_headers: Vec<String>,
    #[serde(default)]
    pub expose_headers: Vec<String>,
    #[serde(default)]
    pub allow_credentials: bool,
    pub max_age_s: Option<u64>,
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

#[derive(Debug, Deserialize)]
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
const MAX_SECRET_FILE_BYTES: usize = 65536;
const MIN_HS256_KEY_BYTES: usize = 32;
const MAX_CORS_MAX_AGE_S: u64 = 86_400;

pub struct Sources<'a> {
    pub var: &'a dyn Fn(&str) -> Option<OsString>,
    pub file: &'a dyn Fn(&str) -> std::io::Result<Vec<u8>>,
}

pub fn regular_file(path: &str) -> std::io::Result<()> {
    if std::fs::metadata(path)?.is_file() {
        Ok(())
    } else {
        Err(std::io::Error::other("it is not a regular file"))
    }
}

fn read_secret_file(path: &str) -> std::io::Result<Vec<u8>> {
    regular_file(path)?;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_SECRET_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn secret_from_variable(field: &str, variable: &str, sources: &Sources) -> Result<Secret, String> {
    let named = format!("{field} names the variable `{variable}`");
    match (sources.var)(variable) {
        None => Err(format!("{named}, which is not set")),
        Some(value) if value.is_empty() => Err(format!("{named}, which is empty")),
        Some(value) => value
            .into_string()
            .map(|value| Secret(value.into_bytes()))
            .map_err(|_| format!("{named}, which is not UTF-8")),
    }
}

fn secret_from_file(field: &str, path: &str, sources: &Sources) -> Result<Secret, String> {
    let named = format!("{field} names the file `{path}`");
    let mut bytes =
        (sources.file)(path).map_err(|e| format!("{named}, which cannot be read: {e}"))?;
    if bytes.is_empty() {
        return Err(format!("{named}, which is empty"));
    }
    if bytes.len() > MAX_SECRET_FILE_BYTES {
        return Err(format!(
            "{named}, which is larger than {MAX_SECRET_FILE_BYTES} bytes"
        ));
    }
    if bytes.ends_with(b"\r\n") {
        bytes.truncate(bytes.len() - 2);
    } else if bytes.ends_with(b"\n") {
        bytes.pop();
    }
    Ok(Secret(bytes))
}

fn header_secret_problem(secret: &[u8]) -> Option<&'static str> {
    if secret.is_empty() {
        Some("must not be empty")
    } else if [secret.first(), secret.last()]
        .into_iter()
        .flatten()
        .any(|byte| matches!(byte, b' ' | b'\t'))
    {
        Some("must not start or end with a space or a tab")
    } else if reqwest::header::HeaderValue::from_bytes(secret).is_err() {
        Some("holds a byte a header value cannot hold, such as a line feed")
    } else {
        None
    }
}

fn jwt_key_problem(algorithm: JwtAlgorithm, key: &[u8]) -> Option<&'static str> {
    let is_private = key.windows(11).any(|window| window == b"PRIVATE KEY");
    match algorithm {
        JwtAlgorithm::Hs256 if key.len() < MIN_HS256_KEY_BYTES => {
            Some("must hold a key of at least 32 bytes")
        }
        JwtAlgorithm::Hs256 => None,
        _ if is_private => Some("holds a private key, but the gateway needs the public key"),
        JwtAlgorithm::Rs256 => jsonwebtoken::DecodingKey::from_rsa_pem(key)
            .err()
            .map(|_| "is not a PEM RSA public key"),
        JwtAlgorithm::Es256 => jsonwebtoken::DecodingKey::from_ec_pem(key)
            .err()
            .map(|_| "is not a PEM EC public key"),
    }
}

fn jwt_problems(at: &str, jwt: &mut JwtConfig, sources: &Sources) -> Vec<String> {
    let mut problems = Vec::new();
    for (field, value) in [("issuer", &jwt.issuer), ("audience", &jwt.audience)] {
        if value.as_deref() == Some("") {
            problems.push(format!("{at}.jwt.{field} must not be empty"));
        }
    }
    let resolved = match (&jwt.key_env, &jwt.key_file) {
        (Some(variable), None) => (
            "key_env",
            secret_from_variable(&format!("{at}.jwt.key_env"), variable, sources),
        ),
        (None, Some(path)) => (
            "key_file",
            secret_from_file(&format!("{at}.jwt.key_file"), path, sources),
        ),
        _ => {
            problems.push(format!(
                "{at}.jwt must hold exactly one of key_env and key_file"
            ));
            return problems;
        }
    };
    match resolved {
        (field, Ok(key)) => match jwt_key_problem(jwt.algorithm, key.expose()) {
            Some(cause) => problems.push(format!("{at}.jwt.{field} {cause}")),
            None => jwt.key = Some(key),
        },
        (_, Err(problem)) => problems.push(problem),
    }
    problems
}

fn auth_problems(index: usize, auth: &mut AuthConfig, sources: &Sources) -> Vec<String> {
    let at = format!("endpoints[{index}].auth");
    let header_form = auth.header_name.is_some()
        || auth.expected_value.is_some()
        || auth.expected_value_env.is_some()
        || auth.expected_value_file.is_some();
    if let Some(jwt) = &mut auth.jwt {
        if header_form {
            return vec![format!(
                "{at} must hold exactly one of the header form and jwt"
            )];
        }
        return jwt_problems(&at, jwt, sources);
    }
    let mut problems = Vec::new();
    match &auth.header_name {
        None => problems.push(format!("{at}.header_name is required")),
        Some(name) if reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err() => {
            problems.push(format!("{at}.header_name is not a valid header name"))
        }
        Some(_) => {}
    }
    let resolved = match (
        &auth.expected_value,
        &auth.expected_value_env,
        &auth.expected_value_file,
    ) {
        (Some(secret), None, None) => ("expected_value", Ok(secret.clone())),
        (None, Some(variable), None) => (
            "expected_value_env",
            secret_from_variable(&format!("{at}.expected_value_env"), variable, sources),
        ),
        (None, None, Some(path)) => (
            "expected_value_file",
            secret_from_file(&format!("{at}.expected_value_file"), path, sources),
        ),
        _ => {
            problems.push(format!(
                "{at} must hold exactly one of `expected_value`, `expected_value_env` and `expected_value_file`"
            ));
            return problems;
        }
    };
    match resolved {
        (field, Ok(secret)) => match header_secret_problem(secret.expose()) {
            Some(cause) => problems.push(format!("{at}.{field} {cause}")),
            None => auth.secret = Some(secret),
        },
        (_, Err(problem)) => problems.push(problem),
    }
    problems
}

pub fn decode_escapes(path: &str, decode: impl Fn(u8) -> bool) -> Option<String> {
    String::from_utf8(decode_bytes(path, decode)?).ok()
}

fn decode_bytes(path: &str, decode: impl Fn(u8) -> bool) -> Option<Vec<u8>> {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'%' {
            decoded.push(bytes[at]);
            at += 1;
            continue;
        }
        let escape = bytes.get(at..at + 3)?;
        if !escape[1..].iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let value = u8::from_str_radix(std::str::from_utf8(&escape[1..]).ok()?, 16).ok()?;
        if decode(value) {
            decoded.push(value);
        } else {
            decoded.extend_from_slice(escape);
        }
        at += 3;
    }
    Some(decoded)
}

pub fn canonical_path(path: &str) -> Option<Vec<u8>> {
    let decoded = decode_bytes(path, |_| true)?;
    if decoded.contains(&b'\\') {
        return None;
    }
    let mut canonical = Vec::with_capacity(decoded.len());
    for (index, segment) in decoded.split(|byte| *byte == b'/').enumerate() {
        if index > 0 && canonical.last() != Some(&b'/') {
            canonical.push(b'/');
        }
        canonical.extend_from_slice(
            segment
                .split(|byte| *byte == b';')
                .next()
                .unwrap_or_default(),
        );
    }
    Some(canonical)
}

fn is_plain_endpoint_path(path: &str) -> bool {
    !path.contains(['\\', ';'])
        && !path.contains("//")
        && decode_escapes(path, |byte| {
            byte.is_ascii_alphanumeric() || b"-._~/\\;".contains(&byte)
        })
        .as_deref()
            == Some(path)
}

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

fn is_canonical_origin(origin: &str) -> bool {
    reqwest::Url::parse(origin).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https") && url.origin().ascii_serialization() == origin
    })
}

fn header_names_problem(names: &[String]) -> Option<&'static str> {
    let lower: Vec<String> = names.iter().map(|name| name.to_ascii_lowercase()).collect();
    if names
        .iter()
        .any(|name| reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err())
    {
        Some("must hold only header names")
    } else if (1..lower.len()).any(|i| lower[..i].contains(&lower[i])) {
        Some("must not hold a name twice")
    } else {
        None
    }
}

fn cors_problems(index: usize, cors: &Cors) -> Vec<String> {
    let at = format!("endpoints[{index}].cors");
    let origins = &cors.allow_origins;
    let mut problems = Vec::new();
    if origins.is_empty() {
        problems.push(format!("{at}.allow_origins must not be empty"));
    } else if origins.len() > 1 && origins.iter().any(|origin| origin == "*") {
        problems.push(format!(
            "{at}.allow_origins must be exactly [\"*\"] when it holds `*`"
        ));
    } else if origins == &["*"] && cors.allow_credentials {
        problems.push(format!(
            "{at}.allow_credentials cannot be true when allow_origins is [\"*\"]"
        ));
    }
    for (position, origin) in origins.iter().enumerate() {
        if origin != "*" && !is_canonical_origin(origin) {
            problems.push(format!(
                "{at}.allow_origins[{position}] is not an origin in canonical form, such as `https://app.example`"
            ));
        }
        if origins[..position].contains(origin) {
            problems.push(format!(
                "{at}.allow_origins[{position}] is already in the list"
            ));
        }
    }
    if let Some(cause) = methods_problem(&cors.allow_methods) {
        problems.push(format!("{at}.allow_methods {cause}"));
    }
    for (field, names) in [
        ("allow_headers", &cors.allow_headers),
        ("expose_headers", &cors.expose_headers),
    ] {
        if let Some(cause) = header_names_problem(names) {
            problems.push(format!("{at}.{field} {cause}"));
        }
    }
    if cors
        .max_age_s
        .is_some_and(|max_age_s| max_age_s > MAX_CORS_MAX_AGE_S)
    {
        problems.push(format!(
            "{at}.max_age_s must be from 0 to {MAX_CORS_MAX_AGE_S}"
        ));
    }
    problems
}

fn validate(config: &mut Config, sources: &Sources) -> Result<(), String> {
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
        } else if !is_plain_endpoint_path(&endpoint.path) {
            problems.push(format!(
                "endpoints[{index}].path must be in canonical form: no `//`, `;` or `\\`, and no percent escape of a letter, a digit, `-`, `.`, `_`, `~`, `/`, `\\` or `;`, and no invalid one"
            ));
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
        if let Some(cors) = &endpoint.cors {
            problems.extend(cors_problems(index, cors));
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
        let same_path = config.endpoints[..index].iter().position(|earlier| {
            earlier.path == endpoint.path
                || canonical_path(&earlier.path)
                    .is_some_and(|earlier| canonical_path(&endpoint.path) == Some(earlier))
        });
        if let Some(earlier) = same_path {
            problems.push(format!(
                "endpoints[{earlier}].path and endpoints[{index}].path are the same"
            ));
        }
    }
    for (index, endpoint) in config.endpoints.iter_mut().enumerate() {
        if let Some(auth) = &mut endpoint.auth {
            problems.extend(auth_problems(index, auth, sources));
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

pub fn parse_config(json_str: &str, sources: &Sources) -> Result<Config, String> {
    let mut config = serde_json::from_str(json_str).map_err(describe_parse_error)?;
    validate(&mut config, sources)?;
    Ok(config)
}

#[cfg(test)]
pub fn parse_config_from_str(json_str: &str) -> Result<Config, String> {
    let sources = Sources {
        var: &|name| std::env::var_os(name),
        file: &read_secret_file,
    };
    parse_config(json_str, &sources)
}

pub fn load_config_file(
    file_path: &str,
    seen: &mut dyn FnMut(&str, &std::io::Result<Vec<u8>>),
) -> Result<Config, String> {
    let raw = regular_file(file_path).and_then(|()| std::fs::read(file_path));
    seen(file_path, &raw);
    let raw = String::from_utf8(raw.map_err(|e| e.to_string())?)
        .map_err(|_| "stream did not contain valid UTF-8".to_string())?;
    let seen = std::cell::RefCell::new(seen);
    let sources = Sources {
        var: &|name| std::env::var_os(name),
        file: &|path| {
            let read = read_secret_file(path);
            (seen.borrow_mut())(path, &read);
            read
        },
    };
    parse_config(&raw, &sources)
}

#[cfg(test)]
pub fn parse_config_from_file(file_path: &str) -> Result<Config, String> {
    load_config_file(file_path, &mut |_, _| {})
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

        let config = parse_config(
            example,
            &Sources {
                var: &|_| Some("let-me-in-123".into()),
                file: &|_| Ok(include_bytes!("../tests/fixtures/jwt-rs256-public.pem").to_vec()),
            },
        )
        .expect("the README example must load");

        assert!(readme.contains("nor the content of a variable or of a file a secret comes from"));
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
            "expected_value_env",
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
            "jwt",
            "algorithm",
            "key_file",
            "issuer",
            "audience",
            "cors",
            "allow_origins",
            "allow_methods",
            "allow_headers",
            "expose_headers",
            "allow_credentials",
            "max_age_s",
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
        let jwt = config.endpoints[2]
            .auth
            .as_ref()
            .unwrap()
            .jwt
            .as_ref()
            .unwrap();
        assert_eq!(jwt.algorithm, JwtAlgorithm::Rs256);
        assert_eq!(jwt.audience.as_deref(), Some("orders-api"));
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
    fn test_readme_documents_the_metrics() {
        let readme = include_str!("../README.md");
        for part in [
            "--metrics-addr",
            "RAPIG_METRICS_ADDR",
            "rapig_http_requests_total",
            "rapig_http_request_duration_seconds",
            "rapig_http_requests_in_flight",
            "rapig_upstream_errors_total",
        ] {
            assert!(readme.contains(part), "{part} is missing in the README");
        }
        let (_, metrics) = readme
            .split_once("### Metrics")
            .expect("the README must hold the section Metrics");
        let (_, example) = metrics
            .split_once("```text\n")
            .expect("the section Metrics must hold a scrape example");
        let (example, _) = example.split_once("```").unwrap();
        for family in [
            "rapig_http_requests_total{",
            "rapig_http_request_duration_seconds_bucket{",
            "rapig_http_requests_in_flight{",
            "rapig_upstream_errors_total{",
        ] {
            assert!(
                example.lines().any(|line| line.starts_with(family)),
                "{family} is missing in the scrape example"
            );
        }
    }

    #[test]
    fn test_readme_documents_tracing() {
        let readme = include_str!("../README.md");
        for part in [
            "--otlp-endpoint",
            "RAPIG_OTLP_ENDPOINT",
            "request_id",
            "traceparent",
            "/v1/traces",
            "Trace export failed",
            "Trace flush did not finish",
        ] {
            assert!(readme.contains(part), "{part} is missing in the README");
        }
    }

    #[test]
    fn test_roadmap_decisions_and_dependencies_name_the_observability_work() {
        let roadmap = include_str!("../ROADMAP.md");
        let (current, milestones) = roadmap.split_once("## Milestone 0").unwrap();
        for part in [
            "--metrics-addr",
            "/metrics",
            "rapig_http_requests_total",
            "rapig_http_request_duration_seconds",
            "rapig_http_requests_in_flight",
            "rapig_upstream_errors_total",
            "--otlp-endpoint",
            "traceparent",
            "OTLP",
            "`request_id`",
            "Health routes",
        ] {
            assert!(
                current.contains(part),
                "{part} is missing in the current state"
            );
        }
        assert!(!current.contains("request ID as `trace_id`"));
        let (_, observability) = milestones.split_once("## Milestone 4").unwrap();
        let (observability, _) = observability.split_once("## Milestone 5").unwrap();
        assert!(!observability.contains("- [ ]"), "{observability}");
        assert_eq!(observability.matches("- [x]").count(), 4, "{observability}");

        let state = include_str!("../.specs/STATE.md");
        let row = |id: &str| {
            state
                .lines()
                .find(|line| line.starts_with(&format!("| {id} |")))
                .unwrap_or_else(|| panic!("{id} is missing"))
        };
        assert!(row("AD-001").contains("| superseded by AD-019 |"));
        for id in ["AD-019", "AD-020", "AD-021", "AD-022"] {
            assert!(row(id).contains("| active |"), "{id}");
        }

        let manifest = include_str!("../Cargo.toml");
        assert!(
            manifest.contains("prometheus = { version = \"0.14.0\", default-features = false }")
        );
        assert!(!manifest.contains("opentelemetry"));
        for (name, source) in [
            ("main.rs", include_str!("main.rs")),
            ("parser.rs", include_str!("parser.rs")),
            ("tls.rs", include_str!("tls.rs")),
            ("metrics.rs", include_str!("metrics.rs")),
            ("trace.rs", include_str!("trace.rs")),
            ("export.rs", include_str!("export.rs")),
            ("reload.rs", include_str!("reload.rs")),
            ("tests/failures.rs", include_str!("tests/failures.rs")),
            (
                "tests/observability.rs",
                include_str!("tests/observability.rs"),
            ),
            ("tests/reload.rs", include_str!("tests/reload.rs")),
            ("startup.rs", include_str!("../tests/startup.rs")),
            ("structure.rs", include_str!("../tests/structure.rs")),
            (
                "examples/bench_upstream.rs",
                include_str!("../examples/bench_upstream.rs"),
            ),
        ] {
            assert!(
                !source
                    .lines()
                    .any(|line| line.trim_start().starts_with("//")),
                "{name} holds a comment line"
            );
        }
    }

    #[test]
    fn test_readme_documents_the_reload() {
        let readme = include_str!("../README.md");
        let (_, reloading) = readme
            .split_once("### Reloading the config")
            .expect("the README must hold the section Reloading the config");
        let (reloading, _) = reloading.split_once("\n### ").unwrap();
        for part in [
            "SIGHUP",
            "Config reloaded",
            "Config reload failed; the running config is kept",
            "expected_value_file",
            "key_file",
            "TLS",
            "Windows",
            "writable by the operator only",
            "before the `Gateway listening on` line never ends the gateway",
            "runtime state",
            "strip_prefix",
            "old requests in flight plus its new limit",
            "global `max_concurrent_requests`",
            "metric series",
            "file change",
            "2 seconds",
            "2 to 4 seconds",
            "ConfigMap",
            "not watched",
            "always on",
        ] {
            assert!(reloading.contains(part), "{part} is missing in the section");
        }
        assert!(!readme.contains("read once, when the gateway starts"));
        let (_, upgrade) = readme.split_once("### Upgrade note").unwrap();
        assert!(upgrade.contains("`SIGHUP` no longer ends the gateway"));
        assert!(upgrade.contains("must send `SIGTERM`"));
    }

    #[test]
    fn test_readme_documents_the_container() {
        let readme = include_str!("../README.md");
        let (_, container) = readme
            .split_once("## Running in a container")
            .expect("the README must hold the section Running in a container");
        let (container, _) = container.split_once("\n## ").unwrap();
        for part in [
            "docker build",
            "/etc/rapig/config.json",
            "65532",
            "RAPIG_CONFIG",
            "no shell",
            "/healthz",
            "/readyz",
            "livenessProbe",
            "--time 30",
            "docker kill --signal HUP",
            "--read-only",
            "scripts/check-container.sh",
        ] {
            assert!(container.contains(part), "{part} is missing in the section");
        }
    }

    #[test]
    fn test_readme_documents_the_development_checks() {
        let readme = include_str!("../README.md");
        let (_, development) = readme
            .split_once("## Development")
            .expect("the README must hold the section Development");
        let (development, _) = development.split_once("\n## ").unwrap();
        for part in [
            "cargo fmt --all -- --check",
            "cargo clippy --all-targets --all-features -- -D warnings",
            "cargo test",
            "every push",
            "cargo audit",
            "RustSec",
            "warnings",
            "auto-merge",
            "workflow_dispatch",
            "branch protection",
            "cargo update -p",
            "`1.10.1`",
            "scripts/check-workflows.sh",
        ] {
            assert!(
                development.contains(part),
                "{part} is missing in the section"
            );
        }
    }

    #[test]
    fn test_readme_documents_the_releases() {
        let readme = include_str!("../README.md");
        let (_, releases) = readme
            .split_once("## Releases")
            .expect("the README must hold the section Releases");
        let (releases, _) = releases.split_once("\n## ").unwrap();
        for part in [
            "No release exists yet",
            "`v0.0.1`",
            "Milestone 6",
            "Cargo.toml",
            "development",
            "`main`",
            "has a release already",
            "cargo audit",
            "x86_64-unknown-linux-gnu",
            "glibc 2.34",
            "SHA256SUMS",
            "sha256sum -c SHA256SUMS",
            "ghcr.io/mbenencase/rapig",
            "linux/amd64",
            "no `latest` image tag",
            "has not run on GitHub yet",
            "starts private",
            "`denied`",
            "never published twice",
        ] {
            assert!(releases.contains(part), "{part} is missing in the section");
        }
    }

    #[test]
    fn test_roadmap_decisions_and_manifest_name_the_operations_work() {
        let roadmap = include_str!("../ROADMAP.md");
        let (current, milestones) = roadmap.split_once("## Milestone 0").unwrap();
        for part in [
            "SIGHUP",
            "Dockerfile",
            "cargo audit",
            "release",
            "pushes to `development`",
        ] {
            assert!(
                current.contains(part),
                "{part} is missing in the current state"
            );
        }
        assert!(!current.contains("read once at startup"));
        let (_, operations) = milestones.split_once("## Milestone 5").unwrap();
        let (operations, _) = operations.split_once("## Milestone 6").unwrap();
        assert!(!operations.contains("- [ ]"), "{operations}");
        assert_eq!(operations.matches("- [x]").count(), 5, "{operations}");

        let state = include_str!("../.specs/STATE.md");
        let row = |id: &str| {
            state
                .lines()
                .find(|line| line.starts_with(&format!("| {id} |")))
                .unwrap_or_else(|| panic!("{id} is missing"))
        };
        assert!(row("AD-013").contains("| superseded by AD-027 |"));
        for id in ["AD-023", "AD-024", "AD-025", "AD-026", "AD-027"] {
            assert!(row(id).ends_with("| active | 2026-12-13 |"), "{id}");
        }
        assert!(row("AD-027").contains("both are read at startup and at every reload"));

        let manifest = include_str!("../Cargo.toml");
        let (_, development) = manifest.split_once("[dev-dependencies]\n").unwrap();
        assert_eq!(
            development,
            "yaml-rust2 = { version = \"0.13.2\", default-features = false }\n"
        );
        for name in ["notify", "arc-swap"] {
            assert!(!manifest.contains(name), "{name}");
        }
    }

    #[test]
    fn test_roadmap_and_decisions_name_the_battle_testing_work() {
        let roadmap = include_str!("../ROADMAP.md");
        let (current, milestones) = roadmap.split_once("## Milestone 0").unwrap();
        for part in ["redirect", "docs/battle-testing.md", "`body`"] {
            assert!(
                current.contains(part),
                "{part} is missing in the current state"
            );
        }
        let (_, battle) = milestones.split_once("## Milestone 6").unwrap();
        let (battle, _) = battle.split_once("\n## ").unwrap();
        assert!(battle.contains("Required before `main` is created and `v0.0.1` is released."));
        assert!(!battle.contains("There is one handler test today."));
        assert!(battle.matches("- [x]").count() >= 2, "{battle}");
        for item in [
            "- [ ] Soak test to detect memory growth and connection leaks.",
            "- [ ] Run the gateway in front of a real service for a sustained period.",
        ] {
            assert!(battle.contains(item), "{item}");
        }
        assert!(battle.contains("a run of at least 24 hours by the owner"));
        assert!(battle.contains("a run of at least 7 days by the owner"));

        let state = include_str!("../.specs/STATE.md");
        for id in ["AD-028", "AD-029", "AD-030"] {
            let row = state
                .lines()
                .find(|line| line.starts_with(&format!("| {id} |")))
                .unwrap_or_else(|| panic!("{id} is missing"));
            assert!(row.ends_with("| active | 2026-12-13 |"), "{id}");
        }

        let readme = include_str!("../README.md");
        let (_, metrics) = readme.split_once("### Metrics").unwrap();
        let (metrics, _) = metrics.split_once("### Tracing").unwrap();
        assert!(metrics.contains("`error`: `body`"));
        let (_, answers) = readme.split_once("## Gateway answers").unwrap();
        let (answers, _) = answers.split_once("\n## ").unwrap();
        assert!(answers.contains("Upstream response body ended early"));
        assert!(answers.contains("never followed"));
        let (_, upgrade) = readme.split_once("### Upgrade note").unwrap();
        let (upgrade, _) = upgrade.split_once("\n## ").unwrap();
        assert!(upgrade.contains("never followed"));
        assert!(upgrade.contains("an API key among them"));
    }

    #[test]
    fn test_battle_testing_page_holds_its_sections_and_no_placeholder() {
        let page = include_str!("../docs/battle-testing.md");
        let mut at = 0;
        for heading in [
            "## Load test",
            "## Soak test",
            "## Failure tests",
            "## Sustained run",
            "## Known limits",
        ] {
            let found = page[at..]
                .find(&format!("\n{heading}\n"))
                .unwrap_or_else(|| panic!("{heading} is missing or out of order"));
            at += found + heading.len();
        }
        let section = |heading: &str| {
            let (_, rest) = page.split_once(&format!("\n{heading}\n")).unwrap();
            rest.split("\n## ").next().unwrap()
        };
        let sustained = section("## Sustained run");
        let row = sustained
            .lines()
            .find(|line| line.starts_with("| not run yet |"))
            .expect("the sustained run table must read not run yet");
        assert_eq!(row.matches("not run yet").count(), 8, "{row}");
        assert!(sustained.contains("| Started | Ended | Commit | Service | Requests | Answers by class | Memory first and last | Verdict |"));

        let load = section("## Load test");
        if !load.contains("Result: not run yet.") {
            for field in [
                "Date (UTC):",
                "Commit: `",
                "CPU:",
                "CPU lists:",
                "Kernel:",
                "Frequency governor:",
                "rustc:",
                "cargo:",
                "k6:",
                "Build profile: release, `--locked`",
                "Duration:",
                "Closed loop:",
                "Open loop rate:",
                "configs/gateway.json",
                "The load generator, the gateway and the upstream ran on one machine.",
            ] {
                assert!(
                    load.contains(field),
                    "{field} is missing under the load test"
                );
            }
        }
        for line in page.lines().filter(|line| line.contains("Commit: `")) {
            let commit = line.split('`').nth(1).unwrap();
            assert!(
                commit.len() >= 7 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "{line}"
            );
        }
        for line in page.lines().filter(|line| line.starts_with('|')) {
            for word in ["TODO", "TBD", "expected"] {
                assert!(!line.contains(word), "{line}");
            }
            assert!(
                !line
                    .as_bytes()
                    .windows(2)
                    .any(|pair| pair[0] == b'<' && pair[1].is_ascii_alphabetic()),
                "{line}"
            );
        }

        let readme = include_str!("../README.md");
        let (_, battle) = readme.split_once("\n## Battle testing\n").unwrap();
        let battle = battle.split("\n## ").next().unwrap();
        assert!(battle.contains("(./docs/battle-testing.md)"));
        for command in [
            "scripts/load-test.sh",
            "scripts/soak-test.sh",
            "scripts/sustained-run.sh",
        ] {
            assert!(battle.contains(command), "{command}");
        }
        assert!(
            !battle.bytes().any(|byte| byte.is_ascii_digit()),
            "{battle}"
        );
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
            ("request target size", "414"),
            ("header size", "431"),
            ("framing headers", "400"),
            ("path", "400"),
            ("endpoint match", "404"),
            ("path prefix", "400"),
            ("cors preflight", "200"),
            ("method", "405"),
            ("rate limit", "429"),
            ("auth", "401"),
            ("concurrency limits", "503"),
            ("body size", "413"),
            ("target selection", "503"),
            ("upstream address", "400"),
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

    type Variables<'a> = &'a [(&'a str, OsString)];
    type Files<'a> = &'a [(&'a str, &'a [u8])];

    fn parse_with(endpoints: &str, variables: Variables, files: Files) -> Result<Config, String> {
        let var = |name: &str| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        };
        let file = |path: &str| match files.iter().find(|(key, _)| *key == path) {
            Some((_, bytes)) => Ok(bytes.to_vec()),
            None => read_secret_file(path),
        };
        parse_config(
            &format!(r#"{{ "endpoints": [{endpoints}] }}"#),
            &Sources {
                var: &var,
                file: &file,
            },
        )
    }

    fn secret_of(config: &Config, index: usize) -> &[u8] {
        config.endpoints[index]
            .auth
            .as_ref()
            .and_then(|auth| auth.secret.as_ref())
            .expect("the endpoint must hold a resolved secret")
            .expose()
    }

    fn locked(auth: &str) -> String {
        format!(
            r#"{{ "base": "http://a", "path": "/a", "auth": {{ "header_name": "x-key", {auth} }} }}"#
        )
    }

    #[test]
    fn test_secret_comes_from_the_variable_it_names() {
        let config = parse_with(
            &locked(r#""expected_value_env": "RAPIG_TEST_KEY""#),
            &[("RAPIG_TEST_KEY", "open-sesame".into())],
            &[],
        )
        .unwrap();

        assert_eq!(secret_of(&config, 0), b"open-sesame");
    }

    #[test]
    fn test_secret_file_loses_one_trailing_line_ending() {
        for content in [&b"open-sesame\n"[..], b"open-sesame\r\n", b"open-sesame"] {
            let config = parse_with(
                &locked(r#""expected_value_file": "key.txt""#),
                &[],
                &[("key.txt", content)],
            )
            .unwrap();

            assert_eq!(secret_of(&config, 0), b"open-sesame", "{content:?}");
        }

        let config = parse_with(
            &locked(r#""expected_value_file": "key.txt""#),
            &[],
            &[("key.txt", b"p\xc3\xa4ss\n")],
        )
        .unwrap();
        assert_eq!(secret_of(&config, 0), b"p\xc3\xa4ss");
    }

    #[test]
    fn test_plain_expected_value_is_still_the_secret() {
        let config = parse_with(&locked(r#""expected_value": "open""#), &[], &[]).unwrap();

        assert_eq!(secret_of(&config, 0), b"open");
    }

    #[test]
    fn test_header_form_needs_one_secret_source_and_a_header_name() {
        let problems = problems_of(
            r#"{ "base": "http://a", "path": "/a", "auth": { "header_name": "x-key" } }"#,
        );
        assert_eq!(
            problems,
            "endpoints[0].auth must hold exactly one of `expected_value`, `expected_value_env` and `expected_value_file`"
        );

        let problems = problems_of(
            r#"{ "base": "http://a", "path": "/a" },
               { "base": "http://a", "path": "/b", "auth": {
                   "header_name": "x-key", "expected_value": "a", "expected_value_env": "B" } }"#,
        );
        assert!(
            problems.starts_with("endpoints[1].auth must hold exactly one of"),
            "{problems}"
        );
        assert!(!problems.contains("\"a\""), "{problems}");
        assert!(!problems.contains("`B`"), "{problems}");

        let problems = problems_of(
            r#"{ "base": "http://a", "path": "/a", "auth": {
                   "expected_value_env": "B", "expected_value_file": "c" } }"#,
        );
        assert!(
            problems.contains("endpoints[0].auth.header_name"),
            "{problems}"
        );
        assert!(problems.contains("exactly one of"), "{problems}");

        let problems = problems_of(
            r#"{ "base": "http://a", "path": "/a", "auth": { "expected_value": "hunter7" } }"#,
        );
        assert_eq!(problems, "endpoints[0].auth.header_name is required");
        assert!(!problems.contains("hunter7"), "{problems}");
    }

    #[test]
    fn test_secret_sources_that_cannot_be_used_are_named_without_the_secret() {
        let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        let too_large = vec![b'k'; 65537];
        let largest = vec![b'k'; 65536];
        let cases: [(&str, Variables, Files, &[&str]); 6] = [
            (
                r#""expected_value_env": "RAPIG_MISSING""#,
                &[],
                &[],
                &[
                    "endpoints[1].auth.expected_value_env",
                    "`RAPIG_MISSING`",
                    "not set",
                ],
            ),
            (
                r#""expected_value_env": "RAPIG_MISSING""#,
                &[("RAPIG_MISSING", OsString::new())],
                &[],
                &[
                    "endpoints[1].auth.expected_value_env",
                    "`RAPIG_MISSING`",
                    "empty",
                ],
            ),
            (
                r#""expected_value_file": "missing.txt""#,
                &[],
                &[],
                &[
                    "endpoints[1].auth.expected_value_file",
                    "`missing.txt`",
                    "cannot be read",
                    "No such file or directory",
                ],
            ),
            (
                r#""expected_value_file": "empty.txt""#,
                &[],
                &[("empty.txt", b"")],
                &[
                    "endpoints[1].auth.expected_value_file",
                    "`empty.txt`",
                    "is empty",
                ],
            ),
            (
                &format!(r#""expected_value_file": "{directory}""#),
                &[],
                &[],
                &[
                    "endpoints[1].auth.expected_value_file",
                    directory,
                    "cannot be read",
                    "not a regular file",
                ],
            ),
            (
                r#""expected_value_file": "large.txt""#,
                &[],
                &[("large.txt", &too_large)],
                &[
                    "endpoints[1].auth.expected_value_file",
                    "`large.txt`",
                    "larger than 65536 bytes",
                ],
            ),
        ];
        for (auth, variables, files, expected) in cases {
            let endpoints = format!(
                r#"{{ "base": "http://a", "path": "/a" }},
                   {{ "base": "http://a", "path": "/b", "auth": {{ "header_name": "x-key", {auth} }} }}"#
            );
            let problems = parse_with(&endpoints, variables, files).expect_err(auth);
            for part in expected {
                assert!(problems.contains(part), "{part} is missing in {problems}");
            }
            assert!(!problems.contains("kkkk"), "{problems}");
            assert!(!problems.contains("endpoints[0]"), "{problems}");
        }

        let config = parse_with(
            &locked(r#""expected_value_file": "large.txt""#),
            &[],
            &[("large.txt", &largest)],
        )
        .unwrap();
        assert_eq!(secret_of(&config, 0).len(), 65536);

        let problems = parse_with(
            r#"{ "base": "http://a", "path": "/a", "auth": { "header_name": "x", "expected_value_env": "RAPIG_A" } },
               { "base": "http://a", "path": "/b", "auth": { "header_name": "x", "expected_value_env": "RAPIG_B" } },
               { "base": "http://a", "path": "c" }"#,
            &[],
            &[],
        )
        .expect_err("the config must not load");
        assert!(!problems.contains('\n'), "{problems}");
        for part in [
            "endpoints[0].auth.expected_value_env",
            "`RAPIG_A`",
            "endpoints[1].auth.expected_value_env",
            "`RAPIG_B`",
            "endpoints[2].path",
        ] {
            assert!(problems.contains(part), "{part} is missing in {problems}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_a_variable_that_is_not_utf8_is_named() {
        use std::os::unix::ffi::OsStringExt;

        let problems = parse_with(
            &locked(r#""expected_value_env": "RAPIG_BYTES""#),
            &[("RAPIG_BYTES", OsString::from_vec(b"hunter\xff7".to_vec()))],
            &[],
        )
        .expect_err("the config must not load");

        assert!(
            problems.contains("endpoints[0].auth.expected_value_env names the variable `RAPIG_BYTES`, which is not UTF-8"),
            "{problems}"
        );
        assert!(!problems.contains("hunter"), "{problems}");
    }

    #[test]
    fn test_unusable_header_names_and_secrets_are_named_without_the_secret() {
        for name in ["x key", "", "x:key", "x\u{e9}"] {
            let problems = problems_of(&format!(
                r#"{{ "base": "http://a", "path": "/a", "auth": {{ "header_name": "{name}", "expected_value": "hunter7" }} }}"#
            ));
            assert_eq!(
                problems, "endpoints[0].auth.header_name is not a valid header name",
                "{name}"
            );
        }

        let problems = problems_of(&locked(r#""expected_value": """#));
        assert_eq!(
            problems,
            "endpoints[0].auth.expected_value must not be empty"
        );

        let cases: [(&str, Variables, Files, &str); 6] = [
            (
                r#""expected_value": " hunter7""#,
                &[],
                &[],
                "endpoints[0].auth.expected_value must not start or end",
            ),
            (
                r#""expected_value": "hunter7\t""#,
                &[],
                &[],
                "endpoints[0].auth.expected_value must not start or end",
            ),
            (
                r#""expected_value": "hun\u0001ter7""#,
                &[],
                &[],
                "endpoints[0].auth.expected_value holds a byte",
            ),
            (
                r#""expected_value_file": "key.txt""#,
                &[],
                &[("key.txt", b"hunter7\n\n")],
                "endpoints[0].auth.expected_value_file holds a byte a header value cannot hold, such as a line feed",
            ),
            (
                r#""expected_value_file": "key.txt""#,
                &[],
                &[("key.txt", b"\n")],
                "endpoints[0].auth.expected_value_file must not be empty",
            ),
            (
                r#""expected_value_env": "RAPIG_KEY""#,
                &[("RAPIG_KEY", " hunter7".into())],
                &[],
                "endpoints[0].auth.expected_value_env must not start or end with a space or a tab",
            ),
        ];
        for (auth, variables, files, expected) in cases {
            let problems = parse_with(&locked(auth), variables, files).expect_err(auth);
            assert!(problems.starts_with(expected), "{auth}: {problems}");
            assert!(!problems.contains("hunter"), "{problems}");
            assert!(!problems.contains("ter7"), "{problems}");
        }

        let config = parse_with(&locked(r#""expected_value": "a bé""#), &[], &[]).unwrap();
        assert_eq!(secret_of(&config, 0), "a b\u{e9}".as_bytes());
    }

    #[test]
    fn test_debug_of_the_config_holds_no_secret() {
        let config = parse_with(
            r#"{ "base": "http://a", "path": "/a", "auth": { "header_name": "x", "expected_value": "hunter7" } },
               { "base": "http://a", "path": "/b", "auth": { "header_name": "x", "expected_value_env": "RAPIG_KEY" } },
               { "base": "http://a", "path": "/c", "auth": { "header_name": "x", "expected_value_file": "key.txt" } }"#,
            &[("RAPIG_KEY", "hunter8".into())],
            &[("key.txt", b"hunter9\n")],
        )
        .unwrap();

        let debug = format!("{config:?}");

        for secret in ["hunter7", "hunter8", "hunter9"] {
            assert!(!debug.contains(secret), "{debug}");
        }
        assert!(debug.contains("[redacted]"), "{debug}");
        assert!(debug.contains("RAPIG_KEY"), "{debug}");
    }

    #[test]
    fn test_canonical_path_decodes_every_escape_once_and_cuts_path_parameters() {
        let cases: [(&str, &[u8]); 20] = [
            ("/api/%61dmin/x", b"/api/admin/x"),
            ("/api/%41dmin", b"/api/Admin"),
            ("/api/admin;v=1/x", b"/api/admin/x"),
            ("/api/admin%2fx", b"/api/admin/x"),
            ("/api/admin%2Fx", b"/api/admin/x"),
            ("/api//admin///x", b"/api/admin/x"),
            ("/api/%2f/admin", b"/api/admin"),
            ("/api/;x/admin", b"/api/admin"),
            ("/api/admin%3bv=1/x", b"/api/admin/x"),
            ("/a/b/", b"/a/b/"),
            ("/", b"/"),
            ("/api/%2561dmin", b"/api/%61dmin"),
            ("/a/%20b", b"/a/ b"),
            ("/a/%3fb", b"/a/?b"),
            ("/a/%3Fb", b"/a/?b"),
            ("/a/%7e%2D%5f%2E", b"/a/~-_."),
            ("/api/v1%3Aadmin", b"/api/v1:admin"),
            ("/api/a%2ab", b"/api/a*b"),
            ("/api/caf%c3%a9", "/api/caf\u{e9}".as_bytes()),
            ("/api/caf\u{e9}", "/api/caf\u{e9}".as_bytes()),
        ];
        for (path, canonical) in cases {
            assert_eq!(canonical_path(path).as_deref(), Some(canonical), "{path}");
        }
        for path in [
            "/a/%zz",
            "/a/%4",
            "/a/b%",
            "/a/%+1",
            "/a/%%41",
            "/api/admin%5cx",
            "/api/admin%5Cx",
            "/api/admin\\x",
        ] {
            assert_eq!(canonical_path(path), None, "{path}");
        }
    }

    #[test]
    fn test_endpoint_path_must_be_in_canonical_form() {
        for path in [
            "/a//b", "/a;b", "/%61", "/a\\\\b", "/a/%2fb", "/a/%zz", "/a//",
        ] {
            let problems = problems_of(&format!(r#"{{ "base": "http://a", "path": "{path}" }}"#));
            assert!(
                problems.starts_with("endpoints[0].path must be in canonical form"),
                "{path}: {problems}"
            );
        }
        for path in ["/a/", "/a%20b", "/", "/a/b", "/a%2561"] {
            let raw = format!(r#"{{ "endpoints": [{{ "base": "http://a", "path": "{path}" }}] }}"#);
            assert!(parse_config_from_str(&raw).is_ok(), "{path}");
        }
    }

    fn fixture(name: &str) -> String {
        format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    fn jwt_endpoint(jwt: &str) -> String {
        format!(r#"{{ "base": "http://a", "path": "/a", "auth": {{ "jwt": {{ {jwt} }} }} }}"#)
    }

    const HS_KEY_32: &str = "test-only-hs256-key-of-32-bytes!";

    #[test]
    fn test_jwt_config_loads_for_each_algorithm_and_key_source() {
        let cases = [
            r#""algorithm": "HS256", "key_env": "RAPIG_HS""#.to_string(),
            r#""algorithm": "HS256", "key_file": "hs.txt""#.to_string(),
            format!(
                r#""algorithm": "RS256", "key_file": "{}", "issuer": "https://issuer.example", "audience": "users-api""#,
                fixture("jwt-rs256-public.pem")
            ),
            format!(
                r#""algorithm": "ES256", "key_file": "{}""#,
                fixture("jwt-es256-public.pem")
            ),
            r#""algorithm": "RS256", "key_env": "RAPIG_RS""#.to_string(),
        ];
        let rs_public = std::fs::read_to_string(fixture("jwt-rs256-public.pem")).unwrap();
        for jwt in cases {
            let config = parse_with(
                &jwt_endpoint(&jwt),
                &[
                    ("RAPIG_HS", HS_KEY_32.into()),
                    ("RAPIG_RS", rs_public.clone().into()),
                ],
                &[("hs.txt", format!("{HS_KEY_32}\n").as_bytes())],
            )
            .unwrap_or_else(|e| panic!("{jwt}: {e}"));
            let auth = config.endpoints[0].auth.as_ref().unwrap();
            let key = auth.jwt.as_ref().unwrap().key.as_ref().unwrap();
            if jwt.contains("HS256") {
                assert_eq!(key.expose(), HS_KEY_32.as_bytes(), "{jwt}");
            }
            assert!(!format!("{config:?}").contains("BEGIN PUBLIC KEY"));
            assert!(!format!("{config:?}").contains(HS_KEY_32));
        }
    }

    #[test]
    fn test_jwt_config_problems_are_named_without_the_key() {
        let rs_private = fixture("jwt-rs256-private.pem");
        let rs_public = fixture("jwt-rs256-public.pem");
        let es_public = fixture("jwt-es256-public.pem");
        let short_key = &HS_KEY_32[..31];
        let cases = [
            (
                r#""algorithm": "HS256""#.to_string(),
                "endpoints[0].auth.jwt must hold exactly one of key_env and key_file",
            ),
            (
                r#""algorithm": "HS256", "key_env": "RAPIG_HS", "key_file": "hs.txt""#.to_string(),
                "endpoints[0].auth.jwt must hold exactly one of key_env and key_file",
            ),
            (
                r#""algorithm": "HS256", "key_env": "RAPIG_SHORT""#.to_string(),
                "endpoints[0].auth.jwt.key_env must hold a key of at least 32 bytes",
            ),
            (
                r#""algorithm": "HS256", "key_env": "RAPIG_UNSET""#.to_string(),
                "endpoints[0].auth.jwt.key_env names the variable `RAPIG_UNSET`, which is not set",
            ),
            (
                format!(r#""algorithm": "RS256", "key_file": "{es_public}""#),
                "endpoints[0].auth.jwt.key_file is not a PEM RSA public key",
            ),
            (
                format!(r#""algorithm": "ES256", "key_file": "{rs_public}""#),
                "endpoints[0].auth.jwt.key_file is not a PEM EC public key",
            ),
            (
                format!(r#""algorithm": "RS256", "key_file": "{rs_private}""#),
                "endpoints[0].auth.jwt.key_file holds a private key",
            ),
            (
                r#""algorithm": "RS256", "key_file": "hello.txt""#.to_string(),
                "endpoints[0].auth.jwt.key_file is not a PEM RSA public key",
            ),
            (
                format!(r#""algorithm": "ES256", "key_file": "{es_public}", "issuer": """#),
                "endpoints[0].auth.jwt.issuer must not be empty",
            ),
            (
                format!(r#""algorithm": "ES256", "key_file": "{es_public}", "audience": """#),
                "endpoints[0].auth.jwt.audience must not be empty",
            ),
        ];
        for (jwt, expected) in cases {
            let problems = parse_with(
                &jwt_endpoint(&jwt),
                &[
                    ("RAPIG_HS", HS_KEY_32.into()),
                    ("RAPIG_SHORT", short_key.into()),
                ],
                &[("hello.txt", b"hello"), ("hs.txt", HS_KEY_32.as_bytes())],
            )
            .expect_err(&jwt);
            assert!(problems.starts_with(expected), "{jwt}: {problems}");
            assert!(!problems.contains("test-only"), "{problems}");
            assert!(!problems.contains("MII"), "{problems}");
        }

        let problems = problems_of(
            r#"{ "base": "http://a", "path": "/a", "auth": { "header_name": "x", "expected_value": "y",
                 "jwt": { "algorithm": "HS256", "key_env": "RAPIG_HS" } } }"#,
        );
        assert_eq!(
            problems,
            "endpoints[0].auth must hold exactly one of the header form and jwt"
        );

        for algorithm in ["none", "HS384", "RS512", "hs256"] {
            let error = parse_config_from_str(&format!(
                r#"{{ "endpoints": [{}] }}"#,
                jwt_endpoint(&format!(r#""algorithm": "{algorithm}", "key_env": "X""#))
            ))
            .expect_err(algorithm);
            assert!(error.contains("unknown variant"), "{algorithm}: {error}");
        }
        let error = parse_config_from_str(&format!(
            r#"{{ "endpoints": [{}] }}"#,
            jwt_endpoint(r#""algorithm": "HS256", "key": "abc""#)
        ))
        .expect_err("key is not a field");
        assert!(error.contains("unknown field `key`"), "{error}");
    }

    #[test]
    fn test_hs256_key_of_32_bytes_loads_without_its_line_ending() {
        let config = parse_with(
            &jwt_endpoint(r#""algorithm": "HS256", "key_file": "hs.txt""#),
            &[],
            &[("hs.txt", format!("{HS_KEY_32}\r\n").as_bytes())],
        )
        .unwrap();
        let jwt = config.endpoints[0]
            .auth
            .as_ref()
            .unwrap()
            .jwt
            .as_ref()
            .unwrap();
        assert_eq!(jwt.key.as_ref().unwrap().expose().len(), 32);

        let problems = parse_with(
            &jwt_endpoint(r#""algorithm": "HS256", "key_file": "hs.txt""#),
            &[],
            &[("hs.txt", format!("{}\n", &HS_KEY_32[..31]).as_bytes())],
        )
        .expect_err("31 bytes must not load");
        assert!(problems.contains("at least 32 bytes"), "{problems}");
    }

    fn cors_endpoint(cors: &str) -> String {
        format!(r#"{{ "base": "http://a", "path": "/a", "cors": {{ {cors} }} }}"#)
    }

    #[test]
    fn test_cors_config_loads_with_defaults() {
        let raw = format!(
            r#"{{ "endpoints": [{}, {}] }}"#,
            cors_endpoint(
                r#""allow_origins": ["https://app.example", "http://localhost:5173"], "allow_methods": ["GET"]"#
            ),
            r#"{ "base": "http://a", "path": "/b", "cors": { "allow_origins": ["*"], "allow_methods": ["GET", "POST"],
                 "allow_headers": ["authorization"], "expose_headers": ["x-total"], "max_age_s": 86400 } }"#
        );
        let config = parse_config_from_str(&raw).unwrap();
        let cors = config.endpoints[0].cors.as_ref().unwrap();
        assert!(cors.allow_headers.is_empty());
        assert!(cors.expose_headers.is_empty());
        assert!(!cors.allow_credentials);
        assert_eq!(cors.max_age_s, None);
        assert_eq!(
            config.endpoints[1].cors.as_ref().unwrap().max_age_s,
            Some(86400)
        );

        for max_age_s in [0, 86400] {
            let raw = format!(
                r#"{{ "endpoints": [{}] }}"#,
                cors_endpoint(&format!(
                    r#""allow_origins": ["https://app.example"], "allow_methods": ["GET"], "max_age_s": {max_age_s}"#
                ))
            );
            assert!(parse_config_from_str(&raw).is_ok(), "{max_age_s}");
        }
    }

    #[test]
    fn test_cors_config_problems_are_named() {
        let get = r#""allow_methods": ["GET"]"#;
        let cases = [
            (
                format!(r#""allow_origins": [], {get}"#),
                "endpoints[0].cors.allow_origins must not be empty".to_string(),
            ),
            (
                format!(r#""allow_origins": ["*", "https://a.example"], {get}"#),
                "endpoints[0].cors.allow_origins must be exactly".to_string(),
            ),
            (
                format!(r#""allow_origins": ["*"], {get}, "allow_credentials": true"#),
                "endpoints[0].cors.allow_credentials cannot be true when allow_origins is [\"*\"]"
                    .to_string(),
            ),
            (
                format!(r#""allow_origins": ["https://a.example", "https://a.example"], {get}"#),
                "endpoints[0].cors.allow_origins[1] is already in the list".to_string(),
            ),
            (
                r#""allow_origins": ["https://a.example"], "allow_methods": []"#.to_string(),
                "endpoints[0].cors.allow_methods must not be empty".to_string(),
            ),
            (
                r#""allow_origins": ["https://a.example"], "allow_methods": ["FETCH"]"#.to_string(),
                "endpoints[0].cors.allow_methods must hold only".to_string(),
            ),
            (
                format!(
                    r#""allow_origins": ["https://a.example"], {get}, "allow_headers": ["x y"]"#
                ),
                "endpoints[0].cors.allow_headers must hold only header names".to_string(),
            ),
            (
                format!(
                    r#""allow_origins": ["https://a.example"], {get}, "expose_headers": ["x-a", "X-A"]"#
                ),
                "endpoints[0].cors.expose_headers must not hold a name twice".to_string(),
            ),
            (
                format!(r#""allow_origins": ["https://a.example"], {get}, "max_age_s": 86401"#),
                "endpoints[0].cors.max_age_s must be from 0 to 86400".to_string(),
            ),
        ];
        for (cors, expected) in cases {
            let problems = problems_of(&cors_endpoint(&cors));
            assert!(problems.starts_with(&expected), "{cors}: {problems}");
        }

        for (position, origin) in [
            "https://app.example/",
            "https://App.Example",
            "https://app.example:443",
            "http://app.example:80",
            "app.example",
            "null",
            "ftp://a",
            "https://user@app.example",
            "https://app.example/x",
        ]
        .into_iter()
        .enumerate()
        {
            let problems = problems_of(&cors_endpoint(&format!(
                r#""allow_origins": ["https://ok.example", "{origin}"], {get}"#
            )));
            assert_eq!(
                problems,
                "endpoints[0].cors.allow_origins[1] is not an origin in canonical form, such as `https://app.example`",
                "{position} {origin}"
            );
        }

        let error =
            parse_config_from_str(&format!(r#"{{ "endpoints": [{}] }}"#, cors_endpoint(get)))
                .expect_err("allow_origins is required");
        assert!(error.contains("missing field `allow_origins`"), "{error}");
        let error = parse_config_from_str(&format!(
            r#"{{ "endpoints": [{}] }}"#,
            cors_endpoint(r#""allow_origin": ["https://a.example"], "allow_methods": ["GET"]"#)
        ))
        .expect_err("allow_origin is not a field");
        assert!(error.contains("unknown field `allow_origin`"), "{error}");
    }

    #[test]
    fn test_two_spellings_of_one_endpoint_path_are_the_same_path() {
        for (first, second) in [
            ("/api/v1:admin", "/api/v1%3Aadmin"),
            ("/api/caf%C3%A9", "/api/caf%c3%a9"),
            ("/api/a*b", "/api/a%2Ab"),
            ("/api/a%2ab", "/api/a%2Ab"),
        ] {
            let problems = problems_of(&format!(
                r#"{{ "base": "http://a", "path": "{first}" }}, {{ "base": "http://a", "path": "{second}" }}"#
            ));
            assert_eq!(
                problems, "endpoints[0].path and endpoints[1].path are the same",
                "{first} {second}"
            );
        }
        for path in ["/a%3bb", "/a%5cb", "/a\\\\b"] {
            let problems = problems_of(&format!(r#"{{ "base": "http://a", "path": "{path}" }}"#));
            assert!(
                problems.starts_with("endpoints[0].path must be in canonical form"),
                "{path}: {problems}"
            );
        }
    }

    #[test]
    fn test_a_secret_file_is_read_up_to_one_byte_over_the_limit() {
        let path = std::env::temp_dir().join(format!("rapig-large-secret-{}", std::process::id()));
        std::fs::write(&path, vec![b'k'; 70000]).unwrap();
        let bytes = read_secret_file(path.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(bytes.len(), 65537);
        for special in ["/dev/zero", "/dev/null", env!("CARGO_MANIFEST_DIR")] {
            let error = read_secret_file(special).expect_err(special);
            assert_eq!(error.to_string(), "it is not a regular file", "{special}");
        }
    }
}
