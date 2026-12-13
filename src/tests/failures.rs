use super::observability::{
    in_flight_line, observed, requests_total, scrape, series, upstream_errors, value,
    wait_for_value,
};
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const OK_KEEP: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";

#[derive(Clone)]
struct Scripted {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Scripted {
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn seen(&self, request_line: &str) -> usize {
        self.requests()
            .iter()
            .filter(|line| *line == request_line)
            .count()
    }
}

async fn read_head(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> Option<String> {
    let mut chunk = [0u8; 65536];
    loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end + 4]).into_owned();
            buffer.drain(..end + 4);
            return Some(head);
        }
        match stream.read(&mut chunk).await {
            Ok(read) if read > 0 => buffer.extend_from_slice(&chunk[..read]),
            _ => return None,
        }
    }
}

async fn read_body(stream: &mut TcpStream, buffer: &mut Vec<u8>, head: &str) -> bool {
    let lower = head.to_ascii_lowercase();
    let length: Option<usize> = lower
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map(|value| value.trim().parse().unwrap());
    let chunked = lower.contains("transfer-encoding: chunked");
    let mut chunk = [0u8; 65536];
    loop {
        let complete = match length {
            Some(length) => buffer.len() >= length,
            None if chunked => buffer.windows(5).any(|window| window == b"0\r\n\r\n"),
            None => true,
        };
        if complete {
            let used = match length {
                Some(length) => length,
                None if chunked => {
                    buffer
                        .windows(5)
                        .position(|window| window == b"0\r\n\r\n")
                        .unwrap()
                        + 5
                }
                None => 0,
            };
            buffer.drain(..used);
            return true;
        }
        match stream.read(&mut chunk).await {
            Ok(read) if read > 0 => buffer.extend_from_slice(&chunk[..read]),
            _ => return false,
        }
    }
}

async fn reset(stream: TcpStream) {
    stream.set_zero_linger().unwrap();
    drop(stream);
}

async fn serve_scripted(mut stream: TcpStream, location: &'static str, script: Scripted) {
    let mut buffer = Vec::new();
    let mut served = 0;
    while let Some(head) = read_head(&mut stream, &mut buffer).await {
        let line = head.lines().next().unwrap_or_default().to_string();
        script.requests.lock().unwrap().push(line.clone());
        served += 1;
        let target = line.split_whitespace().nth(1).unwrap_or_default();
        let action = target
            .split('?')
            .next()
            .unwrap_or_default()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string();
        match action.as_str() {
            "reset-upload" => return reset(stream).await,
            "forbid-upload" => {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                    )
                    .await;
                let _ = stream.shutdown().await;
                let mut chunk = [0u8; 65536];
                let _ = tokio::time::timeout(Duration::from_secs(2), async {
                    while matches!(stream.read(&mut chunk).await, Ok(read) if read > 0) {}
                })
                .await;
                return;
            }
            "silent" => {
                let mut chunk = [0u8; 65536];
                while matches!(stream.read(&mut chunk).await, Ok(read) if read > 0) {}
                return;
            }
            _ => {}
        }
        if !read_body(&mut stream, &mut buffer, &head).await {
            return;
        }
        let written = match action.as_str() {
            "reset" => return reset(stream).await,
            "half" => {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-le").await;
                return;
            }
            "garbage" => {
                let _ = stream.write_all(b"\x00\x01garbage\r\n\r\n").await;
                return;
            }
            "close" => {
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
                return;
            }
            "late" => {
                tokio::time::sleep(Duration::from_millis(400)).await;
                stream.write_all(OK_KEEP).await
            }
            "slow" => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                stream.write_all(OK_KEEP).await
            }
            "pieces" => {
                let mut written = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n")
                    .await;
                for _ in 0..10 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    written = written.and(stream.write_all(&[b'p'; 100]).await);
                }
                written
            }
            "cut-length" => {
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\nhalf")
                    .await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                return reset(stream).await;
            }
            "cut-chunked" => {
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n")
                    .await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                return;
            }
            "two-then-close" => {
                let written = stream.write_all(OK_KEEP).await;
                if served == 2 {
                    return;
                }
                written
            }
            "second-drop" if served > 1 => return,
            code if code.len() == 4 && code.starts_with('r') => {
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {} Redirect\r\nLocation: {location}\r\nContent-Length: 5\r\n\r\nmoved",
                            &code[1..]
                        )
                        .as_bytes(),
                    )
                    .await
            }
            "elsewhere" => {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nlanded")
                    .await
            }
            _ => stream.write_all(OK_KEEP).await,
        };
        if written.is_err() {
            return;
        }
    }
}

async fn spawn_scripted(location: &'static str) -> Scripted {
    captured_logs();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let script = Scripted {
        addr: listener.local_addr().unwrap(),
        accepted: Arc::default(),
        closed: Arc::default(),
        requests: Arc::default(),
    };
    let accepting = script.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            accepting.accepted.fetch_add(1, Ordering::SeqCst);
            let script = accepting.clone();
            tokio::spawn(async move {
                let closed = script.closed.clone();
                serve_scripted(stream, location, script).await;
                closed.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    script
}

struct Exchange {
    head: String,
    body: Vec<u8>,
    failed: bool,
}

impl Exchange {
    fn status(&self) -> u16 {
        self.head
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0)
    }

    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().find_map(|line| {
            let (key, value) = line.split_once(": ")?;
            key.eq_ignore_ascii_case(name).then(|| value.to_string())
        })
    }

    fn declared_length(&self) -> Option<usize> {
        self.header("content-length")
            .and_then(|value| value.parse().ok())
    }
}

async fn exchange(gateway: SocketAddr, request: &str) -> Exchange {
    let mut client = TcpStream::connect(gateway).await.unwrap();
    client.write_all(request.as_bytes()).await.unwrap();
    read_until_closed(&mut client).await
}

async fn read_until_closed(client: &mut TcpStream) -> Exchange {
    let mut seen = Vec::new();
    let mut chunk = [0u8; 65536];
    let failed = loop {
        match tokio::time::timeout(Duration::from_secs(5), client.read(&mut chunk)).await {
            Ok(Ok(0)) => break false,
            Ok(Ok(read)) => seen.extend_from_slice(&chunk[..read]),
            Ok(Err(_)) => break true,
            Err(_) => panic!("the gateway did not end the connection within 5 s"),
        }
    };
    let end = seen
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map_or(seen.len(), |end| end + 4);
    Exchange {
        head: String::from_utf8_lossy(&seen[..end]).into_owned(),
        body: seen[end..].to_vec(),
        failed,
    }
}

fn get_closing(path: &str, request_id: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nx-request-id: {request_id}\r\n\r\n"
    )
}

fn post_closing(path: &str, request_id: &str, body: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nx-request-id: {request_id}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

async fn assert_released(gateway: SocketAddr, metrics: &Router, endpoint: &str, follow: &str) {
    wait_for_value(metrics, &in_flight_line(endpoint), "0").await;
    let response = exchange(gateway, &get_closing(follow, "follow")).await;
    assert_eq!(response.status(), 200, "{follow}: {}", response.head);
}

fn one_line(request_id: &str, level: &str, message: &str) -> String {
    let lines = captured_logs().lines_for(request_id);
    assert_eq!(lines.len(), 1, "{request_id}: {lines:?}");
    assert!(
        lines[0].contains(&format!(r#""level":"{level}""#)),
        "{lines:?}"
    );
    assert!(
        lines[0].contains(&format!(r#""message":"{message}""#)),
        "{lines:?}"
    );
    lines[0].clone()
}

fn one_error_line(request_id: &str, message: &str) -> String {
    let lines: Vec<String> = captured_logs()
        .lines_for(request_id)
        .into_iter()
        .filter(|line| line.contains(r#""level":"ERROR""#))
        .collect();
    assert_eq!(lines.len(), 1, "{request_id}: {lines:?}");
    assert!(
        lines[0].contains(&format!(r#""message":"{message}""#)),
        "{lines:?}"
    );
    lines[0].clone()
}

fn count(body: &str, series: &str) -> u64 {
    value(body, series).map_or(0, |count| count.parse().unwrap())
}

#[tokio::test]
async fn test_a_reset_a_half_head_or_garbage_before_the_headers_answers_502() {
    let script = spawn_scripted("/elsewhere").await;
    let (app, metrics) = observed(&format!(
        r#"{{ "endpoints": [
            {{ "base": "{0}", "path": "/f", "max_concurrent_requests": 1 }},
            {{ "base": "{0}", "path": "/b", "circuit_breaker": {{ "failures": 2, "open_ms": 60000 }} }}
        ] }}"#,
        script.url()
    ));
    let gateway = serve_gateway(app).await;

    for (index, mode) in ["reset", "half", "garbage"].into_iter().enumerate() {
        let request_id = format!("c7-{mode}");
        let response = exchange(gateway, &get_closing(&format!("/f/{mode}"), &request_id)).await;
        assert_eq!(response.status(), 502, "{mode}: {}", response.head);
        one_line(&request_id, "ERROR", "Upstream request failed");
        let body = scrape(&metrics).await;
        assert_eq!(
            count(&body, &upstream_errors("/f", "failed")),
            index as u64 + 1,
            "{body}"
        );
        assert_released(gateway, &metrics, "/f", "/f/ok").await;
    }

    for mode in ["reset", "garbage"] {
        let response = exchange(gateway, &get_closing(&format!("/b/{mode}"), "c7-breaker")).await;
        assert_eq!(response.status(), 502, "{}", response.head);
    }
    let response = exchange(gateway, &get_closing("/b/ok", "c7-open")).await;
    assert_eq!(response.status(), 503, "{}", response.head);
    assert_eq!(script.seen("GET /b/ok HTTP/1.1"), 0);
}

#[tokio::test]
async fn test_a_body_sent_in_pieces_inside_total_ms_is_relayed_whole() {
    let script = spawn_scripted("/elsewhere").await;
    let (app, metrics) = observed(&format!(
        r#"{{ "endpoints": [
            {{ "base": "{}", "path": "/p", "max_concurrent_requests": 1,
               "timeouts": {{ "response_ms": 200, "total_ms": 5000 }} }}
        ] }}"#,
        script.url()
    ));
    let gateway = serve_gateway(app).await;

    let response = exchange(gateway, &get_closing("/p/pieces", "c8-pieces")).await;
    assert_eq!(response.status(), 200, "{}", response.head);
    assert!(!response.failed);
    assert_eq!(response.body, vec![b'p'; 1000]);
    let lines = captured_logs().lines_for("c8-pieces");
    assert!(
        lines
            .iter()
            .all(|line| !line.contains(r#""level":"ERROR""#)),
        "{lines:?}"
    );
    assert!(series(&scrape(&metrics).await, "rapig_upstream_errors_total").is_empty());
    assert_released(gateway, &metrics, "/p", "/p/ok").await;
}

#[tokio::test]
async fn test_an_upstream_that_never_answers_or_answers_late_gets_504_and_holds_nothing() {
    let script = spawn_scripted("/elsewhere").await;
    let (app, metrics) = observed(&format!(
        r#"{{ "endpoints": [
            {{ "base": "{}", "path": "/t", "max_concurrent_requests": 1,
               "timeouts": {{ "response_ms": 200 }} }}
        ] }}"#,
        script.url()
    ));
    let gateway = serve_gateway(app).await;

    for (index, mode) in ["silent", "late"].into_iter().enumerate() {
        let request_id = format!("c9-{mode}");
        let response = exchange(gateway, &get_closing(&format!("/t/{mode}"), &request_id)).await;
        assert_eq!(response.status(), 504, "{mode}: {}", response.head);
        let line = one_line(&request_id, "ERROR", "Upstream did not answer in time");
        assert!(line.contains(r#""gateway.timeout":"response""#), "{line}");
        let body = scrape(&metrics).await;
        assert_eq!(
            count(&body, &upstream_errors("/t", "timeout")),
            index as u64 + 1,
            "{body}"
        );
        assert_released(gateway, &metrics, "/t", "/t/ok").await;
    }
}

#[tokio::test]
async fn test_an_upstream_redirect_is_relayed_and_never_followed() {
    let script = spawn_scripted("/elsewhere").await;
    let (app, _) = observed(&format!(
        r#"{{ "endpoints": [{{ "base": "{}", "path": "/r" }}] }}"#,
        script.url()
    ));
    let gateway = serve_gateway(app).await;

    for code in [301, 302, 303, 307, 308] {
        let path = format!("/r/r{code}");
        for (method, request) in [
            ("GET", get_closing(&path, "c10")),
            ("POST", post_closing(&path, "c10", "")),
            ("POST", post_closing(&path, "c10", "payload")),
        ] {
            let before = script.requests().len();
            let response = exchange(gateway, &request).await;
            assert_eq!(
                response.status(),
                code,
                "{method} {code}: {}",
                response.head
            );
            assert_eq!(
                response.header("location").as_deref(),
                Some("/elsewhere"),
                "{method} {code}"
            );
            assert_eq!(response.body, b"moved", "{method} {code}");
            assert_eq!(
                script.requests()[before..],
                [format!("{method} {path} HTTP/1.1")],
                "{method} {code}"
            );
        }
    }
    assert_eq!(script.seen("GET /r/elsewhere HTTP/1.1"), 0);
    assert_eq!(script.seen("GET /elsewhere HTTP/1.1"), 0);
}

#[tokio::test]
async fn test_a_redirect_to_another_host_sends_it_nothing() {
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let location: &'static str =
        Box::leak(format!("http://{}/x", other.local_addr().unwrap()).into_boxed_str());
    let other_accepted = Arc::new(AtomicUsize::new(0));
    let counting = other_accepted.clone();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = other.accept().await.unwrap();
            counting.fetch_add(1, Ordering::SeqCst);
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nother",
                )
                .await;
        }
    });
    let script = spawn_scripted(location).await;
    let (app, _) = observed(&format!(
        r#"{{ "endpoints": [{{ "base": "{}", "path": "/r" }}] }}"#,
        script.url()
    ));
    let gateway = serve_gateway(app).await;

    let see_other = exchange(gateway, &get_closing("/r/r303", "c10-other")).await;
    let posted = exchange(
        gateway,
        "POST /r/r302 HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nx-api-key: hunter7\r\nContent-Length: 4\r\n\r\nbody",
    )
    .await;
    for (response, code) in [(&see_other, 303), (&posted, 302)] {
        assert_eq!(response.status(), code, "{}", response.head);
        assert_eq!(response.header("location").as_deref(), Some(location));
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(other_accepted.load(Ordering::SeqCst), 0);
    assert_eq!(script.requests().len(), 2);
}

async fn upload(gateway: SocketAddr, path: &str, request_id: &str, length: usize) -> Exchange {
    let client = TcpStream::connect(gateway).await.unwrap();
    let (mut reader, mut writer) = client.into_split();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: gateway\r\nx-request-id: {request_id}\r\nContent-Length: {length}\r\n\r\n"
    );
    let writing = tokio::spawn(async move {
        writer.write_all(head.as_bytes()).await?;
        let piece = vec![b'u'; 65536];
        let mut sent = 0;
        while sent < length {
            let size = piece.len().min(length - sent);
            writer.write_all(&piece[..size]).await?;
            sent += size;
        }
        writer.flush().await?;
        Ok::<_, std::io::Error>(writer)
    });
    let mut seen = Vec::new();
    let mut chunk = [0u8; 65536];
    let failed = loop {
        match tokio::time::timeout(Duration::from_secs(5), reader.read(&mut chunk)).await {
            Ok(Ok(0)) => break false,
            Ok(Ok(read)) => seen.extend_from_slice(&chunk[..read]),
            Ok(Err(_)) => break true,
            Err(_) => panic!("the gateway did not end the connection within 5 s"),
        }
    };
    writing.abort();
    let end = seen
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map_or(seen.len(), |end| end + 4);
    Exchange {
        head: String::from_utf8_lossy(&seen[..end]).into_owned(),
        body: seen[end..].to_vec(),
        failed,
    }
}

#[tokio::test]
async fn test_an_upstream_that_ends_an_upload_gets_an_answer_and_no_breaker_failure() {
    let script = spawn_scripted("/elsewhere").await;
    let (app, metrics) = observed(&format!(
        r#"{{ "endpoints": [
            {{ "base": "{}", "path": "/u", "max_concurrent_requests": 1,
               "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }} }}
        ] }}"#,
        script.url()
    ));
    let gateway = serve_gateway(app).await;

    let reset = upload(gateway, "/u/reset-upload", "c11-reset", 3 * 1024 * 1024).await;
    assert_eq!(reset.status(), 502, "{}", reset.head);
    one_line("c11-reset", "ERROR", "Upstream request failed");
    let body = scrape(&metrics).await;
    assert_eq!(count(&body, &upstream_errors("/u", "failed")), 1, "{body}");
    assert_released(gateway, &metrics, "/u", "/u/ok").await;

    let forbidden = upload(
        gateway,
        "/u/forbid-upload",
        "c11-forbidden",
        3 * 1024 * 1024,
    )
    .await;
    assert_eq!(forbidden.status(), 403, "{}", forbidden.head);
    assert_released(gateway, &metrics, "/u", "/u/ok").await;
    assert_eq!(script.seen("GET /u/ok HTTP/1.1"), 2);
}

#[tokio::test]
async fn test_a_body_cut_after_the_headers_is_logged_and_counted_once() {
    let script = spawn_scripted("/elsewhere").await;
    let (app, metrics) = observed(&format!(
        r#"{{ "endpoints": [
            {{ "base": "{}", "path": "/c", "max_concurrent_requests": 1,
               "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }} }},
            {{ "base": "http://user:pass@{}", "path": "/q" }}
        ] }}"#,
        script.url(),
        script.addr
    ));
    let gateway = serve_gateway(app).await;

    let length = exchange(gateway, &get_closing("/c/cut-length", "c12-length")).await;
    assert_eq!(length.status(), 200, "{}", length.head);
    assert_eq!(length.declared_length(), Some(100));
    assert!(length.body.len() < 100, "{:?}", length.body);
    let line = one_error_line("c12-length", "Upstream response body ended early");
    for field in ["trace_id", "request_id", "error"] {
        assert!(line.contains(&format!(r#""{field}":"#)), "{line}");
    }

    let chunked = exchange(gateway, &get_closing("/c/cut-chunked", "c12-chunked")).await;
    assert_eq!(chunked.status(), 200, "{}", chunked.head);
    assert!(
        !chunked.body.windows(5).any(|window| window == b"0\r\n\r\n"),
        "{:?}",
        String::from_utf8_lossy(&chunked.body)
    );
    one_error_line("c12-chunked", "Upstream response body ended early");

    let body = scrape(&metrics).await;
    assert_eq!(count(&body, &upstream_errors("/c", "body")), 2, "{body}");
    assert_eq!(count(&body, &upstream_errors("/c", "failed")), 0, "{body}");
    assert_released(gateway, &metrics, "/c", "/c/ok").await;
    assert_eq!(script.seen("GET /c/cut-length HTTP/1.1"), 1);
    assert_eq!(script.seen("GET /c/cut-chunked HTTP/1.1"), 1);

    let hidden = exchange(
        gateway,
        &get_closing("/q/cut-length?token=qmarker81", "c12-hidden"),
    )
    .await;
    assert_eq!(hidden.status(), 200, "{}", hidden.head);
    let line = one_error_line("c12-hidden", "Upstream response body ended early");
    for marker in ["qmarker81", "user", "pass"] {
        assert!(!line.contains(marker), "{line}");
    }
}

#[tokio::test]
async fn test_a_body_cut_by_total_ms_keeps_its_line_and_counts_as_body() {
    let script = spawn_scripted("/elsewhere").await;
    let stalling = spawn_stalling_upstream(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
    )
    .await;
    let (app, metrics) = observed(&format!(
        r#"{{ "endpoints": [
            {{ "base": "http://{stalling}", "path": "/s", "timeouts": {{ "total_ms": 300 }} }},
            {{ "base": "{}", "path": "/ok" }}
        ] }}"#,
        script.url()
    ));
    let gateway = serve_gateway(app).await;

    let cut = exchange(gateway, &get_closing("/s", "c12-total")).await;
    assert_eq!(cut.status(), 200, "{}", cut.head);
    one_error_line(
        "c12-total",
        "Upstream response body was cut by the total timeout",
    );
    let body = scrape(&metrics).await;
    assert_eq!(count(&body, &upstream_errors("/s", "body")), 1, "{body}");
    assert_eq!(
        series(&body, "rapig_upstream_errors_total").len(),
        1,
        "{body}"
    );
    wait_for_value(&metrics, &in_flight_line("/s"), "0").await;
}

#[tokio::test]
async fn test_a_client_that_leaves_during_its_upload_counts_no_upstream_error() {
    let script = spawn_scripted("/elsewhere").await;
    let (app, metrics) = observed(&format!(
        r#"{{ "endpoints": [
            {{ "base": "{}", "path": "/g", "max_concurrent_requests": 1,
               "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }} }}
        ] }}"#,
        script.url()
    ));
    let gateway = serve_gateway(app).await;

    let mut client = TcpStream::connect(gateway).await.unwrap();
    client
        .write_all(
            b"POST /g/silent HTTP/1.1\r\nHost: gateway\r\nx-request-id: c13-upload\r\nContent-Length: 1048576\r\n\r\n",
        )
        .await
        .unwrap();
    client.write_all(&vec![b'u'; 524288]).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while script.accepted.load(Ordering::SeqCst) == 0 {
        assert!(
            Instant::now() < deadline,
            "the upload never reached the upstream"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(client);

    wait_for_value(&metrics, &in_flight_line("/g"), "0").await;
    let deadline = Instant::now() + Duration::from_secs(2);
    while script.closed.load(Ordering::SeqCst) == 0 {
        assert!(
            Instant::now() < deadline,
            "the upstream connection stayed open"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let body = scrape(&metrics).await;
    assert!(
        series(&body, "rapig_upstream_errors_total").is_empty(),
        "{body}"
    );
    let response = exchange(gateway, &get_closing("/g/ok", "c13-after")).await;
    assert_eq!(response.status(), 200, "{}", response.head);
}

#[tokio::test]
async fn test_a_client_that_leaves_during_the_response_body_counts_no_upstream_error() {
    let (half, _gate) = spawn_half_body_upstream().await;
    let (app, metrics) = observed(&format!(
        r#"{{ "endpoints": [
            {{ "base": "http://{half}", "path": "/h", "max_concurrent_requests": 1,
               "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }} }}
        ] }}"#
    ));
    let gateway = serve_gateway(app).await;

    let mut client = TcpStream::connect(gateway).await.unwrap();
    client
        .write_all(b"GET /h HTTP/1.1\r\nHost: gateway\r\n\r\n")
        .await
        .unwrap();
    let mut seen = Vec::new();
    let mut chunk = [0u8; 1024];
    while !seen.windows(4).any(|window| window == b"half") {
        let read = client.read(&mut chunk).await.unwrap();
        assert!(read > 0, "the gateway closed the connection");
        seen.extend_from_slice(&chunk[..read]);
    }
    drop(client);

    wait_for_value(&metrics, &in_flight_line("/h"), "0").await;
    let body = scrape(&metrics).await;
    assert!(
        series(&body, "rapig_upstream_errors_total").is_empty(),
        "{body}"
    );
    let mut follow = TcpStream::connect(gateway).await.unwrap();
    follow
        .write_all(b"GET /h HTTP/1.1\r\nHost: gateway\r\n\r\n")
        .await
        .unwrap();
    let mut head = Vec::new();
    while !head.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = follow.read(&mut chunk).await.unwrap();
        assert!(read > 0, "the gateway closed the connection");
        head.extend_from_slice(&chunk[..read]);
    }
    assert!(head.starts_with(b"HTTP/1.1 200"), "{head:?}");
}

async fn keep_alive_exchange(client: &mut TcpStream, request: &str) -> String {
    client.write_all(request.as_bytes()).await.unwrap();
    let mut seen = Vec::new();
    let mut byte = [0u8; 1];
    while !seen.ends_with(b"\r\n\r\n") {
        assert_eq!(
            client.read(&mut byte).await.unwrap(),
            1,
            "the gateway closed"
        );
        seen.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&seen).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |value| value.trim().parse().unwrap());
    let mut body = vec![0u8; length];
    client.read_exact(&mut body).await.unwrap();
    head
}

#[tokio::test]
async fn test_an_idle_connection_the_upstream_closed_is_replaced() {
    for (method, body) in [("GET", ""), ("POST", "payload")] {
        let script = spawn_scripted("/elsewhere").await;
        let (app, metrics) = observed(&format!(
            r#"{{ "endpoints": [{{ "base": "{}", "path": "/k" }}] }}"#,
            script.url()
        ));
        let gateway = serve_gateway(app).await;
        let mut client = TcpStream::connect(gateway).await.unwrap();
        let request = format!(
            "{method} /k/two-then-close HTTP/1.1\r\nHost: gateway\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );

        for _ in 0..2 {
            let head = keep_alive_exchange(&mut client, &request).await;
            assert!(head.starts_with("http/1.1 200"), "{method}: {head}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let head = keep_alive_exchange(&mut client, &request).await;
        assert!(head.starts_with("http/1.1 200"), "{method}: {head}");

        assert_eq!(script.accepted.load(Ordering::SeqCst), 2, "{method}");
        assert_eq!(script.requests().len(), 3, "{method}");
        assert!(
            series(&scrape(&metrics).await, "rapig_upstream_errors_total").is_empty(),
            "{method}"
        );
    }
}

#[tokio::test]
async fn test_a_target_that_comes_back_is_used_again_without_a_reload() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (app, metrics) = observed(&format!(
        r#"{{ "endpoints": [
            {{ "base": "http://127.0.0.1:{port}", "path": "/plain" }},
            {{ "base": "http://127.0.0.1:{port}", "path": "/guarded",
               "circuit_breaker": {{ "failures": 1, "open_ms": 300 }} }}
        ] }}"#
    ));
    let gateway = serve_gateway(app).await;

    for path in ["/plain", "/guarded"] {
        let response = exchange(gateway, &get_closing(path, "c15-refused")).await;
        assert_eq!(response.status(), 502, "{path}: {}", response.head);
    }
    let response = exchange(gateway, &get_closing("/guarded", "c15-open")).await;
    assert_eq!(response.status(), 503, "{}", response.head);
    let body = scrape(&metrics).await;
    for path in ["/plain", "/guarded"] {
        assert_eq!(count(&body, &upstream_errors(path, "connect")), 1, "{body}");
    }

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                while read_head(&mut stream, &mut buffer).await.is_some() {
                    if stream.write_all(OK_KEEP).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    let response = exchange(gateway, &get_closing("/plain", "c15-back")).await;
    assert_eq!(response.status(), 200, "{}", response.head);
    tokio::time::sleep(Duration::from_millis(400)).await;
    for _ in 0..2 {
        let response = exchange(gateway, &get_closing("/guarded", "c15-closed")).await;
        assert_eq!(response.status(), 200, "{}", response.head);
    }
}

async fn second_request_dropped(endpoints: &str, path: &str) -> (Router, SocketAddr) {
    let (app, metrics) = observed(&format!(r#"{{ "endpoints": [{endpoints}] }}"#));
    let gateway = serve_gateway(app).await;
    let mut client = TcpStream::connect(gateway).await.unwrap();
    let head = keep_alive_exchange(
        &mut client,
        &format!("GET {path} HTTP/1.1\r\nHost: gateway\r\n\r\n"),
    )
    .await;
    assert!(head.starts_with("http/1.1 200"), "{head}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    (metrics, gateway)
}

#[tokio::test]
async fn test_a_request_on_a_connection_the_upstream_closes_is_sent_once() {
    for (method, body) in [("GET", ""), ("POST", "payload")] {
        let script = spawn_scripted("/elsewhere").await;
        let (metrics, gateway) = second_request_dropped(
            &format!(r#"{{ "base": "{}", "path": "/d" }}"#, script.url()),
            "/d/second-drop",
        )
        .await;
        let request_id = format!("c16-{method}");
        let request = format!(
            "{method} /d/second-drop HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nx-request-id: {request_id}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let response = exchange(gateway, &request).await;
        assert_eq!(response.status(), 502, "{method}: {}", response.head);
        one_line(&request_id, "ERROR", "Upstream request failed");
        assert_eq!(
            script.seen(&format!("{method} /d/second-drop HTTP/1.1")),
            1 + usize::from(method == "GET"),
            "{method}"
        );
        let body = scrape(&metrics).await;
        assert_eq!(count(&body, &upstream_errors("/d", "failed")), 1, "{body}");
    }
}

#[tokio::test]
async fn test_retries_send_a_get_again_and_never_a_post_after_a_closed_connection() {
    for second_target in [false, true] {
        for (method, body, expected) in [("GET", "", 200), ("POST", "payload", 502)] {
            let script = spawn_scripted("/elsewhere").await;
            let other = spawn_scripted("/elsewhere").await;
            let targets = if second_target {
                format!(r#""{}", "{}""#, script.url(), other.url())
            } else {
                format!(r#""{}""#, script.url())
            };
            let (_, gateway) = second_request_dropped(
                &format!(
                    r#"{{ "targets": [{targets}], "path": "/d",
                          "retries": {{ "per_request": 1, "budget_percent": 100 }} }}"#
                ),
                "/d/second-drop",
            )
            .await;
            if second_target {
                let response = exchange(gateway, &get_closing("/d/close", "rotate")).await;
                assert_eq!(response.status(), 200);
            }
            let request_id = format!("c16-retry-{second_target}-{method}");
            let request = format!(
                "{method} /d/second-drop HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nx-request-id: {request_id}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let response = exchange(gateway, &request).await;
            assert_eq!(
                response.status(),
                expected,
                "{second_target} {method}: {}",
                response.head
            );
            let line = format!("{method} /d/second-drop HTTP/1.1");
            let lines = captured_logs().lines_for(&request_id);
            let retried = lines
                .iter()
                .filter(|line| line.contains(r#""message":"Retrying upstream call""#))
                .count();
            match (method, second_target) {
                ("GET", false) => {
                    assert_eq!(script.seen(&line), 3, "{:?}", script.requests());
                    assert_eq!(retried, 1, "{lines:?}");
                }
                ("GET", true) => {
                    assert_eq!(script.seen(&line), 2, "{:?}", script.requests());
                    assert_eq!(other.seen(&line), 1, "{:?}", other.requests());
                    assert_eq!(retried, 1, "{lines:?}");
                }
                _ => {
                    assert_eq!(script.seen(&line) + other.seen(&line), 1);
                    assert_eq!(retried, 0, "{lines:?}");
                }
            }
        }
    }
}

#[tokio::test]
async fn test_one_cut_response_never_fails_the_requests_beside_it() {
    let script = spawn_scripted("/elsewhere").await;
    let (app, _) = observed(&format!(
        r#"{{ "endpoints": [{{ "base": "{}", "path": "/m" }}] }}"#,
        script.url()
    ));
    let gateway = serve_gateway(app).await;

    let mut beside = tokio::task::JoinSet::new();
    for _ in 0..20 {
        beside.spawn(async move { exchange(gateway, &get_closing("/m/slow", "c18-beside")).await });
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while script.seen("GET /m/slow HTTP/1.1") < 20 {
        assert!(Instant::now() < deadline, "{:?}", script.requests());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let cut = exchange(gateway, &get_closing("/m/cut-length", "c18-cut")).await;
    assert_eq!(cut.status(), 200);
    assert!(cut.body.len() < 100);
    while let Some(response) = beside.join_next().await {
        let response = response.unwrap();
        assert_eq!(response.status(), 200, "{}", response.head);
        assert_eq!(response.body, b"ok");
        assert!(!response.failed);
    }
}

#[tokio::test]
async fn test_a_storm_of_failures_leaves_no_slot_gauge_or_task_behind() {
    let script = spawn_scripted("/elsewhere").await;
    let (app, metrics) = observed(&format!(
        r#"{{ "max_concurrent_requests": 100, "endpoints": [
            {{ "base": "{0}", "path": "/s", "max_concurrent_requests": 50 }},
            {{ "base": "{0}", "path": "/h" }},
            {{ "base": "{0}", "path": "/n", "timeouts": {{ "response_ms": 100 }} }},
            {{ "base": "{0}", "path": "/g", "timeouts": {{ "response_ms": 10000 }} }},
            {{ "base": "http://127.0.0.1:1", "path": "/r" }}
        ] }}"#,
        script.url()
    ));
    let gateway = serve_gateway(app).await;
    let tasks = || {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    };
    let paths = [
        "/s/reset",
        "/s/cut-length",
        "/n/silent",
        "/r",
        "/s/close",
        "/g/silent",
    ];
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = tasks();

    let mut answered = 0;
    for batch in 0..6 {
        let mut clients = tokio::task::JoinSet::new();
        for index in 0..50 {
            let path = paths[(batch * 50 + index) % paths.len()];
            clients.spawn(async move {
                let mut client = TcpStream::connect(gateway).await.unwrap();
                client
                    .write_all(get_closing(path, "storm").as_bytes())
                    .await
                    .unwrap();
                if path == "/g/silent" {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    return false;
                }
                let response = read_until_closed(&mut client).await;
                response.status() != 0
            });
        }
        while let Some(got_answer) = clients.join_next().await {
            answered += usize::from(got_answer.unwrap());
        }
    }
    assert_eq!(answered, 250);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let body = scrape(&metrics).await;
        let gauges_at_zero = series(&body, "rapig_http_requests_in_flight")
            .iter()
            .all(|line| line.ends_with(" 0"));
        if gauges_at_zero && tasks() == before {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{} tasks, {before} before: {body}",
            tasks()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let body = scrape(&metrics).await;
    let counted: u64 = series(&body, "rapig_http_requests_total")
        .iter()
        .map(|line| line.rsplit(' ').next().unwrap().parse::<u64>().unwrap())
        .sum();
    assert_eq!(counted, answered as u64, "{body}");
    assert_eq!(count(&body, &requests_total("/g", 504)), 0, "{body}");

    let mut held = tokio::task::JoinSet::new();
    for path in ["/s/slow", "/h/slow"] {
        for _ in 0..50 {
            held.spawn(async move { exchange(gateway, &get_closing(path, "slots")).await });
        }
    }
    while let Some(response) = held.join_next().await {
        let response = response.unwrap();
        assert_eq!(response.status(), 200, "{}", response.head);
    }
}
