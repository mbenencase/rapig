mod export;
mod metrics;
mod parser;
mod reload;
mod tls;
mod trace;

use axum::body::Body;
use axum::{
    Router,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use parser::Config;
use std::{
    collections::HashMap,
    io::Write,
    net::{IpAddr, Ipv6Addr},
    process::ExitCode,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tls::Peer;
use tokio::sync::Semaphore;
use tower::{Layer, ServiceExt, util::MapRequestLayer};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};

static REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
const MAX_REQUEST_ID_BYTES: usize = 128;
const MAX_TARGET_BYTES: usize = 8192;
const MAX_HEADER_BYTES: usize = 16384;
const JWT_LEEWAY_SECONDS: u64 = 60;
const DEFAULT_CONFIG_PATH: &str = "./config.json";
const DEFAULT_LISTEN_ADDR: &str = "0.0.0.0:3000";
const DEFAULT_LOG_LEVEL: &str = "info";
const DEFAULT_SHUTDOWN_TIMEOUT: &str = "25";
const MAX_SHUTDOWN_TIMEOUT_SECS: u64 = 3600;
const MAX_TRACKED_CLIENTS: usize = 100_000;
const NANOS_PER_SECOND: u128 = 1_000_000_000;
const RETRY_BUDGET_HUNDREDTHS: u64 = 1000;
const RETRY_HUNDREDTHS: u64 = 100;
const RETRYABLE_METHODS: [Method; 6] = [
    Method::GET,
    Method::HEAD,
    Method::OPTIONS,
    Method::TRACE,
    Method::PUT,
    Method::DELETE,
];
const HOP_BY_HOP_HEADERS: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

struct InFlight;

impl InFlight {
    fn start() -> Self {
        IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
}

struct AppState {
    config: Config,
    global_limit: Option<Arc<Semaphore>>,
    routes: Vec<Route>,
    metrics: metrics::Metrics,
    exporter: Option<export::Exporter>,
}

#[derive(Clone)]
struct Ids {
    request: String,
    trace: String,
}

struct HeaderAuth {
    name: HeaderName,
    digest: aws_lc_rs::digest::Digest,
}

fn sha256(bytes: &[u8]) -> aws_lc_rs::digest::Digest {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes)
}

fn header_auth_passes(auth: &HeaderAuth, headers: &HeaderMap) -> bool {
    headers.get(&auth.name).is_some_and(|value| {
        aws_lc_rs::constant_time::verify_slices_are_equal(
            sha256(value.as_bytes()).as_ref(),
            auth.digest.as_ref(),
        )
        .is_ok()
    })
}

struct JwtAuth {
    key: jsonwebtoken::DecodingKey,
    validation: jsonwebtoken::Validation,
}

enum Auth {
    Header(HeaderAuth),
    Jwt(Box<JwtAuth>),
}

enum JwtRefusal {
    Missing,
    Invalid(&'static str),
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return None;
    };
    let (scheme, token) = value.to_str().ok()?.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

fn jwt_auth_check(auth: &JwtAuth, headers: &HeaderMap) -> Result<(), JwtRefusal> {
    use jsonwebtoken::errors::ErrorKind;

    let token = bearer_token(headers).ok_or(JwtRefusal::Missing)?;
    jsonwebtoken::decode::<serde_json::Value>(token, &auth.key, &auth.validation)
        .map(|_| ())
        .map_err(|e| {
            JwtRefusal::Invalid(match e.kind() {
                ErrorKind::InvalidAlgorithm => "algorithm",
                ErrorKind::InvalidSignature
                | ErrorKind::InvalidEcdsaKey
                | ErrorKind::InvalidRsaKey(_) => "signature",
                ErrorKind::ExpiredSignature => "expired",
                ErrorKind::ImmatureSignature => "not_yet_valid",
                ErrorKind::InvalidIssuer => "issuer",
                ErrorKind::InvalidAudience => "audience",
                ErrorKind::MissingRequiredClaim(_) | ErrorKind::InvalidClaimFormat(_) => "claims",
                _ => "malformed",
            })
        })
}

fn cors_layer(cors: &parser::Cors) -> CorsLayer {
    let header_names = |names: &[String]| -> Vec<HeaderName> {
        names
            .iter()
            .filter_map(|name| HeaderName::from_bytes(name.as_bytes()).ok())
            .collect()
    };
    let origin = if cors.allow_origins == ["*"] {
        AllowOrigin::any()
    } else {
        AllowOrigin::list(
            cors.allow_origins
                .iter()
                .filter_map(|origin| HeaderValue::from_str(origin).ok()),
        )
    };
    let mut layer = CorsLayer::new()
        .allow_origin(origin)
        .allow_methods(
            cors.allow_methods
                .iter()
                .filter_map(|method| Method::from_bytes(method.as_bytes()).ok())
                .collect::<Vec<_>>(),
        )
        .allow_credentials(cors.allow_credentials);
    if !cors.allow_headers.is_empty() {
        layer = layer.allow_headers(header_names(&cors.allow_headers));
    }
    if !cors.expose_headers.is_empty() {
        layer = layer.expose_headers(header_names(&cors.expose_headers));
    }
    if let Some(max_age_s) = cors.max_age_s {
        layer = layer.max_age(Duration::from_secs(max_age_s));
    }
    layer
}

fn jwt_auth(index: usize, jwt: &parser::JwtConfig) -> Result<JwtAuth, String> {
    use jsonwebtoken::{Algorithm, DecodingKey, Validation};

    let unusable = |_| format!("endpoints[{index}].auth.jwt key is not usable");
    let Some(key) = &jwt.key else {
        return Err(format!("endpoints[{index}].auth.jwt holds no usable key"));
    };
    let (algorithm, key) = match jwt.algorithm {
        parser::JwtAlgorithm::Hs256 => (
            Algorithm::HS256,
            DecodingKey::from_secret(key.expose()).map_err(unusable)?,
        ),
        parser::JwtAlgorithm::Rs256 => (
            Algorithm::RS256,
            DecodingKey::from_rsa_pem(key.expose()).map_err(unusable)?,
        ),
        parser::JwtAlgorithm::Es256 => (
            Algorithm::ES256,
            DecodingKey::from_ec_pem(key.expose()).map_err(unusable)?,
        ),
    };
    let mut validation = Validation::new(algorithm);
    validation.leeway = JWT_LEEWAY_SECONDS;
    validation.validate_exp = true;
    validation.validate_nbf = true;
    validation.validate_aud = true;
    if let Some(issuer) = &jwt.issuer {
        validation.set_issuer(&[issuer]);
        validation.required_spec_claims.insert("iss".to_string());
    }
    if let Some(audience) = &jwt.audience {
        validation.set_audience(&[audience]);
        validation.required_spec_claims.insert("aud".to_string());
    }
    Ok(JwtAuth { key, validation })
}

struct Route {
    auth: Option<Auth>,
    cors: Option<CorsLayer>,
    runtime: Arc<Runtime>,
    in_flight: prometheus::IntGauge,
}

struct Runtime {
    client: reqwest::Client,
    limit: Option<Arc<Semaphore>>,
    limiter: Option<RateLimiter>,
    targets: TargetSet,
    budget: Option<RetryBudget>,
}

fn same_runtime(old: &parser::Endpoint, new: &parser::Endpoint) -> bool {
    old.path == new.path
        && old.targets() == new.targets()
        && old.timeouts == new.timeouts
        && old.max_concurrent_requests == new.max_concurrent_requests
        && old.rate_limit == new.rate_limit
        && old.circuit_breaker == new.circuit_breaker
        && old.retries == new.retries
}

struct RetryBudget {
    percent: u64,
    hundredths: Mutex<u64>,
}

impl RetryBudget {
    fn new(percent: u64) -> Self {
        Self {
            percent,
            hundredths: Mutex::new(RETRY_BUDGET_HUNDREDTHS),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, u64> {
        self.hundredths.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn deposit(&self) {
        let mut hundredths = self.lock();
        *hundredths = (*hundredths + self.percent).min(RETRY_BUDGET_HUNDREDTHS);
    }

    fn refund(&self) {
        let mut hundredths = self.lock();
        *hundredths = (*hundredths + RETRY_HUNDREDTHS).min(RETRY_BUDGET_HUNDREDTHS);
    }

    fn withdraw(&self) -> bool {
        let mut hundredths = self.lock();
        let granted = *hundredths >= RETRY_HUNDREDTHS;
        if granted {
            *hundredths -= RETRY_HUNDREDTHS;
        }
        granted
    }
}

enum AttemptError {
    Timeout(&'static str),
    TooLarge,
    TrialTaken,
    Failed(reqwest::Error),
    ClientGone(reqwest::Error),
}

impl AttemptError {
    fn metric_label(&self) -> Option<&'static str> {
        match self {
            Self::Timeout("connect") => Some("connect"),
            Self::Timeout(_) => Some("timeout"),
            Self::Failed(e) if e.is_connect() => Some("connect"),
            Self::Failed(_) => Some("failed"),
            Self::TooLarge | Self::TrialTaken | Self::ClientGone(_) => None,
        }
    }
}

struct TargetSet {
    endpoint: String,
    breaker: Option<(u64, Duration)>,
    rotation: Mutex<Rotation>,
}

struct Rotation {
    last: Option<usize>,
    targets: Vec<Target>,
}

#[derive(Clone, Copy)]
struct Target {
    health: Health,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Health {
    Closed(u64),
    Open(Instant),
    HalfOpen(Instant),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    Success,
    Failure,
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Claim {
    Waiting,
    Taken(u64),
    Refused,
}

struct Ticket<'a> {
    set: &'a TargetSet,
    index: usize,
    generation: u64,
    claim: Option<Arc<Mutex<Claim>>>,
    settled: bool,
}

fn lock_claim(claim: &Mutex<Claim>) -> std::sync::MutexGuard<'_, Claim> {
    claim.lock().unwrap_or_else(|e| e.into_inner())
}

impl Ticket<'_> {
    fn current(&self) -> Option<u64> {
        match self.claim.as_deref().map(|claim| *lock_claim(claim)) {
            None => Some(self.generation),
            Some(Claim::Taken(generation)) => Some(generation),
            Some(Claim::Waiting | Claim::Refused) => None,
        }
    }

    fn refused(&self) -> bool {
        self.claim
            .as_deref()
            .is_some_and(|claim| *lock_claim(claim) == Claim::Refused)
    }

    fn report(mut self, outcome: Outcome, now: Instant) {
        self.settled = true;
        if let Some(generation) = self.current() {
            self.set.settle(self.index, generation, outcome, now);
        }
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        if !self.settled
            && let Some(generation) = self.current()
        {
            self.set
                .settle(self.index, generation, Outcome::Nothing, Instant::now());
        }
    }
}

#[derive(Clone)]
struct PendingTrial {
    state: Arc<AppState>,
    route: usize,
    target: usize,
    generation: u64,
    claim: Arc<Mutex<Claim>>,
}

impl PendingTrial {
    fn take(&self) -> bool {
        let mut claim = lock_claim(&self.claim);
        if *claim == Claim::Waiting {
            *claim = self.state.routes[self.route]
                .runtime
                .targets
                .claim(self.target, self.generation)
                .map_or(Claim::Refused, Claim::Taken);
        }
        *claim != Claim::Refused
    }
}

impl TargetSet {
    fn new(endpoint: &parser::Endpoint) -> Self {
        let closed = Target {
            health: Health::Closed(0),
            generation: 0,
        };
        Self {
            endpoint: endpoint.path.clone(),
            breaker: endpoint
                .circuit_breaker
                .as_ref()
                .map(|breaker| (breaker.failures, Duration::from_millis(breaker.open_ms))),
            rotation: Mutex::new(Rotation {
                last: None,
                targets: vec![closed; endpoint.targets().len()],
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Rotation> {
        self.rotation.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pick(&self, now: Instant, tried: &[usize], whole: bool) -> Option<Ticket<'_>> {
        let mut rotation = self.lock();
        let count = rotation.targets.len();
        let start = rotation.last.map_or(0, |last| last + 1);
        let admits = |index: &usize| match rotation.targets[*index].health {
            Health::Closed(_) => true,
            Health::Open(until) => now >= until,
            Health::HalfOpen(_) => false,
        };
        let order = (start..start + count).map(|position| position % count);
        let index = order
            .clone()
            .filter(|index| !tried.contains(index))
            .find(admits)
            .or_else(|| order.clone().find(admits))?;
        rotation.last = Some(index);
        let target = &mut rotation.targets[index];
        let mut claim = None;
        if let Health::Open(until) = target.health {
            if whole {
                target.health = Health::HalfOpen(until);
                target.generation += 1;
            } else {
                claim = Some(Arc::new(Mutex::new(Claim::Waiting)));
            }
        }
        Some(Ticket {
            set: self,
            index,
            generation: target.generation,
            claim,
            settled: false,
        })
    }

    fn claim(&self, index: usize, generation: u64) -> Option<u64> {
        let mut rotation = self.lock();
        let target = &mut rotation.targets[index];
        match target.health {
            Health::Open(until) if target.generation == generation => {
                target.health = Health::HalfOpen(until);
                target.generation += 1;
                Some(target.generation)
            }
            Health::Closed(_) => Some(target.generation),
            _ => None,
        }
    }

    fn settle(&self, index: usize, generation: u64, outcome: Outcome, now: Instant) {
        let Some((failures, open)) = self.breaker else {
            return;
        };
        let (before, after) = {
            let mut rotation = self.lock();
            let target = &mut rotation.targets[index];
            if target.generation != generation {
                return;
            }
            let before = target.health;
            target.health = match (before, outcome) {
                (Health::Closed(count), Outcome::Failure) if count + 1 < failures => {
                    Health::Closed(count + 1)
                }
                (Health::Closed(_) | Health::HalfOpen(_), Outcome::Failure) => {
                    Health::Open(now.checked_add(open).unwrap_or(now))
                }
                (Health::Closed(_) | Health::HalfOpen(_), Outcome::Success) => Health::Closed(0),
                (Health::HalfOpen(until), Outcome::Nothing) => Health::Open(until),
                (health, _) => health,
            };
            if std::mem::discriminant(&before) != std::mem::discriminant(&target.health) {
                target.generation += 1;
            }
            (before, target.health)
        };
        match (before, after, outcome) {
            (_, Health::Open(_), Outcome::Failure) => tracing::warn!(
                "gateway.endpoint" = %self.endpoint,
                "gateway.target" = index,
                "Circuit breaker opened"
            ),
            (Health::HalfOpen(_), Health::Closed(_), _) => tracing::info!(
                "gateway.endpoint" = %self.endpoint,
                "gateway.target" = index,
                "Circuit breaker closed"
            ),
            _ => {}
        }
    }
}

struct RateLimiter {
    requests: u128,
    period_ns: u128,
    max_clients: usize,
    epoch: Instant,
    buckets: Mutex<Buckets>,
}

#[derive(Default)]
struct Buckets {
    full_at: HashMap<Option<IpAddr>, u128>,
    last_sweep: Option<Instant>,
}

impl RateLimiter {
    fn new(rate_limit: &parser::RateLimit, max_clients: usize) -> Self {
        Self {
            requests: u128::from(rate_limit.requests),
            period_ns: u128::from(rate_limit.per_seconds) * NANOS_PER_SECOND,
            max_clients,
            epoch: Instant::now(),
            buckets: Mutex::default(),
        }
    }

    fn take(&self, client: Option<IpAddr>, now: Instant) -> Result<(), u64> {
        let now_scaled = now.saturating_duration_since(self.epoch).as_nanos() * self.requests;
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());

        if !buckets.full_at.contains_key(&client) && buckets.full_at.len() >= self.max_clients {
            let may_sweep = buckets
                .last_sweep
                .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(1));
            if may_sweep {
                buckets.full_at.retain(|_, full_at| *full_at > now_scaled);
                buckets.last_sweep = Some(now);
            }
            if buckets.full_at.len() >= self.max_clients {
                return Ok(());
            }
        }

        let full_at = buckets
            .full_at
            .get(&client)
            .copied()
            .unwrap_or(0)
            .max(now_scaled);
        let next = full_at + self.period_ns;
        let window = self.period_ns * self.requests;
        if next - now_scaled > window {
            let wait = (next - now_scaled - window).div_ceil(self.requests * NANOS_PER_SECOND);
            return Err(u64::try_from(wait).unwrap_or(u64::MAX));
        }
        buckets.full_at.insert(client, next);
        Ok(())
    }
}

fn rate_limit_client(peer: Option<IpAddr>) -> Option<IpAddr> {
    peer.map(|ip| match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from(u128::from(ip) & (u128::MAX << 64))),
        ip => ip,
    })
}

struct Settings {
    listen_addr: String,
    config_path: String,
    log_level: tracing::Level,
    shutdown_timeout: u64,
    tls: Option<(String, String)>,
    metrics_addr: Option<String>,
    otlp_endpoint: Option<String>,
}

enum Startup {
    Run(Settings),
    Print(String),
}

fn usage() -> String {
    format!(
        "Usage: rapig [OPTIONS]

Options:
  --listen-addr <addr>  Address to listen on [env: RAPIG_LISTEN_ADDR] [default: {DEFAULT_LISTEN_ADDR}]
  --config <path>       Config file to read [env: RAPIG_CONFIG] [default: {DEFAULT_CONFIG_PATH}]
  --log-level <level>   One of trace, debug, info, warn, error [env: RAPIG_LOG_LEVEL] [default: {DEFAULT_LOG_LEVEL}]
  --shutdown-timeout <seconds>
                        Seconds to let in-flight requests finish after SIGTERM or SIGINT, from 0 to {MAX_SHUTDOWN_TIMEOUT_SECS} [env: RAPIG_SHUTDOWN_TIMEOUT] [default: {DEFAULT_SHUTDOWN_TIMEOUT}]
  --tls-cert <path>     TLS certificate chain, PEM; with --tls-key the gateway serves only HTTPS [env: RAPIG_TLS_CERT] [default: none, plain HTTP]
  --tls-key <path>      TLS private key, PEM; with --tls-cert the gateway serves only HTTPS [env: RAPIG_TLS_KEY] [default: none, plain HTTP]
  --metrics-addr <addr> Address to serve /metrics on, in plain HTTP [env: RAPIG_METRICS_ADDR] [default: none, no metrics]
  --otlp-endpoint <url> Base URL of an OTLP collector, such as http://collector:4318; spans go to <url>/v1/traces [env: RAPIG_OTLP_ENDPOINT] [default: none, no tracing]
  --help                Print this help
  --version             Print the version"
    )
}

fn parse_log_level(value: &str) -> Result<tracing::Level, String> {
    match value.to_ascii_lowercase().as_str() {
        "trace" => Ok(tracing::Level::TRACE),
        "debug" => Ok(tracing::Level::DEBUG),
        "info" => Ok(tracing::Level::INFO),
        "warn" => Ok(tracing::Level::WARN),
        "error" => Ok(tracing::Level::ERROR),
        _ => Err(format!(
            "invalid log level `{value}`: expected one of trace, debug, info, warn, error"
        )),
    }
}

fn parse_shutdown_timeout(value: &str) -> Result<u64, String> {
    value
        .parse()
        .ok()
        .filter(|seconds| *seconds <= MAX_SHUTDOWN_TIMEOUT_SECS)
        .ok_or_else(|| {
            format!(
                "invalid shutdown timeout `{value}`: expected a whole number of seconds from 0 to {MAX_SHUTDOWN_TIMEOUT_SECS}"
            )
        })
}

fn otlp_traces_url(value: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(value)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .filter(|url| url.host_str().is_some_and(|host| !host.is_empty()))
        .ok_or("`--otlp-endpoint` must be an absolute http or https URL with a host")?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("`--otlp-endpoint` must not hold user information".to_string());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("`--otlp-endpoint` must not hold a query string or a fragment".to_string());
    }
    if url.path().trim_end_matches('/').ends_with("/v1/traces") {
        return Err(
            "`--otlp-endpoint` must be the base address of the collector, without `/v1/traces`"
                .to_string(),
        );
    }
    Ok(format!("{}/v1/traces", url.as_str().trim_end_matches('/')))
}

fn resolve_settings() -> Result<Startup, String> {
    let mut listen_addr = None;
    let mut config_path = None;
    let mut log_level = None;
    let mut shutdown_timeout = None;
    let mut tls_cert = None;
    let mut tls_key = None;
    let mut metrics_addr = None;
    let mut otlp_endpoint = None;

    let mut args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned());
    while let Some(arg) = args.next() {
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let setting = match name {
            "--help" => return Ok(Startup::Print(usage())),
            "--version" => {
                return Ok(Startup::Print(format!(
                    "rapig {}",
                    env!("CARGO_PKG_VERSION")
                )));
            }
            "--listen-addr" => &mut listen_addr,
            "--config" => &mut config_path,
            "--log-level" => &mut log_level,
            "--shutdown-timeout" => &mut shutdown_timeout,
            "--tls-cert" => &mut tls_cert,
            "--tls-key" => &mut tls_key,
            "--metrics-addr" => &mut metrics_addr,
            "--otlp-endpoint" => &mut otlp_endpoint,
            _ => return Err(format!("unknown argument `{name}`")),
        };
        let value = inline_value.or_else(|| args.next().filter(|next| !next.starts_with("--")));
        let Some(value) = value else {
            return Err(format!("flag `{name}` needs a value"));
        };
        *setting = Some(value);
    }

    let optional = |flag: Option<String>, variable: &str| {
        flag.or_else(|| {
            std::env::var_os(variable)
                .filter(|value| !value.is_empty())
                .map(|value| value.to_string_lossy().into_owned())
        })
    };
    let or_variable = |flag: Option<String>, variable: &str, default: &str| {
        optional(flag, variable).unwrap_or_else(|| default.to_string())
    };
    let tls = match (
        optional(tls_cert, "RAPIG_TLS_CERT"),
        optional(tls_key, "RAPIG_TLS_KEY"),
    ) {
        (Some(cert), Some(key)) => Some((cert, key)),
        (None, None) => None,
        _ => {
            return Err(
                "`--tls-cert` and `--tls-key` must be set together, by flag or by RAPIG_TLS_CERT and RAPIG_TLS_KEY"
                    .to_string(),
            );
        }
    };

    Ok(Startup::Run(Settings {
        listen_addr: or_variable(listen_addr, "RAPIG_LISTEN_ADDR", DEFAULT_LISTEN_ADDR),
        config_path: or_variable(config_path, "RAPIG_CONFIG", DEFAULT_CONFIG_PATH),
        log_level: parse_log_level(&or_variable(
            log_level,
            "RAPIG_LOG_LEVEL",
            DEFAULT_LOG_LEVEL,
        ))?,
        shutdown_timeout: parse_shutdown_timeout(&or_variable(
            shutdown_timeout,
            "RAPIG_SHUTDOWN_TIMEOUT",
            DEFAULT_SHUTDOWN_TIMEOUT,
        ))?,
        tls,
        metrics_addr: optional(metrics_addr, "RAPIG_METRICS_ADDR"),
        otlp_endpoint: optional(otlp_endpoint, "RAPIG_OTLP_ENDPOINT")
            .map(|value| otlp_traces_url(&value))
            .transpose()?,
    }))
}

fn init_logging(level: tracing::Level) {
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_max_level(level)
        .init();
}

#[cfg(unix)]
struct Signals {
    terminate: tokio::signal::unix::Signal,
    interrupt: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    fn install() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
        })
    }

    async fn next(&mut self) -> &'static str {
        tokio::select! {
            _ = self.terminate.recv() => "SIGTERM",
            _ = self.interrupt.recv() => "SIGINT",
        }
    }
}

#[cfg(windows)]
struct Signals(tokio::signal::windows::CtrlC);

#[cfg(windows)]
impl Signals {
    fn install() -> std::io::Result<Self> {
        tokio::signal::windows::ctrl_c().map(Self)
    }

    async fn next(&mut self) -> &'static str {
        self.0.recv().await;
        "Ctrl-C"
    }
}

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(e) => {
            init_logging(tracing::Level::INFO);
            tracing::error!("error" = %e, "Failed to start the async runtime");
            return ExitCode::FAILURE;
        }
    };
    let code = runtime.block_on(run());
    runtime.shutdown_background();
    code
}

async fn run() -> ExitCode {
    let hangup = reload::Hangup::install();
    let settings = match resolve_settings() {
        Ok(Startup::Run(settings)) => settings,
        Ok(Startup::Print(text)) => {
            let _ = writeln!(std::io::stdout(), "{text}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            init_logging(tracing::Level::INFO);
            tracing::error!("error" = %e, "Failed to read the startup settings");
            return ExitCode::FAILURE;
        }
    };
    init_logging(settings.log_level);

    let reload::Reading { config, digest } = reload::read(&settings.config_path);
    let config = match config {
        Ok(config) => config,
        Err(e) => {
            tracing::error!(
                "gateway.config_path" = %settings.config_path,
                "error" = %e,
                "Failed to load the config file"
            );
            return ExitCode::FAILURE;
        }
    };

    let export = match &settings.otlp_endpoint {
        None => None,
        Some(url) => match export::Exporter::start(url.clone(), export::LIMITS) {
            Ok(export) => Some(export),
            Err(e) => {
                tracing::error!("error" = %e, "Failed to start the trace exporter");
                return ExitCode::FAILURE;
            }
        },
    };

    let exporter = export.as_ref().map(|(exporter, _)| exporter.clone());
    let (app, metrics_app, reloader) = match gateway(config, exporter) {
        Ok(routers) => routers,
        Err(e) => {
            tracing::error!("error" = %e, "Failed to build the upstream clients");
            return ExitCode::FAILURE;
        }
    };

    let mut signals = match Signals::install() {
        Ok(signals) => signals,
        Err(e) => {
            tracing::error!("error" = %e, "Failed to install the shutdown signal handlers");
            return ExitCode::FAILURE;
        }
    };
    let hangup = match hangup {
        Ok(hangup) => hangup,
        Err(e) => {
            tracing::error!("error" = %e, "Failed to install the reload signal handler");
            return ExitCode::FAILURE;
        }
    };

    let acceptor = match &settings.tls {
        None => None,
        Some((cert, key)) => match tls::acceptor(cert, key) {
            Ok(acceptor) => Some(acceptor),
            Err(tls::TlsError::Cert(cause)) => {
                tracing::error!(
                    "gateway.tls_cert" = %cert,
                    "error" = %cause,
                    "Failed to load the TLS certificate"
                );
                return ExitCode::FAILURE;
            }
            Err(tls::TlsError::Key(cause)) => {
                tracing::error!(
                    "gateway.tls_key" = %key,
                    "error" = %cause,
                    "Failed to load the TLS key"
                );
                return ExitCode::FAILURE;
            }
        },
    };

    let listener = match tokio::net::TcpListener::bind(&settings.listen_addr).await {
        Ok(listener) => listener,
        Err(e) => {
            tracing::error!(
                "gateway.listen_addr" = %settings.listen_addr,
                "error" = %e,
                "Failed to bind the listen address"
            );
            return ExitCode::FAILURE;
        }
    };

    let metrics_listener = match &settings.metrics_addr {
        None => None,
        Some(metrics_addr) => match tokio::net::TcpListener::bind(metrics_addr).await {
            Ok(listener) => Some(listener),
            Err(e) => {
                tracing::error!(
                    "gateway.metrics_addr" = %metrics_addr,
                    "error" = %e,
                    "Failed to bind the metrics address"
                );
                return ExitCode::FAILURE;
            }
        },
    };

    tracing::info!(
        "gateway.shutdown_timeout_s" = settings.shutdown_timeout,
        "gateway.tls" = acceptor.is_some(),
        "gateway.metrics" = metrics_listener.is_some(),
        "gateway.tracing" = settings.otlp_endpoint.is_some(),
        "Gateway listening on {}",
        settings.listen_addr
    );

    let metrics_server = metrics_listener
        .map(|listener| tokio::spawn(axum::serve(listener, metrics_app).into_future()));
    let watcher = tokio::spawn(reload::watch(
        reloader.clone(),
        settings.config_path.clone(),
        hangup,
        reload::Poll::new(digest),
        reload::POLL_INTERVAL,
    ));

    let (drain, draining) = tokio::sync::oneshot::channel::<()>();
    let mut server = match acceptor {
        None => serve(listener, app, draining),
        Some(acceptor) => serve(
            tls::TlsListener::new(listener, acceptor, tls::HANDSHAKE_TIMEOUT),
            app,
            draining,
        ),
    };

    let served = tokio::select! {
        served = &mut server => served,
        signal = signals.next() => {
            reloader.stop();
            watcher.abort();
            tracing::info!("gateway.signal" = signal, "Shutdown signal received");
            if let Some(metrics_server) = &metrics_server {
                metrics_server.abort();
            }
            let deadline =
                tokio::time::Instant::now() + Duration::from_secs(settings.shutdown_timeout);
            let _ = drain.send(());
            let (served, interrupted) = tokio::select! {
                served = &mut server => (served, false),
                () = tokio::time::sleep_until(deadline) => {
                    if IN_FLIGHT.load(Ordering::SeqCst) > 0 {
                        tracing::warn!("Shutdown timeout passed");
                    }
                    (Ok(()), false)
                }
                _ = signals.next() => (Ok(()), true),
            };
            if let Some((exporter, task)) = export.filter(|_| !interrupted) {
                exporter.flush();
                tokio::select! {
                    _ = task => {}
                    () = tokio::time::sleep_until(deadline) => {
                        if exporter.unsent() > 0 {
                            tracing::warn!("Trace flush did not finish");
                        }
                    }
                    _ = signals.next() => {}
                }
            }
            served
        }
    };

    if let Err(e) = served {
        tracing::error!(
            "gateway.listen_addr" = %settings.listen_addr,
            "error" = %e,
            "Gateway stopped serving"
        );
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

type Serving = std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send>>;

fn serve<L>(listener: L, app: Router, draining: tokio::sync::oneshot::Receiver<()>) -> Serving
where
    L: axum::serve::Listener,
    L::Addr: std::fmt::Debug,
    Peer: for<'a> axum::extract::connect_info::Connected<axum::serve::IncomingStream<'a, L>>,
{
    Box::pin(
        axum::serve(listener, app.into_make_service_with_connect_info::<Peer>())
            .with_graceful_shutdown(async {
                let _ = draining.await;
            })
            .into_future(),
    )
}

fn upstream_client(connect_ms: u64) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(connect_ms))
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
}

fn with_request_id(router: Router) -> Router {
    router
        .layer(PropagateRequestIdLayer::new(REQUEST_ID.clone()))
        .layer(SetRequestIdLayer::new(REQUEST_ID.clone(), MakeRequestUuid))
        .layer(MapRequestLayer::new(drop_invalid_request_id))
}

#[cfg(test)]
fn app_router(config: Config) -> Result<Router, String> {
    gateway_routers(config, None).map(|(app, _)| app)
}

#[cfg(test)]
fn gateway_routers(
    config: Config,
    exporter: Option<export::Exporter>,
) -> Result<(Router, Router), String> {
    gateway(config, exporter).map(|(app, metrics, _)| (app, metrics))
}

struct Current(std::sync::RwLock<Arc<AppState>>);

impl Current {
    fn load(&self) -> Arc<AppState> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn store(&self, state: Arc<AppState>) -> Arc<AppState> {
        std::mem::replace(
            &mut *self.0.write().unwrap_or_else(|e| e.into_inner()),
            state,
        )
    }
}

fn gateway(
    config: Config,
    exporter: Option<export::Exporter>,
) -> Result<(Router, Router, Arc<reload::Reloader>), String> {
    let metrics = metrics::Metrics::new().map_err(|e| format!("metrics: {e}"))?;
    let state = build_state(config, None, &metrics, exporter.clone())?;
    metrics.configure(state.config.endpoints.iter().map(|e| e.path.as_str()));
    let current = Arc::new(Current(std::sync::RwLock::new(Arc::new(state))));
    let reloader = Arc::new(reload::Reloader::new(
        current.clone(),
        metrics.clone(),
        exporter,
    ));

    let app = Router::new()
        .route("/healthz", get(health_handler))
        .route("/readyz", get(health_handler))
        .fallback(proxy_handler)
        .with_state(current);
    Ok((
        with_request_id(app),
        with_request_id(metrics.router()),
        reloader,
    ))
}

fn build_runtime(index: usize, endpoint: &parser::Endpoint) -> Result<Runtime, String> {
    Ok(Runtime {
        client: upstream_client(endpoint.timeouts.connect_ms)
            .build()
            .map_err(|e| format!("endpoints[{index}] upstream client: {e}"))?,
        limit: endpoint
            .max_concurrent_requests
            .map(|limit| Arc::new(Semaphore::new(limit))),
        limiter: endpoint
            .rate_limit
            .as_ref()
            .map(|rate_limit| RateLimiter::new(rate_limit, MAX_TRACKED_CLIENTS)),
        targets: TargetSet::new(endpoint),
        budget: endpoint
            .retries
            .as_ref()
            .map(|retries| RetryBudget::new(retries.budget_percent)),
    })
}

fn build_auth(index: usize, endpoint: &parser::Endpoint) -> Result<Option<Auth>, String> {
    Ok(match &endpoint.auth {
        None => None,
        Some(parser::AuthConfig { jwt: Some(jwt), .. }) => {
            Some(Auth::Jwt(Box::new(jwt_auth(index, jwt)?)))
        }
        Some(auth) => {
            let (Some(name), Some(secret)) = (&auth.header_name, &auth.secret) else {
                return Err(format!("endpoints[{index}].auth holds no usable secret"));
            };
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("endpoints[{index}].auth.header_name is not usable"))?;
            Some(Auth::Header(HeaderAuth {
                name,
                digest: sha256(secret.expose()),
            }))
        }
    })
}

fn build_state(
    config: Config,
    old: Option<&AppState>,
    metrics: &metrics::Metrics,
    exporter: Option<export::Exporter>,
) -> Result<AppState, String> {
    let mut parts = Vec::with_capacity(config.endpoints.len());
    for (index, endpoint) in config.endpoints.iter().enumerate() {
        let kept = old.and_then(|old| {
            old.config
                .endpoints
                .iter()
                .zip(&old.routes)
                .find(|(old_endpoint, _)| same_runtime(old_endpoint, endpoint))
                .map(|(_, route)| route.runtime.clone())
        });
        let runtime = match kept {
            Some(runtime) => runtime,
            None => Arc::new(build_runtime(index, endpoint)?),
        };
        parts.push((build_auth(index, endpoint)?, runtime));
    }
    let routes = parts
        .into_iter()
        .zip(&config.endpoints)
        .map(|((auth, runtime), endpoint)| Route {
            auth,
            cors: endpoint.cors.as_ref().map(cors_layer),
            runtime,
            in_flight: metrics.in_flight(&endpoint.path),
        })
        .collect();
    let global_limit = match old {
        Some(old) if old.config.max_concurrent_requests == config.max_concurrent_requests => {
            old.global_limit.clone()
        }
        _ => config
            .max_concurrent_requests
            .map(|limit| Arc::new(Semaphore::new(limit))),
    };
    Ok(AppState {
        config,
        global_limit,
        routes,
        metrics: metrics.clone(),
        exporter,
    })
}

async fn health_handler() -> &'static str {
    "ok"
}

fn is_valid_request_id(value: &HeaderValue) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_REQUEST_ID_BYTES
        && bytes.iter().all(u8::is_ascii_graphic)
}

fn drop_invalid_request_id(mut req: Request<Body>) -> Request<Body> {
    let mut values = req.headers().get_all(&REQUEST_ID).iter();
    let keep = matches!(
        (values.next(), values.next()),
        (Some(value), None) if is_valid_request_id(value)
    );
    if !keep {
        req.headers_mut().remove(&REQUEST_ID);
    }
    req
}

fn remove_hop_by_hop_headers(headers: &mut HeaderMap) {
    let nominated: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .flat_map(|value| value.as_bytes().split(|byte| *byte == b','))
        .filter_map(|name| HeaderName::from_bytes(name.trim_ascii()).ok())
        .collect();

    for name in nominated {
        headers.remove(name);
    }
    for name in HOP_BY_HOP_HEADERS {
        headers.remove(name);
    }
}

fn set_forwarded_headers(
    headers: &mut HeaderMap,
    client_ip: Option<IpAddr>,
    host: Option<HeaderValue>,
    scheme: &'static str,
) {
    let from_client: Vec<HeaderName> = headers
        .keys()
        .filter(|name| {
            let name = name.as_str();
            name == "forwarded" || name == "x-real-ip" || name.starts_with("x-forwarded-")
        })
        .cloned()
        .collect();
    for name in from_client {
        headers.remove(name);
    }

    if let Some(client_ip) = client_ip
        && let Ok(value) = HeaderValue::from_str(&client_ip.to_string())
    {
        headers.insert("x-forwarded-for", value);
    }
    headers.insert("x-forwarded-proto", HeaderValue::from_static(scheme));
    if let Some(host) = host {
        headers.insert("x-forwarded-host", host);
    }
}

fn upstream_url(
    target: &str,
    endpoint: &parser::Endpoint,
    path: &str,
    query: &str,
) -> Option<String> {
    let path = if endpoint.strip_prefix {
        path.strip_prefix(&endpoint.path).unwrap_or(path)
    } else {
        path
    };
    let separator = if path.is_empty() || path.starts_with('/') {
        ""
    } else {
        "/"
    };
    let url = if query.is_empty() {
        format!("{target}{separator}{path}")
    } else {
        format!("{target}{separator}{path}?{query}")
    };
    let authority = |url: &str| {
        reqwest::Url::parse(url).ok().map(|url| {
            (
                url.scheme().to_string(),
                url.host_str().map(str::to_string),
                url.port_or_known_default(),
                url.username().to_string(),
                url.password().map(str::to_string),
            )
        })
    };
    authority(&url)
        .filter(|built| authority(target).as_ref() == Some(built))
        .map(|_| url)
}

fn log_url(url: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(url) else {
        return String::new();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

fn starts_with_endpoint(path: &[u8], endpoint_path: &[u8]) -> bool {
    path.strip_prefix(endpoint_path).is_some_and(|rest| {
        rest.is_empty() || rest.starts_with(b"/") || endpoint_path.ends_with(b"/")
    })
}

fn match_endpoint<'a>(
    endpoints: &'a [parser::Endpoint],
    path: &[u8],
) -> Option<(usize, &'a parser::Endpoint)> {
    endpoints
        .iter()
        .enumerate()
        .filter_map(|(index, e)| Some((index, e, parser::canonical_path(&e.path)?)))
        .filter(|(_, _, endpoint_path)| starts_with_endpoint(path, endpoint_path))
        .max_by_key(|(index, _, endpoint_path)| (endpoint_path.len(), std::cmp::Reverse(*index)))
        .map(|(index, e, _)| (index, e))
}

fn has_dot_segment(path: &str) -> bool {
    parser::decode_escapes(path, |byte| matches!(byte, b'.' | b'/' | b'\\')).is_none_or(|decoded| {
        decoded.split(['/', '\\']).any(|segment| {
            let segment = segment.split(';').next().unwrap_or_default();
            segment == "." || segment == ".."
        })
    })
}

fn header_bytes(headers: &HeaderMap) -> usize {
    headers
        .iter()
        .filter(|(name, _)| **name != REQUEST_ID)
        .map(|(name, value)| name.as_str().len() + value.len())
        .sum()
}

fn has_ambiguous_framing(headers: &HeaderMap) -> bool {
    (headers.contains_key(header::CONTENT_LENGTH)
        && headers.contains_key(header::TRANSFER_ENCODING))
        || headers.get_all(header::HOST).iter().count() > 1
}

async fn proxy_handler(State(current): State<Arc<Current>>, req: Request<Body>) -> Response<Body> {
    let state = current.load();
    let started = Instant::now();
    let start_time = std::time::SystemTime::now();
    let method = req.method().clone();
    let request_id = req
        .headers()
        .get(&REQUEST_ID)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let trace = state
        .exporter
        .as_ref()
        .map(|_| trace::Context::from_headers(req.headers()));
    let ids = Ids {
        trace: trace.map_or_else(|| request_id.clone(), |trace| trace.trace_id_hex()),
        request: request_id,
    };
    let mut matched = None;
    let response = route_request(state.clone(), req, ids, trace, &mut matched)
        .await
        .into_response();
    let elapsed = started.elapsed();
    let endpoint = matched.map(|index| state.config.endpoints[index].path.as_str());
    state.metrics.observe(endpoint, response.status(), elapsed);
    if let (Some(exporter), Some(trace)) = (&state.exporter, trace)
        && trace.sampled
    {
        exporter.finish(export::Span::new(
            trace,
            &method,
            endpoint,
            response.status().as_u16(),
            start_time,
            elapsed,
        ));
    }
    response
}

async fn route_request(
    state: Arc<AppState>,
    req: Request<Body>,
    ids: Ids,
    trace: Option<trace::Context>,
    matched: &mut Option<usize>,
) -> Result<Response<Body>, StatusCode> {
    let path = req.uri().path().to_string();
    let method = req.method().clone();

    let target_bytes = path.len() + req.uri().query().map_or(0, |query| query.len() + 1);
    if target_bytes > MAX_TARGET_BYTES {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.method" = %method,
            "gateway.target_bytes" = target_bytes,
            "http.status_code" = 414,
            "Request target is too long"
        );
        return Err(StatusCode::URI_TOO_LONG);
    }

    let header_bytes = header_bytes(req.headers());
    if header_bytes > MAX_HEADER_BYTES {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "http.method" = %method,
            "gateway.header_bytes" = header_bytes,
            "http.status_code" = 431,
            "Request headers are too large"
        );
        return Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
    }

    if has_ambiguous_framing(req.headers()) {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "http.method" = %method,
            "http.status_code" = 400,
            "Request headers are not usable"
        );
        return Err(StatusCode::BAD_REQUEST);
    }

    let canonical = parser::canonical_path(&path).filter(|_| !has_dot_segment(&path));
    let Some(canonical) = canonical else {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "http.method" = %method,
            "http.status_code" = 400,
            "Request path holds a dot segment or an invalid percent escape"
        );
        return Err(StatusCode::BAD_REQUEST);
    };

    let endpoint = match_endpoint(&state.config.endpoints, &canonical);

    let Some((index, endpoint)) = endpoint else {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "http.method" = %method,
            "http.status_code" = 404,
            "No routing config found for path"
        );
        return Err(StatusCode::NOT_FOUND);
    };
    *matched = Some(index);

    if endpoint.strip_prefix && !starts_with_endpoint(path.as_bytes(), endpoint.path.as_bytes()) {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "http.method" = %method,
            "http.status_code" = 400,
            "Request path does not start with the endpoint path as written"
        );
        return Err(StatusCode::BAD_REQUEST);
    }

    let Some(cors) = state.routes[index].cors.clone() else {
        return endpoint_handler(state, index, path, ids, trace, req).await;
    };
    let service = cors.layer(tower::service_fn(move |req| {
        let (state, path, ids) = (state.clone(), path.clone(), ids.clone());
        async move {
            Ok::<_, std::convert::Infallible>(
                endpoint_handler(state, index, path, ids, trace, req)
                    .await
                    .into_response(),
            )
        }
    }));
    service.oneshot(req).await.map_err(|never| match never {})
}

async fn endpoint_handler(
    state: Arc<AppState>,
    index: usize,
    path: String,
    ids: Ids,
    trace: Option<trace::Context>,
    req: Request<Body>,
) -> Result<Response<Body>, StatusCode> {
    let route = &state.routes[index];
    let in_flight = (
        InFlight::start(),
        metrics::InFlightGauge::start(&route.in_flight),
    );
    let query = req.uri().query().unwrap_or_default().to_string();
    let method = req.method().clone();
    let endpoint = &state.config.endpoints[index];

    if let Some(methods) = &endpoint.methods
        && !methods.iter().any(|allowed| allowed == method.as_str())
    {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "http.method" = %method,
            "http.status_code" = 405,
            "Method not allowed for endpoint"
        );
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
        if let Ok(allow) = HeaderValue::from_str(&methods.join(", ")) {
            response.headers_mut().insert(header::ALLOW, allow);
        }
        return Ok(response);
    }

    let peer = req
        .extensions()
        .get::<ConnectInfo<Peer>>()
        .map(|ConnectInfo(peer)| *peer);
    let client_ip = peer.map(|peer| peer.addr.ip().to_canonical());
    let scheme = if peer.is_some_and(|peer| peer.tls) {
        "https"
    } else {
        "http"
    };

    if let Some(limiter) = &route.runtime.limiter
        && let Err(retry_after) = limiter.take(rate_limit_client(client_ip), Instant::now())
    {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "http.method" = %method,
            "gateway.retry_after_s" = retry_after,
            "http.status_code" = 429,
            "Rate limit exceeded"
        );
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(retry_after));
        return Ok(response);
    }

    match &route.auth {
        Some(Auth::Header(auth)) if !header_auth_passes(auth, req.headers()) => {
            tracing::warn!(
                "trace_id" = %ids.trace,
            "request_id" = %ids.request,
                "http.path" = %path,
                "gateway.auth_status" = "failed",
                "gateway.auth_header" = %auth.name,
                "http.status_code" = 401,
                "Unauthorized access attempt"
            );
            return Err(StatusCode::UNAUTHORIZED);
        }
        Some(Auth::Jwt(auth)) => {
            if let Err(refusal) = jwt_auth_check(auth, req.headers()) {
                let (failure, challenge) = match refusal {
                    JwtRefusal::Missing => ("missing", "Bearer"),
                    JwtRefusal::Invalid(failure) => (failure, "Bearer error=\"invalid_token\""),
                };
                tracing::warn!(
                        "trace_id" = %ids.trace,
                "request_id" = %ids.request,
                        "http.path" = %path,
                        "gateway.auth_status" = "failed",
                        "gateway.auth_failure" = failure,
                        "http.status_code" = 401,
                        "Unauthorized access attempt"
                    );
                let mut response = Response::new(Body::empty());
                *response.status_mut() = StatusCode::UNAUTHORIZED;
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static(challenge),
                );
                return Ok(response);
            }
        }
        _ => {}
    }

    let shed = |limit: &str| {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "http.method" = %method,
            "gateway.limit" = limit,
            "http.status_code" = 503,
            "Concurrency limit is full"
        );
        StatusCode::SERVICE_UNAVAILABLE
    };
    let take_slot = |limit: &Option<Arc<Semaphore>>| {
        limit.clone().map(Semaphore::try_acquire_owned).transpose()
    };
    let global_slot = take_slot(&state.global_limit).map_err(|_| shed("global"))?;
    let endpoint_slot = take_slot(&route.runtime.limit).map_err(|_| shed("endpoint"))?;
    let slots = (global_slot, endpoint_slot, in_flight, state.clone());

    let max_body_bytes = state.config.max_body_bytes;
    let reject_too_large = || {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "http.method" = %method,
            "gateway.max_body_bytes" = max_body_bytes,
            "http.status_code" = 413,
            "Request body exceeds the configured limit"
        );
        StatusCode::PAYLOAD_TOO_LARGE
    };

    if axum::body::HttpBody::size_hint(req.body()).lower() > max_body_bytes as u64 {
        return Err(reject_too_large());
    }

    let arrived_empty = axum::body::HttpBody::is_end_stream(req.body());
    let declared_length = axum::body::HttpBody::size_hint(req.body()).exact();

    let request_id = req.headers().get(&REQUEST_ID).cloned();
    let forwarded_host = req.headers().get(header::HOST).cloned().or_else(|| {
        req.uri()
            .authority()
            .and_then(|authority| HeaderValue::from_str(authority.as_str()).ok())
    });

    let mut headers = req.headers().clone();
    headers.remove(header::HOST);
    remove_hop_by_hop_headers(&mut headers);
    if let Some(request_id) = request_id {
        headers.insert(REQUEST_ID.clone(), request_id);
    }
    set_forwarded_headers(&mut headers, client_ip, forwarded_host, scheme);
    if let Some(trace) = &trace {
        if !trace.continued() {
            headers.remove(trace::TRACESTATE);
        }
        if let Ok(traceparent) = HeaderValue::from_str(&trace.traceparent()) {
            headers.insert(trace::TRACEPARENT, traceparent);
        }
    }

    let retries = endpoint
        .retries
        .as_ref()
        .filter(|_| arrived_empty && RETRYABLE_METHODS.contains(&method))
        .map_or(0, |retries| retries.per_request);

    let no_target = || {
        tracing::warn!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "http.method" = %method,
            "gateway.breaker" = "open",
            "http.status_code" = 503,
            "No target of the endpoint admits a request"
        );
        StatusCode::SERVICE_UNAVAILABLE
    };
    if let Some(budget) = &route.runtime.budget {
        budget.deposit();
    }
    let mut tried = Vec::new();
    let Some(mut ticket) = route
        .runtime
        .targets
        .pick(Instant::now(), &tried, arrived_empty)
    else {
        return Err(no_target());
    };
    let trial = ticket.claim.clone().map(|claim| PendingTrial {
        state: state.clone(),
        route: index,
        target: ticket.index,
        generation: ticket.generation,
        claim,
    });
    let length_trial = trial.clone();

    let too_large = Arc::new(AtomicBool::new(false));
    let client_gone = Arc::new(AtomicBool::new(false));
    let (too_large_flag, client_gone_flag) = (too_large.clone(), client_gone.clone());
    let body_read = Arc::new(AtomicBool::new(arrived_empty));
    let (body_read_flag, length_read_flag) = (body_read.clone(), body_read.clone());
    let mut bytes_read = 0;
    let limited = Limited::new(req.into_body(), max_body_bytes)
        .map_err(move |e| {
            if e.is::<LengthLimitError>() {
                too_large_flag.store(true, Ordering::Relaxed);
            } else {
                client_gone_flag.store(true, Ordering::Relaxed);
            }
            e
        })
        .map_frame(move |frame| {
            if let Some(data) = frame.data_ref() {
                bytes_read += data.len() as u64;
                if declared_length == Some(bytes_read) {
                    length_read_flag.store(true, Ordering::Relaxed);
                    if length_trial.as_ref().is_some_and(|trial| !trial.take()) {
                        return frame.map_data(|data| data.slice(..data.len().saturating_sub(1)));
                    }
                }
            }
            frame
        })
        .with_trailers(async move {
            body_read_flag.store(true, Ordering::Relaxed);
            trial
                .filter(|trial| !trial.take())
                .map(|_| Err("another request took the trial of the target".into()))
        });
    let mut body = Some(reqwest::Body::wrap_stream(
        Body::new(limited).into_data_stream(),
    ));
    let if_body_read = || {
        if body_read.load(Ordering::Relaxed) {
            Outcome::Failure
        } else {
            Outcome::Nothing
        }
    };

    let timed_out = |cause: &str, downstream_url: &str| {
        tracing::error!(
            "trace_id" = %ids.trace,
            "request_id" = %ids.request,
            "http.path" = %path,
            "gateway.upstream_url" = %log_url(downstream_url),
            "gateway.timeout" = cause,
            "http.status_code" = 504,
            "Upstream did not answer in time"
        );
        StatusCode::GATEWAY_TIMEOUT
    };

    let timeouts = &endpoint.timeouts;
    let total = Duration::from_millis(timeouts.total_ms);
    let start = Instant::now();

    let (res, downstream_url) = loop {
        tried.push(ticket.index);
        let Some(downstream_url) =
            upstream_url(&endpoint.targets()[ticket.index], endpoint, &path, &query)
        else {
            tracing::warn!(
                "trace_id" = %ids.trace,
            "request_id" = %ids.request,
                "http.path" = %path,
                "http.method" = %method,
                "http.status_code" = 400,
                "Request path would change the upstream address"
            );
            return Err(StatusCode::BAD_REQUEST);
        };
        let mut upstream_call = route
            .runtime
            .client
            .request(method.clone(), &downstream_url)
            .headers(headers.clone())
            .timeout(total.saturating_sub(start.elapsed()));
        upstream_call = upstream_call.body(
            body.take()
                .unwrap_or_else(|| reqwest::Body::wrap_stream(Body::empty().into_data_stream())),
        );
        let ended = tokio::time::timeout(
            Duration::from_millis(timeouts.response_ms),
            upstream_call.send(),
        )
        .await;
        let (outcome, error) = match ended {
            Ok(Ok(res)) => {
                ticket.report(Outcome::Success, Instant::now());
                break (res, downstream_url);
            }
            Err(_) => (if_body_read(), AttemptError::Timeout("response")),
            Ok(Err(_)) if ticket.refused() => (Outcome::Nothing, AttemptError::TrialTaken),
            Ok(Err(_)) if too_large.load(Ordering::Relaxed) => {
                (Outcome::Nothing, AttemptError::TooLarge)
            }
            Ok(Err(e)) if client_gone.load(Ordering::Relaxed) => {
                (Outcome::Nothing, AttemptError::ClientGone(e))
            }
            Ok(Err(e)) if e.is_timeout() && e.is_connect() => {
                (Outcome::Failure, AttemptError::Timeout("connect"))
            }
            Ok(Err(e)) if e.is_timeout() => {
                let outcome = if tried.len() == 1 {
                    if_body_read()
                } else {
                    Outcome::Nothing
                };
                (outcome, AttemptError::Timeout("total"))
            }
            Ok(Err(e)) if e.is_connect() => (Outcome::Failure, AttemptError::Failed(e)),
            Ok(Err(e)) => (if_body_read(), AttemptError::Failed(e)),
        };
        ticket.report(outcome, Instant::now());
        if let Some(label) = error.metric_label() {
            state.metrics.upstream_error(&endpoint.path, label);
        }

        if tried.len() as u64 <= retries {
            if start.elapsed() >= total {
                return Err(timed_out("total", &downstream_url));
            }
            let budget = route
                .runtime
                .budget
                .as_ref()
                .filter(|budget| budget.withdraw());
            let next = budget.and_then(|budget| {
                let next = route.runtime.targets.pick(Instant::now(), &tried, true);
                if next.is_none() {
                    budget.refund();
                }
                next
            });
            if let Some(next) = next {
                tracing::warn!(
                        "trace_id" = %ids.trace,
                "request_id" = %ids.request,
                        "http.path" = %path,
                        "gateway.attempt" = tried.len(),
                        "gateway.upstream_url" = %log_url(&downstream_url),
                        "Retrying upstream call"
                    );
                ticket = next;
                continue;
            }
        }

        return Err(match error {
            AttemptError::Timeout(cause) => timed_out(cause, &downstream_url),
            AttemptError::TooLarge => reject_too_large(),
            AttemptError::TrialTaken => no_target(),
            AttemptError::Failed(e) | AttemptError::ClientGone(e) => {
                tracing::error!(
                        "trace_id" = %ids.trace,
                "request_id" = %ids.request,
                        "http.path" = %path,
                        "gateway.upstream_url" = %log_url(&downstream_url),
                        "error" = %e.without_url(),
                        "http.status_code" = 502,
                        "Upstream request failed"
                    );
                StatusCode::BAD_GATEWAY
            }
        });
    };

    let request_time = start.elapsed();
    let (parts, upstream_body) = axum::http::Response::<reqwest::Body>::from(res).into_parts();
    let status_code = parts.status;

    let mut response_headers = parts.headers;
    remove_hop_by_hop_headers(&mut response_headers);
    response_headers.remove(&REQUEST_ID);
    for value in response_headers.values_mut() {
        let sensitive = value.is_sensitive();
        if let Ok(mut owned) = HeaderValue::from_bytes(value.as_bytes()) {
            owned.set_sensitive(sensitive);
            *value = owned;
        }
    }
    if route.cors.is_some() {
        let upstream_cors: Vec<HeaderName> = response_headers
            .keys()
            .filter(|name| name.as_str().starts_with("access-control-"))
            .cloned()
            .collect();
        for name in upstream_cors {
            response_headers.remove(name);
        }
    }

    tracing::info!(
        "trace_id" = %ids.trace,
        "request_id" = %ids.request,
        "http.method" = %method,
        "http.path" = %path,
        "http.status_code" = status_code.as_u16(),
        "http.latency_ms" = request_time.as_millis(),
        "gateway.upstream_url" = %log_url(&downstream_url)
    );

    let body_ids = ids.clone();
    let mut counted = false;
    let body = upstream_body.map_err(move |e| {
        let e = e.without_url();
        if !counted {
            counted = true;
            if e.is_timeout() {
                tracing::error!(
                    "trace_id" = %body_ids.trace,
                    "request_id" = %body_ids.request,
                    "gateway.timeout" = "total",
                    "Upstream response body was cut by the total timeout"
                );
            } else {
                tracing::error!(
                    "trace_id" = %body_ids.trace,
                    "request_id" = %body_ids.request,
                    "error" = %e,
                    "Upstream response body ended early"
                );
            }
            let (_, _, _, body_state) = &slots;
            body_state
                .metrics
                .upstream_error(&body_state.config.endpoints[index].path, "body");
        }
        e
    });

    let mut response = Response::new(Body::new(body));
    *response.status_mut() = status_code;
    *response.headers_mut() = response_headers;

    Ok(response)
}

#[cfg(test)]
mod tests {
    mod failures;
    mod observability;
    mod reload;

    use super::*;
    use crate::parser::parse_config_from_str;
    use std::net::SocketAddr;
    use std::sync::{Mutex, OnceLock};
    use tower::ServiceExt;

    #[derive(Clone, Default)]
    struct LogBuffer(Arc<Mutex<Vec<u8>>>);

    impl LogBuffer {
        fn lines_for(&self, request_id: &str) -> Vec<String> {
            let trace_id = format!(r#""trace_id":"{request_id}""#);
            String::from_utf8_lossy(&self.0.lock().unwrap())
                .lines()
                .filter(|line| line.contains(&trace_id))
                .map(str::to_string)
                .collect()
        }
    }

    impl LogBuffer {
        fn breaker_lines(&self, endpoint: &str, message: &str) -> Vec<String> {
            let endpoint = format!(r#""gateway.endpoint":"{endpoint}""#);
            let message = format!(r#""message":"{message}""#);
            String::from_utf8_lossy(&self.0.lock().unwrap())
                .lines()
                .filter(|line| line.contains(&endpoint) && line.contains(&message))
                .map(str::to_string)
                .collect()
        }
    }

    impl std::io::Write for LogBuffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn captured_logs() -> &'static LogBuffer {
        static LOGS: OnceLock<LogBuffer> = OnceLock::new();
        LOGS.get_or_init(|| {
            let buffer = LogBuffer::default();
            let writer = buffer.clone();
            let subscriber = tracing_subscriber::fmt()
                .json()
                .flatten_event(true)
                .with_max_level(tracing::Level::INFO)
                .with_writer(move || writer.clone())
                .finish();
            tracing::subscriber::set_global_default(subscriber).unwrap();
            buffer
        })
    }

    fn is_uuid_v4(value: &str) -> bool {
        value.len() == 36
            && value.chars().enumerate().all(|(i, c)| match i {
                8 | 13 | 18 | 23 => c == '-',
                14 => c == '4',
                19 => matches!(c, '8' | '9' | 'a' | 'b'),
                _ => matches!(c, '0'..='9' | 'a'..='f'),
            })
    }

    async fn spawn_echo_upstream() -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().fallback(|headers: HeaderMap, body: String| async move {
            let mut seen = String::new();
            for (name, value) in &headers {
                seen.push_str(&format!(
                    "{name}: {}\n",
                    String::from_utf8_lossy(value.as_bytes())
                ));
            }
            seen.push_str(&format!("body: {body}\n"));
            ([("x-request-id", "from-upstream")], seen)
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    fn gateway_to(upstream: SocketAddr) -> Router {
        let raw_config = format!(
            r#"{{ "max_body_bytes": 8, "endpoints": [
                {{ "base": "http://{upstream}", "path": "/up" }},
                {{ "base": "http://127.0.0.1:1", "path": "/dead" }},
                {{ "base": "http://{upstream}", "path": "/locked",
                   "auth": {{ "header_name": "x-key", "expected_value": "open" }} }}
            ] }}"#
        );
        app_router(parse_config_from_str(&raw_config).unwrap()).unwrap()
    }

    async fn send(app: Router, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    async fn serve_gateway(app: Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<Peer>())
                .await
                .unwrap()
        });
        addr
    }

    async fn raw_request(gateway: SocketAddr, request: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut client = tokio::net::TcpStream::connect(gateway).await.unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        response
    }

    async fn spawn_raw_upstream(response: &'static str) -> SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut seen = Vec::new();
                let mut chunk = [0u8; 1024];
                while !seen.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut chunk).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    seen.extend_from_slice(&chunk[..read]);
                }
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        addr
    }

    fn has_header(upstream_saw: &str, name: &str) -> bool {
        upstream_saw
            .lines()
            .any(|line| line.starts_with(&format!("{name}: ")))
    }

    fn request_ids(headers: &HeaderMap) -> Vec<String> {
        headers
            .get_all("x-request-id")
            .iter()
            .map(|value| value.to_str().unwrap().to_string())
            .collect()
    }

    fn get_with_request_id(uri: &str, request_id: &[u8]) -> Request<Body> {
        Request::builder()
            .uri(uri)
            .header("x-request-id", HeaderValue::from_bytes(request_id).unwrap())
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn test_missing_request_id_is_generated() {
        let app = gateway_to(spawn_echo_upstream().await);
        let request = Request::builder().uri("/up").body(Body::empty()).unwrap();

        let (status, headers, upstream_saw) = send(app, request).await;

        assert_eq!(status, StatusCode::OK);
        let ids = request_ids(&headers);
        assert_eq!(ids.len(), 1);
        assert!(is_uuid_v4(&ids[0]), "{} is not a UUID v4", ids[0]);
        assert!(upstream_saw.contains(&format!("x-request-id: {}\n", ids[0])));
    }

    #[tokio::test]
    async fn test_valid_request_id_is_kept() {
        let app = gateway_to(spawn_echo_upstream().await);

        let (status, headers, upstream_saw) =
            send(app, get_with_request_id("/up", b"abc-123")).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(request_ids(&headers), ["abc-123"]);
        assert!(upstream_saw.contains("x-request-id: abc-123\n"));
    }

    #[tokio::test]
    async fn test_invalid_request_id_is_replaced() {
        let upstream = spawn_echo_upstream().await;
        let longest_valid = "a".repeat(128);

        let (_, headers, upstream_saw) = send(
            gateway_to(upstream),
            get_with_request_id("/up", longest_valid.as_bytes()),
        )
        .await;
        assert_eq!(request_ids(&headers), [longest_valid.as_str()]);
        assert!(upstream_saw.contains(&format!("x-request-id: {longest_valid}\n")));

        let too_long = "a".repeat(129);
        let invalid: [&[u8]; 5] = [
            too_long.as_bytes(),
            b"",
            b"abc\xff",
            b"abc 123",
            b"abc\t123",
        ];
        let logs = captured_logs();
        for value in invalid {
            let (status, headers, upstream_saw) =
                send(gateway_to(upstream), get_with_request_id("/up", value)).await;

            assert_eq!(status, StatusCode::OK);
            let ids = request_ids(&headers);
            assert_eq!(ids.len(), 1);
            assert!(is_uuid_v4(&ids[0]), "{value:?} was kept as {}", ids[0]);
            assert!(upstream_saw.contains(&format!("x-request-id: {}\n", ids[0])));
            let lines = logs.lines_for(&ids[0]);
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains(r#""http.status_code":200"#));
            assert!(logs.lines_for("unknown").is_empty());
        }
    }

    #[tokio::test]
    async fn test_two_request_ids_are_replaced_by_one() {
        let app = gateway_to(spawn_echo_upstream().await);
        let request = Request::builder()
            .uri("/up")
            .header("x-request-id", "first")
            .header("x-request-id", "second")
            .body(Body::empty())
            .unwrap();

        let (_, headers, upstream_saw) = send(app, request).await;

        let ids = request_ids(&headers);
        assert_eq!(ids.len(), 1);
        assert!(is_uuid_v4(&ids[0]));
        assert_eq!(upstream_saw.matches("x-request-id: ").count(), 1);
    }

    #[test]
    fn test_dot_segments_are_detected() {
        for path in [
            "/up/../locked",
            "/up/%2e%2E/locked",
            "/up/.%2e/locked",
            "/up\\..\\locked",
            "/up/./x",
            "/up/..",
            "/a/../b",
            "/a/./b",
            "/a/%2e%2e/b",
            "/a/%2E./b",
            "/a/..\\b",
            "/a/..%2fb",
            "/a/..%2Fb",
            "/a/%2e%2e%5cb",
            "/a/%2E%2E%5Cb",
            "/a/..;/b",
            "/a/..;x=1/b",
            "/a/.;/b",
            "/a/%2e%2e;/b",
            "/a/%zz",
            "/a/%4",
            "/a/b%",
        ] {
            assert!(has_dot_segment(path), "{path} was let through");
        }
        for path in [
            "/up",
            "/up/..x",
            "/up/a.b/c",
            "/up/.../x",
            "/",
            "/a/...",
            "/a/..b",
            "/a/b..",
            "/files/a%2fb",
            "/a/b;..",
            "/a/b;v=1/c",
            "/a/%252e%252e/b",
            "/a/%2e%2e%2e/b",
        ] {
            assert!(!has_dot_segment(path), "{path} was refused");
        }
    }

    #[tokio::test]
    async fn test_dot_segment_path_cannot_reach_another_endpoint() {
        let upstream = spawn_echo_upstream().await;
        let logs = captured_logs();
        for uri in ["/up/../locked", "/up/%2e%2E/locked"] {
            let request = Request::builder()
                .method("POST")
                .uri(uri)
                .body(Body::empty())
                .unwrap();

            let (status, headers, body) = send(gateway_to(upstream), request).await;

            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
            assert!(body.is_empty(), "{uri} reached the upstream: {body}");
            let ids = request_ids(&headers);
            assert_eq!(ids.len(), 1);
            let lines = logs.lines_for(&ids[0]);
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains(r#""http.status_code":400"#));
        }
    }

    #[tokio::test]
    async fn test_gateway_errors_carry_request_id() {
        let upstream = spawn_echo_upstream().await;
        let request = |method: &str, uri: &str, body: &'static str| {
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::from(body))
                .unwrap()
        };
        let cases = [
            (request("GET", "/missing", ""), StatusCode::NOT_FOUND),
            (request("GET", "/locked", ""), StatusCode::UNAUTHORIZED),
            (
                request("POST", "/up", "123456789"),
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            (request("GET", "/dead", ""), StatusCode::BAD_GATEWAY),
        ];

        let logs = captured_logs();
        for (request, expected) in cases {
            let (status, headers, _) = send(gateway_to(upstream), request).await;

            assert_eq!(status, expected);
            let ids = request_ids(&headers);
            assert_eq!(ids.len(), 1);
            assert!(is_uuid_v4(&ids[0]));
            let lines = logs.lines_for(&ids[0]);
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains(&format!(r#""http.status_code":{}"#, expected.as_u16())));
            assert!(logs.lines_for("unknown").is_empty());
        }

        let (status, headers, _) = send(
            gateway_to(upstream),
            get_with_request_id("/missing", b"kept-on-404"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(request_ids(&headers), ["kept-on-404"]);
        let lines = logs.lines_for("kept-on-404");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains(r#""http.status_code":404"#));
    }

    #[tokio::test]
    async fn test_upstream_request_id_is_not_returned() {
        let upstream = spawn_echo_upstream().await;

        let (status, headers, _) =
            send(gateway_to(upstream), get_with_request_id("/up", b"abc-123")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(request_ids(&headers), ["abc-123"]);

        let request = Request::builder().uri("/up").body(Body::empty()).unwrap();
        let (_, headers, upstream_saw) = send(gateway_to(upstream), request).await;
        let ids = request_ids(&headers);
        assert_eq!(ids.len(), 1);
        assert_ne!(ids[0], "from-upstream");
        assert!(upstream_saw.contains(&format!("x-request-id: {}\n", ids[0])));
    }

    #[test]
    fn test_upstream_url_applies_strip_prefix() {
        let raw_config = r#"{ "endpoints": [
            { "base": "http://up/users", "path": "/secure-users", "strip_prefix": true },
            { "base": "http://up", "path": "/todos" }
        ] }"#;
        let config = parse_config_from_str(raw_config).unwrap();
        let stripped = &config.endpoints[0];
        let kept = &config.endpoints[1];

        assert_eq!(
            upstream_url("http://up/users", stripped, "/secure-users", "").as_deref(),
            Some("http://up/users")
        );
        assert_eq!(
            upstream_url("http://up/users", stripped, "/secure-users/1", "a=b").as_deref(),
            Some("http://up/users/1?a=b")
        );
        assert_eq!(
            upstream_url("http://up", kept, "/todos/1", "").as_deref(),
            Some("http://up/todos/1")
        );
    }

    #[test]
    fn test_match_endpoint_uses_segments_and_longest_prefix() {
        let raw_config = r#"{ "endpoints": [
            { "base": "http://a", "path": "/api" },
            { "base": "http://b", "path": "/api/v1/users" },
            { "base": "http://c", "path": "/todos" }
        ] }"#;
        let config = parse_config_from_str(raw_config).unwrap();
        let matched = |path: &str| {
            match_endpoint(&config.endpoints, path.as_bytes()).and_then(|(_, e)| e.base.as_deref())
        };

        assert_eq!(matched("/todos"), Some("http://c"));
        assert_eq!(matched("/todos/1"), Some("http://c"));
        assert_eq!(matched("/todos-anything"), None);
        assert_eq!(matched("/api/v1"), Some("http://a"));
        assert_eq!(matched("/api/v1/users/7"), Some("http://b"));
        assert_eq!(matched("/api/v1/users-x"), Some("http://a"));
    }

    #[tokio::test]
    async fn test_longest_matching_endpoint_gets_the_request_through_the_router() {
        let upstreams = [
            spawn_counting_upstream().await,
            spawn_counting_upstream().await,
            spawn_counting_upstream().await,
        ];
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{}", "path": "/api" }},
               {{ "base": "http://{}", "path": "/api/v1" }},
               {{ "base": "http://{}", "path": "/api/v1/users" }}"#,
            upstreams[0].0, upstreams[1].0, upstreams[2].0
        ));

        for (path, expected) in [
            ("/api/v1/users/7", Some(2)),
            ("/api/v1/usersx", Some(1)),
            ("/api/v2", Some(0)),
            ("/apix", None),
        ] {
            let before: Vec<usize> = upstreams
                .iter()
                .map(|(_, hits)| hits.load(Ordering::SeqCst))
                .collect();
            let (status, _, _) = send(app.clone(), with_method("GET", path)).await;
            let after: Vec<usize> = upstreams
                .iter()
                .map(|(_, hits)| hits.load(Ordering::SeqCst))
                .collect();
            let grown: Vec<usize> = (0..3)
                .filter(|&index| after[index] > before[index])
                .collect();
            match expected {
                Some(index) => {
                    assert_eq!(status, StatusCode::OK, "{path}");
                    assert_eq!(grown, [index], "{path}");
                }
                None => {
                    assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
                    assert!(grown.is_empty(), "{path}");
                }
            }
        }
    }

    #[tokio::test]
    async fn test_not_found_endpoint() {
        let raw_config = r#"{ "endpoints": [] }"#;
        let config = parse_config_from_str(raw_config).unwrap();
        let app = app_router(config).unwrap();

        let request = Request::builder()
            .uri("/does-not-exist")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    async fn spawn_counting_upstream() -> (SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().fallback(move |method: axum::http::Method| {
            seen.fetch_add(1, Ordering::Relaxed);
            async move { format!("upstream saw {method}") }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (addr, hits)
    }

    fn gateway_with_methods(upstream: SocketAddr) -> Router {
        let raw_config = format!(
            r#"{{ "endpoints": [
                {{ "base": "http://{upstream}", "path": "/some", "methods": ["GET", "POST"] }},
                {{ "base": "http://{upstream}", "path": "/read", "methods": ["GET"] }},
                {{ "base": "http://{upstream}", "path": "/any" }},
                {{ "base": "http://{upstream}", "path": "/locked", "methods": ["GET"],
                   "auth": {{ "header_name": "x-key", "expected_value": "open" }} }}
            ] }}"#
        );
        app_router(parse_config_from_str(&raw_config).unwrap()).unwrap()
    }

    fn with_method(method: &str, uri: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn test_listed_methods_are_proxied() {
        let (upstream, hits) = spawn_counting_upstream().await;

        for (method, uri) in [("GET", "/some"), ("POST", "/some/1"), ("GET", "/read")] {
            let (status, headers, body) =
                send(gateway_with_methods(upstream), with_method(method, uri)).await;

            assert_eq!(status, StatusCode::OK, "{method} {uri}");
            assert_eq!(body, format!("upstream saw {method}"));
            assert!(!headers.contains_key(header::ALLOW));
        }
        assert_eq!(hits.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn test_endpoint_without_methods_forwards_every_method() {
        let (upstream, hits) = spawn_counting_upstream().await;
        let methods = [
            "GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "PROPFIND",
        ];

        for method in methods {
            let (status, _, body) =
                send(gateway_with_methods(upstream), with_method(method, "/any")).await;

            assert_eq!(status, StatusCode::OK, "{method}");
            assert_eq!(body, format!("upstream saw {method}"));
        }
        let (status, _, _) =
            send(gateway_with_methods(upstream), with_method("HEAD", "/any")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(hits.load(Ordering::Relaxed), methods.len() + 1);
    }

    #[tokio::test]
    async fn test_unlisted_method_gets_405_with_allow() {
        let (upstream, hits) = spawn_counting_upstream().await;
        let logs = captured_logs();
        let cases = [
            ("DELETE", "/some", "GET, POST"),
            ("PUT", "/some/1", "GET, POST"),
            ("get", "/some", "GET, POST"),
            ("HEAD", "/read", "GET"),
            ("POST", "/read", "GET"),
            ("PROPFIND", "/read", "GET"),
        ];

        for (method, uri, allow) in cases {
            let (status, headers, body) =
                send(gateway_with_methods(upstream), with_method(method, uri)).await;

            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {uri}");
            assert_eq!(headers[header::ALLOW], allow);
            assert_eq!(body, "");
            let ids = request_ids(&headers);
            assert_eq!(ids.len(), 1);
            assert!(is_uuid_v4(&ids[0]));
            let lines = logs.lines_for(&ids[0]);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(lines[0].contains(r#""level":"WARN""#), "{lines:?}");
            assert!(lines[0].contains(r#""http.status_code":405"#), "{lines:?}");
        }
        assert_eq!(hits.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn test_method_check_runs_after_matching_and_before_auth() {
        let (upstream, hits) = spawn_counting_upstream().await;

        let (status, headers, _) = send(
            gateway_with_methods(upstream),
            with_method("POST", "/locked"),
        )
        .await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(headers[header::ALLOW], "GET");

        let (status, headers, _) = send(
            gateway_with_methods(upstream),
            with_method("GET", "/locked"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!headers.contains_key(header::ALLOW));
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let request = Request::builder()
            .uri("/locked")
            .header("x-key", "open")
            .body(Body::empty())
            .unwrap();
        let (status, _, _) = send(gateway_with_methods(upstream), request).await;
        assert_eq!(status, StatusCode::OK);

        for method in ["GET", "HEAD", "POST", "DELETE", "PROPFIND"] {
            let (status, headers, _) = send(
                gateway_with_methods(upstream),
                with_method(method, "/missing"),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method}");
            assert!(!headers.contains_key(header::ALLOW));
        }
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }

    async fn post_chunked(max_body_bytes: usize, body_len: usize) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let upstream_app = Router::new().fallback(|_: axum::body::Bytes| async { "ok" });
        tokio::spawn(async move { axum::serve(upstream, upstream_app).await.unwrap() });

        let raw_config = format!(
            r#"{{ "max_body_bytes": {max_body_bytes}, "endpoints": [
                {{ "base": "http://{upstream_addr}", "path": "/up" }}
            ] }}"#
        );
        let gateway = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway_addr = gateway.local_addr().unwrap();
        let gateway_app = app_router(parse_config_from_str(&raw_config).unwrap()).unwrap();
        tokio::spawn(async move {
            axum::serve(
                gateway,
                gateway_app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap()
        });

        let mut client = tokio::net::TcpStream::connect(gateway_addr).await.unwrap();
        let request = format!(
            "POST /up HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            body_len,
            "a".repeat(body_len)
        );
        client.write_all(request.as_bytes()).await.unwrap();

        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        response
    }

    #[tokio::test]
    async fn test_hop_by_hop_request_headers_are_dropped() {
        let app = gateway_to(spawn_echo_upstream().await);
        let request = Request::builder()
            .uri("/up")
            .header("Connection", "keep-alive")
            .header("Keep-Alive", "timeout=5")
            .header("Proxy-Authenticate", "Basic")
            .header("Proxy-Authorization", "Basic abc")
            .header("Proxy-Connection", "keep-alive")
            .header("TE", "trailers")
            .header("Trailer", "Expires")
            .header("Transfer-Encoding", "chunked")
            .header("Upgrade", "websocket")
            .header("Accept", "*/*")
            .body(Body::empty())
            .unwrap();

        let (status, _, upstream_saw) = send(app, request).await;

        assert_eq!(status, StatusCode::OK);
        for name in HOP_BY_HOP_HEADERS {
            assert!(!has_header(&upstream_saw, name), "{name} reached upstream");
        }
        assert!(upstream_saw.contains("accept: */*\n"));
    }

    #[tokio::test]
    async fn test_connection_nominated_request_headers_are_dropped() {
        let upstream = spawn_echo_upstream().await;
        let request = Request::builder()
            .uri("/up")
            .header("Connection", "close, X-Secret-Hop")
            .header("Connection", "X-SECOND-HOP")
            .header("X-Secret-Hop", "1")
            .header("x-second-hop", "2")
            .header("X-Secret-Hop-Not", "kept")
            .body(Body::empty())
            .unwrap();

        let (status, _, upstream_saw) = send(gateway_to(upstream), request).await;

        assert_eq!(status, StatusCode::OK);
        assert!(!has_header(&upstream_saw, "x-secret-hop"));
        assert!(!has_header(&upstream_saw, "x-second-hop"));
        assert!(!has_header(&upstream_saw, "connection"));
        assert!(upstream_saw.contains("x-secret-hop-not: kept\n"));

        let request = Request::builder()
            .uri("/up")
            .header("Connection", "x-request-id")
            .header("x-request-id", "abc-123")
            .body(Body::empty())
            .unwrap();

        let (_, headers, upstream_saw) = send(gateway_to(upstream), request).await;

        assert_eq!(request_ids(&headers), ["abc-123"]);
        assert!(upstream_saw.contains("x-request-id: abc-123\n"));
    }

    #[tokio::test]
    async fn test_hop_by_hop_response_headers_are_dropped() {
        let upstream = spawn_raw_upstream(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nKeep-Alive: timeout=5\r\n\
             Connection: close, X-Up-Hop\r\nX-Up-Hop: 1\r\nUpgrade: h2c\r\nTrailer: Expires\r\n\
             Proxy-Authenticate: Basic\r\nX-Up-Kept: yes\r\nContent-Length: 2\r\n\r\nok",
        )
        .await;
        let request = Request::builder().uri("/up").body(Body::empty()).unwrap();

        let (status, headers, body) = send(gateway_to(upstream), request).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "ok");
        for name in HOP_BY_HOP_HEADERS {
            assert!(!headers.contains_key(name), "{name} reached the client");
        }
        assert!(!headers.contains_key("x-up-hop"));
        assert_eq!(headers["content-type"], "text/plain");
        assert_eq!(headers["x-up-kept"], "yes");
    }

    #[tokio::test]
    async fn test_chunked_body_reaches_upstream_in_full() {
        let gateway = serve_gateway(gateway_to(spawn_echo_upstream().await)).await;

        let response = raw_request(
            gateway,
            "POST /up HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\
             Transfer-Encoding: chunked\r\n\r\n4\r\n1234\r\n4\r\n5678\r\n0\r\n\r\n",
        )
        .await;

        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("body: 12345678\n"), "{response}");
    }

    #[tokio::test]
    async fn test_forwarded_headers_are_set() {
        let upstream = spawn_echo_upstream().await;
        let gateway = serve_gateway(gateway_to(upstream)).await;

        let response = raw_request(
            gateway,
            "GET /up HTTP/1.1\r\nHost: gateway.test:3000\r\nConnection: close\r\n\r\n",
        )
        .await;

        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(
            response.contains("x-forwarded-for: 127.0.0.1\n"),
            "{response}"
        );
        assert!(response.contains("x-forwarded-proto: http\n"), "{response}");
        assert!(
            response.contains("x-forwarded-host: gateway.test:3000\n"),
            "{response}"
        );
        assert!(
            response.contains(&format!("host: {upstream}\n")),
            "{response}"
        );
        assert_eq!(response.matches("host: ").count(), 2, "{response}");
    }

    #[tokio::test]
    async fn test_client_forwarding_headers_are_overwritten_or_dropped() {
        let gateway = serve_gateway(gateway_to(spawn_echo_upstream().await)).await;

        let response = raw_request(
            gateway,
            "GET /up HTTP/1.1\r\nHost: gateway.test:3000\r\nConnection: close\r\n\
             X-Forwarded-For: 1.2.3.4\r\nX-Forwarded-For: 5.6.7.8\r\n\
             X-Forwarded-Proto: https\r\nX-Forwarded-Host: spoofed.test\r\n\
             Forwarded: for=10.0.0.1;proto=https\r\nX-Real-IP: 10.0.0.1\r\n\
             X-Forwarded-Port: 443\r\nX-Forwarded-Prefix: /admin\r\nX-Forwardedx: kept\r\n\r\n",
        )
        .await;

        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(
            response.contains("x-forwarded-for: 127.0.0.1\n"),
            "{response}"
        );
        assert!(response.contains("x-forwarded-proto: http\n"), "{response}");
        assert!(
            response.contains("x-forwarded-host: gateway.test:3000\n"),
            "{response}"
        );
        assert_eq!(response.matches("x-forwarded-").count(), 3, "{response}");
        assert!(!response.contains("forwarded: "), "{response}");
        assert!(!response.contains("x-real-ip"), "{response}");
        assert!(response.contains("x-forwardedx: kept\n"), "{response}");
    }

    #[tokio::test]
    async fn test_connection_cannot_nominate_gateway_headers() {
        let gateway = serve_gateway(gateway_to(spawn_echo_upstream().await)).await;

        let response = raw_request(
            gateway,
            "GET /up HTTP/1.1\r\nHost: gateway.test:3000\r\nx-request-id: abc-123\r\n\
             Connection: close, x-request-id, x-forwarded-for, X-Forwarded-Proto, x-forwarded-host\r\n\r\n",
        )
        .await;

        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("x-request-id: abc-123\r\n"), "{response}");
        assert!(response.contains("x-request-id: abc-123\n"), "{response}");
        assert!(
            response.contains("x-forwarded-for: 127.0.0.1\n"),
            "{response}"
        );
        assert!(response.contains("x-forwarded-proto: http\n"), "{response}");
        assert!(
            response.contains("x-forwarded-host: gateway.test:3000\n"),
            "{response}"
        );
    }

    #[tokio::test]
    async fn test_unknown_client_address_sends_no_forwarded_for() {
        let app = gateway_to(spawn_echo_upstream().await);
        let request = Request::builder()
            .uri("/up")
            .header("Host", "gateway.test:3000")
            .header("X-Forwarded-For", "1.2.3.4")
            .body(Body::empty())
            .unwrap();

        let (status, _, upstream_saw) = send(app, request).await;

        assert_eq!(status, StatusCode::OK);
        assert!(!has_header(&upstream_saw, "x-forwarded-for"));
        assert!(upstream_saw.contains("x-forwarded-proto: http\n"));
        assert!(upstream_saw.contains("x-forwarded-host: gateway.test:3000\n"));
    }

    #[tokio::test]
    async fn test_body_over_limit_is_rejected() {
        let raw_config = r#"{ "max_body_bytes": 8, "endpoints": [
            { "base": "http://127.0.0.1:1", "path": "/up" }
        ] }"#;
        let app = app_router(parse_config_from_str(raw_config).unwrap()).unwrap();
        let request = Request::builder()
            .method("POST")
            .uri("/up")
            .body(Body::from("123456789"))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn test_chunked_body_is_limited() {
        assert!(post_chunked(8, 8).await.starts_with("HTTP/1.1 200"));
        assert!(post_chunked(8, 9).await.starts_with("HTTP/1.1 413"));
    }

    fn gateway_with(endpoints: &str) -> Router {
        let raw_config = format!(r#"{{ "endpoints": [{endpoints}] }}"#);
        app_router(parse_config_from_str(&raw_config).unwrap()).unwrap()
    }

    async fn timed_send(
        app: Router,
        request: Request<Body>,
    ) -> (StatusCode, HeaderMap, String, Duration) {
        let started = Instant::now();
        let (status, headers, body) = send(app, request).await;
        (status, headers, body, started.elapsed())
    }

    fn assert_timeout_line(request_id: &str, cause: &str) {
        let lines = captured_logs().lines_for(request_id);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains(r#""level":"ERROR""#), "{lines:?}");
        assert!(lines[0].contains(r#""http.status_code":504"#), "{lines:?}");
        assert!(
            lines[0].contains(&format!(r#""gateway.timeout":"{cause}""#)),
            "{lines:?}"
        );
    }

    async fn spawn_silent_upstream() -> (SocketAddr, tokio::sync::mpsc::UnboundedReceiver<()>) {
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (closed_tx, closed) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let closed_tx = closed_tx.clone();
                tokio::spawn(async move {
                    let mut chunk = [0u8; 1024];
                    while matches!(stream.read(&mut chunk).await, Ok(read) if read > 0) {}
                    let _ = closed_tx.send(());
                });
            }
        });
        (addr, closed)
    }

    async fn spawn_stalling_upstream(head: &'static str) -> SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut seen = Vec::new();
                let mut chunk = [0u8; 1024];
                while !seen.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut chunk).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    seen.extend_from_slice(&chunk[..read]);
                }
                stream.write_all(head.as_bytes()).await.unwrap();
                held.push(stream);
            }
        });
        addr
    }

    async fn spawn_delayed_upstream(delay: Duration) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().fallback(move || async move {
            tokio::time::sleep(delay).await;
            "late"
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    async fn full_backlog_upstream() -> (
        SocketAddr,
        tokio::net::TcpListener,
        Vec<tokio::net::TcpStream>,
    ) {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(1).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut fillers = Vec::new();
        while let Ok(Ok(filler)) = tokio::time::timeout(
            Duration::from_millis(200),
            tokio::net::TcpStream::connect(addr),
        )
        .await
        {
            fillers.push(filler);
            assert!(fillers.len() < 16, "the accept queue never filled");
        }
        (addr, listener, fillers)
    }

    async fn raw_request_within(gateway: SocketAddr, request: &str, limit: Duration) -> String {
        tokio::time::timeout(limit, raw_request(gateway, request))
            .await
            .expect("the gateway did not end the response in time")
    }

    #[tokio::test]
    async fn test_connect_timeout_answers_504_per_endpoint() {
        let (upstream, _listener, _fillers) = full_backlog_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/quick", "timeouts": {{ "connect_ms": 300 }} }},
               {{ "base": "http://{upstream}", "path": "/patient", "timeouts": {{ "connect_ms": 5000 }} }}"#
        ));
        let started = Instant::now();
        let patient = tokio::spawn(send(
            app.clone(),
            get_with_request_id("/patient", b"connect-patient"),
        ));

        let (status, headers, body, elapsed) =
            timed_send(app, get_with_request_id("/quick", b"connect-quick")).await;

        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(body, "");
        assert_eq!(request_ids(&headers), ["connect-quick"]);
        assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert_timeout_line("connect-quick", "connect");

        tokio::time::sleep_until((started + Duration::from_secs(2)).into()).await;
        assert!(!patient.is_finished(), "the 5000 ms endpoint gave up early");
        patient.abort();
    }

    #[tokio::test]
    async fn test_response_timeout_answers_504_and_stops_the_call() {
        let (silent, mut closed) = spawn_silent_upstream().await;
        let late = spawn_delayed_upstream(Duration::from_millis(100)).await;
        let timeouts = r#""timeouts": { "response_ms": 300, "total_ms": 5000 }"#;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{silent}", "path": "/silent", {timeouts} }},
               {{ "base": "http://{late}", "path": "/late", {timeouts} }}"#
        ));

        let (status, headers, body, elapsed) = timed_send(
            app.clone(),
            get_with_request_id("/silent", b"response-silent"),
        )
        .await;

        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(body, "");
        assert_eq!(request_ids(&headers), ["response-silent"]);
        assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert_timeout_line("response-silent", "response");
        tokio::time::timeout(Duration::from_secs(2), closed.recv())
            .await
            .expect("the upstream call was not stopped");

        let (status, _, body) = send(app, get_with_request_id("/late", b"response-late")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "late");
    }

    #[tokio::test]
    async fn test_total_timeout_before_headers_answers_504() {
        let (silent, _closed) = spawn_silent_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{silent}", "path": "/silent",
                  "timeouts": {{ "response_ms": 5000, "total_ms": 300 }} }}"#
        ));

        let (status, headers, body, elapsed) =
            timed_send(app, get_with_request_id("/silent", b"total-silent")).await;

        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(body, "");
        assert_eq!(request_ids(&headers), ["total-silent"]);
        assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert_timeout_line("total-silent", "total");
    }

    #[tokio::test]
    async fn test_upload_time_counts_against_the_timeouts() {
        let upstream = spawn_echo_upstream().await;
        let cases = [
            (
                r#"{ "response_ms": 300, "total_ms": 5000 }"#,
                "upload-response",
                "response",
            ),
            (
                r#"{ "response_ms": 5000, "total_ms": 300 }"#,
                "upload-total",
                "total",
            ),
        ];

        for (timeouts, request_id, cause) in cases {
            let gateway = serve_gateway(gateway_with(&format!(
                r#"{{ "base": "http://{upstream}", "path": "/up", "timeouts": {timeouts} }}"#
            )))
            .await;

            let response = raw_request_within(
                gateway,
                &format!(
                    "POST /up HTTP/1.1\r\nHost: gateway\r\nx-request-id: {request_id}\r\n\
                     Content-Length: 10\r\n\r\na"
                ),
                Duration::from_secs(2),
            )
            .await;

            assert!(response.starts_with("HTTP/1.1 504"), "{response}");
            assert!(
                response.contains(&format!("x-request-id: {request_id}\r\n")),
                "{response}"
            );
            assert_timeout_line(request_id, cause);
        }
    }

    #[tokio::test]
    async fn test_total_timeout_after_headers_cuts_the_body() {
        let stalling = spawn_stalling_upstream(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
        )
        .await;
        let gateway = serve_gateway(gateway_with(&format!(
            r#"{{ "base": "http://{stalling}", "path": "/up", "timeouts": {{ "total_ms": 300 }} }}"#
        )))
        .await;

        let response = raw_request_within(
            gateway,
            "GET /up HTTP/1.1\r\nHost: gateway\r\nx-request-id: cut-body\r\n\r\n",
            Duration::from_secs(2),
        )
        .await;

        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("hello"), "{response}");
        assert!(!response.contains("\r\n0\r\n\r\n"), "{response}");
        let cut: Vec<String> = captured_logs()
            .lines_for("cut-body")
            .into_iter()
            .filter(|line| line.contains("gateway.timeout"))
            .collect();
        assert_eq!(cut.len(), 1, "{cut:?}");
        assert!(cut[0].contains(r#""level":"ERROR""#), "{cut:?}");
        assert!(cut[0].contains(r#""gateway.timeout":"total""#), "{cut:?}");
    }

    #[tokio::test]
    async fn test_body_inside_the_total_timeout_is_complete() {
        let upstream = spawn_raw_upstream(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
        )
        .await;
        let gateway = serve_gateway(gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/up", "timeouts": {{ "total_ms": 2000 }} }}"#
        )))
        .await;

        let response = raw_request_within(
            gateway,
            "GET /up HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nx-request-id: whole-body\r\n\r\n",
            Duration::from_secs(2),
        )
        .await;

        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("0\r\n\r\n"), "{response}");
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        let text: String = body.split("\r\n").skip(1).step_by(2).collect();
        assert_eq!(text, "hello world");
        let lines = captured_logs().lines_for("whole-body");
        assert!(
            lines.iter().all(|line| !line.contains("gateway.timeout")),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn test_failures_that_are_not_timeouts_keep_their_status() {
        let upstream = spawn_echo_upstream().await;
        let timeouts = r#""timeouts": { "connect_ms": 300, "response_ms": 300, "total_ms": 300 }"#;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://127.0.0.1:1", "path": "/dead", {timeouts} }}"#
        ));

        let (status, _, _) = send(app, get_with_request_id("/dead", b"refused")).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let lines = captured_logs().lines_for("refused");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(!lines[0].contains("gateway.timeout"), "{lines:?}");

        let raw_config = format!(
            r#"{{ "max_body_bytes": 8, "endpoints": [
                {{ "base": "http://{upstream}", "path": "/up", {timeouts} }}
            ] }}"#
        );
        let app = app_router(parse_config_from_str(&raw_config).unwrap()).unwrap();
        let request = Request::builder()
            .method("POST")
            .uri("/up")
            .body(Body::from("123456789"))
            .unwrap();
        let (status, _, _) = send(app, request).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn test_largest_timeouts_still_proxy() {
        let upstream = spawn_echo_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/up", "timeouts": {{
                  "connect_ms": 18446744073709551615, "response_ms": 18446744073709551615,
                  "total_ms": 18446744073709551615 }} }}"#
        ));

        let (status, _, body) = send(app, get_with_request_id("/up", b"largest")).await;

        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("x-request-id: largest\n"), "{body}");
    }

    struct Gated {
        addr: SocketAddr,
        hits: Arc<std::sync::atomic::AtomicUsize>,
        gate: Arc<Semaphore>,
    }

    impl Gated {
        async fn wait_for_hits(&self, expected: usize) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.hits.load(Ordering::SeqCst) < expected {
                assert!(
                    Instant::now() < deadline,
                    "the upstream never saw {expected} requests"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    async fn spawn_gated_upstream() -> Gated {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen, held) = (hits.clone(), gate.clone());
        let app = Router::new().fallback(move |uri: axum::http::Uri| {
            let (seen, held) = (seen.clone(), held.clone());
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                if uri.path().ends_with("/hold") {
                    held.acquire().await.unwrap().forget();
                }
                "released"
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Gated { addr, hits, gate }
    }

    fn in_flight(
        app: &Router,
        uri: &str,
    ) -> tokio::task::JoinHandle<(StatusCode, HeaderMap, String)> {
        tokio::spawn(send(app.clone(), with_method("GET", uri)))
    }

    async fn assert_shed(app: &Router, uri: &str, request_id: &str, limit: &str) {
        let started = Instant::now();
        let (status, headers, body) =
            send(app.clone(), get_with_request_id(uri, request_id.as_bytes())).await;

        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(body, "");
        assert_eq!(request_ids(&headers), [request_id]);
        let lines = captured_logs().lines_for(request_id);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains(r#""level":"WARN""#), "{lines:?}");
        assert!(lines[0].contains(r#""http.status_code":503"#), "{lines:?}");
        assert!(
            lines[0].contains(&format!(r#""gateway.limit":"{limit}""#)),
            "{lines:?}"
        );
    }

    fn limited_gateway(global: &str, upstream: SocketAddr, a_limit: &str) -> Router {
        let raw_config = format!(
            r#"{{ {global} "endpoints": [
                {{ "base": "http://{upstream}", "path": "/a" {a_limit} }},
                {{ "base": "http://{upstream}", "path": "/b" }}
            ] }}"#
        );
        app_router(parse_config_from_str(&raw_config).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn test_global_limit_sheds_with_503() {
        let upstream = spawn_gated_upstream().await;
        let app = limited_gateway(r#""max_concurrent_requests": 2,"#, upstream.addr, "");

        let mut held = tokio::task::JoinSet::new();
        held.spawn(send(app.clone(), with_method("GET", "/a/hold")));
        held.spawn(send(app.clone(), with_method("GET", "/a/hold")));
        upstream.wait_for_hits(2).await;

        assert_shed(&app, "/a", "global-full", "global").await;
        assert_eq!(upstream.hits.load(Ordering::SeqCst), 2);

        upstream.gate.add_permits(1);
        let (status, _, _) = held.join_next().await.unwrap().unwrap();
        assert_eq!(status, StatusCode::OK);
        let (status, _, body) = send(app.clone(), with_method("GET", "/a")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "released");

        let b = in_flight(&app, "/b/hold");
        upstream.wait_for_hits(4).await;
        assert_shed(&app, "/a", "global-across-a", "global").await;
        assert_shed(&app, "/b", "global-across-b", "global").await;
        upstream.gate.add_permits(2);
        assert_eq!(b.await.unwrap().0, StatusCode::OK);
        assert_eq!(held.join_next().await.unwrap().unwrap().0, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_endpoint_limit_sheds_only_its_endpoint() {
        let upstream = spawn_gated_upstream().await;
        let app = limited_gateway("", upstream.addr, r#", "max_concurrent_requests": 1"#);

        let a = in_flight(&app, "/a/hold");
        upstream.wait_for_hits(1).await;
        assert_shed(&app, "/a", "endpoint-full", "endpoint").await;
        let (status, _, _) = send(app.clone(), with_method("GET", "/b")).await;
        assert_eq!(status, StatusCode::OK);
        upstream.gate.add_permits(1);
        assert_eq!(a.await.unwrap().0, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_global_slot_is_checked_first_and_a_shed_request_keeps_none() {
        let upstream = spawn_gated_upstream().await;
        let app = limited_gateway(
            r#""max_concurrent_requests": 2,"#,
            upstream.addr,
            r#", "max_concurrent_requests": 1"#,
        );

        let a = in_flight(&app, "/a/hold");
        upstream.wait_for_hits(1).await;
        assert_shed(&app, "/a", "first-endpoint", "endpoint").await;
        let (status, _, _) = send(app.clone(), with_method("GET", "/b")).await;
        assert_eq!(status, StatusCode::OK);

        let b = in_flight(&app, "/b/hold");
        upstream.wait_for_hits(3).await;
        assert_shed(&app, "/a", "first-global", "global").await;
        upstream.gate.add_permits(2);
        assert_eq!(a.await.unwrap().0, StatusCode::OK);
        assert_eq!(b.await.unwrap().0, StatusCode::OK);
    }

    async fn spawn_half_body_upstream() -> (SocketAddr, Arc<Semaphore>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let gate = Arc::new(Semaphore::new(0));
        let held = gate.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let held = held.clone();
                tokio::spawn(async move {
                    let mut seen = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !seen.windows(4).any(|window| window == b"\r\n\r\n") {
                        let read = stream.read(&mut chunk).await.unwrap();
                        if read == 0 {
                            return;
                        }
                        seen.extend_from_slice(&chunk[..read]);
                    }
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nhalf\r\n",
                        )
                        .await;
                    held.acquire().await.unwrap().forget();
                    let _ = stream.write_all(b"4\r\nrest\r\n0\r\n\r\n").await;
                    let _ = stream.read(&mut chunk).await;
                });
            }
        });
        (addr, gate)
    }

    fn half_body_gateway(half: SocketAddr, upstream: SocketAddr) -> Router {
        let raw_config = format!(
            r#"{{ "max_concurrent_requests": 1, "endpoints": [
                {{ "base": "http://{half}", "path": "/half" }},
                {{ "base": "http://{upstream}", "path": "/up" }}
            ] }}"#
        );
        app_router(parse_config_from_str(&raw_config).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn test_slot_is_held_until_the_body_ends() {
        let (half, gate) = spawn_half_body_upstream().await;
        let app = half_body_gateway(half, spawn_echo_upstream().await);

        let response = app
            .clone()
            .oneshot(with_method("GET", "/half"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_shed(&app, "/up", "body-open", "global").await;

        gate.add_permits(1);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"halfrest");
        let (status, _, _) = send(app, with_method("GET", "/up")).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_slot_is_returned_when_the_client_goes_away() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (half, _gate) = spawn_half_body_upstream().await;
        let gateway = serve_gateway(half_body_gateway(half, spawn_echo_upstream().await)).await;

        let mut client = tokio::net::TcpStream::connect(gateway).await.unwrap();
        client
            .write_all(b"GET /half HTTP/1.1\r\nHost: gateway\r\n\r\n")
            .await
            .unwrap();
        let mut seen = Vec::new();
        let mut chunk = [0u8; 1024];
        while !seen.windows(4).any(|window| window == b"half") {
            let read = client.read(&mut chunk).await.unwrap();
            assert!(read > 0, "the gateway closed the connection");
            seen.extend_from_slice(&chunk[..read]);
        }
        let probe = "GET /up HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\r\n";
        assert!(
            raw_request(gateway, probe)
                .await
                .starts_with("HTTP/1.1 503")
        );
        drop(client);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let response = raw_request(gateway, probe).await;
            if response.starts_with("HTTP/1.1 200") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the slot was not returned: {response}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn test_slot_is_returned_after_a_gateway_error() {
        let (silent, _closed) = spawn_silent_upstream().await;
        let raw_config = format!(
            r#"{{ "max_concurrent_requests": 1, "max_body_bytes": 8, "endpoints": [
                {{ "base": "http://127.0.0.1:1", "path": "/dead" }},
                {{ "base": "http://{silent}", "path": "/silent",
                   "timeouts": {{ "response_ms": 100 }} }}
            ] }}"#
        );
        let app = app_router(parse_config_from_str(&raw_config).unwrap()).unwrap();
        let too_large = || {
            Request::builder()
                .method("POST")
                .uri("/dead")
                .body(Body::from("123456789"))
                .unwrap()
        };

        for _ in 0..2 {
            let (status, _, _) = send(app.clone(), with_method("GET", "/dead")).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY);
        }
        for _ in 0..2 {
            let (status, _, _) = send(app.clone(), with_method("GET", "/silent")).await;
            assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        }
        for _ in 0..2 {
            let (status, _, _) = send(app.clone(), too_large()).await;
            assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        }
    }

    #[tokio::test]
    async fn test_no_limit_means_no_shedding() {
        let upstream = spawn_gated_upstream().await;
        let app = limited_gateway("", upstream.addr, "");

        let mut held = tokio::task::JoinSet::new();
        for _ in 0..50 {
            held.spawn(send(app.clone(), with_method("GET", "/a/hold")));
        }
        upstream.wait_for_hits(50).await;
        upstream.gate.add_permits(50);

        while let Some(answered) = held.join_next().await {
            assert_eq!(answered.unwrap().0, StatusCode::OK);
        }
    }

    fn limiter(requests: u64, per_seconds: u64, max_clients: usize) -> RateLimiter {
        RateLimiter::new(
            &parser::RateLimit {
                requests,
                per_seconds,
            },
            max_clients,
        )
    }

    fn ip(text: &str) -> Option<IpAddr> {
        Some(text.parse().unwrap())
    }

    fn after(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn test_bucket_holds_requests_and_refills_evenly() {
        let bucket = limiter(2, 10, MAX_TRACKED_CLIENTS);
        let t0 = Instant::now();
        let client = ip("192.0.2.7");

        assert_eq!(bucket.take(client, t0), Ok(()));
        assert_eq!(bucket.take(client, t0), Ok(()));
        assert_eq!(bucket.take(client, t0), Err(5));
        assert_eq!(bucket.take(client, after(t0, 4500)), Err(1));
        assert_eq!(bucket.take(client, after(t0, 5000)), Ok(()));
        assert_eq!(bucket.take(client, after(t0, 5000)), Err(5));

        let idle = after(t0, 3_600_000);
        assert_eq!(bucket.take(client, idle), Ok(()));
        assert_eq!(bucket.take(client, idle), Ok(()));
        assert_eq!(bucket.take(client, idle), Err(5));
    }

    #[test]
    fn test_retry_after_rounds_up_to_whole_seconds() {
        let bucket = limiter(1, 60, MAX_TRACKED_CLIENTS);
        let t0 = Instant::now();
        let client = ip("192.0.2.7");

        assert_eq!(bucket.take(client, t0), Ok(()));
        assert_eq!(bucket.take(client, after(t0, 30_500)), Err(30));
        assert_eq!(bucket.take(client, after(t0, 59_999)), Err(1));
        assert_eq!(bucket.take(client, after(t0, 60_000)), Ok(()));
    }

    #[test]
    fn test_rejected_requests_do_not_push_the_recovery_back() {
        let bucket = limiter(2, 10, MAX_TRACKED_CLIENTS);
        let t0 = Instant::now();
        let client = ip("192.0.2.7");

        assert_eq!(bucket.take(client, t0), Ok(()));
        assert_eq!(bucket.take(client, t0), Ok(()));
        for i in 0..100 {
            assert!(bucket.take(client, after(t0, i * 10)).is_err());
        }
        assert_eq!(bucket.take(client, after(t0, 5000)), Ok(()));
    }

    #[test]
    fn test_client_is_the_peer_address_with_ipv6_by_its_first_64_bits() {
        let same = [
            ("192.0.2.7", "::ffff:192.0.2.7"),
            ("2001:db8:1:2::1", "2001:db8:1:2:ffff::9"),
        ];
        for (first, second) in same {
            let bucket = limiter(1, 10, MAX_TRACKED_CLIENTS);
            let t0 = Instant::now();
            assert_eq!(bucket.take(rate_limit_client(ip(first)), t0), Ok(()));
            assert!(
                bucket.take(rate_limit_client(ip(second)), t0).is_err(),
                "{first} and {second} must share a bucket"
            );
        }

        let apart = [
            ("192.0.2.7", "192.0.2.8"),
            ("2001:db8:1:2::1", "2001:db8:1:3::1"),
        ];
        for (first, second) in apart {
            let bucket = limiter(1, 10, MAX_TRACKED_CLIENTS);
            let t0 = Instant::now();
            assert_eq!(bucket.take(rate_limit_client(ip(first)), t0), Ok(()));
            assert_eq!(
                bucket.take(rate_limit_client(ip(second)), t0),
                Ok(()),
                "{first} and {second} must not share a bucket"
            );
        }
    }

    #[test]
    fn test_tracked_clients_are_capped() {
        let bucket = limiter(1, 10, 3);
        let t0 = Instant::now();
        for client in ["192.0.2.1", "192.0.2.2", "192.0.2.3"] {
            assert_eq!(bucket.take(ip(client), t0), Ok(()));
        }

        let newcomer = ip("192.0.2.4");
        for _ in 0..5 {
            assert_eq!(bucket.take(newcomer, t0), Ok(()));
        }
        assert!(
            !bucket
                .buckets
                .lock()
                .unwrap()
                .full_at
                .contains_key(&newcomer)
        );

        let later = after(t0, 10_000);
        assert_eq!(bucket.take(newcomer, later), Ok(()));
        assert_eq!(bucket.take(newcomer, later), Err(10));
        let tracked = bucket.buckets.lock().unwrap().full_at.len();
        assert_eq!(tracked, 1);
    }

    fn from_peer(method: &str, uri: &str, peer: &str) -> Request<Body> {
        let mut request = with_method(method, uri);
        let addr = SocketAddr::new(peer.parse().unwrap(), 40000);
        request
            .extensions_mut()
            .insert(ConnectInfo(Peer { addr, tls: false }));
        request
    }

    fn rate_limited_gateway(upstream: SocketAddr) -> Router {
        let raw_config = format!(
            r#"{{ "endpoints": [
                {{ "base": "http://{upstream}", "path": "/a",
                   "rate_limit": {{ "requests": 2, "per_seconds": 10 }} }},
                {{ "base": "http://{upstream}", "path": "/b",
                   "rate_limit": {{ "requests": 2, "per_seconds": 10 }} }},
                {{ "base": "http://{upstream}", "path": "/locked", "methods": ["GET"],
                   "auth": {{ "header_name": "x-key", "expected_value": "open" }},
                   "rate_limit": {{ "requests": 2, "per_seconds": 10 }} }},
                {{ "base": "http://{upstream}", "path": "/free" }}
            ] }}"#
        );
        app_router(parse_config_from_str(&raw_config).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn test_empty_bucket_answers_429_with_retry_after() {
        let (upstream, hits) = spawn_counting_upstream().await;
        let app = rate_limited_gateway(upstream);

        for _ in 0..2 {
            let (status, _, _) = send(app.clone(), from_peer("GET", "/a", "192.0.2.7")).await;
            assert_eq!(status, StatusCode::OK);
        }
        let mut request = from_peer("GET", "/a", "192.0.2.7");
        request
            .headers_mut()
            .insert("x-request-id", HeaderValue::from_static("rate-limited"));
        let (status, headers, body) = send(app.clone(), request).await;

        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(headers[header::RETRY_AFTER], "5");
        assert_eq!(body, "");
        assert_eq!(request_ids(&headers), ["rate-limited"]);
        assert_eq!(hits.load(Ordering::Relaxed), 2);
        let lines = captured_logs().lines_for("rate-limited");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains(r#""level":"WARN""#), "{lines:?}");
        assert!(lines[0].contains(r#""http.status_code":429"#), "{lines:?}");

        let mut spoofed = from_peer("GET", "/a", "192.0.2.7");
        spoofed
            .headers_mut()
            .insert("x-forwarded-for", HeaderValue::from_static("203.0.113.9"));
        let (status, _, _) = send(app.clone(), spoofed).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        let (status, _, _) = send(app.clone(), from_peer("GET", "/a", "::ffff:192.0.2.7")).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

        let (status, _, _) = send(app.clone(), from_peer("GET", "/a", "192.0.2.8")).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = send(app, from_peer("GET", "/b", "192.0.2.7")).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_requests_without_a_peer_share_one_bucket() {
        let (upstream, _) = spawn_counting_upstream().await;
        let app = rate_limited_gateway(upstream);

        let statuses = [
            send(app.clone(), with_method("GET", "/a")).await.0,
            send(app.clone(), with_method("GET", "/a")).await.0,
            send(app, with_method("GET", "/a")).await.0,
        ];

        assert_eq!(
            statuses,
            [
                StatusCode::OK,
                StatusCode::OK,
                StatusCode::TOO_MANY_REQUESTS
            ]
        );
    }

    #[tokio::test]
    async fn test_rate_limit_runs_after_the_method_and_before_auth() {
        let (upstream, hits) = spawn_counting_upstream().await;
        let app = rate_limited_gateway(upstream);

        for _ in 0..3 {
            let (status, _, _) = send(app.clone(), from_peer("POST", "/locked", "192.0.2.9")).await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        }
        for _ in 0..2 {
            let mut request = from_peer("GET", "/locked", "192.0.2.9");
            request
                .headers_mut()
                .insert("x-key", HeaderValue::from_static("guess"));
            let (status, _, _) = send(app.clone(), request).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let mut request = from_peer("GET", "/locked", "192.0.2.9");
        request
            .headers_mut()
            .insert("x-key", HeaderValue::from_static("open"));
        let (status, _, _) = send(app, request).await;

        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(hits.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn test_rate_limit_runs_before_the_concurrency_limits() {
        let upstream = spawn_gated_upstream().await;
        let raw_config = format!(
            r#"{{ "endpoints": [{{ "base": "http://{}", "path": "/a",
                 "max_concurrent_requests": 1,
                 "rate_limit": {{ "requests": 2, "per_seconds": 10 }} }}] }}"#,
            upstream.addr
        );
        let app = app_router(parse_config_from_str(&raw_config).unwrap()).unwrap();

        let held = tokio::spawn(send(app.clone(), from_peer("GET", "/a/hold", "192.0.2.10")));
        upstream.wait_for_hits(1).await;
        let (status, _, _) = send(app.clone(), from_peer("GET", "/a", "192.0.2.10")).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        upstream.gate.add_permits(1);
        assert_eq!(held.await.unwrap().0, StatusCode::OK);

        let (status, _, _) = send(app, from_peer("GET", "/a", "192.0.2.10")).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn test_endpoint_without_rate_limit_never_answers_429() {
        let (upstream, hits) = spawn_counting_upstream().await;
        let app = rate_limited_gateway(upstream);

        for _ in 0..1000 {
            let (status, _, _) = send(app.clone(), from_peer("GET", "/free", "192.0.2.11")).await;
            assert_eq!(status, StatusCode::OK);
        }
        assert_eq!(hits.load(Ordering::Relaxed), 1000);
    }

    #[tokio::test]
    async fn test_health_routes_answer_ok_without_an_upstream() {
        let (upstream, hits) = spawn_counting_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/" }}"#
        ));

        for uri in ["/healthz", "/readyz", "/readyz?probe=1"] {
            let (status, headers, body) = send(app.clone(), with_method("GET", uri)).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(body, "ok", "{uri}");
            assert_eq!(headers[header::CONTENT_TYPE], "text/plain; charset=utf-8");
            assert_eq!(request_ids(&headers).len(), 1);
        }

        let (status, headers, body) = send(app.clone(), with_method("HEAD", "/readyz")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "");
        assert_eq!(request_ids(&headers).len(), 1);

        let (status, headers, _) = send(app, get_with_request_id("/healthz", b"probe-1")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(request_ids(&headers), ["probe-1"]);
        assert!(captured_logs().lines_for("probe-1").is_empty());
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let empty = app_router(parse_config_from_str(r#"{ "endpoints": [] }"#).unwrap()).unwrap();
        for uri in ["/healthz", "/readyz"] {
            let (status, _, body) = send(empty.clone(), with_method("GET", uri)).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(body, "ok");
        }
    }

    #[tokio::test]
    async fn test_health_routes_allow_only_get_and_head() {
        let app = app_router(parse_config_from_str(r#"{ "endpoints": [] }"#).unwrap()).unwrap();

        for (method, uri) in [("POST", "/healthz"), ("DELETE", "/readyz")] {
            let (status, headers, _) = send(app.clone(), with_method(method, uri)).await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {uri}");
            assert_eq!(headers[header::ALLOW], "GET,HEAD");
            assert_eq!(request_ids(&headers).len(), 1);
        }
    }

    #[tokio::test]
    async fn test_health_routes_skip_limits_rates_and_auth() {
        let upstream = spawn_gated_upstream().await;
        let app = limited_gateway(r#""max_concurrent_requests": 1,"#, upstream.addr, "");
        let held = in_flight(&app, "/a/hold");
        upstream.wait_for_hits(1).await;
        let (status, _, _) = send(app.clone(), with_method("GET", "/healthz")).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = send(app.clone(), with_method("GET", "/b")).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        upstream.gate.add_permits(1);
        assert_eq!(held.await.unwrap().0, StatusCode::OK);

        let (counting, hits) = spawn_counting_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{counting}", "path": "/",
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }},
                  "rate_limit": {{ "requests": 1, "per_seconds": 60 }} }}"#
        ));
        for _ in 0..20 {
            let (status, _, _) = send(app.clone(), from_peer("GET", "/readyz", "192.0.2.20")).await;
            assert_eq!(status, StatusCode::OK);
        }
        let mut request = from_peer("GET", "/up", "192.0.2.20");
        request
            .headers_mut()
            .insert("x-key", HeaderValue::from_static("open"));
        let (status, _, _) = send(app, request).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }

    const CLOSING: u8 = 0;
    const ANSWERING: u8 = 1;
    const SILENT: u8 = 2;
    const OK_CLOSE: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";

    #[derive(Clone)]
    struct Mock {
        addr: SocketAddr,
        hits: Arc<AtomicUsize>,
        closed: Arc<AtomicUsize>,
        mode: Arc<std::sync::atomic::AtomicU8>,
        heads: Arc<Mutex<Vec<String>>>,
    }

    impl Mock {
        fn url(&self) -> String {
            format!("http://{}", self.addr)
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }

        fn switch(&self, mode: u8) {
            self.mode.store(mode, Ordering::SeqCst);
        }
    }

    async fn spawn_mock(mode: u8) -> Mock {
        spawn_mock_answering(mode, OK_CLOSE).await
    }

    async fn spawn_mock_answering(mode: u8, answer: &'static str) -> Mock {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        captured_logs();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock = Mock {
            addr: listener.local_addr().unwrap(),
            hits: Arc::default(),
            closed: Arc::default(),
            mode: Arc::new(std::sync::atomic::AtomicU8::new(mode)),
            heads: Arc::default(),
        };
        let (hits, closed, mode) = (mock.hits.clone(), mock.closed.clone(), mock.mode.clone());
        let heads = mock.heads.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (hits, closed, mode) = (hits.clone(), closed.clone(), mode.clone());
                let heads = heads.clone();
                tokio::spawn(async move {
                    let mut chunk = [0u8; 1024];
                    if mode.load(Ordering::SeqCst) == SILENT {
                        hits.fetch_add(1, Ordering::SeqCst);
                        while matches!(stream.read(&mut chunk).await, Ok(read) if read > 0) {}
                        closed.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                    let mut seen = Vec::new();
                    while !seen.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut chunk).await {
                            Ok(read) if read > 0 => seen.extend_from_slice(&chunk[..read]),
                            _ => return,
                        }
                    }
                    heads
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&seen).into_owned());
                    hits.fetch_add(1, Ordering::SeqCst);
                    if mode.load(Ordering::SeqCst) == ANSWERING {
                        let text = String::from_utf8_lossy(&seen).to_ascii_lowercase();
                        let head_end = text.find("\r\n\r\n").unwrap() + 4;
                        let length: usize = text
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length: "))
                            .map_or(0, |value| value.trim().parse().unwrap());
                        while seen.len() < head_end + length {
                            match stream.read(&mut chunk).await {
                                Ok(read) if read > 0 => seen.extend_from_slice(&chunk[..read]),
                                _ => return,
                            }
                        }
                        let _ = stream.write_all(answer.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    }
                });
            }
        });
        mock
    }

    async fn spawn_uri_upstream() -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().fallback(|uri: axum::http::Uri| async move { uri.to_string() });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    fn get_with_id(uri: &str, request_id: &str) -> Request<Body> {
        get_with_request_id(uri, request_id.as_bytes())
    }

    #[tokio::test]
    async fn test_targets_take_turns_and_the_log_names_the_target() {
        let mocks = [
            spawn_mock(ANSWERING).await,
            spawn_mock(ANSWERING).await,
            spawn_mock(ANSWERING).await,
        ];
        let app = gateway_with(&format!(
            r#"{{ "path": "/turns", "targets": ["{}", "{}", "{}"] }}"#,
            mocks[0].url(),
            mocks[1].url(),
            mocks[2].url()
        ));

        for round in 0..6 {
            let request_id = format!("turns-{round}");
            let (status, _, _) = send(app.clone(), get_with_id("/turns", &request_id)).await;

            assert_eq!(status, StatusCode::OK);
            let hits: Vec<usize> = mocks.iter().map(Mock::hits).collect();
            let expected: Vec<usize> = (0..3).map(|target| (round + 3 - target) / 3).collect();
            assert_eq!(hits, expected, "after request {round}");
            let lines = captured_logs().lines_for(&request_id);
            assert_eq!(lines.len(), 1, "{lines:?}");
            let url = format!("{}/turns", mocks[round % 3].url());
            assert!(
                lines[0].contains(&format!(r#""gateway.upstream_url":"{url}""#)),
                "{lines:?}"
            );
        }
    }

    #[tokio::test]
    async fn test_rotation_is_per_endpoint() {
        let (a, b) = (spawn_mock(ANSWERING).await, spawn_mock(ANSWERING).await);
        let app = gateway_with(&format!(
            r#"{{ "path": "/x", "targets": ["{a}", "{b}"] }},
               {{ "path": "/y", "targets": ["{a}", "{b}"] }}"#,
            a = a.url(),
            b = b.url()
        ));

        assert_eq!(
            send(app.clone(), with_method("GET", "/x")).await.0,
            StatusCode::OK
        );
        assert_eq!((a.hits(), b.hits()), (1, 0));
        assert_eq!(send(app, with_method("GET", "/y")).await.0, StatusCode::OK);
        assert_eq!((a.hits(), b.hits()), (2, 0));
    }

    #[tokio::test]
    async fn test_each_target_builds_the_url_like_base() {
        let (a, b) = (spawn_uri_upstream().await, spawn_uri_upstream().await);
        let app = gateway_with(&format!(
            r#"{{ "path": "/users", "strip_prefix": true,
                  "targets": ["http://{a}", "http://{b}/api"] }}"#
        ));

        let (_, _, first) = send(app.clone(), with_method("GET", "/users/1?a=b")).await;
        let (status, _, second) = send(app, with_method("GET", "/users/1?a=b")).await;

        assert_eq!(first, "/1?a=b");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(second, "/api/1?a=b");
    }

    #[tokio::test]
    async fn test_base_is_a_list_of_one_target() {
        let a = spawn_mock(ANSWERING).await;
        let app = gateway_with(&format!(r#"{{ "path": "/one", "base": "{}" }}"#, a.url()));

        for _ in 0..10 {
            assert_eq!(
                send(app.clone(), with_method("GET", "/one")).await.0,
                StatusCode::OK
            );
        }
        assert_eq!(a.hits(), 10);
    }

    #[tokio::test]
    async fn test_without_a_breaker_a_failing_target_keeps_its_turn() {
        let (a, b) = (spawn_mock(CLOSING).await, spawn_mock(ANSWERING).await);
        let app = gateway_with(&format!(
            r#"{{ "path": "/keep", "targets": ["{}", "{}"] }}"#,
            a.url(),
            b.url()
        ));

        let mut statuses = Vec::new();
        for _ in 0..4 {
            statuses.push(send(app.clone(), with_method("GET", "/keep")).await.0);
        }

        assert_eq!(
            statuses,
            [
                StatusCode::BAD_GATEWAY,
                StatusCode::OK,
                StatusCode::BAD_GATEWAY,
                StatusCode::OK
            ]
        );
        assert_eq!((a.hits(), b.hits()), (2, 2));
    }

    fn unit_set(targets: usize, breaker: &str) -> TargetSet {
        let list: Vec<String> = (0..targets).map(|i| format!(r#""http://t{i}""#)).collect();
        let raw = format!(
            r#"{{ "endpoints": [{{ "path": "/unit", "targets": [{}],
                 "circuit_breaker": {breaker} }}] }}"#,
            list.join(", ")
        );
        TargetSet::new(&parse_config_from_str(&raw).unwrap().endpoints[0])
    }

    fn health(set: &TargetSet, index: usize) -> Health {
        set.lock().targets[index].health
    }

    fn attempt(set: &TargetSet, now: Instant, outcome: Outcome) -> usize {
        let ticket = set
            .pick(now, &[], true)
            .expect("a target must admit the request");
        let index = ticket.index;
        ticket.report(outcome, now);
        index
    }

    #[test]
    fn test_failures_in_a_row_open_a_target() {
        let set = unit_set(1, r#"{ "failures": 3, "open_ms": 1000 }"#);
        let t = Instant::now();
        for outcome in [
            Outcome::Failure,
            Outcome::Failure,
            Outcome::Success,
            Outcome::Failure,
            Outcome::Failure,
        ] {
            attempt(&set, t, outcome);
        }
        assert_eq!(health(&set, 0), Health::Closed(2));
        attempt(&set, t, Outcome::Failure);
        assert!(matches!(health(&set, 0), Health::Open(_)));
        assert!(set.pick(t, &[], true).is_none());

        let set = unit_set(2, r#"{ "failures": 2, "open_ms": 1000 }"#);
        assert_eq!(attempt(&set, t, Outcome::Failure), 0);
        assert_eq!(attempt(&set, t, Outcome::Failure), 1);
        assert_eq!(health(&set, 0), Health::Closed(1));
        assert_eq!(health(&set, 1), Health::Closed(1));
    }

    #[test]
    fn test_an_open_target_takes_one_trial_after_open_ms() {
        let set = unit_set(1, r#"{ "failures": 2, "open_ms": 1000 }"#);
        let t = Instant::now();
        attempt(&set, t, Outcome::Failure);
        attempt(&set, t, Outcome::Failure);

        assert!(set.pick(after(t, 999), &[], true).is_none());
        let trial = set.pick(after(t, 1000), &[], true).expect("the trial");
        assert!(set.pick(after(t, 1000), &[], true).is_none());
        assert!(set.pick(after(t, 5000), &[], true).is_none());
        trial.report(Outcome::Success, after(t, 1001));
        assert_eq!(health(&set, 0), Health::Closed(0));
        attempt(&set, after(t, 1002), Outcome::Failure);
        assert_eq!(health(&set, 0), Health::Closed(1));
        assert!(set.pick(after(t, 1003), &[], true).is_some());
    }

    #[test]
    fn test_a_failed_trial_opens_the_target_again() {
        let set = unit_set(1, r#"{ "failures": 2, "open_ms": 1000 }"#);
        let t = Instant::now();
        attempt(&set, t, Outcome::Failure);
        attempt(&set, t, Outcome::Failure);

        let u = after(t, 1500);
        attempt(&set, u, Outcome::Failure);
        assert!(set.pick(after(u, 999), &[], true).is_none());
        assert!(set.pick(after(u, 1000), &[], true).is_some());
    }

    #[test]
    fn test_a_trial_without_a_verdict_frees_the_next_trial() {
        let set = unit_set(1, r#"{ "failures": 1, "open_ms": 1000 }"#);
        let t = Instant::now();
        attempt(&set, t, Outcome::Failure);

        drop(
            set.pick(after(t, 1000), &[], true)
                .expect("the first trial"),
        );
        assert!(set.pick(after(t, 1000), &[], true).is_some());

        let set = unit_set(1, r#"{ "failures": 1, "open_ms": 1000 }"#);
        attempt(&set, t, Outcome::Failure);
        attempt(&set, after(t, 1000), Outcome::Nothing);
        assert!(set.pick(after(t, 1000), &[], true).is_some());
    }

    #[test]
    fn test_a_late_answer_does_not_close_an_open_target() {
        let set = unit_set(1, r#"{ "failures": 1, "open_ms": 1000 }"#);
        let t = Instant::now();
        let early = set.pick(t, &[], true).unwrap();
        let failing = set.pick(t, &[], true).unwrap();
        failing.report(Outcome::Failure, t);
        early.report(Outcome::Success, after(t, 1));

        assert!(matches!(health(&set, 0), Health::Open(_)));
        assert!(set.pick(after(t, 2), &[], true).is_none());
    }

    async fn statuses(app: &Router, uri: &str, count: usize) -> Vec<u16> {
        let mut statuses = Vec::new();
        for _ in 0..count {
            statuses.push(send(app.clone(), with_method("GET", uri)).await.0.as_u16());
        }
        statuses
    }

    #[tokio::test]
    async fn test_breaker_opens_and_logs_the_target() {
        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/open-log", "base": "{}",
                  "circuit_breaker": {{ "failures": 2, "open_ms": 60000 }} }}"#,
            a.url()
        ));

        assert_eq!(statuses(&app, "/open-log", 2).await, [502, 502]);

        let opened = captured_logs().breaker_lines("/open-log", "Circuit breaker opened");
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert!(opened[0].contains(r#""level":"WARN""#), "{opened:?}");
        assert!(opened[0].contains(r#""gateway.target":0"#), "{opened:?}");
    }

    #[tokio::test]
    async fn test_an_upstream_status_never_opens_a_target() {
        let answers = [
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ];
        for (answer, status) in answers.into_iter().zip([500, 503]) {
            let a = spawn_mock_answering(ANSWERING, answer).await;
            let app = gateway_with(&format!(
                r#"{{ "path": "/status", "base": "{}",
                      "circuit_breaker": {{ "failures": 2, "open_ms": 60000 }} }}"#,
                a.url()
            ));

            assert_eq!(statuses(&app, "/status", 3).await, [status; 3]);
            assert_eq!(a.hits(), 3);
        }
    }

    #[tokio::test]
    async fn test_no_connection_and_no_headers_open_a_target() {
        let silent = spawn_mock(SILENT).await;
        let breaker = r#""circuit_breaker": { "failures": 2, "open_ms": 60000 }"#;
        let cases = [
            (
                "http://127.0.0.1:1".to_string(),
                r#"{ "response_ms": 5000 }"#,
                502,
            ),
            (silent.url(), r#"{ "response_ms": 300 }"#, 504),
            (
                silent.url(),
                r#"{ "response_ms": 5000, "total_ms": 300 }"#,
                504,
            ),
        ];
        for (base, timeouts, status) in cases {
            let app = gateway_with(&format!(
                r#"{{ "path": "/fail", "base": "{base}", "timeouts": {timeouts}, {breaker} }}"#
            ));
            assert_eq!(
                statuses(&app, "/fail", 3).await,
                [status, status, 503],
                "{base} {timeouts}"
            );
        }
        assert_eq!(silent.hits(), 4);
    }

    #[tokio::test]
    async fn test_requests_to_a_slow_route_open_the_target() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = listener.local_addr().unwrap();
        let slow = Router::new()
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    "slow"
                }),
            )
            .route("/ok", get(|| async { "ok" }));
        tokio::spawn(async move { axum::serve(listener, slow).await.unwrap() });
        let app = gateway_with(&format!(
            r#"{{ "path": "/", "base": "http://{upstream}", "timeouts": {{ "response_ms": 300 }},
                  "circuit_breaker": {{ "failures": 2, "open_ms": 60000 }} }}"#
        ));

        assert_eq!(statuses(&app, "/slow", 2).await, [504, 504]);
        assert_eq!(statuses(&app, "/ok", 1).await, [503]);
    }

    #[tokio::test]
    async fn test_a_body_read_in_full_does_not_hide_a_failure() {
        let silent = spawn_mock(SILENT).await;
        let gateway = serve_gateway(gateway_with(&format!(
            r#"{{ "path": "/upload", "base": "{}", "timeouts": {{ "response_ms": 300 }},
                  "circuit_breaker": {{ "failures": 2, "open_ms": 60000 }} }}"#,
            silent.url()
        )))
        .await;
        let post = "POST /upload HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\
                    Content-Length: 5\r\n\r\nhello";

        for _ in 0..2 {
            let response = raw_request_within(gateway, post, Duration::from_secs(2)).await;
            assert!(response.starts_with("HTTP/1.1 504"), "{response}");
        }
        let response = raw_request_within(gateway, post, Duration::from_secs(2)).await;
        assert!(response.starts_with("HTTP/1.1 503"), "{response}");
        assert_eq!(silent.hits(), 2);
    }

    #[tokio::test]
    async fn test_what_a_client_does_on_its_connection_never_opens_a_target() {
        let silent = spawn_mock(SILENT).await;
        let gateway = serve_gateway(gateway_with(&format!(
            r#"{{ "path": "/partial", "base": "{}", "timeouts": {{ "response_ms": 300 }},
                  "circuit_breaker": {{ "failures": 2, "open_ms": 60000 }} }}"#,
            silent.url()
        )))
        .await;

        for _ in 0..3 {
            let response = raw_request_within(
                gateway,
                "POST /partial HTTP/1.1\r\nHost: gateway\r\nContent-Length: 10\r\n\r\na",
                Duration::from_secs(2),
            )
            .await;
            assert!(response.starts_with("HTTP/1.1 504"), "{response}");
        }
        assert!(
            captured_logs()
                .breaker_lines("/partial", "Circuit breaker opened")
                .is_empty()
        );
        let response = raw_request_within(
            gateway,
            "GET /partial HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\r\n",
            Duration::from_secs(2),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 504"), "{response}");
        assert_eq!(silent.hits(), 4);
    }

    #[tokio::test]
    async fn test_a_rejected_body_or_a_dropped_client_never_opens_a_target() {
        use tokio::io::AsyncWriteExt;

        let silent = spawn_mock(SILENT).await;
        let raw_config = format!(
            r#"{{ "max_body_bytes": 8, "endpoints": [
                {{ "path": "/drop", "base": "{}", "timeouts": {{ "response_ms": 5000 }},
                   "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }} }}
            ] }}"#,
            silent.url()
        );
        let gateway =
            serve_gateway(app_router(parse_config_from_str(&raw_config).unwrap()).unwrap()).await;

        let response = raw_request_within(
            gateway,
            "POST /drop HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\
             Transfer-Encoding: chunked\r\n\r\n9\r\n123456789\r\n0\r\n\r\n",
            Duration::from_secs(2),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 413"), "{response}");

        let mut client = tokio::net::TcpStream::connect(gateway).await.unwrap();
        client
            .write_all(b"GET /drop HTTP/1.1\r\nHost: gateway\r\n\r\n")
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while silent.hits() < 2 {
            assert!(
                Instant::now() < deadline,
                "the request never reached the upstream"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(client);
        while silent.closed.load(Ordering::SeqCst) < 2 {
            assert!(
                Instant::now() < deadline,
                "the dropped request kept its upstream call"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let probe = tokio::spawn(raw_request(
            gateway,
            "GET /drop HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\r\n",
        ));
        while silent.hits() < 3 {
            assert!(Instant::now() < deadline, "the target was opened");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        probe.abort();
    }

    #[tokio::test]
    async fn test_an_open_target_is_skipped_in_the_rotation() {
        let (a, b, c) = (
            spawn_mock(CLOSING).await,
            spawn_mock(ANSWERING).await,
            spawn_mock(ANSWERING).await,
        );
        let app = gateway_with(&format!(
            r#"{{ "path": "/skip", "targets": ["{}", "{}", "{}"],
                  "circuit_breaker": {{ "failures": 2, "open_ms": 60000 }} }}"#,
            a.url(),
            b.url(),
            c.url()
        ));

        let mut order = Vec::new();
        for _ in 0..8 {
            let before = [a.hits(), b.hits(), c.hits()];
            let (status, _, _) = send(app.clone(), with_method("GET", "/skip")).await;
            let after = [a.hits(), b.hits(), c.hits()];
            let target = (0..3).find(|&i| after[i] > before[i]).unwrap();
            order.push((["A", "B", "C"][target], status.as_u16()));
        }

        assert_eq!(
            order,
            [
                ("A", 502),
                ("B", 200),
                ("C", 200),
                ("A", 502),
                ("B", 200),
                ("C", 200),
                ("B", 200),
                ("C", 200)
            ]
        );
        assert_eq!(a.hits(), 2);
    }

    #[tokio::test]
    async fn test_no_target_left_answers_503_without_an_upstream_call() {
        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/gone", "base": "{}",
                  "circuit_breaker": {{ "failures": 2, "open_ms": 60000 }} }}"#,
            a.url()
        ));
        assert_eq!(statuses(&app, "/gone", 2).await, [502, 502]);

        let (status, headers, body) = send(app, get_with_id("/gone", "breaker-open")).await;

        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body, "");
        assert_eq!(request_ids(&headers), ["breaker-open"]);
        assert!(!headers.contains_key(header::RETRY_AFTER));
        assert_eq!(a.hits(), 2);
        let lines = captured_logs().lines_for("breaker-open");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains(r#""level":"WARN""#), "{lines:?}");
        assert!(lines[0].contains(r#""http.status_code":503"#), "{lines:?}");
        assert!(
            lines[0].contains(r#""gateway.breaker":"open""#),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn test_earlier_checks_win_over_an_open_target() {
        let a = spawn_mock(CLOSING).await;
        let raw_config = format!(
            r#"{{ "max_body_bytes": 8, "endpoints": [
                {{ "path": "/guarded", "base": "{}", "max_concurrent_requests": 1,
                   "auth": {{ "header_name": "x-key", "expected_value": "open" }},
                   "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }} }}
            ] }}"#,
            a.url()
        );
        let app = app_router(parse_config_from_str(&raw_config).unwrap()).unwrap();
        let authorized = |body: &'static str, request_id: &str| {
            Request::builder()
                .method("POST")
                .uri("/guarded")
                .header("x-key", "open")
                .header("x-request-id", request_id)
                .body(Body::from(body))
                .unwrap()
        };
        assert_eq!(send(app.clone(), authorized("", "guard-0")).await.0, 502);

        assert_eq!(
            send(app.clone(), with_method("GET", "/guarded")).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(app.clone(), authorized("123456789", "guard-1"))
                .await
                .0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        for round in 0..10 {
            let request_id = format!("guard-shed-{round}");
            let (status, _, _) = send(app.clone(), authorized("", &request_id)).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            let lines = captured_logs().lines_for(&request_id);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(
                lines[0].contains(r#""gateway.breaker":"open""#),
                "{lines:?}"
            );
            assert!(!lines[0].contains("gateway.limit"), "{lines:?}");
        }
        assert_eq!(a.hits(), 1);
    }

    #[tokio::test]
    async fn test_breaker_state_is_per_endpoint() {
        let a = spawn_mock(CLOSING).await;
        let breaker = r#""circuit_breaker": { "failures": 1, "open_ms": 60000 }"#;
        let app = gateway_with(&format!(
            r#"{{ "path": "/a", "base": "{url}", {breaker} }},
               {{ "path": "/b", "base": "{url}", {breaker} }}"#,
            url = a.url()
        ));

        assert_eq!(statuses(&app, "/a", 2).await, [502, 503]);
        assert_eq!(statuses(&app, "/b", 1).await, [502]);
        assert_eq!(a.hits(), 2);
    }

    #[tokio::test]
    async fn test_a_trial_closes_or_opens_the_target_again() {
        let breaker = r#""circuit_breaker": { "failures": 2, "open_ms": 300 }"#;

        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/trial-ok", "base": "{}", {breaker} }}"#,
            a.url()
        ));
        assert_eq!(statuses(&app, "/trial-ok", 3).await, [502, 502, 503]);
        a.switch(ANSWERING);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(statuses(&app, "/trial-ok", 2).await, [200, 200]);
        let logs = captured_logs();
        assert_eq!(
            logs.breaker_lines("/trial-ok", "Circuit breaker opened")
                .len(),
            1
        );
        let closed = logs.breaker_lines("/trial-ok", "Circuit breaker closed");
        assert_eq!(closed.len(), 1, "{closed:?}");
        assert!(closed[0].contains(r#""level":"INFO""#), "{closed:?}");
        assert!(closed[0].contains(r#""gateway.target":0"#), "{closed:?}");

        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/trial-fails", "base": "{}", {breaker} }}"#,
            a.url()
        ));
        assert_eq!(statuses(&app, "/trial-fails", 3).await, [502, 502, 503]);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(statuses(&app, "/trial-fails", 2).await, [502, 503]);
        assert_eq!(
            logs.breaker_lines("/trial-fails", "Circuit breaker opened")
                .len(),
            2
        );
        assert_eq!(a.hits(), 3);
    }

    #[tokio::test]
    async fn test_a_target_comes_back_in_its_turn() {
        let (a, b) = (spawn_mock(CLOSING).await, spawn_mock(ANSWERING).await);
        let app = gateway_with(&format!(
            r#"{{ "path": "/turn-back", "targets": ["{}", "{}"],
                  "circuit_breaker": {{ "failures": 1, "open_ms": 300 }} }}"#,
            a.url(),
            b.url()
        ));

        assert_eq!(statuses(&app, "/turn-back", 3).await, [502, 200, 200]);
        assert_eq!((a.hits(), b.hits()), (1, 2));
        a.switch(ANSWERING);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(statuses(&app, "/turn-back", 1).await, [200]);
        assert_eq!((a.hits(), b.hits()), (2, 2));
    }

    #[tokio::test]
    async fn test_health_routes_ignore_target_state() {
        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/", "base": "{}",
                  "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }} }}"#,
            a.url()
        ));
        assert_eq!(statuses(&app, "/x", 2).await, [502, 503]);

        assert_eq!(statuses(&app, "/readyz", 1).await, [200]);
        assert_eq!(statuses(&app, "/healthz", 1).await, [200]);
    }

    #[tokio::test]
    async fn test_without_a_breaker_no_target_is_opened() {
        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/no-breaker", "base": "{}" }}"#,
            a.url()
        ));

        for round in 0..20 {
            let request_id = format!("no-breaker-{round}");
            let (status, _, _) = send(app.clone(), get_with_id("/no-breaker", &request_id)).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY);
            let lines = captured_logs().lines_for(&request_id);
            assert!(
                lines.iter().all(|line| !line.contains("gateway.breaker")),
                "{lines:?}"
            );
        }
        assert_eq!(a.hits(), 20);
        assert!(
            captured_logs()
                .breaker_lines("/no-breaker", "Circuit breaker opened")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn test_the_longest_open_ms_answers_503_without_a_panic() {
        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/longest", "base": "{}",
                  "circuit_breaker": {{ "failures": 1, "open_ms": 86400000 }} }}"#,
            a.url()
        ));

        assert_eq!(statuses(&app, "/longest", 2).await, [502, 503]);
    }

    const RETRY_ONCE: &str = r#""retries": { "per_request": 1, "budget_percent": 100 }"#;
    const RETRY_TWICE: &str = r#""retries": { "per_request": 2, "budget_percent": 100 }"#;

    fn retry_lines(request_id: &str) -> Vec<String> {
        captured_logs()
            .lines_for(request_id)
            .into_iter()
            .filter(|line| line.contains("Retrying upstream call"))
            .collect()
    }

    #[tokio::test]
    async fn test_a_failed_attempt_is_retried_on_the_next_target() {
        let (a, b) = (spawn_mock(CLOSING).await, spawn_mock(ANSWERING).await);
        let app = gateway_with(&format!(
            r#"{{ "path": "/retry", "targets": ["{}", "{}"], {RETRY_ONCE} }}"#,
            a.url(),
            b.url()
        ));

        let (status, _, body) = send(app, get_with_id("/retry", "retry-next")).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "ok");
        assert_eq!((a.hits(), b.hits()), (1, 1));
        let retried = retry_lines("retry-next");
        assert_eq!(retried.len(), 1, "{retried:?}");
        assert!(retried[0].contains(r#""level":"WARN""#), "{retried:?}");
        assert!(retried[0].contains(r#""gateway.attempt":1"#), "{retried:?}");
        let url = format!(r#""gateway.upstream_url":"{}/retry""#, a.url());
        assert!(retried[0].contains(&url), "{retried:?}");
        let lines = captured_logs().lines_for("retry-next");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].contains(r#""http.status_code":200"#), "{lines:?}");
    }

    #[tokio::test]
    async fn test_retries_stop_at_per_request() {
        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/twice", "base": "{}", {RETRY_TWICE} }}"#,
            a.url()
        ));
        assert_eq!(statuses(&app, "/twice", 1).await, [502]);
        assert_eq!(a.hits(), 3);

        let app = gateway_with(&format!(
            r#"{{ "path": "/twice", "base": "http://127.0.0.1:1", {RETRY_TWICE} }}"#
        ));
        assert_eq!(statuses(&app, "/twice", 1).await, [502]);

        let silent = spawn_mock(SILENT).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/twice", "base": "{}", {RETRY_TWICE},
                  "timeouts": {{ "response_ms": 200, "total_ms": 5000 }} }}"#,
            silent.url()
        ));
        assert_eq!(statuses(&app, "/twice", 1).await, [504]);
        assert_eq!(silent.hits(), 3);
    }

    #[tokio::test]
    async fn test_an_answered_status_is_never_retried() {
        let answers = [
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy",
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\noops",
        ];
        for (answer, (status, text)) in answers.into_iter().zip([(503, "busy"), (500, "oops")]) {
            let a = spawn_mock_answering(ANSWERING, answer).await;
            let app = gateway_with(&format!(
                r#"{{ "path": "/answered", "base": "{}", {RETRY_TWICE} }}"#,
                a.url()
            ));

            let (got, _, body) = send(app, with_method("GET", "/answered")).await;

            assert_eq!(got.as_u16(), status);
            assert_eq!(body, text);
            assert_eq!(a.hits(), 1);
        }
    }

    #[tokio::test]
    async fn test_only_idempotent_requests_without_a_body_are_retried() {
        let a = spawn_mock(CLOSING).await;
        let gateway = serve_gateway(gateway_with(&format!(
            r#"{{ "path": "/idem", "base": "{}", {RETRY_TWICE} }}"#,
            a.url()
        )))
        .await;
        let cases = [
            ("POST /idem HTTP/1.1\r\n", "", 1),
            ("PATCH /idem HTTP/1.1\r\n", "", 1),
            (
                "PUT /idem HTTP/1.1\r\n",
                "Content-Length: 5\r\n\r\nhello",
                1,
            ),
            (
                "PUT /idem HTTP/1.1\r\n",
                "Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
                1,
            ),
            (
                "GET /idem HTTP/1.1\r\n",
                "Content-Length: 5\r\n\r\nhello",
                1,
            ),
            ("PUT /idem HTTP/1.1\r\n", "Content-Length: 0\r\n\r\n", 3),
            ("DELETE /idem HTTP/1.1\r\n", "", 3),
            ("HEAD /idem HTTP/1.1\r\n", "", 3),
            ("GET /idem HTTP/1.1\r\n", "", 3),
        ];

        for (line, rest, calls) in cases {
            let rest = if rest.is_empty() { "\r\n" } else { rest };
            let before = a.hits();
            let response = raw_request_within(
                gateway,
                &format!("{line}Host: gateway\r\nConnection: close\r\n{rest}"),
                Duration::from_secs(2),
            )
            .await;
            assert!(response.starts_with("HTTP/1.1 502"), "{line}{response}");
            assert_eq!(a.hits() - before, calls, "{line}{rest}");
        }
        let heads = a.heads.lock().unwrap();
        assert_eq!(
            heads.iter().filter(|head| head.contains("hello")).count(),
            heads
                .iter()
                .filter(|head| head.contains("content-length: 5"))
                .count()
        );
    }

    #[tokio::test]
    async fn test_a_retry_goes_to_a_target_not_yet_tried() {
        let (a, b, c) = (
            spawn_mock(CLOSING).await,
            spawn_mock(CLOSING).await,
            spawn_mock(ANSWERING).await,
        );
        let app = gateway_with(&format!(
            r#"{{ "path": "/untried", "targets": ["{}", "{}", "{}"], {RETRY_TWICE} }}"#,
            a.url(),
            b.url(),
            c.url()
        ));
        assert_eq!(statuses(&app, "/untried", 1).await, [200]);
        assert_eq!((a.hits(), b.hits(), c.hits()), (1, 1, 1));

        let (a, b) = (spawn_mock(CLOSING).await, spawn_mock(ANSWERING).await);
        let app = gateway_with(&format!(
            r#"{{ "path": "/untried", "targets": ["{}", "{}"],
                  "retries": {{ "per_request": 3, "budget_percent": 100 }} }}"#,
            a.url(),
            b.url()
        ));
        assert_eq!(statuses(&app, "/untried", 1).await, [200]);
        assert_eq!((a.hits(), b.hits()), (1, 1));
    }

    #[tokio::test]
    async fn test_no_retry_when_no_target_admits_one() {
        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/last", "base": "{}", {RETRY_TWICE},
                  "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }} }}"#,
            a.url()
        ));

        assert_eq!(statuses(&app, "/last", 2).await, [502, 503]);
        assert_eq!(a.hits(), 1);
    }

    #[tokio::test]
    async fn test_failed_attempts_feed_the_breaker() {
        let (a, b) = (spawn_mock(CLOSING).await, spawn_mock(ANSWERING).await);
        let app = gateway_with(&format!(
            r#"{{ "path": "/feed", "targets": ["{}", "{}"], {RETRY_ONCE},
                  "circuit_breaker": {{ "failures": 2, "open_ms": 60000 }} }}"#,
            a.url(),
            b.url()
        ));

        for round in 0..3 {
            let request_id = format!("feed-{round}");
            let (status, _, _) = send(app.clone(), get_with_id("/feed", &request_id)).await;
            assert_eq!(status, StatusCode::OK);
        }
        assert_eq!(a.hits(), 2);
        assert!(retry_lines("feed-2").is_empty());
    }

    #[tokio::test]
    async fn test_all_attempts_share_total_ms() {
        let silent = spawn_mock(SILENT).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/shared", "base": "{}",
                  "retries": {{ "per_request": 5, "budget_percent": 100 }},
                  "timeouts": {{ "response_ms": 300, "total_ms": 500 }} }}"#,
            silent.url()
        ));

        let (status, _, _, elapsed) = timed_send(app, get_with_id("/shared", "shared-total")).await;

        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert!(elapsed >= Duration::from_millis(500), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(1500), "{elapsed:?}");
        let lines = captured_logs().lines_for("shared-total");
        assert!(
            lines
                .last()
                .unwrap()
                .contains(r#""gateway.timeout":"total""#),
            "{lines:?}"
        );
        assert_eq!(silent.hits(), 2);
    }

    #[tokio::test]
    async fn test_each_attempt_gets_its_own_response_ms() {
        let silent = spawn_mock(SILENT).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/own", "base": "{}", {RETRY_ONCE},
                  "timeouts": {{ "response_ms": 200, "total_ms": 5000 }} }}"#,
            silent.url()
        ));

        let (status, _, _, elapsed) = timed_send(app, get_with_id("/own", "own-response")).await;

        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert!(elapsed >= Duration::from_millis(400), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        let lines = captured_logs().lines_for("own-response");
        assert!(
            lines
                .last()
                .unwrap()
                .contains(r#""gateway.timeout":"response""#),
            "{lines:?}"
        );
        assert_eq!(silent.hits(), 2);
    }

    #[tokio::test]
    async fn test_the_body_of_a_retried_request_is_cut_at_the_first_deadline() {
        let silent = spawn_mock(SILENT).await;
        let stalling = spawn_stalling_upstream(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
        )
        .await;
        let gateway = serve_gateway(gateway_with(&format!(
            r#"{{ "path": "/cut", "targets": ["{}", "http://{stalling}"], {RETRY_ONCE},
                  "timeouts": {{ "response_ms": 300, "total_ms": 1000 }} }}"#,
            silent.url()
        )))
        .await;

        let started = Instant::now();
        let response = raw_request_within(
            gateway,
            "GET /cut HTTP/1.1\r\nHost: gateway\r\n\r\n",
            Duration::from_secs(3),
        )
        .await;
        let elapsed = started.elapsed();

        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("hello"), "{response}");
        assert!(!response.contains("\r\n0\r\n\r\n"), "{response}");
        assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(2500), "{elapsed:?}");
    }

    #[tokio::test]
    async fn test_a_retry_cut_by_total_ms_counts_as_nothing() {
        let silent = spawn_mock(SILENT).await;
        let late = spawn_delayed_upstream(Duration::from_millis(250)).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/cut-retry", "targets": ["{}", "http://{late}"], {RETRY_ONCE},
                  "timeouts": {{ "response_ms": 300, "total_ms": 500 }},
                  "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }} }}"#,
            silent.url()
        ));

        let (status, _, _) = send(app.clone(), get_with_id("/cut-retry", "cut-retry")).await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        let lines = captured_logs().lines_for("cut-retry");
        assert!(
            lines
                .last()
                .unwrap()
                .contains(r#""gateway.timeout":"total""#),
            "{lines:?}"
        );

        let (status, _, body) = send(app, with_method("GET", "/cut-retry")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "late");
        assert_eq!(silent.hits(), 1);
        let opened = captured_logs().breaker_lines("/cut-retry", "Circuit breaker opened");
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert!(opened[0].contains(r#""gateway.target":0"#), "{opened:?}");
    }

    fn budget_grants(percent: u64, requests: usize) -> Vec<usize> {
        let budget = RetryBudget::new(percent);
        (1..=requests)
            .filter(|_| {
                budget.deposit();
                budget.withdraw()
            })
            .collect()
    }

    #[test]
    fn test_the_retry_budget_refills_by_budget_percent() {
        let granted = budget_grants(20, 100);
        let expected: Vec<usize> = (1..=12).chain((16..=96).step_by(5)).collect();
        assert_eq!(granted, expected);
        assert_eq!(granted.len(), 29);

        assert_eq!(budget_grants(100, 30), (1..=30).collect::<Vec<_>>());
        assert_eq!(budget_grants(1, 15), (1..=10).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn test_the_retry_budget_bounds_retries_through_the_gateway() {
        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/budget", "base": "{}",
                  "retries": {{ "per_request": 1, "budget_percent": 1 }} }}"#,
            a.url()
        ));
        assert_eq!(statuses(&app, "/budget", 15).await, [502; 15]);
        assert_eq!(a.hits(), 25);

        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/budget", "base": "{}",
                  "retries": {{ "per_request": 3, "budget_percent": 1 }} }}"#,
            a.url()
        ));
        assert_eq!(statuses(&app, "/budget", 1).await, [502]);
        assert_eq!(a.hits(), 4);
        assert_eq!(statuses(&app, "/budget", 2).await, [502, 502]);
        assert_eq!(a.hits(), 12);
        assert_eq!(statuses(&app, "/budget", 1).await, [502]);
        assert_eq!(a.hits(), 14);
    }

    #[tokio::test]
    async fn test_the_retry_budget_is_per_endpoint() {
        let a = spawn_mock(CLOSING).await;
        let retries = r#""retries": { "per_request": 10, "budget_percent": 1 }"#;
        let app = gateway_with(&format!(
            r#"{{ "path": "/a", "base": "{url}", {retries} }},
               {{ "path": "/b", "base": "{url}", {retries} }}"#,
            url = a.url()
        ));
        assert_eq!(statuses(&app, "/a", 2).await, [502, 502]);
        assert_eq!(a.hits(), 12);

        assert_eq!(statuses(&app, "/b", 1).await, [502]);
        assert_eq!(a.hits(), 23);
    }

    #[tokio::test]
    async fn test_a_retried_request_takes_one_token_and_one_slot() {
        let (a, b) = (spawn_mock(CLOSING).await, spawn_mock(ANSWERING).await);
        let app = gateway_with(&format!(
            r#"{{ "path": "/once", "targets": ["{}", "{}"], {RETRY_ONCE},
                  "rate_limit": {{ "requests": 1, "per_seconds": 60 }} }}"#,
            a.url(),
            b.url()
        ));
        assert_eq!(statuses(&app, "/once", 1).await, [200]);

        let (a, b) = (spawn_mock(CLOSING).await, spawn_mock(ANSWERING).await);
        let app = gateway_with(&format!(
            r#"{{ "path": "/once", "targets": ["{}", "{}"], {RETRY_ONCE},
                  "max_concurrent_requests": 1 }}"#,
            a.url(),
            b.url()
        ));
        assert_eq!(statuses(&app, "/once", 5).await, [200; 5]);
        assert_eq!(b.hits(), 5);
    }

    #[tokio::test]
    async fn test_every_attempt_carries_the_same_request_id() {
        let a = spawn_mock(CLOSING).await;
        let b = spawn_echo_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/same-id", "targets": ["{}", "http://{b}"], {RETRY_ONCE} }}"#,
            a.url()
        ));

        let (status, headers, b_saw) = send(app, with_method("GET", "/same-id")).await;

        assert_eq!(status, StatusCode::OK);
        let ids = request_ids(&headers);
        assert_eq!(ids.len(), 1);
        assert!(
            b_saw.contains(&format!("x-request-id: {}\n", ids[0])),
            "{b_saw}"
        );
        let heads = a.heads.lock().unwrap();
        assert_eq!(heads.len(), 1);
        assert!(
            heads[0].contains(&format!("x-request-id: {}\r\n", ids[0])),
            "{heads:?}"
        );
    }

    #[tokio::test]
    async fn test_no_retry_after_response_headers() {
        let a = spawn_mock_answering(
            ANSWERING,
            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhalf",
        )
        .await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/half-body", "base": "{}", {RETRY_TWICE} }}"#,
            a.url()
        ));

        let response = app.oneshot(with_method("GET", "/half-body")).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .is_err()
        );
        assert_eq!(a.hits(), 1);
    }

    #[tokio::test]
    async fn test_without_retries_one_call_per_request() {
        let (a, b) = (spawn_mock(CLOSING).await, spawn_mock(ANSWERING).await);
        let app = gateway_with(&format!(
            r#"{{ "path": "/single", "targets": ["{}", "{}"] }}"#,
            a.url(),
            b.url()
        ));

        assert_eq!(statuses(&app, "/single", 1).await, [502]);
        assert_eq!((a.hits(), b.hits()), (1, 0));
    }

    async fn spawn_refusing_h2_upstream() -> (SocketAddr, Arc<AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let streams = Arc::new(AtomicUsize::new(0));
        let counted = streams.clone();
        tokio::spawn(async move {
            loop {
                let (mut conn, _) = listener.accept().await.unwrap();
                let counted = counted.clone();
                tokio::spawn(async move {
                    let mut preface = [0u8; 24];
                    if conn.read_exact(&mut preface).await.is_err() {
                        return;
                    }
                    let _ = conn.write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0]).await;
                    let mut head = [0u8; 9];
                    while conn.read_exact(&mut head).await.is_ok() {
                        let length = u32::from_be_bytes([0, head[0], head[1], head[2]]);
                        let mut payload = vec![0u8; length as usize];
                        if conn.read_exact(&mut payload).await.is_err() {
                            return;
                        }
                        let stream = [head[5] & 0x7f, head[6], head[7], head[8]];
                        let reply = match (head[3], head[4] & 1) {
                            (4, 0) => vec![0, 0, 0, 4, 1, 0, 0, 0, 0],
                            (1, _) => {
                                counted.fetch_add(1, Ordering::SeqCst);
                                [&[0, 0, 4, 3, 0][..], &stream, &[0, 0, 0, 7]].concat()
                            }
                            _ => continue,
                        };
                        let _ = conn.write_all(&reply).await;
                    }
                });
            }
        });
        (addr, streams)
    }

    #[tokio::test]
    async fn test_the_upstream_client_never_retries_by_itself() {
        let (upstream, streams) = spawn_refusing_h2_upstream().await;
        let client = upstream_client(5000)
            .http2_prior_knowledge()
            .build()
            .unwrap();

        for (method, expected) in [(Method::GET, 1), (Method::POST, 2)] {
            let sent = client
                .request(method.clone(), format!("http://{upstream}/"))
                .send()
                .await;
            assert!(sent.is_err(), "{method}: {sent:?}");
            assert_eq!(streams.load(Ordering::SeqCst), expected, "{method}");
        }
    }

    #[test]
    fn test_every_upstream_client_comes_from_one_function() {
        let builder = concat!("Client::", "builder");
        let new = concat!("Client::", "new");
        for source in [include_str!("main.rs"), include_str!("parser.rs")] {
            assert!(!source.contains(new));
        }
        assert_eq!(include_str!("main.rs").matches(builder).count(), 1);
        assert!(!include_str!("parser.rs").contains(builder));
        let source = include_str!("main.rs");
        let start = source.find("fn upstream_client(").unwrap();
        let function = &source[start..start + source[start..].find("\n}\n").unwrap()];
        assert!(
            function.contains(".retry(reqwest::retry::never())"),
            "{function}"
        );
        assert!(
            function.contains(".redirect(reqwest::redirect::Policy::none())"),
            "{function}"
        );
    }

    async fn wait_for(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn opened_gateway(path: &str, timeouts: &str) -> (Mock, SocketAddr) {
        let a = spawn_mock(CLOSING).await;
        let gateway = serve_gateway(gateway_with(&format!(
            r#"{{ "path": "{path}", "base": "{}", "timeouts": {timeouts},
                  "circuit_breaker": {{ "failures": 1, "open_ms": 300 }} }}"#,
            a.url()
        )))
        .await;
        let get = format!("GET {path} HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\r\n");
        let response = raw_request_within(gateway, &get, Duration::from_secs(2)).await;
        assert!(response.starts_with("HTTP/1.1 502"), "{response}");
        (a, gateway)
    }

    async fn start_upload(gateway: SocketAddr, path: &str, length: usize) -> tokio::net::TcpStream {
        use tokio::io::AsyncWriteExt;

        let mut uploader = tokio::net::TcpStream::connect(gateway).await.unwrap();
        uploader
            .write_all(
                format!(
                    "POST {path} HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\
                     Content-Length: {length}\r\n\r\nh"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        uploader
    }

    #[tokio::test]
    async fn test_an_unfinished_upload_does_not_hold_the_trial() {
        let (a, gateway) = opened_gateway("/held-trial", r#"{ "response_ms": 300 }"#).await;
        a.switch(ANSWERING);
        tokio::time::sleep(Duration::from_millis(400)).await;

        let mut uploaders = Vec::new();
        for _ in 0..4 {
            uploaders.push(start_upload(gateway, "/held-trial", 10).await);
        }
        wait_for("the uploads never reached the upstream", || a.hits() == 5).await;

        let response = raw_request_within(
            gateway,
            "GET /held-trial HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\r\n",
            Duration::from_secs(2),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert_eq!(
            captured_logs()
                .breaker_lines("/held-trial", "Circuit breaker closed")
                .len(),
            1
        );
        drop(uploaders);
    }

    #[tokio::test]
    async fn test_a_complete_upload_can_be_the_trial() {
        let (a, gateway) = opened_gateway("/post-trial", r#"{ "response_ms": 300 }"#).await;
        a.switch(ANSWERING);
        tokio::time::sleep(Duration::from_millis(400)).await;
        let post = "POST /post-trial HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\
                    Content-Length: 5\r\n\r\nhello";

        for _ in 0..2 {
            let response = raw_request_within(gateway, post, Duration::from_secs(2)).await;
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        }
        assert_eq!(
            captured_logs()
                .breaker_lines("/post-trial", "Circuit breaker closed")
                .len(),
            1
        );
        assert_eq!(a.hits(), 3);
    }

    #[tokio::test]
    async fn test_an_upload_that_ends_after_the_trial_was_taken_gets_503() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (a, gateway) =
            opened_gateway("/one-trial", r#"{ "response_ms": 2000, "total_ms": 5000 }"#).await;
        a.switch(SILENT);
        tokio::time::sleep(Duration::from_millis(400)).await;

        let mut uploader = start_upload(gateway, "/one-trial", 5).await;
        wait_for("the upload never reached the upstream", || a.hits() == 2).await;
        let trial = tokio::spawn(raw_request(
            gateway,
            "GET /one-trial HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\r\n",
        ));
        wait_for("the trial never reached the upstream", || a.hits() == 3).await;

        let started = Instant::now();
        uploader.write_all(b"ello").await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(
            Duration::from_secs(1),
            uploader.read_to_string(&mut response),
        )
        .await
        .expect("the upload kept waiting on the upstream")
        .unwrap();

        assert!(response.starts_with("HTTP/1.1 503"), "{response}");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(!trial.is_finished(), "the trial ended early");
        trial.abort();
    }

    #[tokio::test]
    async fn test_a_refused_retry_does_not_move_the_rotation() {
        let (a, b, c) = (
            spawn_mock(CLOSING).await,
            spawn_mock(ANSWERING).await,
            spawn_mock(ANSWERING).await,
        );
        let app = gateway_with(&format!(
            r#"{{ "path": "/starve", "targets": ["{}", "{}", "{}"],
                  "retries": {{ "per_request": 1, "budget_percent": 1 }} }}"#,
            a.url(),
            b.url(),
            c.url()
        ));
        statuses(&app, "/starve", 60).await;
        let before = [a.hits(), b.hits(), c.hits()];

        let last = statuses(&app, "/starve", 30).await;

        let after = [a.hits(), b.hits(), c.hits()];
        assert_eq!(
            [
                after[0] - before[0],
                after[1] - before[1],
                after[2] - before[2]
            ],
            [10, 10, 10]
        );
        assert_eq!(last.iter().filter(|status| **status == 502).count(), 10);
    }

    #[tokio::test]
    async fn test_a_request_without_a_body_keeps_its_framing_upstream() {
        let echo = spawn_echo_upstream().await;
        let a = spawn_mock(CLOSING).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/framing", "base": "http://{echo}" }},
               {{ "path": "/framing-retry", "targets": ["{}", "http://{echo}"], {RETRY_ONCE} }}"#,
            a.url()
        ));

        for method in ["POST", "DELETE"] {
            let (status, _, upstream_saw) =
                send(app.clone(), with_method(method, "/framing")).await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                upstream_saw.contains("transfer-encoding: chunked\n"),
                "{method}: {upstream_saw}"
            );
            assert!(
                !has_header(&upstream_saw, "content-length"),
                "{upstream_saw}"
            );
            assert!(upstream_saw.contains("body: \n"), "{upstream_saw}");
        }

        let (status, _, upstream_saw) =
            send(app.clone(), with_method("DELETE", "/framing-retry")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            upstream_saw.contains("transfer-encoding: chunked\n"),
            "{upstream_saw}"
        );
        let heads = a.heads.lock().unwrap();
        assert!(
            heads[0]
                .to_ascii_lowercase()
                .contains("transfer-encoding: chunked\r\n"),
            "{heads:?}"
        );
    }

    fn gateway_from(endpoints: &str, file: &[u8]) -> Router {
        let file = file.to_vec();
        let config = parser::parse_config(
            &format!(r#"{{ "endpoints": [{endpoints}] }}"#),
            &parser::Sources {
                var: &|_| None,
                file: &|_| Ok(file.clone()),
            },
        )
        .unwrap();
        app_router(config).unwrap()
    }

    fn with_key(uri: &str, values: &[&[u8]]) -> Request<Body> {
        let mut request = with_method("GET", uri);
        for value in values {
            request
                .headers_mut()
                .append("x-key", HeaderValue::from_bytes(value).unwrap());
        }
        request
    }

    #[tokio::test]
    async fn test_header_secret_passes_only_the_exact_bytes() {
        let upstream = spawn_echo_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/locked",
                  "auth": {{ "header_name": "x-key", "expected_value": "open-sesame" }} }}"#
        ));

        let (status, _, _) = send(app.clone(), with_key("/locked", &[b"open-sesame"])).await;
        assert_eq!(status, StatusCode::OK);

        let refused: [&[&[u8]]; 8] = [
            &[],
            &[b"open-sesam"],
            &[b"open-sesame1"],
            &[b"Open-sesame"],
            &[b""],
            &[b"open-sesame\xff"],
            &[b"\xff"],
            &[b"wrong", b"open-sesame"],
        ];
        for values in refused {
            let (status, _, body) = send(app.clone(), with_key("/locked", values)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{values:?}");
            assert!(body.is_empty(), "{values:?}");
        }

        let (status, _, _) = send(
            app.clone(),
            with_key("/locked", &[b"open-sesame", b"wrong"]),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_header_secret_from_a_file_passes_its_bytes() {
        let upstream = spawn_echo_upstream().await;
        let app = gateway_from(
            &format!(
                r#"{{ "base": "http://{upstream}", "path": "/locked",
                      "auth": {{ "header_name": "x-key", "expected_value_file": "key.txt" }} }}"#
            ),
            b"p\xc3\xa4ss\n",
        );

        let (status, _, upstream_saw) =
            send(app.clone(), with_key("/locked", &[b"p\xc3\xa4ss"])).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            upstream_saw.contains("x-key: p\u{e4}ss\n"),
            "{upstream_saw}"
        );

        for value in [&b"p\xc3\xa4ss "[..], b"pass", b"p\xe4ss"] {
            let (status, _, _) = send(app.clone(), with_key("/locked", &[value])).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{value:?}");
        }
    }

    #[test]
    fn test_a_secret_is_compared_in_one_place_by_digest() {
        let compare = concat!("verify_slices", "_are_equal");
        let forbidden = [
            concat!("expected_value ", "=="),
            concat!("expected_value", "=="),
            concat!("== ", "auth."),
            concat!("==", "auth."),
            concat!("== ", "secret"),
            concat!("==", "secret"),
        ];
        for source in [include_str!("main.rs"), include_str!("parser.rs")] {
            for pattern in forbidden {
                assert!(!source.contains(pattern), "{pattern}");
            }
        }
        assert_eq!(include_str!("main.rs").matches(compare).count(), 1);
        assert!(!include_str!("parser.rs").contains(compare));
        assert_eq!(sha256(b"open-sesame").as_ref().len(), 32);
    }

    #[test]
    fn test_log_url_is_scheme_host_port_and_path() {
        assert_eq!(
            log_url("http://user:hunter2@users:8000/api/users/1?token=s3cret#top"),
            "http://users:8000/api/users/1"
        );
        assert_eq!(log_url("https://users/a/b"), "https://users/a/b");
        assert_eq!(log_url("http://hunter2"), "http://hunter2/");
        assert_eq!(log_url("not a url hunter2"), "");
    }

    fn assert_clean_lines(request_id: &str, count: usize) -> Vec<String> {
        let lines = captured_logs().lines_for(request_id);
        assert_eq!(lines.len(), count, "{lines:?}");
        for line in &lines {
            for marker in ["hunter2", "s3cret", "user:", "token"] {
                assert!(!line.contains(marker), "{marker} in {line}");
            }
        }
        lines
    }

    #[tokio::test]
    async fn test_logged_upstream_url_has_no_user_information_and_no_query() {
        let upstream = spawn_uri_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://user:hunter2@{upstream}/api", "path": "/users" }}"#
        ));

        let (status, _, upstream_saw) =
            send(app, get_with_id("/users/1?token=s3cret", "clean-final")).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(upstream_saw, "/api/users/1?token=s3cret");
        let lines = assert_clean_lines("clean-final", 1);
        assert!(
            lines[0].contains(&format!(
                r#""gateway.upstream_url":"http://{upstream}/api/users/1""#
            )),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn test_retry_502_and_504_lines_have_no_user_information_and_no_query() {
        let closing = spawn_mock(CLOSING).await;
        let answering = spawn_mock(ANSWERING).await;
        let silent = spawn_mock(SILENT).await;
        let app = gateway_with(&format!(
            r#"{{ "path": "/retried", "retries": {{ "per_request": 1, "budget_percent": 100 }},
                  "targets": ["http://user:hunter2@{}/api", "http://user:hunter2@{}/api"] }},
               {{ "path": "/failed", "base": "http://user:hunter2@127.0.0.1:1/api" }},
               {{ "path": "/silent", "base": "http://user:hunter2@{}/api",
                  "timeouts": {{ "response_ms": 200 }} }}"#,
            closing.addr, answering.addr, silent.addr
        ));

        let (status, _, _) = send(
            app.clone(),
            get_with_id("/retried/1?token=s3cret", "clean-retry"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let lines = assert_clean_lines("clean-retry", 2);
        assert!(lines[0].contains("Retrying upstream call"), "{lines:?}");
        assert!(
            lines[0].contains(&format!(
                r#""gateway.upstream_url":"http://{}/api/retried/1""#,
                closing.addr
            )),
            "{lines:?}"
        );
        assert!(
            lines[1].contains(&format!(
                r#""gateway.upstream_url":"http://{}/api/retried/1""#,
                answering.addr
            )),
            "{lines:?}"
        );

        let (status, _, _) = send(
            app.clone(),
            get_with_id("/failed/p?token=s3cret", "clean-502"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let lines = assert_clean_lines("clean-502", 1);
        assert!(lines[0].contains("Upstream request failed"), "{lines:?}");
        assert!(
            lines[0].contains(r#""error":"error sending request""#),
            "{lines:?}"
        );
        assert_eq!(lines[0].matches("127.0.0.1:1/").count(), 1, "{lines:?}");
        assert!(
            lines[0].contains(r#""gateway.upstream_url":"http://127.0.0.1:1/api/failed/p""#),
            "{lines:?}"
        );

        let (status, _, _) = send(app, get_with_id("/silent/p?token=s3cret", "clean-504")).await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        let lines = assert_clean_lines("clean-504", 1);
        assert!(
            lines[0].contains(&format!(
                r#""gateway.upstream_url":"http://{}/api/silent/p""#,
                silent.addr
            )),
            "{lines:?}"
        );
    }

    async fn raw_bytes_within(gateway: SocketAddr, request: &[u8]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        tokio::time::timeout(Duration::from_secs(5), async {
            let mut client = tokio::net::TcpStream::connect(gateway).await.unwrap();
            client.write_all(request).await.unwrap();
            let mut response = Vec::new();
            let _ = client.read_to_end(&mut response).await;
            String::from_utf8_lossy(&response).into_owned()
        })
        .await
        .expect("the gateway did not end the response in time")
    }

    fn assert_one_warning(request_id: &str, parts: &[&str]) {
        let lines = captured_logs().lines_for(request_id);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains(r#""level":"WARN""#), "{lines:?}");
        for part in parts {
            assert!(lines[0].contains(part), "{part} is missing in {lines:?}");
        }
    }

    #[tokio::test]
    async fn test_long_request_target_gets_414_before_every_other_check() {
        captured_logs();
        let (upstream, hits) = spawn_counting_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/limited",
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }},
                  "rate_limit": {{ "requests": 1, "per_seconds": 3600 }} }}"#
        ));

        let longest = format!("/{}", "a".repeat(8191));
        let (status, _, _) = send(app.clone(), get_with_id(&longest, "target-8192")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let over = format!("/{}", "a".repeat(8192));
        let (status, headers, body) = send(app.clone(), get_with_id(&over, "target-8193")).await;
        assert_eq!(status, StatusCode::URI_TOO_LONG);
        assert!(body.is_empty());
        assert_eq!(request_ids(&headers), ["target-8193"]);
        assert_one_warning(
            "target-8193",
            &[
                r#""http.status_code":414"#,
                r#""gateway.target_bytes":8193"#,
            ],
        );
        assert!(!captured_logs().lines_for("target-8193")[0].contains("aaaaaaaa"));

        let path = format!("/limited/{}", "b".repeat(91));
        let with_query = format!("{path}?q={}", "c".repeat(8090));
        assert_eq!(path.len(), 100);
        assert_eq!(with_query.len(), 8193);
        let over_by_path = format!("/limited/{}", "d".repeat(8184));
        assert_eq!(over_by_path.len(), 8193);
        for uri in [&with_query, &over_by_path] {
            let mut request = with_key(uri, &[b"open"]);
            *request.uri_mut() = uri.parse().unwrap();
            let (status, _, _) = send(app.clone(), request).await;
            assert_eq!(status, StatusCode::URI_TOO_LONG);
        }
        let just_under = format!("{path}?q={}", "c".repeat(8089));
        let (status, _, _) = send(app.clone(), with_key(&just_under, &[b"open"])).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = send(app.clone(), with_key("/limited", &[b"open"])).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn test_target_limit_counts_path_and_query_over_http1_and_http2() {
        let gateway = serve_gateway(gateway_with(
            r#"{ "base": "http://127.0.0.1:1", "path": "/x" }"#,
        ))
        .await;
        let longest = format!("/{}", "a".repeat(8191));
        let over = format!("/{}", "a".repeat(8192));

        for (path, status) in [(&longest, "404"), (&over, "414")] {
            let response = raw_bytes_within(
                gateway,
                format!("GET {path} HTTP/1.1\r\nHost: g\r\nConnection: close\r\n\r\n").as_bytes(),
            )
            .await;
            assert!(
                response.starts_with(&format!("HTTP/1.1 {status}")),
                "{response}"
            );
            assert!(response.contains("x-request-id: "), "{response}");
        }

        let client = upstream_client(1000)
            .http2_prior_knowledge()
            .build()
            .unwrap();
        for (path, status) in [
            (&longest, StatusCode::NOT_FOUND),
            (&over, StatusCode::URI_TOO_LONG),
        ] {
            let response = client
                .get(format!("http://{gateway}{path}"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.version(), reqwest::Version::HTTP_2);
            assert_eq!(response.status(), status);
            assert!(response.headers().contains_key("x-request-id"));
        }
    }

    #[tokio::test]
    async fn test_large_headers_get_431_after_the_target_check() {
        captured_logs();
        let upstream = spawn_echo_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/up" }}"#
        ));
        let filled = |uri: &str, value_bytes: usize, request_id: Option<&str>| {
            let mut request = with_method("GET", uri);
            request.headers_mut().insert(
                "x-fill",
                HeaderValue::from_str(&"f".repeat(value_bytes)).unwrap(),
            );
            if let Some(request_id) = request_id {
                request
                    .headers_mut()
                    .insert("x-request-id", HeaderValue::from_str(request_id).unwrap());
            }
            request
        };

        for request_id in [None, Some("header-431")] {
            let exactly = request_id.map(|_| "header-16384");
            let (status, _, _) = send(app.clone(), filled("/up", 16384 - 6, exactly)).await;
            assert_eq!(status, StatusCode::OK, "{request_id:?}");

            let (status, headers, body) =
                send(app.clone(), filled("/up", 16384 - 5, request_id)).await;
            assert_eq!(status, StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
            assert!(body.is_empty());
            assert_eq!(request_ids(&headers).len(), 1);
        }
        assert_one_warning(
            "header-431",
            &[
                r#""http.status_code":431"#,
                r#""gateway.header_bytes":16385"#,
            ],
        );

        let over = format!("/{}", "a".repeat(8192));
        let (status, _, _) = send(app.clone(), filled(&over, 20000, None)).await;
        assert_eq!(status, StatusCode::URI_TOO_LONG);
    }

    #[tokio::test]
    async fn test_ambiguous_framing_gets_400_without_an_upstream_call() {
        captured_logs();
        let (upstream, hits) = spawn_counting_upstream().await;
        let gateway = serve_gateway(gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/up" }}"#
        )))
        .await;

        let refused = [
            (
                "framing-both",
                "POST /up HTTP/1.1\r\nHost: g\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\nx-request-id: framing-both\r\nConnection: close\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
            ),
            (
                "framing-hosts",
                "GET /up HTTP/1.1\r\nHost: a\r\nHost: b\r\nx-request-id: framing-hosts\r\nConnection: close\r\n\r\n",
            ),
        ];
        for (request_id, request) in refused {
            let response = raw_bytes_within(gateway, request.as_bytes()).await;
            assert!(response.starts_with("HTTP/1.1 400"), "{response}");
            assert!(
                response.contains(&format!("x-request-id: {request_id}")),
                "{response}"
            );
            assert!(response.ends_with("\r\n\r\n"), "{response}");
            assert_one_warning(
                request_id,
                &[
                    r#""http.status_code":400"#,
                    "Request headers are not usable",
                ],
            );
        }
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let accepted = [
            "GET /up HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n",
            "POST /up HTTP/1.1\r\nHost: a\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
            "POST /up HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
        ];
        for request in accepted {
            let response = raw_bytes_within(gateway, request.as_bytes()).await;
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        }
        assert_eq!(hits.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn test_chunked_before_content_length_is_proxied_as_chunked() {
        let gateway = serve_gateway(gateway_to(spawn_echo_upstream().await)).await;

        let response = raw_bytes_within(
            gateway,
            b"POST /up HTTP/1.1\r\nHost: g\r\nTransfer-Encoding: chunked\r\nContent-Length: 3\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        )
        .await;

        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("body: hello\n"), "{response}");
        assert!(!response.contains("content-length: 3"), "{response}");
    }

    #[tokio::test]
    async fn test_hyper_keeps_refusing_malformed_requests() {
        let gateway = serve_gateway(gateway_to(spawn_echo_upstream().await)).await;
        let with_header = |header: &[u8]| {
            let mut request = b"GET /up HTTP/1.1\r\nHost: g\r\n".to_vec();
            request.extend_from_slice(header);
            request.extend_from_slice(b"\r\nConnection: close\r\n\r\n");
            request
        };
        let mut long_target = b"GET /".to_vec();
        long_target.extend(std::iter::repeat_n(b'a', 65534));
        long_target.extend_from_slice(b" HTTP/1.1\r\nHost: g\r\nConnection: close\r\n\r\n");
        let mut many_fields = b"GET /up HTTP/1.1\r\nHost: g\r\n".to_vec();
        for field in 0..100 {
            many_fields.extend_from_slice(format!("x-h{field}: 1\r\n").as_bytes());
        }
        many_fields.extend_from_slice(b"\r\n");
        let cases = [
            (with_header(b"x-a: a\0b"), "400"),
            (with_header(b"x-a: a\rb"), "400"),
            (with_header(b"x-a: a\x01b"), "400"),
            (with_header(b"x-a: a\x7fb"), "400"),
            (with_header(b"x a: 1"), "400"),
            (with_header(b"x-a: a\r\n b"), "400"),
            (
                with_header(b"Content-Length: 1\r\nContent-Length: 2"),
                "400",
            ),
            (with_header(b"Transfer-Encoding: gzip"), "400"),
            (
                b"GET /u p HTTP/1.1\r\nHost: g\r\nConnection: close\r\n\r\n".to_vec(),
                "400",
            ),
            (long_target, "414"),
            (many_fields, "431"),
        ];
        for (request, status) in cases {
            let response = raw_bytes_within(gateway, &request).await;
            assert!(
                response.starts_with(&format!("HTTP/1.1 {status}")),
                "{}: {response}",
                String::from_utf8_lossy(&request[..request.len().min(80)])
            );
        }

        let response = raw_bytes_within(gateway, &with_header(b"x-name: caf\xc3\xa9")).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("x-name: caf\u{e9}\n"), "{response}");
    }

    #[tokio::test]
    async fn test_health_routes_skip_the_request_limits() {
        let app = gateway_with(r#"{ "base": "http://127.0.0.1:1", "path": "/" }"#);

        let uri = format!("/healthz?{}", "q".repeat(9000));
        let (status, _, body) = send(app.clone(), with_method("GET", &uri)).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "ok"));

        let mut request = with_method("GET", "/readyz");
        request
            .headers_mut()
            .insert("x-fill", HeaderValue::from_str(&"f".repeat(20000)).unwrap());
        let (status, _, body) = send(app.clone(), request).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "ok"));

        let mut request = with_method("GET", "/healthz");
        request
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        request.headers_mut().insert(
            header::TRANSFER_ENCODING,
            HeaderValue::from_static("chunked"),
        );
        let (status, _, _) = send(app, request).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_encoded_separator_cannot_leave_the_endpoint() {
        let (upstream, hits) = spawn_counting_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/public" }},
               {{ "base": "http://{upstream}", "path": "/private",
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }} }}"#
        ));

        for uri in [
            "/public/..%2fprivate/x",
            "/public/..%5Cprivate/x",
            "/public/..;/private/x",
            "/public/%2e%2e;x/private/x",
            "/public/%zz",
        ] {
            let (status, headers, body) = send(app.clone(), with_method("GET", uri)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
            assert!(body.is_empty(), "{uri}");
            assert_eq!(request_ids(&headers).len(), 1);
        }
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let (status, _, _) = send(app, with_method("GET", "/public/a%2fb;..")).await;
        assert_eq!(status, StatusCode::OK);
    }

    const PREFIX_BYPASSES: [&str; 4] = [
        "/api/%61dmin/x",
        "/api/admin;v=1/x",
        "/api/admin%2fx",
        "/api//admin/x",
    ];

    fn admin_gateway(mock: &Mock, open_path: &str, admin_fields: &str) -> Router {
        gateway_with(&format!(
            r#"{{ "base": "{url}", "path": "{open_path}" }},
               {{ "base": "{url}", "path": "/api/admin",
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }} {admin_fields} }}"#,
            url = mock.url()
        ))
    }

    fn last_head(mock: &Mock) -> String {
        mock.heads
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn test_a_prefix_written_another_way_cannot_skip_auth() {
        for open_path in ["/api", "/"] {
            let mock = spawn_mock(ANSWERING).await;
            let app = admin_gateway(&mock, open_path, "");

            for uri in PREFIX_BYPASSES {
                let (status, headers, body) = send(app.clone(), with_method("GET", uri)).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{open_path} {uri}");
                assert!(body.is_empty());
                assert_eq!(request_ids(&headers).len(), 1);
            }
            assert_eq!(mock.hits(), 0, "{open_path}");

            for (count, uri) in PREFIX_BYPASSES.into_iter().enumerate() {
                let (status, _, _) = send(app.clone(), with_key(uri, &[b"open"])).await;
                assert_eq!(status, StatusCode::OK, "{open_path} {uri}");
                assert_eq!(mock.hits(), count + 1);
                assert!(
                    last_head(&mock).starts_with(&format!("GET {uri} HTTP/1.1\r\n")),
                    "{uri}: {}",
                    last_head(&mock)
                );
            }
        }
    }

    #[tokio::test]
    async fn test_escapes_that_are_not_decoded_keep_their_endpoint_and_bytes() {
        let mock = spawn_mock(ANSWERING).await;
        let app = gateway_with(&format!(
            r#"{{ "base": "{url}", "path": "/api" }},
               {{ "base": "{url}", "path": "/api/admin",
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }} }},
               {{ "base": "{url}", "path": "/files" }},
               {{ "base": "{url}", "path": "/a" }}"#,
            url = mock.url()
        ));

        for uri in ["/api/%2561dmin/x", "/files/a%2fb", "/a/b;v=1/c"] {
            let (status, _, _) = send(app.clone(), with_method("GET", uri)).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert!(
                last_head(&mock).starts_with(&format!("GET {uri} HTTP/1.1\r\n")),
                "{uri}: {}",
                last_head(&mock)
            );
        }
    }

    #[tokio::test]
    async fn test_later_checks_follow_the_canonical_match() {
        let mock = spawn_mock(ANSWERING).await;
        let app = admin_gateway(&mock, "/api", r#", "methods": ["GET"]"#);
        let mut request = with_key("/api/%61dmin/x", &[b"open"]);
        *request.method_mut() = Method::POST;
        let (status, headers, _) = send(app, request).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(headers.get(header::ALLOW).unwrap(), "GET");

        let app = admin_gateway(
            &mock,
            "/api",
            r#", "rate_limit": { "requests": 1, "per_seconds": 3600 }"#,
        );
        let mut statuses = Vec::new();
        for _ in 0..2 {
            let (status, _, _) = send(app.clone(), with_key("/api/admin;v=1/x", &[b"open"])).await;
            statuses.push(status);
        }
        assert_eq!(statuses, [StatusCode::OK, StatusCode::TOO_MANY_REQUESTS]);
        let (status, _, _) = send(app, with_key("/api/x", &[b"open"])).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_strip_prefix_needs_the_endpoint_path_as_written() {
        let mock = spawn_mock(ANSWERING).await;
        let app = gateway_with(&format!(
            r#"{{ "base": "{url}", "path": "/api/admin", "strip_prefix": true,
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }} }}"#,
            url = mock.url()
        ));

        let (status, _, _) = send(app.clone(), with_key("/api/admin/x", &[b"open"])).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            last_head(&mock).starts_with("GET /x HTTP/1.1\r\n"),
            "{}",
            last_head(&mock)
        );
        let (status, _, _) = send(app.clone(), with_key("/api/admin", &[b"open"])).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            last_head(&mock).starts_with("GET / HTTP/1.1\r\n"),
            "{}",
            last_head(&mock)
        );

        for uri in PREFIX_BYPASSES {
            for keys in [&[][..], &[&b"open"[..]][..]] {
                let (status, headers, body) = send(app.clone(), with_key(uri, keys)).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} {keys:?}");
                assert!(body.is_empty());
                assert_eq!(request_ids(&headers).len(), 1);
            }
        }
        assert_eq!(mock.hits(), 2);
    }

    const TEST_HS_KEY: &[u8; 32] = b"test-only-hs256-key-of-32-bytes!";

    fn fixture(name: &str) -> String {
        format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    fn unix_now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    fn sign(algorithm: jsonwebtoken::Algorithm, claims: serde_json::Value) -> String {
        use jsonwebtoken::{Algorithm, EncodingKey};

        let key = match algorithm {
            Algorithm::HS256 => EncodingKey::from_secret(TEST_HS_KEY).unwrap(),
            Algorithm::ES256 => {
                EncodingKey::from_ec_pem(&std::fs::read(fixture("jwt-es256-private.pem")).unwrap())
                    .unwrap()
            }
            _ => {
                EncodingKey::from_rsa_pem(&std::fs::read(fixture("jwt-rs256-private.pem")).unwrap())
                    .unwrap()
            }
        };
        jsonwebtoken::encode(&jsonwebtoken::Header::new(algorithm), &claims, &key).unwrap()
    }

    fn valid_claims() -> serde_json::Value {
        serde_json::json!({ "exp": unix_now() + 600, "sub": "someone" })
    }

    fn base64url(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut text = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, byte)| n | u32::from(*byte) << (16 - 8 * i));
            for i in 0..=chunk.len() {
                text.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        text
    }

    fn jwt_gateway(upstream: SocketAddr, fields: &str) -> Router {
        let endpoints = format!(
            r#"{{ "base": "http://{upstream}", "path": "/hs",
                  "auth": {{ "jwt": {{ "algorithm": "HS256", "key_env": "RAPIG_HS" {fields} }} }} }},
               {{ "base": "http://{upstream}", "path": "/rs",
                  "auth": {{ "jwt": {{ "algorithm": "RS256", "key_file": "{rs}" {fields} }} }} }},
               {{ "base": "http://{upstream}", "path": "/es",
                  "auth": {{ "jwt": {{ "algorithm": "ES256", "key_file": "{es}" {fields} }} }} }},
               {{ "base": "http://{upstream}", "path": "/rs-env",
                  "auth": {{ "jwt": {{ "algorithm": "RS256", "key_env": "RAPIG_RS" {fields} }} }} }},
               {{ "base": "http://{upstream}", "path": "/hs-pem",
                  "auth": {{ "jwt": {{ "algorithm": "HS256", "key_env": "RAPIG_RS" {fields} }} }} }},
               {{ "base": "http://{upstream}", "path": "/limited",
                  "rate_limit": {{ "requests": 1, "per_seconds": 3600 }},
                  "auth": {{ "jwt": {{ "algorithm": "HS256", "key_env": "RAPIG_HS" }} }} }}"#,
            rs = fixture("jwt-rs256-public.pem"),
            es = fixture("jwt-es256-public.pem"),
        );
        let rs_public = std::fs::read_to_string(fixture("jwt-rs256-public.pem")).unwrap();
        let config = parser::parse_config(
            &format!(r#"{{ "endpoints": [{endpoints}] }}"#),
            &parser::Sources {
                var: &|name| match name {
                    "RAPIG_HS" => Some(std::str::from_utf8(TEST_HS_KEY).unwrap().into()),
                    "RAPIG_RS" => Some(rs_public.clone().into()),
                    _ => None,
                },
                file: &|path| std::fs::read(path),
            },
        )
        .unwrap();
        app_router(config).unwrap()
    }

    fn with_authorization(uri: &str, values: &[&str], request_id: &str) -> Request<Body> {
        let mut request = get_with_id(uri, request_id);
        for value in values {
            request
                .headers_mut()
                .append(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        }
        request
    }

    async fn bearer_status(app: &Router, uri: &str, token: &str) -> StatusCode {
        let request = with_authorization(uri, &[&format!("Bearer {token}")], "jwt-status");
        send(app.clone(), request).await.0
    }

    #[tokio::test]
    async fn test_jwt_endpoint_passes_a_valid_token_of_its_algorithm() {
        use jsonwebtoken::Algorithm;

        let app = jwt_gateway(spawn_echo_upstream().await, "");
        let cases = [
            ("/hs", Algorithm::HS256),
            ("/rs", Algorithm::RS256),
            ("/es", Algorithm::ES256),
            ("/rs-env", Algorithm::RS256),
        ];
        for (uri, algorithm) in cases {
            let token = sign(algorithm, valid_claims());
            for scheme in ["Bearer", "bearer", "BEARER"] {
                let value = format!("{scheme} {token}");
                let request = with_authorization(uri, &[&value], "jwt-valid");
                let (status, _, upstream_saw) = send(app.clone(), request).await;
                assert_eq!(status, StatusCode::OK, "{uri} {scheme}");
                assert!(
                    upstream_saw.contains(&format!("authorization: {value}\n")),
                    "{upstream_saw}"
                );
            }
        }

        let mut statuses = Vec::new();
        for _ in 0..2 {
            statuses.push(send(app.clone(), with_method("GET", "/limited")).await.0);
        }
        assert_eq!(
            statuses,
            [StatusCode::UNAUTHORIZED, StatusCode::TOO_MANY_REQUESTS]
        );
    }

    #[tokio::test]
    async fn test_jwt_algorithm_confusion_and_none_are_refused() {
        use jsonwebtoken::{Algorithm, EncodingKey, Header};

        let app = jwt_gateway(spawn_echo_upstream().await, "");
        let rs_public = std::fs::read(fixture("jwt-rs256-public.pem")).unwrap();
        let confused = jsonwebtoken::encode(
            &Header::new(Algorithm::HS256),
            &valid_claims(),
            &EncodingKey::from_secret(&rs_public).unwrap(),
        )
        .unwrap();
        for (uri, token) in [
            ("/rs", confused.clone()),
            ("/rs", sign(Algorithm::PS256, valid_claims())),
            ("/rs", sign(Algorithm::ES256, valid_claims())),
            ("/es", sign(Algorithm::RS256, valid_claims())),
            ("/hs", sign(Algorithm::RS256, valid_claims())),
            ("/hs-pem", sign(Algorithm::RS256, valid_claims())),
        ] {
            assert_eq!(
                bearer_status(&app, uri, &token).await,
                StatusCode::UNAUTHORIZED,
                "{uri}"
            );
        }
        assert_eq!(
            bearer_status(&app, "/hs-pem", &confused).await,
            StatusCode::OK
        );

        let valid = sign(Algorithm::RS256, valid_claims());
        let payload = valid.split('.').nth(1).unwrap();
        let mut headers: Vec<String> = ["none", "None", "NONE", "nOnE"]
            .iter()
            .map(|alg| format!(r#"{{"alg":"{alg}","typ":"JWT"}}"#))
            .collect();
        headers.push(r#"{"typ":"JWT"}"#.to_string());
        for header in headers {
            let token = format!("{}.{payload}.", base64url(header.as_bytes()));
            for uri in ["/rs", "/hs", "/es"] {
                assert_eq!(
                    bearer_status(&app, uri, &token).await,
                    StatusCode::UNAUTHORIZED,
                    "{header} {uri}"
                );
            }
        }
    }

    #[tokio::test]
    async fn test_jwt_time_claims_have_60_seconds_of_leeway() {
        use jsonwebtoken::Algorithm;

        let app = jwt_gateway(spawn_echo_upstream().await, "");
        let now = unix_now();
        let cases = [
            (serde_json::json!({ "exp": now + 600 }), StatusCode::OK),
            (serde_json::json!({ "exp": now - 30 }), StatusCode::OK),
            (
                serde_json::json!({ "exp": now - 120 }),
                StatusCode::UNAUTHORIZED,
            ),
            (
                serde_json::json!({ "sub": "someone" }),
                StatusCode::UNAUTHORIZED,
            ),
            (
                serde_json::json!({ "exp": "tomorrow" }),
                StatusCode::UNAUTHORIZED,
            ),
            (
                serde_json::json!({ "exp": now + 600, "nbf": now + 30 }),
                StatusCode::OK,
            ),
            (
                serde_json::json!({ "exp": now + 600, "nbf": now + 120 }),
                StatusCode::UNAUTHORIZED,
            ),
        ];
        for (claims, expected) in cases {
            for (uri, algorithm) in [("/hs", Algorithm::HS256), ("/es", Algorithm::ES256)] {
                let token = sign(algorithm, claims.clone());
                assert_eq!(
                    bearer_status(&app, uri, &token).await,
                    expected,
                    "{uri} {claims}"
                );
            }
        }
    }

    #[tokio::test]
    async fn test_jwt_issuer_is_checked_only_when_configured() {
        use jsonwebtoken::Algorithm;

        let upstream = spawn_echo_upstream().await;
        let with_issuer = jwt_gateway(upstream, r#", "issuer": "https://issuer.example""#);
        let without_issuer = jwt_gateway(upstream, "");
        let exp = unix_now() + 600;
        let cases = [
            (
                serde_json::json!({ "exp": exp, "iss": "https://issuer.example" }),
                StatusCode::OK,
                StatusCode::OK,
            ),
            (
                serde_json::json!({ "exp": exp, "iss": "https://issuer.example/" }),
                StatusCode::UNAUTHORIZED,
                StatusCode::OK,
            ),
            (
                serde_json::json!({ "exp": exp, "iss": "https://other.example" }),
                StatusCode::UNAUTHORIZED,
                StatusCode::OK,
            ),
            (
                serde_json::json!({ "exp": exp }),
                StatusCode::UNAUTHORIZED,
                StatusCode::OK,
            ),
        ];
        for (claims, checked, unchecked) in cases {
            let token = sign(Algorithm::RS256, claims.clone());
            assert_eq!(
                bearer_status(&with_issuer, "/rs", &token).await,
                checked,
                "{claims}"
            );
            assert_eq!(
                bearer_status(&without_issuer, "/rs", &token).await,
                unchecked,
                "{claims}"
            );
        }
    }

    #[tokio::test]
    async fn test_jwt_audience_must_be_configured_to_be_accepted() {
        use jsonwebtoken::Algorithm;

        let upstream = spawn_echo_upstream().await;
        let with_audience = jwt_gateway(upstream, r#", "audience": "users-api""#);
        let without_audience = jwt_gateway(upstream, "");
        let exp = unix_now() + 600;
        let cases = [
            (
                serde_json::json!({ "exp": exp, "aud": "users-api" }),
                StatusCode::OK,
                StatusCode::UNAUTHORIZED,
            ),
            (
                serde_json::json!({ "exp": exp, "aud": ["other", "users-api"] }),
                StatusCode::OK,
                StatusCode::UNAUTHORIZED,
            ),
            (
                serde_json::json!({ "exp": exp, "aud": "other" }),
                StatusCode::UNAUTHORIZED,
                StatusCode::UNAUTHORIZED,
            ),
            (
                serde_json::json!({ "exp": exp }),
                StatusCode::UNAUTHORIZED,
                StatusCode::OK,
            ),
        ];
        for (claims, checked, unchecked) in cases {
            let token = sign(Algorithm::ES256, claims.clone());
            assert_eq!(
                bearer_status(&with_audience, "/es", &token).await,
                checked,
                "{claims}"
            );
            assert_eq!(
                bearer_status(&without_audience, "/es", &token).await,
                unchecked,
                "{claims}"
            );
        }
    }

    #[tokio::test]
    async fn test_jwt_signature_must_verify_with_the_endpoint_key() {
        use jsonwebtoken::{Algorithm, EncodingKey, Header};

        let app = jwt_gateway(spawn_echo_upstream().await, "");
        for (uri, algorithm) in [
            ("/hs", Algorithm::HS256),
            ("/rs", Algorithm::RS256),
            ("/es", Algorithm::ES256),
        ] {
            let valid = sign(algorithm, valid_claims());
            let parts: Vec<&str> = valid.split('.').collect();
            let swapped = format!(
                "{}.{}.{}",
                parts[0],
                base64url(br#"{"exp":9999999999,"admin":true}"#),
                parts[2]
            );
            let cut = format!("{}.{}.", parts[0], parts[1]);
            for token in [swapped, cut] {
                assert_eq!(
                    bearer_status(&app, uri, &token).await,
                    StatusCode::UNAUTHORIZED,
                    "{uri} {token}"
                );
            }
        }
        let other_key = jsonwebtoken::encode(
            &Header::new(Algorithm::HS256),
            &valid_claims(),
            &EncodingKey::from_secret(b"another-test-only-key-of-32-byte").unwrap(),
        )
        .unwrap();
        assert_eq!(
            bearer_status(&app, "/hs", &other_key).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn test_jwt_refusal_names_its_reason_only_in_the_log() {
        use jsonwebtoken::Algorithm;

        captured_logs();
        let app = jwt_gateway(
            spawn_echo_upstream().await,
            r#", "issuer": "https://issuer.example""#,
        );
        let audience_app = jwt_gateway(spawn_echo_upstream().await, r#", "audience": "users-api""#);
        let now = unix_now();
        let claims = |extra: serde_json::Value| {
            let mut claims =
                serde_json::json!({ "exp": now + 600, "iss": "https://issuer.example" });
            claims
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            claims
        };
        let valid = sign(Algorithm::RS256, claims(serde_json::json!({})));
        let payload = valid.split('.').nth(1).unwrap().to_string();
        let none = format!("{}.{payload}.", base64url(br#"{"alg":"none","typ":"JWT"}"#));
        let bearer = |token: &str| format!("Bearer {token}");
        let cases: Vec<(&Router, Vec<String>, &str, &str)> = vec![
            (&app, vec![], "Bearer", "missing"),
            (&app, vec!["Basic abc".into()], "Bearer", "missing"),
            (&app, vec!["Bearer".into()], "Bearer", "missing"),
            (&app, vec!["Bearer ".into()], "Bearer", "missing"),
            (
                &app,
                vec![bearer(&valid), bearer(&valid)],
                "Bearer",
                "missing",
            ),
            (
                &app,
                vec!["Bearer abc".into()],
                "Bearer error=\"invalid_token\"",
                "malformed",
            ),
            (
                &app,
                vec![bearer(&none)],
                "Bearer error=\"invalid_token\"",
                "malformed",
            ),
            (
                &app,
                vec![bearer(&sign(
                    Algorithm::RS256,
                    claims(serde_json::json!({ "exp": now - 120 })),
                ))],
                "Bearer error=\"invalid_token\"",
                "expired",
            ),
            (
                &app,
                vec![bearer(&sign(
                    Algorithm::RS256,
                    claims(serde_json::json!({ "nbf": now + 120 })),
                ))],
                "Bearer error=\"invalid_token\"",
                "not_yet_valid",
            ),
            (
                &app,
                vec![bearer(&sign(
                    Algorithm::RS256,
                    claims(serde_json::json!({ "iss": "https://other.example" })),
                ))],
                "Bearer error=\"invalid_token\"",
                "issuer",
            ),
            (
                &audience_app,
                vec![bearer(&sign(
                    Algorithm::RS256,
                    serde_json::json!({ "exp": now + 600, "aud": "other" }),
                ))],
                "Bearer error=\"invalid_token\"",
                "audience",
            ),
            (
                &app,
                vec![bearer(&sign(
                    Algorithm::RS256,
                    serde_json::json!({ "iss": "https://issuer.example" }),
                ))],
                "Bearer error=\"invalid_token\"",
                "claims",
            ),
            (
                &app,
                vec![bearer(&sign(
                    Algorithm::HS256,
                    claims(serde_json::json!({})),
                ))],
                "Bearer error=\"invalid_token\"",
                "algorithm",
            ),
            (
                &app,
                vec![format!(
                    "Bearer {}.{payload}.{}",
                    valid.split('.').next().unwrap(),
                    base64url(b"forged")
                )],
                "Bearer error=\"invalid_token\"",
                "signature",
            ),
        ];
        for (index, (app, values, challenge, failure)) in cases.into_iter().enumerate() {
            let request_id = format!("jwt-refused-{index}");
            let values: Vec<&str> = values.iter().map(String::as_str).collect();
            let request = with_authorization("/rs", &values, &request_id);
            let (status, headers, body) = send(app.clone(), request).await;

            assert_eq!(status, StatusCode::UNAUTHORIZED, "{failure}");
            assert!(body.is_empty(), "{failure}");
            assert_eq!(request_ids(&headers), [request_id.as_str()]);
            assert_eq!(headers.get_all(header::WWW_AUTHENTICATE).iter().count(), 1);
            assert_eq!(
                headers.get(header::WWW_AUTHENTICATE).unwrap(),
                challenge,
                "{failure}"
            );
            assert_one_warning(
                &request_id,
                &[
                    r#""http.status_code":401"#,
                    r#""gateway.auth_status":"failed""#,
                    &format!(r#""gateway.auth_failure":"{failure}""#),
                ],
            );
            let line = &captured_logs().lines_for(&request_id)[0];
            for value in values {
                for part in value
                    .split(['.', ' '])
                    .filter(|part| part.len() > "Bearer".len())
                {
                    assert!(!line.contains(part), "{part} is in {line}");
                }
                assert!(!line.contains("abc"), "{line}");
            }
            assert!(!line.contains("eyJ"), "{line}");
        }
    }

    const CORS_ANSWER: &str = "HTTP/1.1 200 OK\r\naccess-control-allow-origin: *\r\naccess-control-allow-credentials: true\r\naccess-control-max-age: 1\r\nvary: accept-encoding\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
    const APP: &str = "https://app.example";

    fn cors_gateway(mock: &Mock) -> Router {
        let cors = r#""cors": { "allow_origins": ["https://app.example"], "allow_methods": ["GET", "POST"],
                      "allow_headers": ["authorization", "content-type"], "expose_headers": ["x-total"],
                      "allow_credentials": true, "max_age_s": 600 }"#;
        gateway_with(&format!(
            r#"{{ "base": "{url}", "path": "/cors", "methods": ["GET"],
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }},
                  "rate_limit": {{ "requests": 1, "per_seconds": 3600 }}, {cors} }},
               {{ "base": "http://127.0.0.1:1", "path": "/cors-dead", {cors} }},
               {{ "base": "{url}", "path": "/plain-cors",
                  "cors": {{ "allow_origins": ["https://app.example"], "allow_methods": ["GET"] }} }},
               {{ "base": "{url}", "path": "/any",
                  "cors": {{ "allow_origins": ["*"], "allow_methods": ["GET"] }} }},
               {{ "base": "{url}", "path": "/none" }}"#,
            url = mock.url()
        ))
    }

    fn cors_request(
        method: &str,
        uri: &str,
        peer: &str,
        headers: &[(&str, &str)],
    ) -> Request<Body> {
        let mut request = from_peer(method, uri, peer);
        for (name, value) in headers {
            request.headers_mut().append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        request
    }

    fn header_values(headers: &HeaderMap, name: &str) -> Vec<String> {
        headers
            .get_all(name)
            .iter()
            .map(|value| value.to_str().unwrap().to_string())
            .collect()
    }

    fn varies_on_origin(headers: &HeaderMap) -> bool {
        header_values(headers, "vary")
            .iter()
            .any(|value| value.split(',').any(|part| part.trim() == "origin"))
    }

    #[tokio::test]
    async fn test_cors_preflight_is_answered_by_the_gateway_before_every_check() {
        let mock = spawn_mock_answering(ANSWERING, CORS_ANSWER).await;
        let app = cors_gateway(&mock);
        let preflight = |origin: &str| {
            cors_request(
                "OPTIONS",
                "/cors",
                "192.0.2.1",
                &[
                    ("origin", origin),
                    ("access-control-request-method", "POST"),
                ],
            )
        };

        for _ in 0..3 {
            let (status, headers, body) = send(app.clone(), preflight(APP)).await;
            assert_eq!(status, StatusCode::OK);
            assert!(body.is_empty());
            assert_eq!(request_ids(&headers).len(), 1);
            assert_eq!(
                header_values(&headers, "access-control-allow-origin"),
                [APP]
            );
            assert_eq!(
                header_values(&headers, "access-control-allow-methods"),
                ["GET,POST"]
            );
            assert_eq!(
                header_values(&headers, "access-control-allow-headers"),
                ["authorization,content-type"]
            );
            assert_eq!(header_values(&headers, "access-control-max-age"), ["600"]);
            assert_eq!(
                header_values(&headers, "access-control-allow-credentials"),
                ["true"]
            );
            assert!(varies_on_origin(&headers), "{headers:?}");
        }
        for origin in [
            "https://evil.example",
            "https://app.example.evil.example",
            "http://app.example",
        ] {
            let (status, headers, _) = send(app.clone(), preflight(origin)).await;
            assert_eq!(status, StatusCode::OK, "{origin}");
            assert!(
                !headers.contains_key("access-control-allow-origin"),
                "{origin}"
            );
        }
        let (status, _, _) = send(
            app.clone(),
            cors_request("OPTIONS", "/cors", "192.0.2.1", &[]),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(mock.hits(), 0);

        let (status, _, _) = send(
            app.clone(),
            cors_request(
                "GET",
                "/cors",
                "192.0.2.1",
                &[("origin", APP), ("x-key", "open")],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(mock.hits(), 1);

        let missing = cors_request("OPTIONS", "/nowhere", "192.0.2.1", &[("origin", APP)]);
        let (status, headers, _) = send(app, missing).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(
            !headers
                .keys()
                .any(|name| name.as_str().starts_with("access-control-"))
        );
    }

    #[tokio::test]
    async fn test_cors_headers_reach_every_answer_of_the_endpoint() {
        let mock = spawn_mock_answering(ANSWERING, CORS_ANSWER).await;
        let app = cors_gateway(&mock);
        let origin = [("origin", APP)];

        let (status, headers, _) = send(
            app.clone(),
            cors_request(
                "GET",
                "/cors",
                "192.0.2.2",
                &[("origin", APP), ("x-key", "open")],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            header_values(&headers, "access-control-allow-origin"),
            [APP]
        );
        assert_eq!(
            header_values(&headers, "access-control-expose-headers"),
            ["x-total"]
        );
        assert_eq!(
            header_values(&headers, "access-control-allow-credentials"),
            ["true"]
        );
        assert!(varies_on_origin(&headers), "{headers:?}");
        assert!(
            header_values(&headers, "vary")
                .iter()
                .any(|value| value.contains("accept-encoding")),
            "{headers:?}"
        );
        assert!(!headers.contains_key("access-control-max-age"));

        let (status, headers, _) = send(
            app.clone(),
            cors_request("GET", "/cors", "192.0.2.3", &origin),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            header_values(&headers, "access-control-allow-origin"),
            [APP]
        );

        let (status, headers, _) = send(
            app.clone(),
            cors_request(
                "GET",
                "/cors",
                "192.0.2.2",
                &[("origin", APP), ("x-key", "open")],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            header_values(&headers, "access-control-allow-origin"),
            [APP]
        );
        assert!(headers.contains_key(header::RETRY_AFTER));

        let (status, headers, _) = send(
            app.clone(),
            cors_request("POST", "/cors", "192.0.2.4", &origin),
        )
        .await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(
            header_values(&headers, "access-control-allow-origin"),
            [APP]
        );
        assert!(headers.contains_key(header::ALLOW));

        let (status, headers, _) = send(
            app.clone(),
            cors_request("GET", "/cors-dead", "192.0.2.5", &origin),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(
            header_values(&headers, "access-control-allow-origin"),
            [APP]
        );

        let hits = mock.hits();
        let (status, headers, _) = send(
            app.clone(),
            cors_request(
                "GET",
                "/plain-cors",
                "192.0.2.6",
                &[("origin", "https://evil.example")],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(mock.hits(), hits + 1);
        assert!(!headers.contains_key("access-control-allow-origin"));
        let (status, headers, _) =
            send(app, cors_request("GET", "/plain-cors", "192.0.2.6", &[])).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!headers.contains_key("access-control-allow-origin"));
    }

    #[tokio::test]
    async fn test_upstream_cors_headers_are_replaced_by_the_gateway() {
        let mock = spawn_mock_answering(ANSWERING, CORS_ANSWER).await;
        let app = cors_gateway(&mock);

        let (_, headers, _) = send(
            app.clone(),
            cors_request(
                "GET",
                "/plain-cors",
                "192.0.2.7",
                &[("origin", "https://evil.example")],
            ),
        )
        .await;
        assert!(
            !headers.contains_key("access-control-allow-origin"),
            "{headers:?}"
        );
        assert!(
            !headers.contains_key("access-control-allow-credentials"),
            "{headers:?}"
        );
        assert!(
            !headers.contains_key("access-control-max-age"),
            "{headers:?}"
        );

        let (_, headers, _) = send(
            app.clone(),
            cors_request("GET", "/plain-cors", "192.0.2.7", &[("origin", APP)]),
        )
        .await;
        assert_eq!(
            header_values(&headers, "access-control-allow-origin"),
            [APP]
        );
        assert!(!headers.contains_key("access-control-allow-credentials"));

        let (_, headers, _) = send(
            app,
            cors_request(
                "GET",
                "/cors",
                "192.0.2.8",
                &[("origin", "https://evil.example"), ("x-key", "open")],
            ),
        )
        .await;
        assert!(
            !headers.contains_key("access-control-allow-origin"),
            "{headers:?}"
        );
        assert_eq!(
            header_values(&headers, "access-control-allow-credentials"),
            ["true"]
        );
    }

    #[tokio::test]
    async fn test_cors_with_any_origin_answers_star() {
        let mock = spawn_mock_answering(ANSWERING, CORS_ANSWER).await;
        let app = cors_gateway(&mock);
        let origin = ("origin", "https://anything.example");

        for request in [
            cors_request(
                "OPTIONS",
                "/any",
                "192.0.2.9",
                &[origin, ("access-control-request-method", "GET")],
            ),
            cors_request("GET", "/any", "192.0.2.9", &[origin]),
        ] {
            let (status, headers, _) = send(app.clone(), request).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                header_values(&headers, "access-control-allow-origin"),
                ["*"]
            );
        }
        assert_eq!(mock.hits(), 1);
    }

    #[tokio::test]
    async fn test_endpoint_without_cors_proxies_options_and_upstream_cors_headers() {
        let mock = spawn_mock_answering(ANSWERING, CORS_ANSWER).await;
        let app = cors_gateway(&mock);

        let (status, headers, body) = send(
            app,
            cors_request("OPTIONS", "/none", "192.0.2.10", &[("origin", APP)]),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "ok");
        assert_eq!(mock.hits(), 1);
        assert_eq!(
            header_values(&headers, "access-control-allow-origin"),
            ["*"]
        );
        assert!(mock.heads.lock().unwrap()[0].starts_with("OPTIONS /none HTTP/1.1"));
    }

    async fn serve_tls_gateway(app: Router, handshake_timeout: Duration) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let Ok(acceptor) = tls::acceptor(&fixture("tls-cert.pem"), &fixture("tls-key.pem")) else {
            panic!("the TLS fixtures must load");
        };
        tokio::spawn(async move {
            axum::serve(
                tls::TlsListener::new(listener, acceptor, handshake_timeout),
                app.into_make_service_with_connect_info::<Peer>(),
            )
            .await
            .unwrap()
        });
        addr
    }

    fn trusting_client(builder: reqwest::ClientBuilder) -> reqwest::Client {
        let cert = std::fs::read(fixture("tls-cert.pem")).unwrap();
        builder
            .tls_certs_only([reqwest::Certificate::from_pem(&cert).unwrap()])
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn test_tls_listener_serves_http2_and_http1_to_a_trusting_client() {
        let gateway = serve_tls_gateway(
            gateway_to(spawn_echo_upstream().await),
            tls::HANDSHAKE_TIMEOUT,
        )
        .await;
        let url = format!("https://localhost:{}/healthz", gateway.port());
        let resolve = |builder: reqwest::ClientBuilder| builder.resolve("localhost", gateway);

        let response = trusting_client(resolve(upstream_client(1000)))
            .get(&url)
            .send()
            .await
            .unwrap();
        assert_eq!(response.version(), reqwest::Version::HTTP_2);
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().contains_key("x-request-id"));
        assert_eq!(response.text().await.unwrap(), "ok");

        let response = trusting_client(resolve(upstream_client(1000)).http1_only())
            .get(&url)
            .send()
            .await
            .unwrap();
        assert_eq!(response.version(), reqwest::Version::HTTP_11);
        assert_eq!(response.status(), StatusCode::OK);

        let refused = resolve(upstream_client(1000))
            .build()
            .unwrap()
            .get(&url)
            .send()
            .await;
        assert!(refused.is_err(), "{refused:?}");
    }

    #[tokio::test]
    async fn test_x_forwarded_proto_follows_the_connection() {
        let upstream = spawn_echo_upstream().await;
        let tls_gateway = serve_tls_gateway(gateway_to(upstream), tls::HANDSHAKE_TIMEOUT).await;
        let plain_gateway = serve_gateway(gateway_to(upstream)).await;
        let client = trusting_client(upstream_client(1000));

        for sent in [None, Some("http"), Some("https")] {
            let mut request = client.get(format!("https://127.0.0.1:{}/up", tls_gateway.port()));
            if let Some(sent) = sent {
                request = request.header("x-forwarded-proto", sent);
            }
            let upstream_saw = request.send().await.unwrap().text().await.unwrap();
            assert!(
                upstream_saw.contains("x-forwarded-proto: https\n"),
                "{upstream_saw}"
            );
            assert!(
                upstream_saw.contains("x-forwarded-for: 127.0.0.1\n"),
                "{upstream_saw}"
            );
            assert_eq!(upstream_saw.matches("x-forwarded-proto").count(), 1);

            let mut request = "GET /up HTTP/1.1\r\nHost: g\r\nConnection: close\r\n".to_string();
            if let Some(sent) = sent {
                request.push_str(&format!("x-forwarded-proto: {sent}\r\n"));
            }
            request.push_str("\r\n");
            let response = raw_bytes_within(plain_gateway, request.as_bytes()).await;
            assert!(response.contains("x-forwarded-proto: http\n"), "{response}");
            assert_eq!(response.matches("x-forwarded-proto").count(), 1);
        }
    }

    #[tokio::test]
    async fn test_a_stalled_handshake_is_closed_and_blocks_nobody() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let gateway = serve_tls_gateway(
            gateway_to(spawn_echo_upstream().await),
            Duration::from_millis(300),
        )
        .await;
        let client = trusting_client(upstream_client(1000));
        let url = format!("https://127.0.0.1:{}/healthz", gateway.port());

        let started = Instant::now();
        let mut stalled = tokio::net::TcpStream::connect(gateway).await.unwrap();
        let answered = tokio::time::timeout(Duration::from_secs(1), client.get(&url).send())
            .await
            .expect("a TLS request waited for the stalled handshake")
            .unwrap();
        assert_eq!(answered.status(), StatusCode::OK);
        let mut buffer = [0u8; 16];
        let read = tokio::time::timeout(Duration::from_secs(2), stalled.read(&mut buffer))
            .await
            .expect("the stalled connection was not closed");
        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
        let closed_after = started.elapsed();
        assert!(
            closed_after >= Duration::from_millis(300),
            "{closed_after:?}"
        );
        assert!(closed_after < Duration::from_secs(2), "{closed_after:?}");

        let mut plain = tokio::net::TcpStream::connect(gateway).await.unwrap();
        plain
            .write_all(b"GET / HTTP/1.1\r\nHost: g\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), plain.read_to_end(&mut response))
            .await
            .expect("the plain connection was not closed");
        assert!(!response.starts_with(b"HTTP/"), "{response:?}");

        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_every_check_behaves_the_same_over_tls() {
        let upstream = spawn_echo_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/locked",
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }} }},
               {{ "base": "http://{upstream}", "path": "/limited",
                  "rate_limit": {{ "requests": 1, "per_seconds": 3600 }} }}"#
        ));
        let gateway = serve_tls_gateway(app, tls::HANDSHAKE_TIMEOUT).await;
        let client = trusting_client(upstream_client(1000));
        let url = |path: &str| format!("https://127.0.0.1:{}{path}", gateway.port());

        let response = client.get(url("/locked")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().contains_key("x-request-id"));

        let mut statuses = Vec::new();
        for _ in 0..2 {
            statuses.push(client.get(url("/limited")).send().await.unwrap().status());
        }
        assert_eq!(statuses, [StatusCode::OK, StatusCode::TOO_MANY_REQUESTS]);

        let over = format!("/{}", "a".repeat(8192));
        let response = client.get(url(&over)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::URI_TOO_LONG);
    }

    #[tokio::test]
    async fn test_a_backslash_in_the_path_is_refused() {
        let mock = spawn_mock(ANSWERING).await;
        let gateway = serve_gateway(admin_gateway(&mock, "/", "")).await;

        for path in [
            "/api\\admin/x",
            "/api%5cadmin/x",
            "/api%5Cadmin/x",
            "/open/a\\b",
            "/open/a%5cb",
        ] {
            let response = raw_bytes_within(
                gateway,
                format!("GET {path} HTTP/1.1\r\nHost: g\r\nConnection: close\r\n\r\n").as_bytes(),
            )
            .await;
            assert!(response.starts_with("HTTP/1.1 400"), "{path}: {response}");
            assert!(response.contains("x-request-id: "), "{path}: {response}");
        }
        assert_eq!(mock.hits(), 0, "{:?}", mock.heads.lock().unwrap());
    }

    fn escaped_gateway(mock: &Mock) -> Router {
        gateway_with(&format!(
            r#"{{ "base": "{url}", "path": "/api" }},
               {{ "base": "{url}", "path": "/api/v1:admin",
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }} }},
               {{ "base": "{url}", "path": "/api/a%2Ab",
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }} }},
               {{ "base": "{url}", "path": "/api/caf%C3%A9",
                  "auth": {{ "header_name": "x-key", "expected_value": "open" }} }}"#,
            url = mock.url()
        ))
    }

    #[tokio::test]
    async fn test_every_spelling_of_a_guarded_path_needs_its_auth() {
        let mock = spawn_mock(ANSWERING).await;
        let app = escaped_gateway(&mock);
        let spellings = [
            "/api/v1:admin/x",
            "/api/v1%3Aadmin/x",
            "/api/v1%3aadmin/x",
            "/api/%76%31%3a%61dmin/x",
            "/api/v1:admin;p=1/x",
            "/api//v1%3Aadmin//x",
            "/api/v1:admin%2fx",
            "/api/a*b/x",
            "/api/a%2ab/x",
            "/api/a%2Ab/x",
            "/api/%61%2a%62",
            "/api/caf%c3%a9/x",
            "/api/caf%C3%A9/x",
            "/api/caf%C3%a9",
            "/api/%63af%c3%a9;x/y",
        ];
        for uri in spellings {
            let (status, _, _) = send(app.clone(), with_method("GET", uri)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        }
        assert_eq!(mock.hits(), 0);

        for uri in spellings {
            let (status, _, _) = send(app.clone(), with_key(uri, &[b"open"])).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert!(
                last_head(&mock).starts_with(&format!("GET {uri} HTTP/1.1\r\n")),
                "{uri}: {}",
                last_head(&mock)
            );
        }

        for uri in [
            "/api/v1:adminx",
            "/api/a%2Abc",
            "/api/%2561dmin",
            "/api/caf",
        ] {
            let (status, _, _) = send(app.clone(), with_method("GET", uri)).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
        }
    }

    #[tokio::test]
    async fn test_raw_non_ascii_bytes_match_their_escaped_endpoint() {
        let mock = spawn_mock(ANSWERING).await;
        let gateway = serve_gateway(escaped_gateway(&mock)).await;
        let request = |key: &str| {
            let mut request = b"GET /api/caf\xc3\xa9/x HTTP/1.1\r\nHost: g\r\n".to_vec();
            request.extend_from_slice(key.as_bytes());
            request.extend_from_slice(b"Connection: close\r\n\r\n");
            request
        };

        let response = raw_bytes_within(gateway, &request("")).await;
        assert!(response.starts_with("HTTP/1.1 401"), "{response}");
        assert_eq!(mock.hits(), 0);

        let response = raw_bytes_within(gateway, &request("x-key: open\r\n")).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(
            last_head(&mock).starts_with("GET /api/caf%C3%A9/x HTTP/1.1\r\n"),
            "{}",
            last_head(&mock)
        );
    }

    #[tokio::test]
    async fn test_a_stripped_path_cannot_change_the_upstream_address() {
        let chosen = spawn_mock(ANSWERING).await;
        let other = spawn_mock(ANSWERING).await;
        let attacks = [
            format!("@{}/pwn", other.addr),
            format!("@{}", other.addr),
            format!("user@{}/pwn", other.addr),
            format!("/{}/x", other.addr),
            format!("%40{}/x", other.addr),
        ];
        for base in [
            chosen.url(),
            format!("{}/", chosen.url()),
            format!("{}/base", chosen.url()),
        ] {
            for endpoint_path in ["/s/", "/"] {
                let app = gateway_with(&format!(
                    r#"{{ "base": "{base}", "path": "{endpoint_path}", "strip_prefix": true }}"#
                ));
                for attack in &attacks {
                    let uri = format!("{endpoint_path}{attack}");
                    let (status, _, _) = send(app.clone(), with_method("GET", &uri)).await;
                    assert_eq!(status, StatusCode::OK, "{base} {uri}");
                    let head = last_head(&chosen);
                    let target = head.lines().next().unwrap_or_default().to_string();
                    assert!(target.starts_with("GET /"), "{base} {uri}: {head}");
                }
                let (status, _, _) = send(
                    app.clone(),
                    with_method("GET", &format!("{endpoint_path}\\{}/x", other.addr)),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{base} {endpoint_path}");
            }
        }
        assert_eq!(other.hits(), 0);
    }

    #[test]
    fn test_upstream_url_joins_a_stripped_path_with_a_slash() {
        let config = parse_config_from_str(
            r#"{ "endpoints": [{ "base": "http://up", "path": "/s/", "strip_prefix": true }] }"#,
        )
        .unwrap();
        let endpoint = &config.endpoints[0];

        assert_eq!(
            upstream_url("http://up", endpoint, "/s/@evil:1/pwn", "").as_deref(),
            Some("http://up/@evil:1/pwn")
        );
        assert_eq!(
            upstream_url("http://up/api", endpoint, "/s/x", "q=1").as_deref(),
            Some("http://up/api/x?q=1")
        );
        assert_eq!(
            upstream_url("http://up/api", endpoint, "/s/", "").as_deref(),
            Some("http://up/api")
        );
        assert_eq!(upstream_url("http://[::1", endpoint, "/s/x", ""), None);
    }

    #[tokio::test]
    async fn test_paths_below_the_health_routes_are_not_health_routes() {
        let app = app_router(parse_config_from_str(r#"{ "endpoints": [] }"#).unwrap()).unwrap();
        for uri in ["/healthz/", "/healthz/x", "/readyz/"] {
            let (status, _, _) = send(app.clone(), with_method("GET", uri)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }

        let (upstream, hits) = spawn_counting_upstream().await;
        let app = gateway_with(&format!(
            r#"{{ "base": "http://{upstream}", "path": "/" }}"#
        ));
        for uri in ["/healthz/", "/healthz/x"] {
            let (status, _, body) = send(app.clone(), with_method("GET", uri)).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(body, "upstream saw GET");
        }
        assert_eq!(hits.load(Ordering::Relaxed), 2);
    }
}
