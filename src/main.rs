mod parser;

use axum::body::Body;
use axum::{
    Router,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::Response,
};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use parser::Config;
use std::{
    io::Write,
    net::{IpAddr, SocketAddr},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use tower::util::MapRequestLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};

static REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
const MAX_REQUEST_ID_BYTES: usize = 128;
const DEFAULT_CONFIG_PATH: &str = "./config.json";
const DEFAULT_LISTEN_ADDR: &str = "0.0.0.0:3000";
const DEFAULT_LOG_LEVEL: &str = "info";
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

struct AppState {
    config: Config,
    http_client: reqwest::Client,
}

struct Settings {
    listen_addr: String,
    config_path: String,
    log_level: tracing::Level,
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

fn resolve_settings() -> Result<Startup, String> {
    let mut listen_addr = None;
    let mut config_path = None;
    let mut log_level = None;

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
            _ => return Err(format!("unknown argument `{name}`")),
        };
        let value = inline_value.or_else(|| args.next().filter(|next| !next.starts_with("--")));
        let Some(value) = value else {
            return Err(format!("flag `{name}` needs a value"));
        };
        *setting = Some(value);
    }

    let or_variable = |flag: Option<String>, variable: &str, default: &str| {
        flag.or_else(|| {
            std::env::var_os(variable)
                .filter(|value| !value.is_empty())
                .map(|value| value.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| default.to_string())
    };

    Ok(Startup::Run(Settings {
        listen_addr: or_variable(listen_addr, "RAPIG_LISTEN_ADDR", DEFAULT_LISTEN_ADDR),
        config_path: or_variable(config_path, "RAPIG_CONFIG", DEFAULT_CONFIG_PATH),
        log_level: parse_log_level(&or_variable(
            log_level,
            "RAPIG_LOG_LEVEL",
            DEFAULT_LOG_LEVEL,
        ))?,
    }))
}

fn init_logging(level: tracing::Level) {
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_max_level(level)
        .init();
}

#[tokio::main]
async fn main() -> ExitCode {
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

    let config = match parser::parse_config_from_file(&settings.config_path) {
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

    let app = app_router(config);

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

    tracing::info!("Gateway listening on {}", settings.listen_addr);

    let served = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await;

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

fn app_router(config: Config) -> Router {
    let state = Arc::new(AppState {
        config,
        http_client: reqwest::Client::new(),
    });

    Router::new()
        .fallback(proxy_handler)
        .layer(PropagateRequestIdLayer::new(REQUEST_ID.clone()))
        .layer(SetRequestIdLayer::new(REQUEST_ID.clone(), MakeRequestUuid))
        .layer(MapRequestLayer::new(drop_invalid_request_id))
        .with_state(state)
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
    headers.insert("x-forwarded-proto", HeaderValue::from_static("http"));
    if let Some(host) = host {
        headers.insert("x-forwarded-host", host);
    }
}

fn upstream_url(endpoint: &parser::Endpoint, path: &str, query: &str) -> String {
    let path = if endpoint.strip_prefix {
        path.strip_prefix(&endpoint.path).unwrap_or(path)
    } else {
        path
    };

    if query.is_empty() {
        format!("{}{}", endpoint.base, path)
    } else {
        format!("{}{}?{}", endpoint.base, path, query)
    }
}

fn match_endpoint<'a>(
    endpoints: &'a [parser::Endpoint],
    path: &str,
) -> Option<&'a parser::Endpoint> {
    endpoints
        .iter()
        .filter(|e| {
            path.strip_prefix(e.path.as_str()).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with('/') || e.path.ends_with('/')
            })
        })
        .min_by_key(|e| std::cmp::Reverse(e.path.len()))
}

fn has_dot_segment(path: &str) -> bool {
    path.split(['/', '\\']).any(|segment| {
        let segment = segment.to_ascii_lowercase().replace("%2e", ".");
        segment == "." || segment == ".."
    })
}

async fn proxy_handler(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Response<Body>, StatusCode> {
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or_default().to_string();
    let method = req.method().clone();

    let trace_id = req
        .headers()
        .get(&REQUEST_ID)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default()
        .to_string();

    if has_dot_segment(&path) {
        tracing::warn!(
            "trace_id" = %trace_id,
            "http.path" = %path,
            "http.method" = %method,
            "http.status_code" = 400,
            "Request path holds a dot segment"
        );
        return Err(StatusCode::BAD_REQUEST);
    }

    let endpoint = match_endpoint(&state.config.endpoints, &path);

    let Some(endpoint) = endpoint else {
        tracing::warn!(
            "trace_id" = %trace_id,
            "http.path" = %path,
            "http.method" = %method,
            "http.status_code" = 404,
            "No routing config found for path"
        );
        return Err(StatusCode::NOT_FOUND);
    };

    if let Some(methods) = &endpoint.methods
        && !methods.iter().any(|allowed| allowed == method.as_str())
    {
        tracing::warn!(
            "trace_id" = %trace_id,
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

    if let Some(auth) = &endpoint.auth {
        let header_value = req.headers().get(&auth.header_name);
        let is_authorized = match header_value {
            Some(val) => val.to_str().unwrap_or("") == auth.expected_value,
            None => false,
        };

        if !is_authorized {
            tracing::warn!(
                "trace_id" = %trace_id,
                "http.path" = %path,
                "gateway.auth_status" = "failed",
                "gateway.auth_header" = %auth.header_name,
                "http.status_code" = 401,
                "Unauthorized access attempt"
            );
            return Err(StatusCode::UNAUTHORIZED);
        }
    }

    let max_body_bytes = state.config.max_body_bytes;
    let reject_too_large = || {
        tracing::warn!(
            "trace_id" = %trace_id,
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

    let downstream_url = upstream_url(endpoint, &path, &query);

    let request_id = req.headers().get(&REQUEST_ID).cloned();
    let client_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip().to_canonical());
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
    set_forwarded_headers(&mut headers, client_ip, forwarded_host);

    let too_large = Arc::new(AtomicBool::new(false));
    let too_large_flag = too_large.clone();
    let limited = Limited::new(req.into_body(), max_body_bytes).map_err(move |e| {
        if e.is::<LengthLimitError>() {
            too_large_flag.store(true, Ordering::Relaxed);
        }
        e
    });
    let body = reqwest::Body::wrap_stream(Body::new(limited).into_data_stream());

    let start = Instant::now();

    let mut res = state
        .http_client
        .request(method.clone(), &downstream_url)
        .headers(headers)
        .body(body)
        .send()
        .await
        .map_err(|e| {
            if too_large.load(Ordering::Relaxed) {
                return reject_too_large();
            }
            tracing::error!(
                "trace_id" = %trace_id,
                "http.path" = %path,
                "gateway.upstream_url" = %downstream_url,
                "error" = %e,
                "http.status_code" = 502,
                "Upstream request failed"
            );
            StatusCode::BAD_GATEWAY
        })?;

    let request_time = start.elapsed();
    let status_code = res.status();

    let mut response_headers = std::mem::take(res.headers_mut());
    remove_hop_by_hop_headers(&mut response_headers);
    response_headers.remove(&REQUEST_ID);

    tracing::info!(
        "trace_id" = %trace_id,
        "http.method" = %method,
        "http.path" = %path,
        "http.status_code" = status_code.as_u16(),
        "http.latency_ms" = request_time.as_millis(),
        "gateway.upstream_url" = %downstream_url
    );

    let mut response = Response::new(Body::from_stream(res.bytes_stream()));
    *response.status_mut() = status_code;
    *response.headers_mut() = response_headers;

    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_config_from_str;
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
        app_router(parse_config_from_str(&raw_config).unwrap())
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
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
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
        ] {
            assert!(has_dot_segment(path), "{path} was let through");
        }
        for path in ["/up", "/up/..x", "/up/a.b/c", "/up/.../x", "/"] {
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
            upstream_url(stripped, "/secure-users", ""),
            "http://up/users"
        );
        assert_eq!(
            upstream_url(stripped, "/secure-users/1", "a=b"),
            "http://up/users/1?a=b"
        );
        assert_eq!(upstream_url(kept, "/todos/1", ""), "http://up/todos/1");
    }

    #[test]
    fn test_match_endpoint_uses_segments_and_longest_prefix() {
        let raw_config = r#"{ "endpoints": [
            { "base": "http://a", "path": "/api" },
            { "base": "http://b", "path": "/api/v1/users" },
            { "base": "http://c", "path": "/todos" }
        ] }"#;
        let config = parse_config_from_str(raw_config).unwrap();
        let matched = |path| match_endpoint(&config.endpoints, path).map(|e| e.base.as_str());

        assert_eq!(matched("/todos"), Some("http://c"));
        assert_eq!(matched("/todos/1"), Some("http://c"));
        assert_eq!(matched("/todos-anything"), None);
        assert_eq!(matched("/api/v1"), Some("http://a"));
        assert_eq!(matched("/api/v1/users/7"), Some("http://b"));
        assert_eq!(matched("/api/v1/users-x"), Some("http://a"));
    }

    #[tokio::test]
    async fn test_not_found_endpoint() {
        let raw_config = r#"{ "endpoints": [] }"#;
        let config = parse_config_from_str(raw_config).unwrap();
        let app = app_router(config);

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
        app_router(parse_config_from_str(&raw_config).unwrap())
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
        let gateway_app = app_router(parse_config_from_str(&raw_config).unwrap());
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
        let app = app_router(parse_config_from_str(raw_config).unwrap());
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
}
