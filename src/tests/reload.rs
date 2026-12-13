use super::*;

fn reloadable(raw_config: &str) -> (Router, Router, Arc<crate::reload::Reloader>) {
    gateway(parse_config_from_str(raw_config).unwrap(), None).unwrap()
}

fn one_route(upstream: SocketAddr, path: &str, extra: &str) -> String {
    format!(r#"{{ {extra} "endpoints": [{{ "base": "http://{upstream}", "path": "{path}" }}] }}"#)
}

fn post(uri: &str, body: &'static str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .body(Body::from(body))
        .unwrap()
}

async fn spawn_named_upstream(name: &'static str) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().fallback(move || async move { name });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

async fn read_response(stream: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;

    let mut seen = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let text = String::from_utf8_lossy(&seen).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length: ")
                        .map(str::to_string)
                })
                .and_then(|length| length.trim().parse::<usize>().ok());
            match length {
                Some(length) if body.len() >= length => return text,
                None if body.ends_with("0\r\n\r\n") => return text,
                _ => {}
            }
        }
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .expect("the response did not arrive")
            .unwrap();
        assert!(
            read > 0,
            "the connection was closed: {text}",
            text = String::from_utf8_lossy(&seen)
        );
        seen.extend_from_slice(&chunk[..read]);
    }
}

#[tokio::test]
async fn test_reload_takes_a_new_body_limit() {
    let upstream = spawn_echo_upstream().await;
    let (app, _, reloader) = reloadable(&one_route(upstream, "/up", ""));

    let (status, _, _) = send(app.clone(), post("/up", "12345678901")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        reloader.reload(&one_route(upstream, "/up", r#""max_body_bytes": 10,"#)),
        Ok(1)
    );
    let (status, _, _) = send(app.clone(), post("/up", "12345678901")).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let (status, _, _) = send(app, post("/up", "1234567890")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn test_reload_to_no_endpoint_leaves_only_the_health_routes() {
    let upstream = spawn_echo_upstream().await;
    let (app, _, reloader) = reloadable(&one_route(upstream, "/up", ""));

    assert_eq!(reloader.reload(r#"{ "endpoints": [] }"#), Ok(0));
    for path in ["/up", "/", "/other"] {
        let (status, _, _) = send(app.clone(), with_method("GET", path)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    for path in ["/healthz", "/readyz"] {
        let (status, _, body) = send(app.clone(), with_method("GET", path)).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "ok"), "{path}");
    }
}

#[tokio::test]
async fn test_failed_reload_changes_nothing() {
    let upstream = spawn_echo_upstream().await;
    let (app, _, reloader) = reloadable(&one_route(upstream, "/a", ""));
    let before = reloader.current();

    let error = reloader.reload("not json").unwrap_err();
    assert!(error.contains("line 1 column"), "{error}");
    let error = reloader
        .reload(r#"{ "endpoints": [{ "base": "http://h", "path": "b", "methods": [] }] }"#)
        .unwrap_err();
    assert!(
        error.contains("endpoints[0].path must start with `/`"),
        "{error}"
    );
    assert!(
        error.contains("endpoints[0].methods must not be empty"),
        "{error}"
    );
    let half_valid = format!(
        r#"{{ "endpoints": [{{ "base": "http://{upstream}", "path": "/new" }}, {{ "base": "http://h", "path": "z" }}] }}"#
    );
    assert!(reloader.reload(&half_valid).is_err());

    assert!(Arc::ptr_eq(&before, &reloader.current()));
    let (status, _, _) = send(app.clone(), with_method("GET", "/new")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = send(app, with_method("GET", "/a")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn test_held_request_ends_on_the_upstream_it_started_with() {
    let gated = spawn_gated_upstream().await;
    let echo = spawn_echo_upstream().await;
    let (app, _, reloader) = reloadable(&one_route(gated.addr, "/a", ""));

    let held = in_flight(&app, "/a/hold");
    gated.wait_for_hits(1).await;
    assert_eq!(reloader.reload(&one_route(echo, "/a", "")), Ok(1));
    let (status, _, body) = send(app.clone(), with_method("GET", "/a/now")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("body: "), "{body}");

    gated.gate.add_permits(1);
    let (status, _, body) = held.await.unwrap();
    assert_eq!((status, body.as_str()), (StatusCode::OK, "released"));
}

#[tokio::test]
async fn test_response_body_in_flight_ends_after_its_endpoint_is_removed() {
    let (half, gate) = spawn_half_body_upstream().await;
    let (app, _, reloader) = reloadable(&one_route(half, "/half", ""));

    let response = app.oneshot(with_method("GET", "/half")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(reloader.reload(r#"{ "endpoints": [] }"#), Ok(0));
    gate.add_permits(1);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"halfrest");
}

#[tokio::test]
async fn test_upload_in_flight_ends_after_its_endpoint_is_removed() {
    use tokio::io::AsyncWriteExt;

    let upstream = spawn_echo_upstream().await;
    let (app, metrics_app, reloader) = reloadable(&one_route(upstream, "/up", ""));
    let gateway_addr = serve_gateway(app).await;

    let mut client = tokio::net::TcpStream::connect(gateway_addr).await.unwrap();
    client
        .write_all(b"POST /up HTTP/1.1\r\nHost: gateway\r\nContent-Length: 10\r\n\r\n12345")
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (_, _, body) = send(metrics_app.clone(), with_method("GET", "/metrics")).await;
        if body.contains(r#"rapig_http_requests_in_flight{endpoint="/up"} 1"#) {
            break;
        }
        assert!(Instant::now() < deadline, "{body}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(reloader.reload(r#"{ "endpoints": [] }"#), Ok(0));
    client.write_all(b"67890").await.unwrap();

    let response = read_response(&mut client).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("body: 1234567890\n"), "{response}");
}

#[tokio::test]
async fn test_open_connection_is_answered_by_the_new_config() {
    use tokio::io::AsyncWriteExt;

    let (first, second) = (
        spawn_named_upstream("upstream A").await,
        spawn_named_upstream("upstream B").await,
    );
    let (app, _, reloader) = reloadable(&one_route(first, "/a", ""));
    let gateway_addr = serve_gateway(app).await;
    let mut client = tokio::net::TcpStream::connect(gateway_addr).await.unwrap();

    client
        .write_all(b"GET /a HTTP/1.1\r\nHost: gateway\r\n\r\n")
        .await
        .unwrap();
    let response = read_response(&mut client).await;
    assert!(response.ends_with("upstream A"), "{response}");
    assert_eq!(reloader.reload(&one_route(second, "/a", "")), Ok(1));
    client
        .write_all(b"GET /a HTTP/1.1\r\nHost: gateway\r\n\r\n")
        .await
        .unwrap();
    let response = read_response(&mut client).await;
    assert!(response.ends_with("upstream B"), "{response}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_reloads_at_once_leave_one_complete_state() {
    let upstream = spawn_echo_upstream().await;
    let first = format!(
        r#"{{ "max_body_bytes": 11, "endpoints": [
            {{ "base": "http://{upstream}", "path": "/one" }},
            {{ "base": "http://{upstream}", "path": "/two" }}
        ] }}"#
    );
    let second = format!(
        r#"{{ "max_body_bytes": 22, "endpoints": [
            {{ "base": "http://{upstream}", "path": "/three" }}
        ] }}"#
    );
    let (_, _, reloader) = reloadable(&first);

    let mut reloads = tokio::task::JoinSet::new();
    for index in 0..50 {
        let (reloader, text) = (
            reloader.clone(),
            if index % 2 == 0 {
                second.clone()
            } else {
                first.clone()
            },
        );
        reloads.spawn(async move { reloader.reload(&text) });
    }
    while let Some(outcome) = reloads.join_next().await {
        assert!(outcome.unwrap().is_ok());
    }

    let state = reloader.current();
    let paths: Vec<&str> = state
        .config
        .endpoints
        .iter()
        .map(|e| e.path.as_str())
        .collect();
    match state.config.max_body_bytes {
        11 => assert_eq!(paths, ["/one", "/two"]),
        22 => assert_eq!(paths, ["/three"]),
        other => panic!("{other}"),
    }
    assert_eq!(state.routes.len(), paths.len());
}

fn production_part(source: &str) -> &str {
    source.split("#[cfg(test)]\nmod tests").next().unwrap()
}

#[test]
fn test_reload_path_holds_no_unwrap_expect_or_panic() {
    let main = production_part(include_str!("../main.rs"));
    let (_, builder) = main.split_once("struct Current(").unwrap();
    let (builder, _) = builder.split_once("async fn health_handler").unwrap();
    let reload = include_str!("../reload.rs");
    let metrics = include_str!("../metrics.rs");
    let (_, configure) = metrics.split_once("pub fn configure").unwrap();
    let (configure, _) = configure.split_once("pub fn render").unwrap();
    for (name, code) in [
        ("main.rs builder", builder),
        ("reload.rs", reload),
        ("metrics.rs", configure),
    ] {
        for word in ["unwrap(", "expect(", "panic!", "unreachable!", "todo!"] {
            assert!(!code.contains(word), "{name} holds {word}");
        }
    }
}

#[test]
fn test_help_names_the_same_startup_settings() {
    let help = usage();
    let flags: Vec<&str> = help
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("--"))
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    assert_eq!(
        flags,
        [
            "listen-addr",
            "config",
            "log-level",
            "shutdown-timeout",
            "tls-cert",
            "tls-key",
            "metrics-addr",
            "otlp-endpoint",
            "help",
            "version"
        ]
    );
    assert!(!help.contains("reload"));
    assert!(!help.contains("SIGHUP"));
}

struct Connections {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
}

async fn spawn_connection_upstream() -> Connections {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (accepted, closed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (accepted_count, closed_count) = (accepted.clone(), closed.clone());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            accepted_count.fetch_add(1, Ordering::SeqCst);
            let closed_count = closed_count.clone();
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match stream.read(&mut chunk).await {
                        Ok(read) if read > 0 => seen.extend_from_slice(&chunk[..read]),
                        _ => break,
                    }
                    while let Some(end) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
                        seen.drain(..end + 4);
                        let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                        if stream.write_all(answer).await.is_err() {
                            break;
                        }
                    }
                }
                closed_count.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    Connections {
        addr,
        accepted,
        closed,
    }
}

async fn status_of(app: &Router, uri: &str) -> StatusCode {
    send(app.clone(), with_method("GET", uri)).await.0
}

async fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !done() {
        assert!(
            Instant::now() < deadline,
            "the condition did not hold in time"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn runtime_of(reloader: &crate::reload::Reloader, path: &str) -> Arc<Runtime> {
    let state = reloader.current();
    let index = state
        .config
        .endpoints
        .iter()
        .position(|endpoint| endpoint.path == path)
        .unwrap();
    state.routes[index].runtime.clone()
}

fn endpoint(upstream: impl std::fmt::Display, path: &str, extra: &str) -> String {
    format!(r#"{{ "base": "http://{upstream}", "path": "{path}" {extra} }}"#)
}

fn config_of(endpoints: &[String]) -> String {
    format!(r#"{{ "endpoints": [{}] }}"#, endpoints.join(", "))
}

#[tokio::test]
async fn test_reload_keeps_the_rate_limit_buckets() {
    let upstream = spawn_echo_upstream().await;
    let limited = r#", "rate_limit": { "requests": 1, "per_seconds": 60 }"#;
    let raw = config_of(&[endpoint(upstream, "/a", limited)]);
    let (app, _, reloader) = reloadable(&raw);

    assert_eq!(status_of(&app, "/a").await, StatusCode::OK);
    reloader.reload(&raw).unwrap();
    assert_eq!(status_of(&app, "/a").await, StatusCode::TOO_MANY_REQUESTS);
    let with_methods = format!(r#"{limited}, "methods": ["GET", "POST"], "strip_prefix": true"#);
    reloader
        .reload(&format!(
            r#"{{ "max_body_bytes": 100, "endpoints": [{}] }}"#,
            endpoint(upstream, "/a", &with_methods)
        ))
        .unwrap();
    assert_eq!(status_of(&app, "/a").await, StatusCode::TOO_MANY_REQUESTS);

    let changed = r#", "rate_limit": { "requests": 2, "per_seconds": 60 }"#;
    reloader
        .reload(&config_of(&[endpoint(upstream, "/a", changed)]))
        .unwrap();
    assert_eq!(status_of(&app, "/a").await, StatusCode::OK);
    assert_eq!(status_of(&app, "/a").await, StatusCode::OK);
    assert_eq!(status_of(&app, "/a").await, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn test_reload_keeps_an_open_breaker_until_its_settings_change() {
    let logs = captured_logs();
    let path = "/reload-breaker";
    let breaker = r#", "circuit_breaker": { "failures": 1, "open_ms": 60000 }"#;
    let raw = config_of(&[endpoint("127.0.0.1:1", path, breaker)]);
    let (app, _, reloader) = reloadable(&raw);

    assert_eq!(status_of(&app, path).await, StatusCode::BAD_GATEWAY);
    assert_eq!(logs.breaker_lines(path, "Circuit breaker opened").len(), 1);
    reloader.reload(&raw).unwrap();
    assert_eq!(status_of(&app, path).await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(logs.breaker_lines(path, "Circuit breaker opened").len(), 1);

    let changed = r#", "circuit_breaker": { "failures": 1, "open_ms": 50000 }"#;
    reloader
        .reload(&config_of(&[endpoint("127.0.0.1:1", path, changed)]))
        .unwrap();
    assert_eq!(status_of(&app, path).await, StatusCode::BAD_GATEWAY);
    assert_eq!(logs.breaker_lines(path, "Circuit breaker opened").len(), 2);
}

#[tokio::test]
async fn test_reload_keeps_the_slots_in_use() {
    let upstream = spawn_gated_upstream().await;
    let one = config_of(&[endpoint(
        upstream.addr,
        "/a",
        r#", "max_concurrent_requests": 1"#,
    )]);
    let (app, _, reloader) = reloadable(&one);

    let first = in_flight(&app, "/a/hold");
    upstream.wait_for_hits(1).await;
    reloader.reload(&one).unwrap();
    assert_eq!(status_of(&app, "/a").await, StatusCode::SERVICE_UNAVAILABLE);
    upstream.gate.add_permits(1);
    assert_eq!(first.await.unwrap().0, StatusCode::OK);
    assert_eq!(status_of(&app, "/a").await, StatusCode::OK);

    let held = in_flight(&app, "/a/hold");
    upstream.wait_for_hits(3).await;
    let two = config_of(&[endpoint(
        upstream.addr,
        "/a",
        r#", "max_concurrent_requests": 2"#,
    )]);
    reloader.reload(&two).unwrap();
    let more = [in_flight(&app, "/a/hold"), in_flight(&app, "/a/hold")];
    upstream.wait_for_hits(5).await;
    assert_eq!(status_of(&app, "/a").await, StatusCode::SERVICE_UNAVAILABLE);
    upstream.gate.add_permits(3);
    assert_eq!(held.await.unwrap().0, StatusCode::OK);
    for request in more {
        assert_eq!(request.await.unwrap().0, StatusCode::OK);
    }
}

#[tokio::test]
async fn test_reload_keeps_the_global_slots_while_the_global_limit_is_equal() {
    let upstream = spawn_gated_upstream().await;
    let with_limit = |limit: &str| {
        format!(
            r#"{{ {limit} "endpoints": [{}, {}] }}"#,
            endpoint(upstream.addr, "/a", ""),
            endpoint(upstream.addr, "/b", "")
        )
    };
    let one = with_limit(r#""max_concurrent_requests": 1,"#);
    let (app, _, reloader) = reloadable(&one);

    let first = in_flight(&app, "/a/hold");
    upstream.wait_for_hits(1).await;
    reloader.reload(&one).unwrap();
    assert_eq!(status_of(&app, "/b").await, StatusCode::SERVICE_UNAVAILABLE);

    reloader
        .reload(&with_limit(r#""max_concurrent_requests": 2,"#))
        .unwrap();
    let two = [in_flight(&app, "/a/hold"), in_flight(&app, "/b/hold")];
    upstream.wait_for_hits(3).await;
    assert_eq!(status_of(&app, "/b").await, StatusCode::SERVICE_UNAVAILABLE);

    reloader.reload(&with_limit("")).unwrap();
    let free: Vec<_> = (0..5).map(|_| in_flight(&app, "/b/hold")).collect();
    upstream.wait_for_hits(8).await;
    upstream.gate.add_permits(8);
    assert_eq!(first.await.unwrap().0, StatusCode::OK);
    for request in two.into_iter().chain(free) {
        assert_eq!(request.await.unwrap().0, StatusCode::OK);
    }
}

#[tokio::test]
async fn test_reload_keeps_the_rotation_and_a_new_order_starts_it_again() {
    let (first, second) = (
        spawn_named_upstream("upstream A").await,
        spawn_named_upstream("upstream B").await,
    );
    let targets = |a: SocketAddr, b: SocketAddr| {
        format!(
            r#"{{ "endpoints": [{{ "targets": ["http://{a}", "http://{b}"], "path": "/t" }}] }}"#
        )
    };
    let (app, _, reloader) = reloadable(&targets(first, second));

    assert_eq!(
        send(app.clone(), with_method("GET", "/t")).await.2,
        "upstream A"
    );
    reloader.reload(&targets(first, second)).unwrap();
    assert_eq!(
        send(app.clone(), with_method("GET", "/t")).await.2,
        "upstream B"
    );
    reloader.reload(&targets(second, first)).unwrap();
    assert_eq!(
        send(app.clone(), with_method("GET", "/t")).await.2,
        "upstream B"
    );
    assert_eq!(send(app, with_method("GET", "/t")).await.2, "upstream A");
}

#[tokio::test]
async fn test_reload_keeps_the_upstream_connections() {
    let upstream = spawn_connection_upstream().await;
    let raw = config_of(&[endpoint(upstream.addr, "/c", "")]);
    let (app, _, reloader) = reloadable(&raw);

    assert_eq!(status_of(&app, "/c").await, StatusCode::OK);
    reloader.reload(&raw).unwrap();
    assert_eq!(status_of(&app, "/c").await, StatusCode::OK);
    assert_eq!(upstream.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(upstream.closed.load(Ordering::SeqCst), 0);

    let changed = config_of(&[endpoint(
        upstream.addr,
        "/c",
        r#", "timeouts": { "connect_ms": 4000 }"#,
    )]);
    reloader.reload(&changed).unwrap();
    let reloaded = Instant::now();
    let closed = upstream.closed.clone();
    wait_until(Duration::from_secs(2), || {
        closed.load(Ordering::SeqCst) == 1
    })
    .await;
    assert!(reloaded.elapsed() < Duration::from_secs(2));
    assert_eq!(status_of(&app, "/c").await, StatusCode::OK);
    assert_eq!(upstream.accepted.load(Ordering::SeqCst), 2);
}

fn upstream_errors(body: &str, path: &str) -> u64 {
    body.lines()
        .filter(|line| {
            line.starts_with(&format!(
                r#"rapig_upstream_errors_total{{endpoint="{path}","#
            ))
        })
        .filter_map(|line| line.rsplit(' ').next()?.parse::<u64>().ok())
        .sum()
}

#[tokio::test]
async fn test_reload_keeps_an_empty_retry_budget() {
    let retried = r#""retries": { "per_request": 1, "budget_percent": 1 }"#;
    let raw = format!(
        r#"{{ "endpoints": [{{ "targets": ["http://127.0.0.1:1", "http://127.0.0.1:2"], "path": "/r", {retried} }}] }}"#
    );
    let (app, metrics_app, reloader) = reloadable(&raw);
    let errors = || async {
        let (_, _, body) = send(metrics_app.clone(), with_method("GET", "/metrics")).await;
        upstream_errors(&body, "/r")
    };

    let mut attempts = 0;
    for _ in 0..20 {
        assert_eq!(status_of(&app, "/r").await, StatusCode::BAD_GATEWAY);
        let now = errors().await;
        let made = now - attempts;
        attempts = now;
        if made == 1 {
            break;
        }
        assert_eq!(made, 2);
    }
    assert!(attempts > 2, "{attempts}");
    reloader.reload(&raw).unwrap();
    assert_eq!(status_of(&app, "/r").await, StatusCode::BAD_GATEWAY);
    assert_eq!(errors().await, attempts + 1);

    reloader
        .reload(&raw.replace(r#""per_request": 1"#, r#""per_request": 2"#))
        .unwrap();
    assert_eq!(status_of(&app, "/r").await, StatusCode::BAD_GATEWAY);
    assert_eq!(errors().await, attempts + 1 + 3);
}

#[tokio::test]
async fn test_runtime_state_is_kept_by_the_one_rule() {
    let upstream = spawn_echo_upstream().await;
    let full = r#", "timeouts": { "connect_ms": 900 }, "max_concurrent_requests": 3,
        "rate_limit": { "requests": 5, "per_seconds": 9 },
        "circuit_breaker": { "failures": 2, "open_ms": 800 },
        "retries": { "per_request": 1, "budget_percent": 20 }"#;
    let raw = config_of(&[endpoint(upstream, "/a", full), endpoint(upstream, "/b", "")]);
    let (_, _, reloader) = reloadable(&raw);
    let (a, b) = (runtime_of(&reloader, "/a"), runtime_of(&reloader, "/b"));

    let reordered = format!(
        r#"{{ "max_body_bytes": 5, "endpoints": [{}, {}] }}"#,
        format_args!(r#"{{ "targets": ["http://{upstream}"], "path": "/b", "methods": ["GET"] }}"#),
        endpoint(
            upstream,
            "/a",
            &format!(
                r#"{full}, "strip_prefix": true, "auth": {{ "header_name": "x-key", "expected_value": "k" }},
                "cors": {{ "allow_origins": ["*"], "allow_methods": ["GET"] }}"#
            )
        )
    );
    reloader.reload(&reordered).unwrap();
    assert!(Arc::ptr_eq(&a, &runtime_of(&reloader, "/a")));
    assert!(Arc::ptr_eq(&b, &runtime_of(&reloader, "/b")));

    for changed in [
        full.replace("900", "901"),
        full.replace(
            r#""max_concurrent_requests": 3"#,
            r#""max_concurrent_requests": 4"#,
        ),
        full.replace(r#""requests": 5"#, r#""requests": 6"#),
        full.replace(r#""failures": 2"#, r#""failures": 3"#),
        full.replace(r#""budget_percent": 20"#, r#""budget_percent": 21"#),
        full.replace(
            r#""retries": { "per_request": 1, "budget_percent": 20 }"#,
            r#""retries": null"#,
        ),
    ] {
        reloader.reload(&raw).unwrap();
        let kept = runtime_of(&reloader, "/a");
        reloader
            .reload(&config_of(&[
                endpoint(upstream, "/a", &changed),
                endpoint(upstream, "/b", ""),
            ]))
            .unwrap();
        assert!(
            !Arc::ptr_eq(&kept, &runtime_of(&reloader, "/a")),
            "{changed}"
        );
        assert!(Arc::ptr_eq(&b, &runtime_of(&reloader, "/b")), "{changed}");
    }
    reloader
        .reload(&config_of(&[
            endpoint("127.0.0.1:9", "/a", full),
            endpoint(upstream, "/b", ""),
        ]))
        .unwrap();
    let moved = runtime_of(&reloader, "/a");
    reloader
        .reload(&config_of(&[endpoint(upstream, "/b", "")]))
        .unwrap();
    reloader
        .reload(&config_of(&[
            endpoint("127.0.0.1:9", "/a", full),
            endpoint(upstream, "/b", ""),
        ]))
        .unwrap();
    assert!(!Arc::ptr_eq(&moved, &runtime_of(&reloader, "/a")));
    assert!(Arc::ptr_eq(&b, &runtime_of(&reloader, "/b")));
}

#[tokio::test]
async fn test_removed_and_added_again_starts_fresh() {
    let upstream = spawn_echo_upstream().await;
    let limited = endpoint(
        upstream,
        "/a",
        r#", "rate_limit": { "requests": 1, "per_seconds": 60 }"#,
    );
    let raw = config_of(&[limited]);
    let (app, _, reloader) = reloadable(&raw);

    assert_eq!(status_of(&app, "/a").await, StatusCode::OK);
    assert_eq!(status_of(&app, "/a").await, StatusCode::TOO_MANY_REQUESTS);
    reloader.reload(r#"{ "endpoints": [] }"#).unwrap();
    reloader.reload(&raw).unwrap();
    assert_eq!(status_of(&app, "/a").await, StatusCode::OK);
}

async fn scrape(metrics_app: &Router) -> String {
    send(metrics_app.clone(), with_method("GET", "/metrics"))
        .await
        .2
}

fn endpoint_labels(body: &str) -> Vec<String> {
    let mut labels: Vec<String> = body
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once(r#"endpoint=""#))
        .filter_map(|(_, rest)| rest.split_once('"'))
        .map(|(label, _)| label.to_string())
        .collect();
    labels.sort();
    labels.dedup();
    labels
}

#[tokio::test]
async fn test_reload_keeps_the_series_of_kept_paths() {
    let upstream = spawn_echo_upstream().await;
    let raw = config_of(&[endpoint(upstream, "/a", "")]);
    let (app, metrics_app, reloader) = reloadable(&raw);

    assert_eq!(status_of(&app, "/a").await, StatusCode::OK);
    assert_eq!(status_of(&app, "/a").await, StatusCode::OK);
    reloader.reload(&raw).unwrap();
    assert_eq!(status_of(&app, "/a").await, StatusCode::OK);
    let body = scrape(&metrics_app).await;
    assert!(
        body.contains(r#"rapig_http_requests_total{endpoint="/a",status="200"} 3"#),
        "{body}"
    );

    reloader
        .reload(&config_of(&[
            endpoint(upstream, "/a", ""),
            endpoint(upstream, "/b", ""),
        ]))
        .unwrap();
    let body = scrape(&metrics_app).await;
    assert!(
        body.contains(r#"rapig_http_requests_in_flight{endpoint="/b"} 0"#),
        "{body}"
    );
    assert!(
        body.contains(r#"rapig_http_requests_total{endpoint="/a",status="200"} 3"#),
        "{body}"
    );
}

#[tokio::test]
async fn test_reload_removes_the_series_of_removed_paths() {
    let upstream = spawn_echo_upstream().await;
    let old = format!(
        r#"{{ "endpoints": [{{ "targets": ["http://{upstream}", "http://127.0.0.1:1"], "path": "/old" }}, {}] }}"#,
        endpoint(upstream, "/keep", "")
    );
    let (app, metrics_app, reloader) = reloadable(&old);
    assert_eq!(status_of(&app, "/old").await, StatusCode::OK);
    assert_eq!(status_of(&app, "/old").await, StatusCode::BAD_GATEWAY);
    assert_eq!(status_of(&app, "/nowhere").await, StatusCode::NOT_FOUND);
    let body = scrape(&metrics_app).await;
    assert_eq!(endpoint_labels(&body), ["/keep", "/old", "unmatched"]);
    assert_eq!(upstream_errors(&body, "/old"), 1);
    let unmatched = r#"rapig_http_requests_total{endpoint="unmatched",status="404"} 1"#;
    assert!(body.contains(unmatched), "{body}");

    reloader
        .reload(&config_of(&[endpoint(upstream, "/keep", "")]))
        .unwrap();
    let body = scrape(&metrics_app).await;
    assert!(!body.contains(r#"endpoint="/old""#), "{body}");
    assert_eq!(endpoint_labels(&body), ["/keep", "unmatched"]);
    assert!(body.contains(unmatched), "{body}");

    reloader.reload(&old).unwrap();
    assert_eq!(status_of(&app, "/old").await, StatusCode::OK);
    let body = scrape(&metrics_app).await;
    assert!(
        body.contains(r#"rapig_http_requests_total{endpoint="/old",status="200"} 1"#),
        "{body}"
    );
    assert!(
        !body.contains(r#"rapig_http_requests_total{endpoint="/old",status="502"}"#),
        "{body}"
    );
    assert_eq!(upstream_errors(&body, "/old"), 0);
}

#[tokio::test]
async fn test_request_in_flight_for_a_removed_path_is_not_observed() {
    let gated = spawn_gated_upstream().await;
    let (silent, _closed) = spawn_silent_upstream().await;
    let raw = config_of(&[
        endpoint(gated.addr, "/old", ""),
        endpoint(silent, "/mute", r#", "timeouts": { "response_ms": 300 }"#),
    ]);
    let (app, metrics_app, reloader) = reloadable(&raw);

    let held = in_flight(&app, "/old/hold");
    let mute = in_flight(&app, "/mute");
    gated.wait_for_hits(1).await;
    reloader.reload(r#"{ "endpoints": [] }"#).unwrap();
    assert_eq!(
        endpoint_labels(&scrape(&metrics_app).await),
        Vec::<String>::new()
    );
    gated.gate.add_permits(1);
    let (status, _, body) = held.await.unwrap();
    assert_eq!((status, body.as_str()), (StatusCode::OK, "released"));
    assert_eq!(mute.await.unwrap().0, StatusCode::GATEWAY_TIMEOUT);

    let body = scrape(&metrics_app).await;
    assert!(!body.contains(r#"endpoint="/old""#), "{body}");
    assert!(!body.contains(r#"endpoint="/mute""#), "{body}");
}

#[tokio::test]
async fn test_many_reloads_leave_the_series_of_the_last_config_only() {
    let upstream = spawn_echo_upstream().await;
    let (app, metrics_app, reloader) = reloadable(r#"{ "endpoints": [] }"#);
    assert_eq!(status_of(&app, "/nowhere").await, StatusCode::NOT_FOUND);

    for index in 0..100 {
        let path = format!("/p{index}");
        reloader
            .reload(&config_of(&[endpoint(upstream, &path, "")]))
            .unwrap();
        assert_eq!(status_of(&app, &path).await, StatusCode::OK);
    }
    assert_eq!(
        endpoint_labels(&scrape(&metrics_app).await),
        ["/p99", "unmatched"]
    );
}

#[tokio::test]
async fn test_replaced_state_is_freed_and_reloads_start_no_task() {
    let upstream = spawn_echo_upstream().await;
    let form = |connect_ms: u32| {
        config_of(&[endpoint(
            upstream,
            "/up",
            &format!(r#", "timeouts": {{ "connect_ms": {connect_ms} }}"#),
        )])
    };
    let (app, _, reloader) = reloadable(&form(1000));
    let tasks = || {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    };
    assert_eq!(status_of(&app, "/up").await, StatusCode::OK);
    let before = tasks();

    let mut seen = vec![Arc::downgrade(&reloader.current())];
    for index in 0..200 {
        reloader.reload(&form(1000 + index % 2)).unwrap();
        seen.push(Arc::downgrade(&reloader.current()));
        assert_eq!(status_of(&app, "/up").await, StatusCode::OK);
    }
    let current = reloader.current();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let alive = seen.iter().filter(|weak| weak.strong_count() > 0).count();
        if alive == 1 && tasks() == before {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{alive} states and {} tasks are alive, {before} before",
            tasks()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(Arc::ptr_eq(&seen[200].upgrade().unwrap(), &current));
}

#[tokio::test]
async fn test_state_lives_until_the_last_request_on_it_ends() {
    let gated = spawn_gated_upstream().await;
    let (app, _, reloader) = reloadable(&config_of(&[endpoint(gated.addr, "/a", "")]));
    let old = Arc::downgrade(&reloader.current());

    let held = in_flight(&app, "/a/hold");
    gated.wait_for_hits(1).await;
    reloader.reload(r#"{ "endpoints": [] }"#).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(old.strong_count() > 0);

    gated.gate.add_permits(1);
    assert_eq!(held.await.unwrap().2, "released");
    wait_until(Duration::from_secs(2), || old.strong_count() == 0).await;
}

fn poll_attempts(readings: &str) -> String {
    let mut poll = crate::reload::Poll::new(b"A".to_vec());
    readings
        .chars()
        .map(|reading| {
            if poll.step(reading.to_string().as_bytes()) {
                reading
            } else {
                '-'
            }
        })
        .collect()
}

#[test]
fn test_poll_attempts_once_two_equal_readings_differ_from_the_last_attempt() {
    assert_eq!(poll_attempts("AA"), "--");
    assert_eq!(poll_attempts("B"), "-");
    assert_eq!(poll_attempts("BB"), "-B");
    assert_eq!(poll_attempts("BBB"), "-B-");
    assert_eq!(poll_attempts("BCC"), "--C");
    assert_eq!(poll_attempts("BA"), "--");
    assert_eq!(poll_attempts("BAB"), "---");
    assert_eq!(poll_attempts("BBBCC"), "-B--C");
    assert_eq!(poll_attempts("BCBC"), "----");
    assert_eq!(poll_attempts("BBAA"), "-B-A");

    let mut poll = crate::reload::Poll::new(b"A".to_vec());
    assert!(!poll.step(b"B"));
    poll.attempted(b"B");
    assert!(!poll.step(b"B"));
    assert!(!poll.step(b"B"));
    poll.attempted(b"C");
    assert!(!poll.step(b"B"));
    assert!(poll.step(b"B"));
}

#[test]
fn test_poll_interval_is_two_seconds() {
    assert_eq!(crate::reload::POLL_INTERVAL, Duration::from_secs(2));
}

#[test]
fn test_reading_covers_the_config_and_the_files_it_names() {
    let dir = std::env::temp_dir().join(format!("rapig-reading-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (config, secret, other) = (
        dir.join("config.json"),
        dir.join("key.txt"),
        dir.join("other.txt"),
    );
    let path = config.to_string_lossy().into_owned();
    let naming = |file: &std::path::Path| {
        format!(
            r#"{{ "endpoints": [{{ "base": "http://a", "path": "/a",
                "auth": {{ "header_name": "x-key", "expected_value_file": "{}" }} }}] }}"#,
            file.display()
        )
    };
    std::fs::write(&config, naming(&secret)).unwrap();
    std::fs::write(&secret, "first").unwrap();
    std::fs::write(&other, "first").unwrap();
    let digest = || crate::reload::read(&path).digest;

    let first = digest();
    assert_eq!(digest(), first);
    std::fs::write(&secret, "second").unwrap();
    let second = digest();
    assert_ne!(second, first);
    std::fs::remove_file(&secret).unwrap();
    let missing = digest();
    assert!(crate::reload::read(&path).config.is_err());
    assert_ne!(missing, second);
    std::fs::write(&secret, "second").unwrap();
    assert_eq!(digest(), second);

    std::fs::write(&config, naming(&other)).unwrap();
    let renamed = digest();
    std::fs::write(&secret, "third").unwrap();
    assert_eq!(digest(), renamed);
    std::fs::write(&config, "not json").unwrap();
    let broken = digest();
    std::fs::remove_file(&config).unwrap();
    assert_ne!(digest(), broken);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_watch_loads_a_changed_file_by_itself() {
    let upstream = spawn_echo_upstream().await;
    let dir = std::env::temp_dir().join(format!("rapig-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.json");
    let path = file.to_string_lossy().into_owned();
    std::fs::write(&file, config_of(&[endpoint(upstream, "/a", "")])).unwrap();
    let crate::reload::Reading { config, digest } = crate::reload::read(&path);
    let (app, _, reloader) = gateway(config.unwrap(), None).unwrap();
    let watch = tokio::spawn(crate::reload::watch(
        reloader.clone(),
        path,
        crate::reload::Hangup::install().unwrap(),
        crate::reload::Poll::new(digest),
        Duration::from_millis(20),
    ));

    std::fs::write(&file, config_of(&[endpoint(upstream, "/b", "")])).unwrap();
    let current = reloader.clone();
    wait_until(Duration::from_secs(2), move || {
        current.current().config.endpoints[0].path == "/b"
    })
    .await;
    assert_eq!(status_of(&app, "/b").await, StatusCode::OK);
    assert_eq!(status_of(&app, "/a").await, StatusCode::NOT_FOUND);

    let loaded = reloader.current();
    std::fs::write(&file, "not json").unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(Arc::ptr_eq(&loaded, &reloader.current()));
    watch.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
