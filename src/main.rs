mod parser;

use axum::body::Body;
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderName, HeaderValue, StatusCode},
    response::Response,
};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use parser::Config;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use tower::util::MapRequestLayer;
use tower_http::{
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    trace::TraceLayer,
};

static REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
const MAX_REQUEST_ID_BYTES: usize = 128;

struct AppState {
    config: Config,
    http_client: reqwest::Client,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_max_level(tracing::Level::INFO)
        .init();

    let config = parser::parse_config_from_file("./config.json").unwrap();

    let app = app_router(config);

    let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await.unwrap();

    tracing::info!("Gateway listening on {}", listener.local_addr().unwrap());

    axum::serve(listener, app).await.unwrap();
}

fn app_router(config: Config) -> Router {
    let state = Arc::new(AppState {
        config,
        http_client: reqwest::Client::new(),
    });

    Router::new()
        .layer(TraceLayer::new_for_http())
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

async fn proxy_handler(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Response<Body>, StatusCode> {
    // FIX: Convert the borrowed &str into an owned String immediately
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or_default().to_string();
    let method = req.method().clone();

    let trace_id = req
        .headers()
        .get(&REQUEST_ID)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default()
        .to_string();

    let endpoint = match_endpoint(&state.config.endpoints, &path);

    let Some(endpoint) = endpoint else {
        // STRUCTURED LOG: 404 Error
        tracing::warn!(
            "trace_id" = %trace_id,
            "http.path" = %path,
            "http.method" = %method,
            "http.status_code" = 404,
            "No routing config found for path"
        );
        return Err(StatusCode::NOT_FOUND);
    };

    // =======================================
    // Handling Dynamic Auth Header
    // =======================================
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

    let mut headers = req.headers().clone();
    headers.remove(axum::http::header::HOST);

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

    let res = state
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

    let mut response_builder = axum::http::Response::builder().status(status_code);
    if let Some(headers_mut) = response_builder.headers_mut() {
        for (k, v) in res.headers() {
            if k != REQUEST_ID {
                headers_mut.insert(k, v.clone());
            }
        }
    }

    tracing::info!(
        "trace_id" = %trace_id,
        "http.method" = %method,
        "http.path" = %path,
        "http.status_code" = status_code.as_u16(),
        "http.latency_ms" = request_time.as_millis(),
        "gateway.upstream_url" = %downstream_url
    );

    Ok(response_builder
        .body(Body::from_stream(res.bytes_stream()))
        .unwrap())
}

// ==========================================
// TESTS
// ==========================================
#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_config_from_str;
    use axum::http::HeaderMap;
    use std::{net::SocketAddr, sync::Mutex};
    use tower::ServiceExt;

    #[derive(Clone, Default)]
    struct LogBuffer(Arc<Mutex<Vec<u8>>>);

    impl LogBuffer {
        fn lines(&self) -> Vec<String> {
            String::from_utf8_lossy(&self.0.lock().unwrap())
                .lines()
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

    fn capture_logs() -> (LogBuffer, tracing::subscriber::DefaultGuard) {
        let buffer = LogBuffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish();
        (buffer, tracing::subscriber::set_default(subscriber))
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
                {{ "base": "http://{upstream}", "path": "/up", "port": 80 }},
                {{ "base": "http://127.0.0.1:1", "path": "/dead", "port": 80 }},
                {{ "base": "http://{upstream}", "path": "/locked", "port": 80,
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
        for value in invalid {
            let (logs, _guard) = capture_logs();

            let (status, headers, upstream_saw) =
                send(gateway_to(upstream), get_with_request_id("/up", value)).await;

            assert_eq!(status, StatusCode::OK);
            let ids = request_ids(&headers);
            assert_eq!(ids.len(), 1);
            assert!(is_uuid_v4(&ids[0]), "{value:?} was kept as {}", ids[0]);
            assert!(upstream_saw.contains(&format!("x-request-id: {}\n", ids[0])));
            let lines = logs.lines();
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains(&format!(r#""trace_id":"{}""#, ids[0])));
            assert!(!lines[0].contains("unknown"));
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

        for (request, expected) in cases {
            let (logs, _guard) = capture_logs();

            let (status, headers, _) = send(gateway_to(upstream), request).await;

            assert_eq!(status, expected);
            let ids = request_ids(&headers);
            assert_eq!(ids.len(), 1);
            assert!(is_uuid_v4(&ids[0]));
            let lines = logs.lines();
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains(&format!(r#""trace_id":"{}""#, ids[0])));
            assert!(lines[0].contains(&format!(r#""http.status_code":{}"#, expected.as_u16())));
            assert!(!lines[0].contains("unknown"));
        }

        let (logs, _guard) = capture_logs();
        let (status, headers, _) = send(
            gateway_to(upstream),
            get_with_request_id("/missing", b"abc-123"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(request_ids(&headers), ["abc-123"]);
        assert!(logs.lines()[0].contains(r#""trace_id":"abc-123""#));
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
            { "base": "http://up/users", "path": "/secure-users", "port": 80, "strip_prefix": true },
            { "base": "http://up", "path": "/todos", "port": 80 }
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
            { "base": "http://a", "path": "/api", "port": 80 },
            { "base": "http://b", "path": "/api/v1/users", "port": 80 },
            { "base": "http://c", "path": "/todos", "port": 80 }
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

    async fn post_chunked(max_body_bytes: usize, body_len: usize) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let upstream_app = Router::new().fallback(|_: axum::body::Bytes| async { "ok" });
        tokio::spawn(async move { axum::serve(upstream, upstream_app).await.unwrap() });

        let raw_config = format!(
            r#"{{ "max_body_bytes": {max_body_bytes}, "endpoints": [
                {{ "base": "http://{upstream_addr}", "path": "/up", "port": 80 }}
            ] }}"#
        );
        let gateway = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway_addr = gateway.local_addr().unwrap();
        let gateway_app = app_router(parse_config_from_str(&raw_config).unwrap());
        tokio::spawn(async move { axum::serve(gateway, gateway_app).await.unwrap() });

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
    async fn test_body_over_limit_is_rejected() {
        let raw_config = r#"{ "max_body_bytes": 8, "endpoints": [
            { "base": "http://127.0.0.1:1", "path": "/up", "port": 80 }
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
