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
