use super::*;

fn observed(raw_config: &str) -> (Router, Router) {
    gateway_routers(parse_config_from_str(raw_config).unwrap()).unwrap()
}

fn observed_with(endpoints: &str) -> (Router, Router) {
    observed(&format!(r#"{{ "endpoints": [{endpoints}] }}"#))
}

fn get_request(uri: &str) -> Request<Body> {
    with_method("GET", uri)
}

async fn scrape(metrics: &Router) -> String {
    let (status, headers, body) = send(metrics.clone(), get_request("/metrics")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/plain; version=0.0.4");
    body
}

fn value(body: &str, series: &str) -> Option<String> {
    body.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '))
        .map(str::to_string)
}

fn series<'a>(body: &'a str, family: &str) -> Vec<&'a str> {
    body.lines()
        .filter(|line| {
            line.strip_prefix(family)
                .is_some_and(|rest| rest.starts_with('{') || rest.starts_with(' '))
        })
        .collect()
}

fn requests_total(endpoint: &str, status: u16) -> String {
    format!(r#"rapig_http_requests_total{{endpoint="{endpoint}",status="{status}"}}"#)
}

fn duration(endpoint: &str, class: &str, suffix: &str, le: Option<&str>) -> String {
    let le = le.map_or(String::new(), |le| format!(r#",le="{le}""#));
    format!(
        r#"rapig_http_request_duration_seconds_{suffix}{{endpoint="{endpoint}",status_class="{class}"{le}}}"#
    )
}

async fn spawn_status_upstream() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().fallback(|uri: axum::http::Uri| async move {
        let code = uri
            .query()
            .and_then(|query| query.strip_prefix("status="))
            .and_then(|code| code.parse().ok())
            .unwrap_or(200);
        StatusCode::from_u16(code).unwrap()
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

#[tokio::test]
async fn test_metrics_address_skips_every_check_and_proxies_nothing() {
    captured_logs();
    let (upstream, hits) = spawn_counting_upstream().await;
    let (_, metrics) = observed(&format!(
        r#"{{ "max_concurrent_requests": 1, "endpoints": [
            {{ "base": "http://{upstream}", "path": "/",
               "auth": {{ "header_name": "x-key", "expected_value": "open" }},
               "cors": {{ "allow_origins": ["*"], "allow_methods": ["GET"] }},
               "rate_limit": {{ "requests": 1, "per_seconds": 60 }},
               "max_concurrent_requests": 1 }}
        ] }}"#
    ));

    for index in 0..3 {
        let request_id = format!("metrics-scrape-{index}");
        let mut request = get_with_id("/metrics", &request_id);
        request.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://app.example"),
        );
        let (status, headers, _) = send(metrics.clone(), request).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "text/plain; version=0.0.4");
        assert_eq!(request_ids(&headers), [request_id.as_str()]);
        assert!(
            !headers
                .keys()
                .any(|name| name.as_str().starts_with("access-control-")),
            "{headers:?}"
        );
        assert!(captured_logs().lines_for(&request_id).is_empty());
    }

    let long_query = format!("/metrics?{}", "q".repeat(9000));
    let (status, _, _) = send(metrics.clone(), get_request(&long_query)).await;
    assert_eq!(status, StatusCode::OK);
    let mut request = get_request("/metrics");
    for index in 0..20 {
        request.headers_mut().insert(
            HeaderName::from_bytes(format!("x-big-{index}").as_bytes()).unwrap(),
            HeaderValue::from_str(&"v".repeat(1000)).unwrap(),
        );
    }
    let (status, _, _) = send(metrics.clone(), request).await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = send(metrics.clone(), with_method("HEAD", "/metrics")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "");
    let (status, headers, _) = send(metrics.clone(), with_method("POST", "/metrics")).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers[header::ALLOW], "GET,HEAD");

    for uri in ["/", "/healthz", "/todos/1", "/metrics/", "/metrics/x"] {
        let (status, _, _) = send(metrics.clone(), get_request(uri)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
    assert_eq!(hits.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn test_metrics_of_an_idle_gateway_are_empty() {
    let (_, metrics) = observed(r#"{ "endpoints": [] }"#);
    assert_eq!(scrape(&metrics).await, "");
}

#[tokio::test]
async fn test_requests_are_counted_by_endpoint_and_status() {
    let echo = spawn_echo_upstream().await;
    let unavailable = spawn_raw_upstream(
        "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await;
    let (app, metrics) = observed_with(&format!(
        r#"{{ "base": "http://{echo}", "path": "/todos" }},
           {{ "base": "http://{echo}", "path": "/private",
              "auth": {{ "header_name": "x-key", "expected_value": "open" }} }},
           {{ "base": "http://{echo}", "path": "/read", "methods": ["GET"] }},
           {{ "base": "http://{echo}", "path": "/limited",
              "rate_limit": {{ "requests": 1, "per_seconds": 60 }} }},
           {{ "base": "http://127.0.0.1:1", "path": "/closed" }},
           {{ "base": "http://{unavailable}", "path": "/unavailable" }},
           {{ "base": "http://{echo}", "path": "/cors",
              "cors": {{ "allow_origins": ["*"], "allow_methods": ["GET"] }} }},
           {{ "base": "http://{echo}", "path": "/we\"ird" }}"#
    ));

    for uri in ["/todos/1", "/todos/1", "/nope"] {
        send(app.clone(), get_request(uri)).await;
    }
    let long_target = format!("/todos/{}", "a".repeat(8193 - "/todos/".len()));
    let (status, _, _) = send(app.clone(), get_request(&long_target)).await;
    assert_eq!(status, StatusCode::URI_TOO_LONG);
    let (status, _, _) = send(app.clone(), get_request("/a/../b")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = send(app.clone(), get_request("/private")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = send(app.clone(), with_method("POST", "/read")).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    send(app.clone(), get_request("/limited")).await;
    let (status, _, _) = send(app.clone(), get_request("/limited")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let (status, _, _) = send(app.clone(), get_request("/closed")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let (status, _, _) = send(app.clone(), get_request("/unavailable")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let mut preflight = with_method("OPTIONS", "/cors");
    preflight.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("https://app.example"),
    );
    preflight.headers_mut().insert(
        header::ACCESS_CONTROL_REQUEST_METHOD,
        HeaderValue::from_static("GET"),
    );
    let (status, _, _) = send(app.clone(), preflight).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = send(app.clone(), get_request("/we%22ird")).await;
    assert_eq!(status, StatusCode::OK);

    let body = scrape(&metrics).await;
    for (endpoint, status, count) in [
        ("/todos", 200, "2"),
        ("unmatched", 404, "1"),
        ("unmatched", 414, "1"),
        ("unmatched", 400, "1"),
        ("/private", 401, "1"),
        ("/read", 405, "1"),
        ("/limited", 200, "1"),
        ("/limited", 429, "1"),
        ("/closed", 502, "1"),
        ("/unavailable", 503, "1"),
        ("/cors", 200, "1"),
    ] {
        assert_eq!(
            value(&body, &requests_total(endpoint, status)).as_deref(),
            Some(count),
            "{endpoint} {status} in {body}"
        );
    }
    assert_eq!(
        value(
            &body,
            r#"rapig_http_requests_total{endpoint="/we\"ird",status="200"}"#
        )
        .as_deref(),
        Some("1"),
        "{body}"
    );
    assert_eq!(
        series(&body, "rapig_http_requests_total").len(),
        12,
        "{body}"
    );
}

#[tokio::test]
async fn test_series_do_not_grow_with_paths_queries_headers_or_markers() {
    let echo = spawn_echo_upstream().await;
    let (app, metrics) = observed_with(&format!(
        r#"{{ "base": "http://{echo}", "path": "/todos" }}"#
    ));

    for index in 0..100 {
        let mut request = get_request(&format!("/todos/item-{index}?page={index}"));
        request.headers_mut().insert(
            "x-trace",
            HeaderValue::from_str(&format!("value-{index}")).unwrap(),
        );
        let (status, _, _) = send(app.clone(), request).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = send(app.clone(), get_request(&format!("/other-{index}"))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let mut request = get_request("/todos/hunter7?token=hunter8");
    request.headers_mut().insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer hunter9"),
    );
    send(app.clone(), request).await;

    let body = scrape(&metrics).await;
    assert_eq!(
        series(&body, "rapig_http_requests_total"),
        [
            r#"rapig_http_requests_total{endpoint="/todos",status="200"} 101"#,
            r#"rapig_http_requests_total{endpoint="unmatched",status="404"} 100"#,
        ],
        "{body}"
    );
    for marker in ["hunter7", "hunter8", "hunter9", "item-", "page", "value-"] {
        assert!(!body.contains(marker), "{marker} is in {body}");
    }
}

#[tokio::test]
async fn test_a_retried_request_is_counted_once() {
    let echo = spawn_echo_upstream().await;
    let (app, metrics) = observed_with(&format!(
        r#"{{ "targets": ["http://127.0.0.1:1", "http://{echo}"], "path": "/a",
              "retries": {{ "per_request": 1, "budget_percent": 100 }} }}"#
    ));

    let (status, _, _) = send(app, get_request("/a")).await;
    assert_eq!(status, StatusCode::OK);

    let body = scrape(&metrics).await;
    assert_eq!(
        series(&body, "rapig_http_requests_total"),
        [r#"rapig_http_requests_total{endpoint="/a",status="200"} 1"#],
        "{body}"
    );
}

#[tokio::test]
async fn test_duration_is_observed_until_the_response_headers() {
    let slow = spawn_delayed_upstream(Duration::from_millis(300)).await;
    let (half, gate) = spawn_half_body_upstream().await;
    let (app, metrics) = observed_with(&format!(
        r#"{{ "base": "http://{slow}", "path": "/up" }},
           {{ "base": "http://{half}", "path": "/half" }}"#
    ));

    let (status, _, _) = send(app.clone(), get_request("/up")).await;
    assert_eq!(status, StatusCode::OK);
    let released = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        gate.add_permits(1);
    });
    let started = Instant::now();
    let (status, _, body) = send(app.clone(), get_request("/half")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "halfrest");
    assert!(started.elapsed() >= Duration::from_secs(1));
    released.await.unwrap();

    let body = scrape(&metrics).await;
    let bucket =
        |endpoint: &str, le: &str| value(&body, &duration(endpoint, "2xx", "bucket", Some(le)));
    assert_eq!(bucket("/up", "0.25").as_deref(), Some("0"), "{body}");
    assert_eq!(bucket("/up", "+Inf").as_deref(), Some("1"), "{body}");
    assert_eq!(
        value(&body, &duration("/up", "2xx", "count", None)).as_deref(),
        Some("1")
    );
    let sum: f64 = value(&body, &duration("/up", "2xx", "sum", None))
        .unwrap()
        .parse()
        .unwrap();
    assert!((0.3..5.0).contains(&sum), "{sum}");
    assert_eq!(bucket("/half", "0.5").as_deref(), Some("1"), "{body}");

    let bounds = [
        "0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1", "2.5", "5", "10", "30", "60",
        "+Inf",
    ];
    let lines: Vec<&str> = series(&body, "rapig_http_request_duration_seconds_bucket")
        .into_iter()
        .filter(|line| line.contains(r#"endpoint="/up""#))
        .collect();
    assert_eq!(lines.len(), 14, "{body}");
    let mut previous = 0;
    for (line, bound) in lines.iter().zip(bounds) {
        assert!(line.contains(&format!(r#"le="{bound}"}}"#)), "{line}");
        let count: u64 = line.rsplit(' ').next().unwrap().parse().unwrap();
        assert!(count >= previous, "{line}");
        previous = count;
    }
}

#[test]
fn test_status_class_is_the_first_digit_or_other() {
    for (code, class) in [
        (100, "1xx"),
        (200, "2xx"),
        (204, "2xx"),
        (302, "3xx"),
        (404, "4xx"),
        (429, "4xx"),
        (502, "5xx"),
        (600, "other"),
        (999, "other"),
    ] {
        assert_eq!(metrics::status_class(code), class, "{code}");
    }
}

#[tokio::test]
async fn test_histogram_is_labelled_by_status_class() {
    let statuses = spawn_status_upstream().await;
    let (app, metrics) = observed_with(&format!(
        r#"{{ "base": "http://{statuses}", "path": "/s" }},
           {{ "base": "http://{statuses}", "path": "/t" }}"#
    ));

    for code in 200..250 {
        let (status, _, _) = send(app.clone(), get_request(&format!("/s?status={code}"))).await;
        assert_eq!(status.as_u16(), code);
    }
    for code in [200, 204, 404, 429, 502] {
        send(app.clone(), get_request(&format!("/t?status={code}"))).await;
    }

    let body = scrape(&metrics).await;
    let counted: Vec<&str> = series(&body, "rapig_http_requests_total")
        .into_iter()
        .filter(|line| line.contains(r#"endpoint="/s""#))
        .collect();
    assert_eq!(counted.len(), 50, "{body}");
    let histogram: Vec<&str> = body
        .lines()
        .filter(|line| {
            line.starts_with("rapig_http_request_duration_seconds")
                && line.contains(r#"endpoint="/s""#)
        })
        .collect();
    assert_eq!(histogram.len(), 16, "{body}");
    assert!(
        histogram
            .iter()
            .all(|line| line.contains(r#"status_class="2xx""#)),
        "{body}"
    );
    assert_eq!(
        value(&body, &duration("/s", "2xx", "count", None)).as_deref(),
        Some("50")
    );

    for (endpoint, class) in [("/s", "2xx"), ("/t", "2xx"), ("/t", "4xx"), ("/t", "5xx")] {
        let digit = &class[..1];
        let total: u64 = series(&body, "rapig_http_requests_total")
            .into_iter()
            .filter(|line| line.contains(&format!(r#"endpoint="{endpoint}",status="{digit}"#)))
            .map(|line| line.rsplit(' ').next().unwrap().parse::<u64>().unwrap())
            .sum();
        assert_eq!(
            value(&body, &duration(endpoint, class, "count", None)),
            Some(total.to_string()),
            "{endpoint} {class} in {body}"
        );
    }
    assert_eq!(
        value(&body, &duration("/t", "2xx", "count", None)).as_deref(),
        Some("2")
    );
}

fn is_sample_line(line: &str) -> bool {
    let (name_and_labels, sample) = match line.rsplit_once(' ') {
        Some(parts) => parts,
        None => return false,
    };
    let name = match name_and_labels.split_once('{') {
        Some((name, labels)) => {
            if !labels.ends_with('}') || labels[..labels.len() - 1].contains('}') {
                return false;
            }
            name
        }
        None => name_and_labels,
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
        && !sample.is_empty()
        && sample
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b".e+-".contains(&byte))
}

fn label_names(line: &str) -> Vec<String> {
    let Some((_, labels)) = line.split_once('{') else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut rest = labels;
    while let Some((name, after)) = rest.split_once("=\"") {
        names.push(name.trim_start_matches(',').to_string());
        let mut escaped = false;
        let end = after
            .char_indices()
            .find(|(_, c)| {
                let ends = *c == '"' && !escaped;
                escaped = *c == '\\' && !escaped;
                ends
            })
            .map(|(index, _)| index)
            .unwrap();
        rest = &after[end + 1..];
    }
    names
}

#[tokio::test]
async fn test_metrics_text_is_well_formed() {
    let echo = spawn_echo_upstream().await;
    let (app, metrics) = observed_with(&format!(
        r#"{{ "base": "http://{echo}", "path": "/todos" }},
           {{ "base": "http://{echo}", "path": "/we\"ird" }},
           {{ "base": "http://127.0.0.1:1", "path": "/closed" }}"#
    ));
    send(app.clone(), get_request("/todos/1")).await;
    send(app.clone(), get_request("/we%22ird")).await;
    send(app.clone(), get_request("/nope")).await;
    send(app.clone(), get_request("/closed")).await;

    let body = scrape(&metrics).await;
    for (family, kind) in [
        ("rapig_http_requests_total", "counter"),
        ("rapig_http_request_duration_seconds", "histogram"),
        ("rapig_http_requests_in_flight", "gauge"),
        ("rapig_upstream_errors_total", "counter"),
    ] {
        let help = format!("# HELP {family} ");
        let kind = format!("# TYPE {family} {kind}");
        assert_eq!(body.matches(&help).count(), 1, "{body}");
        assert_eq!(
            body.lines().filter(|line| *line == kind).count(),
            1,
            "{body}"
        );
        let first_series = body
            .lines()
            .position(|line| !line.starts_with('#') && line.starts_with(family))
            .unwrap();
        let type_line = body.lines().position(|line| line == kind).unwrap();
        let help_line = body
            .lines()
            .position(|line| line.starts_with(&help))
            .unwrap();
        assert!(help_line < type_line && type_line < first_series, "{body}");
    }

    let mut names = std::collections::BTreeSet::new();
    for line in body.lines().filter(|line| !line.starts_with('#')) {
        names.extend(label_names(line));
        if line.contains("we") {
            assert!(line.contains(r#"endpoint="/we\"ird""#), "{line}");
            let (_, sample) = line.rsplit_once(' ').unwrap();
            let name = line.split('{').next().unwrap();
            assert!(is_sample_line(&format!("{name} {sample}")), "{line}");
        } else {
            assert!(is_sample_line(line), "{line}");
        }
    }
    assert_eq!(
        names.into_iter().collect::<Vec<_>>(),
        ["endpoint", "error", "le", "status", "status_class"]
    );
}

#[tokio::test]
async fn test_gateway_routes_and_refused_requests_are_not_counted() {
    let echo = spawn_echo_upstream().await;
    let (app, metrics) = observed_with(&format!(r#"{{ "base": "http://{echo}", "path": "/a" }}"#));

    for _ in 0..3 {
        scrape(&metrics).await;
    }
    send(metrics.clone(), get_request("/nope")).await;
    for uri in ["/healthz", "/healthz", "/readyz"] {
        let (status, _, _) = send(app.clone(), get_request(uri)).await;
        assert_eq!(status, StatusCode::OK);
    }
    let gateway = serve_gateway(app).await;
    let response = raw_request(
        gateway,
        "GET /a b HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");

    let body = scrape(&metrics).await;
    assert!(
        series(&body, "rapig_http_requests_total").is_empty(),
        "{body}"
    );
}

#[tokio::test]
async fn test_metrics_path_on_the_listen_address_is_an_ordinary_path() {
    let (app, metrics) = observed(r#"{ "endpoints": [] }"#);
    let (status, _, _) = send(app, get_request("/metrics")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        value(&scrape(&metrics).await, &requests_total("unmatched", 404)).as_deref(),
        Some("1")
    );

    let (upstream, hits) = spawn_counting_upstream().await;
    let (app, _) = observed_with(&format!(
        r#"{{ "base": "http://{upstream}", "path": "/",
              "auth": {{ "header_name": "x-key", "expected_value": "open" }} }}"#
    ));
    let (status, _, _) = send(app.clone(), get_request("/metrics")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let mut request = get_request("/metrics");
    request
        .headers_mut()
        .insert("x-key", HeaderValue::from_static("open"));
    let (status, _, body) = send(app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "upstream saw GET");
    assert_eq!(hits.load(Ordering::Relaxed), 1);

    let (app, _) = observed_with(&format!(
        r#"{{ "base": "http://{upstream}", "path": "/metrics" }}"#
    ));
    let (status, _, body) = send(app, get_request("/metrics")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "upstream saw GET");
    for kept in ["/healthz", "/readyz"] {
        let refused = parse_config_from_str(&format!(
            r#"{{ "endpoints": [{{ "base": "http://host", "path": "{kept}" }}] }}"#
        ))
        .err()
        .unwrap()
        .to_string();
        assert!(
            refused.contains("endpoints[0].path") && refused.contains("kept for the gateway"),
            "{refused}"
        );
    }
}

fn in_flight_line(endpoint: &str) -> String {
    format!(r#"rapig_http_requests_in_flight{{endpoint="{endpoint}"}}"#)
}

fn upstream_errors(endpoint: &str, error: &str) -> String {
    format!(r#"rapig_upstream_errors_total{{endpoint="{endpoint}",error="{error}"}}"#)
}

async fn wait_for_value(metrics: &Router, series: &str, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let body = scrape(metrics).await;
        if value(&body, series).as_deref() == Some(expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{series} is not {expected} in {body}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn test_in_flight_gauge_has_a_series_per_endpoint_from_the_start() {
    let (_, metrics) = observed_with(
        r#"{ "base": "http://127.0.0.1:1", "path": "/a" },
           { "base": "http://127.0.0.1:1", "path": "/b" }"#,
    );
    let body = scrape(&metrics).await;
    assert_eq!(
        series(&body, "rapig_http_requests_in_flight"),
        [
            r#"rapig_http_requests_in_flight{endpoint="/a"} 0"#,
            r#"rapig_http_requests_in_flight{endpoint="/b"} 0"#,
        ],
        "{body}"
    );
    assert!(!body.contains("unmatched"), "{body}");
}

#[tokio::test]
async fn test_in_flight_gauge_follows_requests_until_their_body_ends() {
    let upstream = spawn_gated_upstream().await;
    let (half, gate) = spawn_half_body_upstream().await;
    let (app, metrics) = observed_with(&format!(
        r#"{{ "base": "http://{}", "path": "/g" }},
           {{ "base": "http://{half}", "path": "/half" }}"#,
        upstream.addr
    ));

    let first = in_flight(&app, "/g/hold");
    let second = in_flight(&app, "/g/hold");
    upstream.wait_for_hits(2).await;
    wait_for_value(&metrics, &in_flight_line("/g"), "2").await;
    upstream.gate.add_permits(2);
    assert_eq!(first.await.unwrap().2, "released");
    assert_eq!(second.await.unwrap().2, "released");
    wait_for_value(&metrics, &in_flight_line("/g"), "0").await;

    let response = app.clone().oneshot(get_request("/half")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let first_chunk = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(first_chunk, "half");
    assert_eq!(
        value(&scrape(&metrics).await, &in_flight_line("/half")).as_deref(),
        Some("1")
    );
    gate.add_permits(1);
    let rest = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    assert_eq!(rest, "rest");
    wait_for_value(&metrics, &in_flight_line("/half"), "0").await;
}

#[tokio::test]
async fn test_in_flight_gauge_drops_when_the_client_goes_away() {
    use tokio::io::AsyncWriteExt;

    let (silent, mut closed) = spawn_silent_upstream().await;
    let (app, metrics) =
        observed_with(&format!(r#"{{ "base": "http://{silent}", "path": "/s" }}"#));
    let gateway = serve_gateway(app).await;

    let mut client = tokio::net::TcpStream::connect(gateway).await.unwrap();
    client
        .write_all(b"GET /s HTTP/1.1\r\nHost: gateway\r\n\r\n")
        .await
        .unwrap();
    wait_for_value(&metrics, &in_flight_line("/s"), "1").await;
    drop(client);
    wait_for_value(&metrics, &in_flight_line("/s"), "0").await;
    tokio::time::timeout(Duration::from_secs(2), closed.recv())
        .await
        .unwrap();
}

#[tokio::test]
async fn test_in_flight_gauge_drops_after_a_refusal() {
    let echo = spawn_echo_upstream().await;
    let (app, metrics) = observed_with(&format!(
        r#"{{ "base": "http://{echo}", "path": "/r", "methods": ["GET"],
              "rate_limit": {{ "requests": 2, "per_seconds": 60 }},
              "auth": {{ "header_name": "x-key", "expected_value": "open" }} }}"#
    ));

    for (method, expected) in [
        ("POST", StatusCode::METHOD_NOT_ALLOWED),
        ("GET", StatusCode::UNAUTHORIZED),
        ("GET", StatusCode::UNAUTHORIZED),
        ("GET", StatusCode::TOO_MANY_REQUESTS),
    ] {
        let (status, _, _) = send(app.clone(), with_method(method, "/r")).await;
        assert_eq!(status, expected);
    }
    assert_eq!(
        value(&scrape(&metrics).await, &in_flight_line("/r")).as_deref(),
        Some("0")
    );
}

#[tokio::test]
async fn test_upstream_errors_are_counted_per_attempt_and_kind() {
    let (silent, _closed) = spawn_silent_upstream().await;
    let closing = spawn_mock(CLOSING).await;
    let echo = spawn_echo_upstream().await;
    let failing = spawn_raw_upstream(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await;
    let (app, metrics) = observed(&format!(
        r#"{{ "max_body_bytes": 4, "endpoints": [
            {{ "base": "http://127.0.0.1:1", "path": "/a" }},
            {{ "base": "http://{silent}", "path": "/silent",
               "timeouts": {{ "response_ms": 100 }} }},
            {{ "base": "{}", "path": "/closing" }},
            {{ "targets": ["http://127.0.0.1:1", "http://{echo}"], "path": "/retried",
               "retries": {{ "per_request": 1, "budget_percent": 100 }} }},
            {{ "base": "http://{failing}", "path": "/failing" }},
            {{ "base": "http://{echo}", "path": "/upload" }},
            {{ "base": "http://127.0.0.1:1", "path": "/open",
               "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }} }}
        ] }}"#,
        closing.url()
    ));

    for (uri, expected) in [
        ("/a", StatusCode::BAD_GATEWAY),
        ("/silent", StatusCode::GATEWAY_TIMEOUT),
        ("/closing", StatusCode::BAD_GATEWAY),
        ("/retried", StatusCode::OK),
        ("/failing", StatusCode::INTERNAL_SERVER_ERROR),
        ("/open", StatusCode::BAD_GATEWAY),
        ("/open", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let (status, _, _) = send(app.clone(), get_request(uri)).await;
        assert_eq!(status, expected, "{uri}");
    }
    let gateway = serve_gateway(app).await;
    let response = raw_request(
        gateway,
        "POST /upload HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n10\r\naaaaaaaaaaaaaaaa\r\n0\r\n\r\n",
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 413"), "{response}");

    let body = scrape(&metrics).await;
    assert_eq!(
        series(&body, "rapig_upstream_errors_total"),
        [
            format!("{} 1", upstream_errors("/a", "connect")),
            format!("{} 1", upstream_errors("/closing", "failed")),
            format!("{} 1", upstream_errors("/open", "connect")),
            format!("{} 1", upstream_errors("/retried", "connect")),
            format!("{} 1", upstream_errors("/silent", "timeout")),
        ],
        "{body}"
    );
    for (endpoint, status) in [
        ("/a", 502),
        ("/silent", 504),
        ("/closing", 502),
        ("/retried", 200),
        ("/failing", 500),
        ("/upload", 413),
        ("/open", 503),
    ] {
        assert_eq!(
            value(&body, &requests_total(endpoint, status)).as_deref(),
            Some("1"),
            "{endpoint} {status} in {body}"
        );
    }
}
