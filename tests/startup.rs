use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle, sleep},
    time::{Duration, Instant},
};

fn work_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("startup-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct Gateway {
    child: Child,
    stdout: Option<JoinHandle<Vec<u8>>>,
    lines: mpsc::Receiver<String>,
}

impl Gateway {
    fn exited(&mut self) -> bool {
        self.child.try_wait().unwrap().is_some()
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
    }

    fn output(mut self) -> Output {
        let status = self.child.wait().unwrap();
        let stdout = self.stdout.take().unwrap().join().unwrap();
        let mut stderr = Vec::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            pipe.read_to_end(&mut stderr).unwrap();
        }
        Output {
            status,
            stdout,
            stderr,
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn gateway(dir: &Path, args: &[&str], variables: &[(&str, &str)]) -> Gateway {
    let mut child = spawn_gateway(dir, args, variables);
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let (sender, lines) = mpsc::channel();
    let stdout = thread::spawn(move || {
        let mut all = Vec::new();
        let mut line = Vec::new();
        while stdout
            .read_until(b'\n', &mut line)
            .is_ok_and(|read| read > 0)
        {
            let _ = sender.send(String::from_utf8_lossy(&line).into_owned());
            all.append(&mut line);
        }
        all
    });
    Gateway {
        child,
        stdout: Some(stdout),
        lines,
    }
}

fn spawn_gateway(dir: &Path, args: &[&str], variables: &[(&str, &str)]) -> Child {
    let _forking = forking();
    Command::new(env!("CARGO_BIN_EXE_rapig"))
        .current_dir(dir)
        .args(args)
        .env_remove("RAPIG_LISTEN_ADDR")
        .env_remove("RAPIG_CONFIG")
        .env_remove("RAPIG_LOG_LEVEL")
        .env_remove("RAPIG_SHUTDOWN_TIMEOUT")
        .env_remove("RAPIG_TLS_CERT")
        .env_remove("RAPIG_TLS_KEY")
        .env_remove("RAPIG_METRICS_ADDR")
        .env_remove("RAPIG_OTLP_ENDPOINT")
        .envs(variables.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn gateway_output(dir: &Path, args: &[&str], variables: &[(&str, &str)]) -> Output {
    let mut child = gateway(dir, args, variables);

    let deadline = Instant::now() + Duration::from_secs(10);
    while !child.exited() {
        if Instant::now() > deadline {
            child.kill();
            break;
        }
        sleep(Duration::from_millis(20));
    }

    child.output()
}

fn run_gateway(dir: &Path, args: &[&str], variables: &[(&str, &str)]) -> (Option<i32>, String) {
    let output = gateway_output(dir, args, variables);
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.code(), text)
}

fn request_gateway(
    dir: &Path,
    args: &[&str],
    variables: &[(&str, &str)],
    addr: &str,
    path: &str,
) -> (String, String) {
    let mut child = gateway(dir, args, variables);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut response = String::new();
    while !child.exited() && Instant::now() < deadline {
        let request = format!("GET {path} HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\r\n");
        let answered = TcpStream::connect(addr).and_then(|mut stream| {
            stream.write_all(request.as_bytes())?;
            stream.read_to_string(&mut response)
        });
        if answered.is_ok() && !response.is_empty() {
            break;
        }
        response.clear();
        sleep(Duration::from_millis(20));
    }

    child.kill();
    let output = child.output();
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (response, text)
}

fn free_addr() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let first = std::process::id() % 100 * 100;
    loop {
        let offset = (first + NEXT.fetch_add(1, Ordering::Relaxed)) % 10000;
        let port = 20000 + offset as u16;
        let _forking = forking();
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            return listener.local_addr().unwrap().to_string();
        }
    }
}

fn hold_port_3000() -> MutexGuard<'static, ()> {
    static PORT_3000: Mutex<()> = Mutex::new(());
    PORT_3000.lock().unwrap_or_else(|e| e.into_inner())
}

fn forking() -> MutexGuard<'static, ()> {
    static FORKING: Mutex<()> = Mutex::new(());
    FORKING.lock().unwrap_or_else(|e| e.into_inner())
}

struct HeldPort(Option<TcpListener>);

impl Drop for HeldPort {
    fn drop(&mut self) {
        let _forking = forking();
        self.0.take();
    }
}

fn bind_port_3000() -> HeldPort {
    HeldPort(Some(TcpListener::bind("0.0.0.0:3000").unwrap()))
}

const EMPTY_CONFIG: &str = r#"{ "endpoints": [] }"#;
const LOCKED_CONFIG: &str = r#"{ "endpoints": [
    { "base": "http://127.0.0.1:1", "path": "/locked",
      "auth": { "header_name": "x-key", "expected_value": "open" } }
] }"#;

fn assert_one_error_line(output: &str, expected: &[&str]) {
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 1, "{output}");
    assert!(lines[0].contains(r#""level":"ERROR""#), "{output}");
    for part in expected {
        assert!(lines[0].contains(part), "{part} is missing in {output}");
    }
    assert!(!output.contains("panicked at"), "{output}");
}

#[test]
fn test_missing_config_exits_with_one_error_line() {
    let dir = work_dir("missing-config");

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["./config.json", "No such file or directory"]);
}

#[test]
fn test_invalid_config_exits_with_one_error_line() {
    let dir = work_dir("invalid-config");
    fs::write(dir.join("config.json"), "{\n  \"endpoints\": oops\n}\n").unwrap();

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &["./config.json", "expected value", "line 2 column 16"],
    );
}

#[test]
fn test_config_with_a_missing_field_exits_with_one_error_line() {
    let dir = work_dir("incomplete-config");
    fs::write(
        dir.join("config.json"),
        "{\n  \"endpoints\": [\n    { \"base\": \"http://host\" }\n  ]\n}\n",
    )
    .unwrap();

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &["./config.json", "missing field `path`", "line 3 column"],
    );
}

#[test]
fn test_endpoint_without_exactly_one_upstream_form_exits_with_one_error_line() {
    let dir = work_dir("base-or-targets");
    let cases = [
        (r#"{ "path": "/a" }"#, "endpoints[0]"),
        (
            r#"{ "path": "/a", "base": "http://a" },
               { "path": "/b", "base": "http://a", "targets": ["http://b"] }"#,
            "endpoints[1]",
        ),
    ];

    for (endpoints, named) in cases {
        fs::write(
            dir.join("config.json"),
            format!(r#"{{ "endpoints": [{endpoints}] }}"#),
        )
        .unwrap();

        let (code, output) = run_gateway(&dir, &[], &[]);

        assert_eq!(code, Some(1), "{output}");
        assert_one_error_line(
            &output,
            &[
                "./config.json",
                &format!("{named} must hold exactly one of `base` and `targets`"),
            ],
        );
        assert!(!output.contains("missing field `base`"), "{output}");
    }
}

#[test]
fn test_bad_targets_exit_with_one_error_line_without_the_url() {
    let dir = work_dir("bad-targets");
    fs::write(
        dir.join("config.json"),
        r#"{ "endpoints": [
            { "path": "/a", "targets": [] },
            { "path": "/b", "targets": ["http://user:hunter2@host?x=1", "ftp://hunter3"] },
            { "path": "/c", "targets": ["http://hunter4", "http://hunter4"] }
        ] }"#,
    )
    .unwrap();

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &[
            "endpoints[0].targets must not be empty",
            "endpoints[1].targets[0] must not hold a query string",
            "endpoints[1].targets[1] must use the http or https scheme",
            "endpoints[2].targets[0] and endpoints[2].targets[1] are the same",
        ],
    );
    assert!(!output.contains("hunter"), "{output}");
}

#[test]
fn test_busy_address_exits_with_one_error_line() {
    let dir = work_dir("busy-address");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let _port_3000 = hold_port_3000();
    let _held = bind_port_3000();

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["0.0.0.0:3000", "Address already in use"]);
}

#[test]
fn test_defaults_apply_when_variables_are_unset_or_empty() {
    let dir = work_dir("defaults");
    fs::write(dir.join("config.json"), LOCKED_CONFIG).unwrap();
    let _port_3000 = hold_port_3000();
    let empty = [
        ("RAPIG_LISTEN_ADDR", ""),
        ("RAPIG_CONFIG", ""),
        ("RAPIG_LOG_LEVEL", ""),
    ];

    for variables in [&[][..], &empty[..]] {
        let (response, output) = request_gateway(&dir, &[], variables, "127.0.0.1:3000", "/locked");

        assert!(response.starts_with("HTTP/1.1 401"), "{response}{output}");
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines.len(), 2, "{output}");
        assert!(lines[0].contains(r#""level":"INFO""#), "{output}");
        assert!(
            lines[0].contains("Gateway listening on 0.0.0.0:3000"),
            "{output}"
        );
        assert!(lines[1].contains(r#""level":"WARN""#), "{output}");
        assert!(lines[1].contains(r#""http.status_code":401"#), "{output}");
    }
}

#[test]
fn test_listen_addr_is_bound_and_named() {
    let dir = work_dir("listen-addr");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let _port_3000 = hold_port_3000();
    let _held = bind_port_3000();

    let addr = free_addr();
    let (response, output) =
        request_gateway(&dir, &["--listen-addr", &addr], &[], &addr, "/missing");
    assert!(response.starts_with("HTTP/1.1 404"), "{response}{output}");
    assert!(
        output.contains(&format!("Gateway listening on {addr}\"")),
        "{output}"
    );
    assert!(!output.contains(r#""level":"ERROR""#), "{output}");

    let addr = free_addr();
    let flag = format!("--listen-addr={addr}");
    let (response, output) = request_gateway(&dir, &[&flag], &[], &addr, "/missing");
    assert!(response.starts_with("HTTP/1.1 404"), "{response}{output}");
    assert!(
        output.contains(&format!("Gateway listening on {addr}\"")),
        "{output}"
    );

    let addr = free_addr();
    let variables = [("RAPIG_LISTEN_ADDR", addr.as_str())];
    let (response, output) = request_gateway(&dir, &[], &variables, &addr, "/missing");
    assert!(response.starts_with("HTTP/1.1 404"), "{response}{output}");
    assert!(
        output.contains(&format!("Gateway listening on {addr}\"")),
        "{output}"
    );
}

#[test]
fn test_config_path_is_read_and_named() {
    let dir = work_dir("config-path");

    let (code, output) = run_gateway(&dir, &["--config", "other.json"], &[]);
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["other.json", "No such file or directory"]);
    assert!(!output.contains("./config.json"), "{output}");

    let (code, output) = run_gateway(&dir, &[], &[("RAPIG_CONFIG", "from-variable.json")]);
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &["from-variable.json", "No such file or directory"],
    );
    assert!(!output.contains("./config.json"), "{output}");

    fs::write(dir.join("other.json"), LOCKED_CONFIG).unwrap();
    let addr = free_addr();
    let (response, output) = request_gateway(
        &dir,
        &["--config=other.json", "--listen-addr", &addr],
        &[],
        &addr,
        "/locked",
    );
    assert!(response.starts_with("HTTP/1.1 401"), "{response}{output}");

    let addr = free_addr();
    let variables = [("RAPIG_CONFIG", "other.json")];
    let (response, output) = request_gateway(
        &dir,
        &["--listen-addr", &addr],
        &variables,
        &addr,
        "/locked",
    );
    assert!(response.starts_with("HTTP/1.1 401"), "{response}{output}");
}

#[test]
fn test_flag_beats_its_variable() {
    let dir = work_dir("flag-beats-variable");
    fs::write(dir.join("a.json"), EMPTY_CONFIG).unwrap();

    let (code, output) = run_gateway(&dir, &["--config", "b.json"], &[("RAPIG_CONFIG", "a.json")]);
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["b.json", "No such file or directory"]);
    assert!(!output.contains("a.json"), "{output}");

    fs::write(dir.join("b.json"), LOCKED_CONFIG).unwrap();
    let addr = free_addr();
    let variables = [
        ("RAPIG_CONFIG", "a.json"),
        ("RAPIG_LISTEN_ADDR", "not-an-address"),
        ("RAPIG_LOG_LEVEL", "error"),
    ];
    let (response, output) = request_gateway(
        &dir,
        &[
            "--config",
            "b.json",
            "--listen-addr",
            &addr,
            "--log-level",
            "info",
        ],
        &variables,
        &addr,
        "/locked",
    );
    assert!(response.starts_with("HTTP/1.1 401"), "{response}{output}");
    assert!(
        output.contains(&format!("Gateway listening on {addr}\"")),
        "{output}"
    );
}

#[test]
fn test_log_level_filters_log_lines() {
    let dir = work_dir("log-level");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let not_found = r#""http.status_code":404"#;

    for level in [
        "--log-level=warn",
        "--log-level=WARN",
        "RAPIG_LOG_LEVEL=Warn",
    ] {
        let addr = free_addr();
        let listen = [("RAPIG_LISTEN_ADDR", addr.as_str())];
        let (response, output) = match level.strip_prefix("RAPIG_LOG_LEVEL=") {
            Some(value) => {
                let variables = [listen[0], ("RAPIG_LOG_LEVEL", value)];
                request_gateway(&dir, &[], &variables, &addr, "/missing")
            }
            None => request_gateway(&dir, &[level], &listen, &addr, "/missing"),
        };

        assert!(response.starts_with("HTTP/1.1 404"), "{response}{output}");
        assert!(!output.contains("Gateway listening on"), "{output}");
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines.len(), 1, "{output}");
        assert!(lines[0].contains(r#""level":"WARN""#), "{output}");
        assert!(lines[0].contains(not_found), "{output}");
    }

    let addr = free_addr();
    let (response, output) = request_gateway(
        &dir,
        &["--log-level", "error", "--listen-addr", &addr],
        &[],
        &addr,
        "/missing",
    );
    assert!(response.starts_with("HTTP/1.1 404"), "{response}{output}");
    assert_eq!(output, "");

    for level in ["info", "debug", "TRACE"] {
        let addr = free_addr();
        let (response, output) = request_gateway(
            &dir,
            &["--log-level", level, "--listen-addr", &addr],
            &[],
            &addr,
            "/missing",
        );
        assert!(response.starts_with("HTTP/1.1 404"), "{response}{output}");
        assert!(output.contains("Gateway listening on"), "{output}");
        assert!(output.contains(not_found), "{output}");
    }
}

#[test]
fn test_unknown_log_level_exits_with_one_error_line() {
    let dir = work_dir("unknown-log-level");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();

    for level in ["loud", "3", "warning", ""] {
        let (code, output) = run_gateway(&dir, &[&format!("--log-level={level}")], &[]);
        assert_eq!(code, Some(1), "{output}");
        assert_one_error_line(&output, &[&format!("invalid log level `{level}`")]);
    }

    let (code, output) = run_gateway(&dir, &["--log-level", "loud"], &[]);
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["`loud`"]);

    let (code, output) = run_gateway(&dir, &[], &[("RAPIG_LOG_LEVEL", "5")]);
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["`5`"]);
}

#[test]
fn test_bad_flags_exit_with_one_error_line() {
    let dir = work_dir("bad-flags");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();

    let cases: [(&[&str], &str); 7] = [
        (&["--port", "80"], "`--port`"),
        (&["--port=80"], "`--port`"),
        (&["--config"], "`--config`"),
        (&["--log-level", "warn", "--listen-addr"], "`--listen-addr`"),
        (&["--config", "--log-level", "warn"], "`--config`"),
        (&["serve"], "`serve`"),
        (&["-h"], "`-h`"),
    ];
    for (args, named) in cases {
        let (code, output) = run_gateway(&dir, args, &[]);
        assert_eq!(code, Some(1), "{output}");
        assert_one_error_line(&output, &[named]);
    }
}

#[test]
fn test_last_of_a_repeated_flag_wins() {
    let dir = work_dir("repeated-flag");

    let (code, output) = run_gateway(
        &dir,
        &["--config", "first.json", "--config=second.json"],
        &[],
    );

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["second.json", "No such file or directory"]);
    assert!(!output.contains("first.json"), "{output}");
}

#[test]
fn test_help_prints_the_settings_and_exits_with_zero() {
    let dir = work_dir("help");
    let _port_3000 = hold_port_3000();
    let _held = bind_port_3000();

    let output = gateway_output(&dir, &["--help"], &[]);

    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&output.stdout);
    for part in [
        "--listen-addr",
        "RAPIG_LISTEN_ADDR",
        "0.0.0.0:3000",
        "--config",
        "RAPIG_CONFIG",
        "./config.json",
        "--log-level",
        "RAPIG_LOG_LEVEL",
        "info",
        "--shutdown-timeout",
        "RAPIG_SHUTDOWN_TIMEOUT",
        "[default: 25]",
        "--tls-cert",
        "RAPIG_TLS_CERT",
        "--tls-key",
        "RAPIG_TLS_KEY",
        "--metrics-addr",
        "RAPIG_METRICS_ADDR",
        "--otlp-endpoint",
        "RAPIG_OTLP_ENDPOINT",
    ] {
        assert!(stdout.contains(part), "{part} is missing in {stdout}");
    }
    assert!(!stdout.contains(r#""level""#), "{stdout}");
}

#[test]
fn test_version_prints_the_crate_version_and_exits_with_zero() {
    let dir = work_dir("version");

    let output = gateway_output(&dir, &["--version"], &[]);

    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("rapig {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn test_unusable_listen_addr_exits_with_one_error_line() {
    let dir = work_dir("unusable-listen-addr");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();

    let (code, output) = run_gateway(&dir, &["--listen-addr", "not-an-address"], &[]);
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["not-an-address", "invalid socket address"]);

    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = held.local_addr().unwrap().to_string();
    let (code, output) = run_gateway(&dir, &[], &[("RAPIG_LISTEN_ADDR", &addr)]);
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &[&addr, "Address already in use"]);
}

#[test]
fn test_config_that_cannot_work_exits_with_one_error_line() {
    let dir = work_dir("unusable-config");
    fs::write(
        dir.join("config.json"),
        r#"{ "endpoints": [
            { "base": "ftp://user:hunter2@host", "path": "/todos" },
            { "base": "http://host", "path": "/users" },
            { "base": "http://host", "path": "todos" },
            { "base": "http://host", "path": "/todos" }
        ] }"#,
    )
    .unwrap();

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &[
            "./config.json",
            "endpoints[0].base must use the http or https scheme",
            "endpoints[2].path must start with `/`",
            "endpoints[0].path and endpoints[3].path are the same",
        ],
    );
    assert!(!output.contains("hunter2"), "{output}");
    assert!(!output.contains("endpoints[1]"), "{output}");
}

#[test]
fn test_type_error_in_config_does_not_print_the_value() {
    let dir = work_dir("type-error-config");
    let configs = [
        (
            "{ \"endpoints\": [\n{ \"base\": \"http://host\", \"path\": \"/a\",\n\"auth\": { \"header_name\": \"x-key\", \"expected_value\": 123456789 } } ] }",
            "123456789",
        ),
        (
            "{ \"endpoints\": [\n{ \"base\": \"http://host\", \"path\": \"/a\",\n\"auth\": \"let-me-in-123\" } ] }",
            "let-me-in-123",
        ),
    ];

    for (config, secret) in configs {
        fs::write(dir.join("other.json"), config).unwrap();

        let (code, output) = run_gateway(&dir, &["--config", "other.json"], &[]);

        assert_eq!(code, Some(1), "{output}");
        assert_one_error_line(&output, &["other.json", "invalid type", "line 3 column"]);
        assert!(!output.contains(secret), "{output}");
    }
}

#[test]
fn test_unknown_config_field_exits_with_one_error_line() {
    let dir = work_dir("unknown-field");
    fs::write(
        dir.join("config.json"),
        "{\n  \"endpoints\": [\n    { \"base\": \"http://host\", \"path\": \"/todos\", \"port\": 443 }\n  ]\n}\n",
    )
    .unwrap();

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &["./config.json", "unknown field `port`", "line 3 column 53"],
    );
}

fn upstream(answer_after: Option<Duration>) -> (String, mpsc::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (accepted_tx, accepted) = mpsc::channel();
    thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = accepted_tx.send(());
            match answer_after {
                Some(delay) => {
                    thread::spawn(move || {
                        let mut seen = Vec::new();
                        let mut chunk = [0u8; 1024];
                        while !seen.windows(4).any(|window| window == b"\r\n\r\n") {
                            match stream.read(&mut chunk) {
                                Ok(read) if read > 0 => seen.extend_from_slice(&chunk[..read]),
                                _ => return,
                            }
                        }
                        sleep(delay);
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nslow ok",
                        );
                    });
                }
                None => held.push(stream),
            }
        }
    });
    (addr, accepted)
}

fn serving_gateway(dir: &Path, args: &[&str], variables: &[(&str, &str)], addr: &str) -> Gateway {
    let mut child = gateway(dir, args, variables);
    let listening = format!("Gateway listening on {addr}\"");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.lines.recv_timeout(Duration::from_millis(20)) {
            Ok(line) if line.contains(&listening) => return child,
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the gateway exited"),
        }
        assert!(!child.exited(), "the gateway exited");
        assert!(Instant::now() < deadline, "the gateway did not listen");
    }
}

fn send_signal(child: &Gateway, signal: &str) {
    let _forking = forking();
    let status = Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(child.child.id().to_string())
        .status()
        .unwrap();
    assert!(status.success());
}

fn exit_within(mut child: Gateway, limit: Duration) -> (Option<i32>, Instant, String) {
    let deadline = Instant::now() + limit;
    while !child.exited() {
        if Instant::now() > deadline {
            child.kill();
            let output = child.output();
            panic!(
                "the gateway did not exit in time: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        sleep(Duration::from_millis(10));
    }
    let exited = Instant::now();
    let output = child.output();
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.code(), exited, text)
}

fn request_in_flight(addr: &str, accepted: &mpsc::Receiver<()>) -> JoinHandle<String> {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(b"GET /up HTTP/1.1\r\nHost: gateway\r\n\r\n")
        .unwrap();
    accepted
        .recv_timeout(Duration::from_secs(5))
        .expect("the request did not reach the upstream");
    thread::spawn(move || {
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response);
        String::from_utf8_lossy(&response).into_owned()
    })
}

fn config_to(dir: &Path, upstream: &str) {
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "endpoints": [{{ "base": "http://{upstream}", "path": "/up",
                 "timeouts": {{ "response_ms": 60000, "total_ms": 60000 }} }}] }}"#
        ),
    )
    .unwrap();
}

#[test]
fn test_shutdown_timeout_is_resolved_like_every_setting() {
    let dir = work_dir("shutdown-timeout");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let cases = [
        ("", None, "25"),
        ("", Some(""), "25"),
        ("", Some("7"), "7"),
        ("--shutdown-timeout 1", Some("30"), "1"),
        ("--shutdown-timeout=1", None, "1"),
        ("--shutdown-timeout 0", None, "0"),
        ("--shutdown-timeout 3600", None, "3600"),
    ];

    for (flags, variable, expected) in cases {
        let addr = free_addr();
        let mut args = vec!["--listen-addr", &addr];
        args.extend(flags.split_whitespace());
        let variables: Vec<(&str, &str)> = variable
            .map(|value| ("RAPIG_SHUTDOWN_TIMEOUT", value))
            .into_iter()
            .collect();
        let (response, output) = request_gateway(&dir, &args, &variables, &addr, "/missing");

        assert!(response.starts_with("HTTP/1.1 404"), "{response}{output}");
        let listening = output
            .lines()
            .find(|line| line.contains("Gateway listening on"))
            .unwrap_or_else(|| panic!("{output}"));
        assert!(
            listening.contains(&format!(r#""gateway.shutdown_timeout_s":{expected},"#)),
            "{flags} {variable:?}: {listening}"
        );
    }
}

#[test]
fn test_bad_shutdown_timeout_exits_with_one_error_line() {
    let dir = work_dir("bad-shutdown-timeout");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();

    for value in ["abc", "-1", "1.5", "3601"] {
        let (code, output) = run_gateway(&dir, &["--shutdown-timeout", value], &[]);
        assert_eq!(code, Some(1), "{output}");
        assert_one_error_line(&output, &[&format!("`{value}`")]);

        let (code, output) = run_gateway(&dir, &[], &[("RAPIG_SHUTDOWN_TIMEOUT", value)]);
        assert_eq!(code, Some(1), "{output}");
        assert_one_error_line(&output, &[&format!("`{value}`")]);
    }
}

#[test]
fn test_signal_lets_the_request_in_flight_finish() {
    for signal in ["TERM", "INT"] {
        let dir = work_dir(&format!("drain-{signal}"));
        let (upstream, accepted) = upstream(Some(Duration::from_millis(500)));
        config_to(&dir, &upstream);
        let addr = free_addr();
        let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

        let client = request_in_flight(&addr, &accepted);
        sleep(Duration::from_millis(100));
        send_signal(&child, signal);
        sleep(Duration::from_millis(100));
        let refused = TcpStream::connect(&addr);
        let response = client.join().unwrap();
        let answered = Instant::now();
        let (code, exited, output) = exit_within(child, Duration::from_secs(5));

        assert!(
            refused.is_err(),
            "a new connection was accepted while draining"
        );
        assert!(response.starts_with("HTTP/1.1 200"), "{response}{output}");
        assert!(response.ends_with("slow ok"), "{response}");
        assert_eq!(code, Some(0), "{output}");
        assert!(exited - answered < Duration::from_secs(2), "{output}");
        let received: Vec<&str> = output
            .lines()
            .filter(|line| line.contains("Shutdown signal received"))
            .collect();
        assert_eq!(received.len(), 1, "{output}");
        assert!(received[0].contains(r#""level":"INFO""#), "{output}");
        assert!(
            received[0].contains(&format!(r#""gateway.signal":"SIG{signal}""#)),
            "{output}"
        );
        assert!(!output.contains(r#""level":"ERROR""#), "{output}");
        assert!(!output.contains("Shutdown timeout passed"), "{output}");
    }
}

#[test]
fn test_signal_with_nothing_in_flight_exits_at_once() {
    let dir = work_dir("drain-idle");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(5));

    assert_eq!(code, Some(0), "{output}");
    assert!(exited - signalled < Duration::from_secs(2), "{output}");
    assert!(output.contains("Shutdown signal received"), "{output}");
    assert!(!output.contains(r#""level":"ERROR""#), "{output}");
    assert!(!output.contains("panicked at"), "{output}");
}

#[test]
fn test_zero_shutdown_timeout_with_no_request_in_flight_warns_nothing() {
    let dir = work_dir("drain-zero-idle");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();

    for _ in 0..5 {
        let addr = free_addr();
        let child = serving_gateway(
            &dir,
            &["--listen-addr", &addr, "--shutdown-timeout", "0"],
            &[],
            &addr,
        );
        let mut unfinished = TcpStream::connect(&addr).unwrap();
        unfinished.write_all(b"GET /healthz HTTP/1.1\r\n").unwrap();
        sleep(Duration::from_millis(50));

        send_signal(&child, "TERM");
        let (code, _, output) = exit_within(child, Duration::from_secs(5));

        assert_eq!(code, Some(0), "{output}");
        assert!(output.contains("Shutdown signal received"), "{output}");
        assert!(!output.contains("Shutdown timeout passed"), "{output}");
        drop(unfinished);
    }
}

#[test]
fn test_shutdown_timeout_ends_the_drain() {
    let dir = work_dir("drain-timeout");
    let (upstream, accepted) = upstream(None);
    config_to(&dir, &upstream);

    let addr = free_addr();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--shutdown-timeout", "1"],
        &[("RAPIG_SHUTDOWN_TIMEOUT", "30")],
        &addr,
    );
    let _client = request_in_flight(&addr, &accepted);
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));

    assert_eq!(code, Some(0), "{output}");
    let drained = exited - signalled;
    assert!(drained >= Duration::from_secs(1), "{drained:?} {output}");
    assert!(drained < Duration::from_secs(4), "{drained:?} {output}");
    let passed: Vec<&str> = output
        .lines()
        .filter(|line| line.contains("Shutdown timeout passed"))
        .collect();
    assert_eq!(passed.len(), 1, "{output}");
    assert!(passed[0].contains(r#""level":"WARN""#), "{output}");

    let addr = free_addr();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--shutdown-timeout", "0"],
        &[],
        &addr,
    );
    let _client = request_in_flight(&addr, &accepted);
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));

    assert_eq!(code, Some(0), "{output}");
    assert!(exited - signalled < Duration::from_secs(2), "{output}");
}

#[test]
fn test_second_signal_ends_the_drain() {
    let dir = work_dir("drain-second-signal");
    let (upstream, accepted) = upstream(None);
    config_to(&dir, &upstream);
    let addr = free_addr();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--shutdown-timeout", "30"],
        &[],
        &addr,
    );
    let _client = request_in_flight(&addr, &accepted);

    send_signal(&child, "TERM");
    sleep(Duration::from_millis(300));
    assert!(TcpStream::connect(&addr).is_err());
    send_signal(&child, "TERM");
    let second = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));

    assert_eq!(code, Some(0), "{output}");
    assert!(exited - second < Duration::from_secs(2), "{output}");
    assert!(!output.contains("Shutdown timeout passed"), "{output}");
}

#[test]
fn test_health_routes_belong_to_the_gateway() {
    let dir = work_dir("health-routes");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let addr = free_addr();
    let (response, output) =
        request_gateway(&dir, &["--listen-addr", &addr], &[], &addr, "/healthz");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}{output}");
    assert!(response.ends_with("\r\n\r\nok"), "{response}");

    fs::write(
        dir.join("config.json"),
        r#"{ "endpoints": [{ "base": "http://host", "path": "/readyz" }] }"#,
    )
    .unwrap();
    let (code, output) = run_gateway(&dir, &[], &[]);
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["endpoints[0].path", "kept for the gateway"]);
}

fn exchange(addr: &str, request: &[u8]) -> String {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(request).unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    String::from_utf8_lossy(&response).into_owned()
}

fn get(addr: &str, path: &str, headers: &[&str]) -> String {
    let mut request = format!("GET {path} HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n");
    for header in headers {
        request.push_str(header);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    exchange(addr, request.as_bytes())
}

fn locked_config(dir: &Path, upstream: &str, auth: &str) {
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "endpoints": [{{ "base": "http://{upstream}", "path": "/up",
                 "auth": {{ "header_name": "x-key", {auth} }} }}] }}"#
        ),
    )
    .unwrap();
}

#[test]
fn test_secret_from_a_variable_guards_the_endpoint() {
    let dir = work_dir("secret-variable");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    locked_config(&dir, &upstream, r#""expected_value_env": "RAPIG_TEST_KEY""#);
    let addr = free_addr();
    let _child = serving_gateway(
        &dir,
        &["--listen-addr", &addr],
        &[("RAPIG_TEST_KEY", "open-sesame")],
        &addr,
    );

    let response = get(&addr, "/up", &["x-key: open-sesame"]);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("slow ok"), "{response}");
    let response = get(&addr, "/up", &["x-key: RAPIG_TEST_KEY"]);
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    let response = get(&addr, "/up", &[]);
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
}

#[test]
fn test_secret_file_is_read_once_at_startup() {
    let dir = work_dir("secret-file");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    locked_config(&dir, &upstream, r#""expected_value_file": "key.txt""#);
    fs::write(dir.join("key.txt"), "open-sesame\n").unwrap();
    let addr = free_addr();
    let _child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    fs::write(dir.join("key.txt"), "other").unwrap();

    let response = get(&addr, "/up", &["x-key: open-sesame"]);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let response = get(&addr, "/up", &["x-key: other"]);
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
}

#[test]
fn test_unusable_secret_sources_exit_with_one_error_line_without_the_secret() {
    let dir = work_dir("bad-secret-sources");
    type Variables<'a> = &'a [(&'a str, &'a str)];
    let cases: [(&str, Variables, &[&str]); 5] = [
        (
            r#""expected_value_env": "RAPIG_MISSING""#,
            &[],
            &[
                "endpoints[0].auth.expected_value_env",
                "RAPIG_MISSING",
                "not set",
            ],
        ),
        (
            r#""expected_value_env": "RAPIG_MISSING""#,
            &[("RAPIG_MISSING", "")],
            &[
                "endpoints[0].auth.expected_value_env",
                "RAPIG_MISSING",
                "empty",
            ],
        ),
        (
            r#""expected_value_env": "RAPIG_KEY""#,
            &[("RAPIG_KEY", "hunter7 ")],
            &[
                "endpoints[0].auth.expected_value_env",
                "must not start or end",
            ],
        ),
        (
            r#""expected_value_file": "missing.txt""#,
            &[],
            &[
                "endpoints[0].auth.expected_value_file",
                "missing.txt",
                "No such file or directory",
            ],
        ),
        (
            r#""expected_value": "hunter7", "expected_value_env": "RAPIG_KEY""#,
            &[("RAPIG_KEY", "hunter7")],
            &["endpoints[0].auth must hold exactly one of"],
        ),
    ];

    for (auth, variables, expected) in cases {
        locked_config(&dir, "127.0.0.1:1", auth);

        let (code, output) = run_gateway(&dir, &[], variables);

        assert_eq!(code, Some(1), "{output}");
        assert_one_error_line(&output, expected);
        assert!(!output.contains("hunter7"), "{output}");
    }

    fs::write(
        dir.join("config.json"),
        r#"{ "endpoints": [{ "base": "http://127.0.0.1:1", "path": "/up",
             "auth": { "expected_value": "hunter7" } }] }"#,
    )
    .unwrap();
    let (code, output) = run_gateway(&dir, &[], &[]);
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["endpoints[0].auth.header_name"]);
    assert!(!output.contains("hunter7"), "{output}");
}

#[test]
fn test_endless_secret_file_stops_the_start_at_once() {
    let dir = work_dir("endless-secret-file");
    locked_config(&dir, "127.0.0.1:1", r#""expected_value_file": "/dev/zero""#);

    let started = Instant::now();
    let (code, output) = run_gateway(&dir, &[], &[]);

    assert!(started.elapsed() < Duration::from_secs(5), "{output}");
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &[
            "endpoints[0].auth.expected_value_file",
            "/dev/zero",
            "not a regular file",
        ],
    );
}

fn output_of(mut child: Gateway) -> String {
    child.kill();
    let output = child.output();
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    text
}

const JWT_MARKER_KEY: &str = "mkjwtkey81-test-only-0123456789x";

fn marker_token(key: &[u8]) -> String {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &serde_json::json!({ "exp": exp, "sub": "mkclaim82" }),
        &jsonwebtoken::EncodingKey::from_secret(key).unwrap(),
    )
    .unwrap()
}

fn token_markers() -> Vec<String> {
    let mut markers = vec![JWT_MARKER_KEY.to_string(), "mkclaim82".to_string()];
    for token in [
        marker_token(JWT_MARKER_KEY.as_bytes()),
        marker_token(b"another-test-only-key-of-32-byte"),
    ] {
        markers.extend(token.split('.').skip(1).map(str::to_string));
        markers.push(token);
    }
    markers
}

const MARKERS: [&str; 9] = [
    "mkvariable71",
    "mkfile72",
    "mkplain73",
    "mkwrong74",
    "mkbearer75",
    "mkcookie76",
    "mkquery77",
    "mkuserinfo78",
    "mkquery79",
];

fn marker_config(dir: &Path, upstream: &str) {
    fs::write(dir.join("key.txt"), format!("{}\n", MARKERS[1])).unwrap();
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "endpoints": [
                {{ "base": "http://{upstream}", "path": "/variable",
                   "auth": {{ "header_name": "x-key", "expected_value_env": "RAPIG_MARKER_KEY" }} }},
                {{ "base": "http://{upstream}", "path": "/file",
                   "auth": {{ "header_name": "x-key", "expected_value_file": "key.txt" }} }},
                {{ "base": "http://{upstream}", "path": "/plain",
                   "auth": {{ "header_name": "x-key", "expected_value": "{}" }} }},
                {{ "base": "http://user:{}@127.0.0.1:1", "path": "/dead" }},
                {{ "base": "http://{upstream}", "path": "/jwt",
                   "auth": {{ "jwt": {{ "algorithm": "HS256", "key_env": "RAPIG_MARKER_JWT" }} }} }}
            ] }}"#,
            MARKERS[2], MARKERS[7]
        ),
    )
    .unwrap();
}

type MarkerRequest = (String, Vec<(&'static str, String)>, u16);

fn marker_requests() -> Vec<MarkerRequest> {
    let key = |marker: &str| vec![("x-key", marker.to_string())];
    let bearer = |token: String| vec![("authorization", format!("Bearer {token}"))];
    vec![
        ("/variable".into(), key(MARKERS[0]), 200),
        ("/file".into(), key(MARKERS[1]), 200),
        ("/plain".into(), key(MARKERS[2]), 200),
        ("/variable".into(), key(MARKERS[3]), 401),
        (
            format!("/plain?q={}", MARKERS[6]),
            vec![
                ("x-key", MARKERS[2].to_string()),
                ("authorization", format!("Bearer {}", MARKERS[4])),
                ("cookie", format!("session={}", MARKERS[5])),
            ],
            200,
        ),
        (format!("/dead?q={}", MARKERS[8]), vec![], 502),
        (
            "/jwt".into(),
            bearer(marker_token(JWT_MARKER_KEY.as_bytes())),
            200,
        ),
        (
            "/jwt".into(),
            bearer(marker_token(b"another-test-only-key-of-32-byte")),
            401,
        ),
    ]
}

fn send_marker_requests(addr: &str) {
    for (path, headers, status) in marker_requests() {
        let headers: Vec<String> = headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect();
        let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
        let response = get(addr, &path, &headers);
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
    }
}

fn assert_no_marker(output: &str) {
    for marker in MARKERS {
        assert!(!output.contains(marker), "{marker} is in {output}");
    }
    for marker in token_markers() {
        assert!(!output.contains(&marker), "{marker} is in {output}");
    }
}

#[test]
fn test_trace_logs_hold_no_secret_header_value_or_query() {
    let dir = work_dir("marker-logs");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    marker_config(&dir, &upstream);
    let addr = free_addr();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--log-level", "trace"],
        &[
            ("RAPIG_MARKER_KEY", MARKERS[0]),
            ("RAPIG_MARKER_JWT", JWT_MARKER_KEY),
        ],
        &addr,
    );

    send_marker_requests(&addr);
    let output = output_of(child);

    assert_no_marker(&output);
    let unauthorized: Vec<&str> = output
        .lines()
        .filter(|line| line.contains(r#""http.status_code":401"#))
        .collect();
    assert_eq!(unauthorized.len(), 2, "{output}");
    assert!(
        unauthorized[0].contains(r#""gateway.auth_header":"x-key""#),
        "{output}"
    );
    assert!(
        unauthorized[1].contains(r#""gateway.auth_failure":"signature""#),
        "{output}"
    );
    assert!(output.contains(r#""http.status_code":502"#), "{output}");
    assert_eq!(
        output.matches(r#""http.status_code":200"#).count(),
        5,
        "{output}"
    );
    assert!(output.contains(r#""level":"TRACE""#), "{output}");
}

#[test]
fn test_secret_source_error_holds_no_marker() {
    let dir = work_dir("marker-startup");
    locked_config(&dir, "127.0.0.1:1", r#""expected_value_file": "key.txt""#);
    fs::write(dir.join("key.txt"), "mkstartup80\n\n").unwrap();

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["endpoints[0].auth.expected_value_file"]);
    assert!(!output.contains("mkstartup80"), "{output}");
}

#[test]
fn test_endpoint_path_out_of_canonical_form_exits_with_one_error_line() {
    let dir = work_dir("canonical-path");
    fs::write(
        dir.join("config.json"),
        r#"{ "endpoints": [{ "base": "http://host", "path": "/api/%61dmin" }] }"#,
    )
    .unwrap();

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["endpoints[0].path must be in canonical form"]);
}

#[test]
fn test_cors_star_with_credentials_exits_with_one_error_line() {
    let dir = work_dir("cors-star-credentials");
    fs::write(
        dir.join("config.json"),
        r#"{ "endpoints": [{ "base": "http://host", "path": "/a",
             "cors": { "allow_origins": ["*"], "allow_methods": ["GET"], "allow_credentials": true } }] }"#,
    )
    .unwrap();

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["endpoints[0].cors.allow_credentials"]);
    assert!(!output.contains("Invalid CORS configuration"), "{output}");
}

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn tls_args<'a>(addr: &'a str, cert: &'a str, key: &'a str) -> Vec<&'a str> {
    vec!["--listen-addr", addr, "--tls-cert", cert, "--tls-key", key]
}

fn tls_client(addr: &str, http1: bool) -> reqwest::Client {
    let cert = reqwest::Certificate::from_pem(&fs::read(fixture("tls-cert.pem")).unwrap()).unwrap();
    let mut builder = reqwest::Client::builder()
        .tls_certs_only([cert])
        .resolve("localhost", addr.parse().unwrap())
        .retry(reqwest::retry::never());
    if http1 {
        builder = builder.http1_only();
    }
    builder.build().unwrap()
}

fn https_url(addr: &str, path: &str) -> String {
    let port = addr.rsplit(':').next().unwrap();
    format!("https://localhost:{port}{path}")
}

fn key_lines(name: &str) -> Vec<String> {
    fs::read_to_string(fixture(name))
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .map(str::to_string)
        .collect()
}

fn assert_no_key_line(output: &str) {
    for name in ["tls-key.pem", "jwt-es256-private.pem"] {
        for line in key_lines(name) {
            assert!(!output.contains(&line), "a line of {name} is in {output}");
        }
    }
}

fn listening_line(output: &str) -> &str {
    output
        .lines()
        .find(|line| line.contains("Gateway listening on"))
        .unwrap_or_else(|| panic!("{output}"))
}

#[test]
fn test_tls_settings_serve_https_only() {
    let dir = work_dir("tls-serves");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let (cert, key) = (fixture("tls-cert.pem"), fixture("tls-key.pem"));
    let runtime = tokio::runtime::Runtime::new().unwrap();

    let addr = free_addr();
    let child = serving_gateway(&dir, &tls_args(&addr, &cert, &key), &[], &addr);
    runtime.block_on(async {
        for (path, http1) in [("/healthz", false), ("/readyz", true)] {
            let response = tls_client(&addr, http1)
                .get(https_url(&addr, path))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            assert!(response.headers().contains_key("x-request-id"));
            assert_eq!(response.text().await.unwrap(), "ok");
        }
    });
    let plain = get(&addr, "/healthz", &[]);
    assert!(!plain.starts_with("HTTP/"), "{plain}");
    let mut stalled = TcpStream::connect(&addr).unwrap();
    stalled.write_all(b"\x16\x03\x01\x00\x05hello").unwrap();
    drop(stalled);
    sleep(Duration::from_millis(100));
    let output = output_of(child);
    assert!(
        listening_line(&output).contains(r#""gateway.tls":true"#),
        "{output}"
    );
    assert_eq!(output.lines().count(), 1, "{output}");

    let addr = free_addr();
    let variables = [
        ("RAPIG_TLS_CERT", cert.as_str()),
        ("RAPIG_TLS_KEY", key.as_str()),
    ];
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &variables, &addr);
    runtime.block_on(async {
        let response = tls_client(&addr, false)
            .get(https_url(&addr, "/healthz"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
    });
    drop(child);

    let addr = free_addr();
    let variables = [
        ("RAPIG_TLS_CERT", "missing.pem"),
        ("RAPIG_TLS_KEY", key.as_str()),
    ];
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--tls-cert", &cert],
        &variables,
        &addr,
    );
    runtime.block_on(async {
        let response = tls_client(&addr, false)
            .get(https_url(&addr, "/healthz"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
    });
    drop(child);
}

#[test]
fn test_without_tls_settings_the_gateway_serves_plain_http() {
    let dir = work_dir("tls-off");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();

    for variables in [
        &[][..],
        &[("RAPIG_TLS_CERT", ""), ("RAPIG_TLS_KEY", "")][..],
    ] {
        let addr = free_addr();
        let child = serving_gateway(&dir, &["--listen-addr", &addr], variables, &addr);
        let response = get(&addr, "/healthz", &[]);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let output = output_of(child);
        assert!(
            listening_line(&output).contains(r#""gateway.tls":false"#),
            "{output}"
        );
    }
}

#[test]
fn test_one_tls_setting_alone_exits_with_one_error_line() {
    let dir = work_dir("tls-one-setting");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    type Variables<'a> = &'a [(&'a str, &'a str)];
    let cases: [(&[&str], Variables); 4] = [
        (&["--tls-cert", "a.pem"], &[]),
        (&["--tls-key=k.pem"], &[]),
        (&[], &[("RAPIG_TLS_KEY", "k.pem")]),
        (&[], &[("RAPIG_TLS_CERT", ""), ("RAPIG_TLS_KEY", "k.pem")]),
    ];

    for (args, variables) in cases {
        let (code, output) = run_gateway(&dir, args, variables);
        assert_eq!(code, Some(1), "{output}");
        assert_one_error_line(&output, &["--tls-cert", "--tls-key"]);
    }
}

#[test]
fn test_unusable_tls_files_exit_with_one_error_line_without_the_key() {
    let dir = work_dir("tls-bad-files");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    fs::write(dir.join("hello.pem"), "hello").unwrap();
    let (cert, key) = (fixture("tls-cert.pem"), fixture("tls-key.pem"));
    let other_key = fixture("jwt-es256-private.pem");
    let cases = [
        (
            "missing.pem",
            key.as_str(),
            r#""gateway.tls_cert":"missing.pem""#,
            "No such file or directory",
        ),
        (
            "hello.pem",
            key.as_str(),
            r#""gateway.tls_cert":"hello.pem""#,
            "no certificate found",
        ),
        (
            cert.as_str(),
            cert.as_str(),
            "gateway.tls_key",
            "no private key found",
        ),
        (
            cert.as_str(),
            other_key.as_str(),
            "gateway.tls_key",
            "does not match",
        ),
    ];

    for (cert, key, field, cause) in cases {
        let addr = free_addr();
        let (code, output) = run_gateway(&dir, &tls_args(&addr, cert, key), &[]);
        assert_eq!(code, Some(1), "{output}");
        assert_one_error_line(&output, &[field, cause]);
        assert_no_key_line(&output);
    }
}

#[test]
fn test_tls_shutdown_drains_like_plain_connections() {
    let dir = work_dir("tls-drain");
    let (cert, key) = (fixture("tls-cert.pem"), fixture("tls-key.pem"));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (slow, accepted) = upstream(Some(Duration::from_secs(1)));
    config_to(&dir, &slow);

    let addr = free_addr();
    let child = serving_gateway(&dir, &tls_args(&addr, &cert, &key), &[], &addr);
    let client = tls_client(&addr, false);
    let in_flight = runtime.spawn(client.get(https_url(&addr, "/up")).send());
    accepted
        .recv_timeout(Duration::from_secs(5))
        .expect("the request did not reach the upstream");
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    sleep(Duration::from_millis(200));
    let refused = TcpStream::connect(&addr);
    let response = runtime.block_on(in_flight).unwrap().unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(runtime.block_on(response.text()).unwrap(), "slow ok");
    let (code, exited, output) = exit_within(child, Duration::from_secs(5));
    assert!(
        refused.is_err(),
        "a new connection was accepted while draining"
    );
    assert_eq!(code, Some(0), "{output}");
    assert!(exited - signalled < Duration::from_secs(5), "{output}");

    let (silent, accepted) = upstream(None);
    config_to(&dir, &silent);
    let addr = free_addr();
    let mut args = tls_args(&addr, &cert, &key);
    args.extend(["--shutdown-timeout", "1"]);
    let child = serving_gateway(&dir, &args, &[], &addr);
    let client = tls_client(&addr, true);
    let _in_flight = runtime.spawn(client.get(https_url(&addr, "/up")).send());
    accepted
        .recv_timeout(Duration::from_secs(5))
        .expect("the request did not reach the upstream");
    let signalled = Instant::now();
    send_signal(&child, "TERM");
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));
    assert_eq!(code, Some(0), "{output}");
    let drained = exited - signalled;
    assert!(drained >= Duration::from_secs(1), "{drained:?} {output}");
    assert!(drained < Duration::from_secs(4), "{drained:?} {output}");
    assert!(output.contains("Shutdown timeout passed"), "{output}");

    let addr = free_addr();
    let child = serving_gateway(&dir, &tls_args(&addr, &cert, &key), &[], &addr);
    let client = tls_client(&addr, true);
    let response = runtime
        .block_on(client.get(https_url(&addr, "/healthz")).send())
        .unwrap();
    assert_eq!(response.status(), 200);
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(5));
    assert_eq!(code, Some(0), "{output}");
    assert!(exited - signalled < Duration::from_secs(2), "{output}");
    drop(client);
}

#[test]
fn test_tls_trace_logs_hold_no_marker_and_no_key() {
    let dir = work_dir("tls-marker-logs");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    marker_config(&dir, &upstream);
    let (cert, key) = (fixture("tls-cert.pem"), fixture("tls-key.pem"));
    let addr = free_addr();
    let mut args = tls_args(&addr, &cert, &key);
    args.extend(["--log-level", "trace"]);
    let child = serving_gateway(
        &dir,
        &args,
        &[
            ("RAPIG_MARKER_KEY", MARKERS[0]),
            ("RAPIG_MARKER_JWT", JWT_MARKER_KEY),
        ],
        &addr,
    );

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        for http1 in [true, false] {
            let client = tls_client(&addr, http1);
            for (path, headers, status) in marker_requests() {
                let mut request = client.get(https_url(&addr, &path));
                for (name, value) in headers {
                    request = request.header(name, value);
                }
                let response = request.send().await.unwrap();
                assert_eq!(response.status(), status, "{path}");
                let expected = if http1 {
                    reqwest::Version::HTTP_11
                } else {
                    reqwest::Version::HTTP_2
                };
                assert_eq!(response.version(), expected);
            }
        }
    });
    let output = output_of(child);

    assert_no_marker(&output);
    assert_no_key_line(&output);
    assert_eq!(
        output.matches(r#""http.status_code":502"#).count(),
        2,
        "{output}"
    );
    assert!(output.contains(r#""level":"TRACE""#), "{output}");
}

fn special_file_cases(dir: &Path) -> Vec<String> {
    let mut paths = vec![dir.join("a-directory").to_string_lossy().into_owned()];
    fs::create_dir_all(&paths[0]).unwrap();
    #[cfg(unix)]
    {
        let fifo = dir.join("a-fifo");
        let _ = fs::remove_file(&fifo);
        let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());
        paths.push(fifo.to_string_lossy().into_owned());
    }
    paths
}

#[test]
fn test_files_that_are_not_regular_stop_the_start_at_once() {
    let dir = work_dir("special-files");
    let (cert, key) = (fixture("tls-cert.pem"), fixture("tls-key.pem"));

    for special in special_file_cases(&dir) {
        let cases: [(String, Vec<String>, &str); 5] = [
            (
                format!(
                    r#"{{ "endpoints": [{{ "base": "http://a", "path": "/a",
                         "auth": {{ "header_name": "x-key", "expected_value_file": "{special}" }} }}] }}"#
                ),
                vec![],
                "endpoints[0].auth.expected_value_file",
            ),
            (
                format!(
                    r#"{{ "endpoints": [{{ "base": "http://a", "path": "/a",
                         "auth": {{ "jwt": {{ "algorithm": "RS256", "key_file": "{special}" }} }} }}] }}"#
                ),
                vec![],
                "endpoints[0].auth.jwt.key_file",
            ),
            (
                EMPTY_CONFIG.to_string(),
                vec![
                    "--tls-cert".into(),
                    special.clone(),
                    "--tls-key".into(),
                    key.clone(),
                ],
                "gateway.tls_cert",
            ),
            (
                EMPTY_CONFIG.to_string(),
                vec![
                    "--tls-cert".into(),
                    cert.clone(),
                    "--tls-key".into(),
                    special.clone(),
                ],
                "gateway.tls_key",
            ),
            (
                EMPTY_CONFIG.to_string(),
                vec!["--config".into(), special.clone()],
                "gateway.config_path",
            ),
        ];
        for (config, args, field) in cases {
            fs::write(dir.join("config.json"), config).unwrap();
            let args: Vec<&str> = args.iter().map(String::as_str).collect();

            let started = Instant::now();
            let (code, output) = run_gateway(&dir, &args, &[]);

            assert!(
                started.elapsed() < Duration::from_secs(5),
                "{special}: {output}"
            );
            assert_eq!(code, Some(1), "{special}: {output}");
            assert_one_error_line(&output, &[field, "not a regular file"]);
        }
    }
}

#[cfg(target_os = "linux")]
fn socket_count(child: &Gateway) -> usize {
    let pid = child.child.id();
    let inodes: Vec<String> = fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .filter_map(|entry| fs::read_link(entry.ok()?.path()).ok())
        .filter_map(|target| {
            let target = target.to_string_lossy().into_owned();
            Some(
                target
                    .strip_prefix("socket:[")?
                    .strip_suffix(']')?
                    .to_string(),
            )
        })
        .collect();
    ["tcp", "tcp6"]
        .iter()
        .filter_map(|table| fs::read_to_string(format!("/proc/{pid}/net/{table}")).ok())
        .flat_map(|table| {
            table
                .lines()
                .skip(1)
                .map(|line| {
                    line.split_whitespace()
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        })
        .filter(|fields| fields.get(3).is_some_and(|state| state == "0A"))
        .filter(|fields| fields.get(9).is_some_and(|inode| inodes.contains(inode)))
        .count()
}

#[test]
fn test_metrics_address_is_resolved_like_every_setting() {
    let dir = work_dir("metrics-addr");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();

    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);
    #[cfg(target_os = "linux")]
    assert_eq!(socket_count(&child), 1);
    let response = get(&addr, "/metrics", &[]);
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    let output = output_of(child);
    assert!(
        listening_line(&output).contains(r#""gateway.metrics":false"#),
        "{output}"
    );

    let (flag_addr, variable_addr) = (free_addr(), free_addr());
    let cases = [
        (
            vec!["--metrics-addr", flag_addr.as_str()],
            vec![],
            Some(&flag_addr),
        ),
        (
            vec![],
            vec![("RAPIG_METRICS_ADDR", variable_addr.as_str())],
            Some(&variable_addr),
        ),
        (vec![], vec![("RAPIG_METRICS_ADDR", "")], None),
        (
            vec!["--metrics-addr", flag_addr.as_str()],
            vec![("RAPIG_METRICS_ADDR", variable_addr.as_str())],
            Some(&flag_addr),
        ),
    ];
    for (flags, variables, served) in cases {
        let addr = free_addr();
        let mut args = vec!["--listen-addr", addr.as_str()];
        args.extend(flags);
        let child = serving_gateway(&dir, &args, &variables, &addr);
        #[cfg(target_os = "linux")]
        assert_eq!(socket_count(&child), 1 + usize::from(served.is_some()));
        if let Some(metrics_addr) = served {
            let response = get(metrics_addr, "/metrics", &[]);
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            assert!(
                response.contains("content-type: text/plain; version=0.0.4"),
                "{response}"
            );
        }
        for unused in [&flag_addr, &variable_addr] {
            if served != Some(unused) {
                assert!(TcpStream::connect(unused).is_err(), "{unused} is served");
            }
        }
        let output = output_of(child);
        assert!(
            listening_line(&output).contains(&format!(r#""gateway.metrics":{}"#, served.is_some())),
            "{args:?} {variables:?}: {output}"
        );
        assert!(!output.contains("/metrics"), "{output}");
    }
}

#[test]
fn test_unusable_metrics_address_exits_with_one_error_line() {
    let dir = work_dir("metrics-addr-unusable");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();

    let addr = free_addr();
    let (code, output) = run_gateway(
        &dir,
        &["--listen-addr", &addr, "--metrics-addr", "not-an-address"],
        &[],
    );
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &[r#""gateway.metrics_addr":"not-an-address""#]);

    let addr = free_addr();
    let (code, output) = run_gateway(
        &dir,
        &["--listen-addr", &addr, "--metrics-addr", &addr],
        &[],
    );
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &[
            &format!(r#""gateway.metrics_addr":"{addr}""#),
            "Address already in use",
        ],
    );

    let (addr, held) = (free_addr(), free_addr());
    let holder = {
        let _forking = forking();
        TcpListener::bind(&held).unwrap()
    };
    let (code, output) = run_gateway(
        &dir,
        &["--listen-addr", &addr, "--metrics-addr", &held],
        &[],
    );
    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &[
            &format!(r#""gateway.metrics_addr":"{held}""#),
            "Address already in use",
        ],
    );
    assert!(
        TcpStream::connect(&addr).is_err(),
        "the listen address is left open"
    );
    let _forking = forking();
    drop(holder);
}

#[test]
fn test_metrics_address_serves_plain_http_beside_tls() {
    let dir = work_dir("metrics-tls");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let (cert, key) = (fixture("tls-cert.pem"), fixture("tls-key.pem"));
    let (addr, metrics_addr) = (free_addr(), free_addr());
    let mut args = tls_args(&addr, &cert, &key);
    args.extend(["--metrics-addr", &metrics_addr]);

    let child = serving_gateway(&dir, &args, &[], &addr);
    let response = get(&metrics_addr, "/metrics", &[]);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let plain = get(&addr, "/metrics", &[]);
    assert!(!plain.starts_with("HTTP/"), "{plain}");
    let output = output_of(child);
    let listening = listening_line(&output);
    assert!(listening.contains(r#""gateway.tls":true"#), "{output}");
    assert!(listening.contains(r#""gateway.metrics":true"#), "{output}");
}

fn read_head(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut seen = Vec::new();
    let mut chunk = [0u8; 1024];
    while !seen.windows(4).any(|window| window == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(read) if read > 0 => seen.extend_from_slice(&chunk[..read]),
            _ => break,
        }
    }
    String::from_utf8_lossy(&seen).into_owned()
}

#[test]
fn test_shutdown_closes_the_metrics_address_without_waiting_for_it() {
    let dir = work_dir("metrics-shutdown");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let (addr, metrics_addr) = (free_addr(), free_addr());
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--metrics-addr", &metrics_addr],
        &[],
        &addr,
    );

    let mut scrape = TcpStream::connect(&metrics_addr).unwrap();
    scrape
        .write_all(b"GET /metrics HTTP/1.1\r\nHost: metrics\r\n\r\n")
        .unwrap();
    let head = read_head(&mut scrape);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(5));
    assert_eq!(code, Some(0), "{output}");
    assert!(exited - signalled < Duration::from_secs(2), "{output}");
    assert!(!output.contains("Shutdown timeout passed"), "{output}");
    assert!(TcpStream::connect(&metrics_addr).is_err());
    drop(scrape);

    let (slow, accepted) = upstream(Some(Duration::from_secs(1)));
    config_to(&dir, &slow);
    let (addr, metrics_addr) = (free_addr(), free_addr());
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--metrics-addr", &metrics_addr],
        &[],
        &addr,
    );
    let client = request_in_flight(&addr, &accepted);
    send_signal(&child, "TERM");
    let response = client.join().unwrap();
    let (code, _, output) = exit_within(child, Duration::from_secs(5));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}{output}");
    assert!(response.ends_with("slow ok"), "{response}");
    assert_eq!(code, Some(0), "{output}");
}

struct Collector {
    addr: String,
    connections: mpsc::Receiver<()>,
    bodies: mpsc::Receiver<(String, String)>,
}

fn collector(answer: &'static str) -> Collector {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (connected, connections) = mpsc::channel();
    let (received, bodies) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let _ = connected.send(());
            let received = received.clone();
            thread::spawn(move || {
                let mut seen = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let text = String::from_utf8_lossy(&seen).into_owned();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let length: usize = text[..head_end]
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(|value| value.trim().parse().unwrap())
                            })
                            .unwrap_or(0);
                        if seen.len() >= head_end + 4 + length {
                            let head = text[..head_end].to_string();
                            let body =
                                String::from_utf8_lossy(&seen[head_end + 4..head_end + 4 + length])
                                    .into_owned();
                            let _ = received.send((head, body));
                            if answer.is_empty() {
                                sleep(Duration::from_secs(60));
                                return;
                            }
                            let _ = stream.write_all(answer.as_bytes());
                            seen.drain(..head_end + 4 + length);
                            continue;
                        }
                    }
                    match stream.read(&mut chunk) {
                        Ok(read) if read > 0 => seen.extend_from_slice(&chunk[..read]),
                        _ => return,
                    }
                }
            });
        }
    });
    Collector {
        addr,
        connections,
        bodies,
    }
}

const COLLECTOR_OK: &str =
    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";

fn echo_upstream() -> (String, mpsc::Receiver<String>) {
    echo_upstream_at("127.0.0.1")
}

fn echo_upstream_at(ip: &str) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind((ip, 0)).unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (seen_tx, seen) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let seen_tx = seen_tx.clone();
            thread::spawn(move || {
                let mut head = Vec::new();
                let mut chunk = [0u8; 1024];
                while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(read) if read > 0 => head.extend_from_slice(&chunk[..read]),
                        _ => return,
                    }
                }
                let _ = seen_tx.send(String::from_utf8_lossy(&head).to_ascii_lowercase());
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            });
        }
    });
    (addr, seen)
}

fn up_config(dir: &Path, upstream: &str) {
    fs::write(
        dir.join("config.json"),
        format!(r#"{{ "endpoints": [{{ "base": "http://{upstream}", "path": "/up" }}] }}"#),
    )
    .unwrap();
}

#[test]
fn test_otlp_endpoint_is_resolved_like_every_setting() {
    let dir = work_dir("otlp-endpoint");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let flag_url = format!("http://{}", free_addr());
    let cases = [
        (vec![], vec![], false),
        (vec!["--otlp-endpoint", flag_url.as_str()], vec![], true),
        (
            vec![],
            vec![("RAPIG_OTLP_ENDPOINT", flag_url.as_str())],
            true,
        ),
        (vec![], vec![("RAPIG_OTLP_ENDPOINT", "")], false),
        (
            vec!["--otlp-endpoint", flag_url.as_str()],
            vec![("RAPIG_OTLP_ENDPOINT", "not a url")],
            true,
        ),
    ];
    for (flags, variables, tracing) in cases {
        let addr = free_addr();
        let mut args = vec!["--listen-addr", addr.as_str()];
        args.extend(flags);
        let child = serving_gateway(&dir, &args, &variables, &addr);
        let response = get(&addr, "/healthz", &[]);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let output = output_of(child);
        assert!(
            listening_line(&output).contains(&format!(r#""gateway.tracing":{tracing}"#)),
            "{args:?} {variables:?}: {output}"
        );
    }
}

#[test]
fn test_otel_variables_do_not_turn_tracing_on() {
    let dir = work_dir("otel-variables");
    let (upstream, seen) = echo_upstream();
    up_config(&dir, &upstream);
    let collector = collector(COLLECTOR_OK);
    let url = format!("http://{}", collector.addr);
    let addr = free_addr();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr],
        &[
            ("OTEL_EXPORTER_OTLP_ENDPOINT", url.as_str()),
            ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", url.as_str()),
        ],
        &addr,
    );

    let response = get(&addr, "/up", &[]);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let head = seen.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!head.contains("traceparent"), "{head}");
    assert!(
        collector
            .connections
            .recv_timeout(Duration::from_secs(1))
            .is_err()
    );
    assert!(collector.bodies.try_recv().is_err());
    let output = output_of(child);
    assert!(
        listening_line(&output).contains(r#""gateway.tracing":false"#),
        "{output}"
    );
}

#[test]
fn test_a_collector_that_is_not_there_does_not_stop_the_gateway() {
    let dir = work_dir("otlp-absent");
    let (upstream, seen) = echo_upstream();
    up_config(&dir, &upstream);
    let (addr, absent) = (free_addr(), format!("http://{}", free_addr()));
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--otlp-endpoint", &absent],
        &[],
        &addr,
    );

    let response = get(&addr, "/up", &[]);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let head = seen.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(head.contains("traceparent: 00-"), "{head}");
    let output = output_of(child);
    assert!(
        listening_line(&output).contains(r#""gateway.tracing":true"#),
        "{output}"
    );
}

#[test]
fn test_unusable_otlp_endpoint_exits_with_one_error_line_without_the_value() {
    let dir = work_dir("otlp-unusable");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let cases = [
        ("collector:4318", "absolute http or https URL"),
        ("ftp://collector", "absolute http or https URL"),
        ("http://", "absolute http or https URL"),
        ("not a url", "absolute http or https URL"),
        ("http://user:hunter7@collector:4318", "user information"),
        ("http://collector:4318?key=hunter7", "query string"),
        ("http://collector:4318#hunter7", "fragment"),
        ("http://collector:4318/v1/traces", "without `/v1/traces`"),
        ("http://collector:4318/v1/traces/", "without `/v1/traces`"),
        (
            "http://collector:4318/otlp/v1/traces",
            "without `/v1/traces`",
        ),
    ];
    for (value, rule) in cases {
        for (args, variables) in [
            (vec!["--otlp-endpoint", value], vec![]),
            (vec![], vec![("RAPIG_OTLP_ENDPOINT", value)]),
        ] {
            let (code, output) = run_gateway(&dir, &args, &variables);
            assert_eq!(code, Some(1), "{value}: {output}");
            assert_one_error_line(&output, &["--otlp-endpoint", rule]);
            assert!(!output.contains("hunter7"), "{output}");
            assert!(!output.contains(value), "{output}");
        }
    }

    for value in [
        "http://collector:4318",
        "http://collector:4318/",
        "https://collector.example/otlp",
    ] {
        let addr = free_addr();
        let child = serving_gateway(
            &dir,
            &["--listen-addr", &addr, "--otlp-endpoint", value],
            &[],
            &addr,
        );
        let output = output_of(child);
        assert!(
            listening_line(&output).contains(r#""gateway.tracing":true"#),
            "{output}"
        );
    }
}

#[test]
fn test_spans_bypass_the_proxy_variables() {
    let dir = work_dir("otlp-no-proxy");
    let (upstream, _seen) = echo_upstream_at("127.0.0.2");
    up_config(&dir, &upstream);
    let proxy = collector(COLLECTOR_OK);
    let collector = collector(COLLECTOR_OK);
    let proxy_url = format!("http://{}", proxy.addr);
    let otlp = format!("http://{}", collector.addr);
    let addr = free_addr();
    let mut variables = Vec::new();
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        variables.push((name.to_string(), proxy_url.clone()));
        variables.push((name.to_ascii_lowercase(), proxy_url.clone()));
    }
    variables.push(("NO_PROXY".to_string(), "127.0.0.2".to_string()));
    variables.push(("no_proxy".to_string(), "127.0.0.2".to_string()));
    let variables: Vec<(&str, &str)> = variables
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--otlp-endpoint", &otlp],
        &variables,
        &addr,
    );

    let response = get(&addr, "/up", &[]);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    send_signal(&child, "TERM");
    let (code, _, output) = exit_within(child, Duration::from_secs(5));
    assert_eq!(code, Some(0), "{output}");
    let (head, body) = collector
        .bodies
        .try_recv()
        .expect("the collector received no span");
    assert!(head.starts_with("POST /v1/traces "), "{head}");
    assert!(body.contains(r#""name":"GET /up""#), "{body}");
    assert!(proxy.connections.try_recv().is_err());
}

fn traced_gateway(dir: &Path, collector: &str, timeout: &str) -> (Gateway, String) {
    let addr = free_addr();
    let child = serving_gateway(
        dir,
        &[
            "--listen-addr",
            &addr,
            "--otlp-endpoint",
            collector,
            "--shutdown-timeout",
            timeout,
        ],
        &[],
        &addr,
    );
    (child, addr)
}

#[test]
fn test_waiting_spans_are_sent_before_the_exit() {
    let dir = work_dir("flush-spans");
    let (echo, _seen) = echo_upstream();
    up_config(&dir, &echo);
    let collector = collector(COLLECTOR_OK);
    let otlp = format!("http://{}", collector.addr);

    let addr = free_addr();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--otlp-endpoint", &otlp],
        &[],
        &addr,
    );
    let response = get(&addr, "/up", &[]);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));
    assert_eq!(code, Some(0), "{output}");
    assert!(exited - signalled < Duration::from_secs(5), "{output}");
    let (_, body) = collector
        .bodies
        .try_recv()
        .expect("no span before the exit");
    assert!(body.contains(r#""name":"GET /up""#), "{body}");
    assert!(!output.contains("Trace flush did not finish"), "{output}");

    let (slow, accepted) = upstream(Some(Duration::from_secs(1)));
    config_to(&dir, &slow);
    let addr = free_addr();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--otlp-endpoint", &otlp],
        &[],
        &addr,
    );
    let client = request_in_flight(&addr, &accepted);
    send_signal(&child, "TERM");
    let response = client.join().unwrap();
    let (code, _, output) = exit_within(child, Duration::from_secs(10));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}{output}");
    assert!(response.ends_with("slow ok"), "{response}");
    assert_eq!(code, Some(0), "{output}");
    let (_, body) = collector
        .bodies
        .try_recv()
        .expect("no span of the request in flight");
    assert!(body.contains(r#""name":"GET /up""#), "{body}");
}

#[test]
fn test_the_flush_ends_at_the_shutdown_timeout_or_a_second_signal() {
    let dir = work_dir("flush-limits");
    let (upstream, _seen) = echo_upstream();
    up_config(&dir, &upstream);
    let silent = collector("");
    let otlp = format!("http://{}", silent.addr);

    let (child, addr) = traced_gateway(&dir, &otlp, "2");
    assert!(get(&addr, "/up", &[]).starts_with("HTTP/1.1 200"));
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));
    assert_eq!(code, Some(0), "{output}");
    let flushed = exited - signalled;
    assert!(flushed >= Duration::from_secs(1), "{flushed:?} {output}");
    assert!(flushed < Duration::from_secs(4), "{flushed:?} {output}");
    let warned: Vec<&str> = output
        .lines()
        .filter(|line| line.contains("Trace flush did not finish"))
        .collect();
    assert_eq!(warned.len(), 1, "{output}");
    assert!(warned[0].contains(r#""level":"WARN""#), "{output}");
    assert!(silent.bodies.try_recv().is_ok(), "the flush sent nothing");

    let (child, addr) = traced_gateway(&dir, &otlp, "0");
    assert!(get(&addr, "/up", &[]).starts_with("HTTP/1.1 200"));
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));
    assert_eq!(code, Some(0), "{output}");
    assert!(exited - signalled < Duration::from_secs(1), "{output}");

    let (child, addr) = traced_gateway(&dir, &otlp, "20");
    assert!(get(&addr, "/up", &[]).starts_with("HTTP/1.1 200"));
    send_signal(&child, "TERM");
    sleep(Duration::from_millis(500));
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));
    assert_eq!(code, Some(0), "{output}");
    assert!(exited - signalled < Duration::from_secs(2), "{output}");

    let closed = format!("http://{}", free_addr());
    let (child, addr) = traced_gateway(&dir, &closed, "25");
    assert!(get(&addr, "/up", &[]).starts_with("HTTP/1.1 200"));
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));
    assert_eq!(code, Some(0), "{output}");
    assert!(exited - signalled < Duration::from_secs(2), "{output}");
    assert!(output.contains("Trace export failed"), "{output}");
}

#[test]
fn test_traced_logs_spans_and_metrics_hold_no_marker() {
    let dir = work_dir("marker-traced");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    marker_config(&dir, &upstream);
    let collector = collector(COLLECTOR_OK);
    let otlp = format!("http://{}", collector.addr);
    let (addr, metrics_addr) = (free_addr(), free_addr());
    let child = serving_gateway(
        &dir,
        &[
            "--listen-addr",
            &addr,
            "--log-level",
            "trace",
            "--otlp-endpoint",
            &otlp,
            "--metrics-addr",
            &metrics_addr,
        ],
        &[
            ("RAPIG_MARKER_KEY", MARKERS[0]),
            ("RAPIG_MARKER_JWT", JWT_MARKER_KEY),
        ],
        &addr,
    );

    let traceparent = "traceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    for (index, (path, headers, status)) in marker_requests().into_iter().enumerate() {
        let mut lines: Vec<String> = headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect();
        lines.push(traceparent.to_string());
        lines.push(format!("tracestate: {}=1", MARKERS[index % MARKERS.len()]));
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let response = get(&addr, &path, &lines);
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
    }
    let metrics = get(&metrics_addr, "/metrics", &[]);
    assert!(metrics.starts_with("HTTP/1.1 200"), "{metrics}");
    send_signal(&child, "TERM");
    let (code, _, output) = exit_within(child, Duration::from_secs(10));
    assert_eq!(code, Some(0), "{output}");

    let bodies: Vec<String> = collector.bodies.try_iter().map(|(_, body)| body).collect();
    assert!(
        bodies.iter().any(|body| body.contains(r#""spanId""#)),
        "the collector received no span"
    );
    assert_no_marker(&output);
    assert_no_marker(&metrics);
    for body in &bodies {
        assert_no_marker(body);
    }
    assert!(output.contains(r#""level":"TRACE""#), "{output}");
}

#[test]
fn test_an_empty_exporter_never_warns_that_the_flush_did_not_finish() {
    let dir = work_dir("flush-empty");
    let collector = collector(COLLECTOR_OK);
    let otlp = format!("http://{}", collector.addr);

    let (silent, accepted) = upstream(None);
    config_to(&dir, &silent);
    let (child, addr) = traced_gateway(&dir, &otlp, "1");
    let _client = request_in_flight(&addr, &accepted);
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));
    assert_eq!(code, Some(0), "{output}");
    let drained = exited - signalled;
    assert!(drained >= Duration::from_secs(1), "{drained:?} {output}");
    assert!(drained < Duration::from_secs(4), "{drained:?} {output}");
    assert!(output.contains("Shutdown timeout passed"), "{output}");
    assert!(!output.contains("Trace flush did not finish"), "{output}");

    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    for _ in 0..20 {
        let (child, _) = traced_gateway(&dir, &otlp, "0");
        send_signal(&child, "TERM");
        let signalled = Instant::now();
        let (code, exited, output) = exit_within(child, Duration::from_secs(5));
        assert_eq!(code, Some(0), "{output}");
        assert!(exited - signalled < Duration::from_secs(1), "{output}");
        assert!(!output.contains("Trace flush did not finish"), "{output}");
    }
    assert!(collector.bodies.try_recv().is_err());
}

const RELOADED: &str = r#""message":"Config reloaded""#;
const RELOAD_FAILED: &str = r#""message":"Config reload failed; the running config is kept""#;
const RELOAD_LINE: &str = r#""message":"Config reload"#;

fn wait_for_line(child: &Gateway, part: &str, limit: Duration) -> String {
    let deadline = Instant::now() + limit;
    loop {
        match child.lines.recv_timeout(Duration::from_millis(20)) {
            Ok(line) if line.contains(part) => return line,
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the gateway exited"),
        }
        assert!(
            Instant::now() < deadline,
            "no line with {part} in {limit:?}"
        );
    }
}

fn signal_reload(child: &Gateway) -> String {
    send_signal(child, "HUP");
    wait_for_line(child, RELOAD_LINE, Duration::from_secs(5))
}

fn count_lines(output: &str, part: &str) -> usize {
    output.lines().filter(|line| line.contains(part)).count()
}

fn routes_to(dir: &Path, upstream: &str, paths: &[&str]) {
    let endpoints: Vec<String> = paths
        .iter()
        .map(|path| format!(r#"{{ "base": "http://{upstream}", "path": "{path}" }}"#))
        .collect();
    fs::write(
        dir.join("config.json"),
        format!(r#"{{ "endpoints": [{}] }}"#, endpoints.join(", ")),
    )
    .unwrap();
}

fn assert_answers(addr: &str, path: &str, headers: &[&str], status: u16) {
    let response = get(addr, path, headers);
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status}")),
        "{path} {headers:?}: {response}"
    );
}

fn error_field(line: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(line).unwrap();
    value["error"].as_str().unwrap().to_string()
}

#[test]
fn test_sighup_loads_the_new_config_for_new_requests() {
    let dir = work_dir("reload-sighup");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    routes_to(&dir, &upstream, &["/a"]);
    let addr = free_addr();
    let mut child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);
    assert_answers(&addr, "/a", &[], 200);
    assert_answers(&addr, "/b", &[], 404);

    routes_to(&dir, &upstream, &["/b"]);
    let line = signal_reload(&child);
    assert!(line.contains(RELOADED), "{line}");
    assert!(line.contains(r#""level":"INFO""#), "{line}");
    assert!(
        line.contains(r#""gateway.config_path":"./config.json""#),
        "{line}"
    );
    assert!(
        line.contains(r#""gateway.reload_trigger":"SIGHUP""#),
        "{line}"
    );
    assert!(line.contains(r#""gateway.endpoints":1"#), "{line}");
    assert_answers(&addr, "/b", &[], 200);
    assert_answers(&addr, "/a", &[], 404);
    sleep(Duration::from_secs(1));
    assert!(!child.exited(), "the gateway exited after SIGHUP");

    let line = signal_reload(&child);
    assert!(line.contains(RELOADED), "{line}");
    assert_answers(&addr, "/b", &[], 200);
    assert_answers(&addr, "/a", &[], 404);
    assert_answers(&addr, "/healthz", &[], 200);
    sleep(Duration::from_secs(1));
    assert!(!child.exited(), "the gateway exited after SIGHUP");
    send_signal(&child, "TERM");
    let (code, _, output) = exit_within(child, Duration::from_secs(5));
    assert_eq!(code, Some(0), "{output}");
    assert_eq!(count_lines(&output, RELOADED), 2, "{output}");
    assert_eq!(count_lines(&output, RELOAD_LINE), 2, "{output}");
}

#[test]
fn test_request_in_flight_ends_on_the_config_it_started_with() {
    let dir = work_dir("reload-in-flight");
    let (slow, accepted) = upstream(Some(Duration::from_secs(1)));
    config_to(&dir, &slow);
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    let client = request_in_flight(&addr, &accepted);
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let line = signal_reload(&child);
    assert!(line.contains(RELOADED), "{line}");
    assert_answers(&addr, "/up", &[], 404);

    let response = client.join().unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("slow ok"), "{response}");
}

#[cfg(target_os = "linux")]
#[test]
fn test_reloads_close_no_connection_and_refuse_none() {
    let dir = work_dir("reload-connections");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let (addr, metrics_addr) = (free_addr(), free_addr());
    let mut child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--metrics-addr", &metrics_addr],
        &[],
        &addr,
    );
    let sockets = socket_count(&child);
    assert_eq!(sockets, 2);

    let pid = child.child.id().to_string();
    let signals = thread::spawn(move || {
        for _ in 0..20 {
            let _forking = forking();
            let status = Command::new("kill").args(["-HUP", &pid]).status().unwrap();
            assert!(status.success());
            drop(_forking);
            sleep(Duration::from_millis(100));
        }
    });
    let mut answered = 0;
    for _ in 0..100 {
        let response = get(&addr, "/healthz", &[]);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        answered += 1;
        sleep(Duration::from_millis(15));
    }
    signals.join().unwrap();
    assert_eq!(answered, 100);
    wait_for_line(&child, RELOADED, Duration::from_secs(5));
    sleep(Duration::from_millis(500));
    assert_eq!(socket_count(&child), sockets);
    let response = get(&metrics_addr, "/metrics", &[]);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(!child.exited());
}

#[test]
fn test_config_that_does_not_load_keeps_the_running_one() {
    let dir = work_dir("reload-failures");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    let config = dir.join("config.json");
    let with = |extra: &str| {
        format!(r#"{{ "endpoints": [{{ "base": "http://{upstream}", "path": "/a" }}{extra}] }}"#)
    };
    let auth = |auth: &str| {
        with(&format!(
            r#", {{ "base": "http://{upstream}", "path": "/new", "auth": {{ {auth} }} }}"#
        ))
    };
    fs::write(&config, with("")).unwrap();
    fs::write(dir.join("empty.txt"), "").unwrap();
    fs::write(dir.join("large.txt"), vec![b'k'; 65537]).unwrap();
    fs::copy(fixture("jwt-es256-private.pem"), dir.join("private.pem")).unwrap();
    let addr = free_addr();
    let mut child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    let cases: Vec<(&str, Option<String>, Vec<&str>)> = vec![
        ("removed", None, vec!["No such file or directory"]),
        ("directory", None, vec!["not a regular file"]),
        ("not json", Some("not json".into()), vec!["line 1 column"]),
        (
            "port",
            Some(with(r#", { "base": "http://h", "path": "/p", "port": 1 }"#)),
            vec!["unknown field `port`"],
        ),
        (
            "relative path",
            Some(with(r#", { "base": "http://h", "path": "a" }"#)),
            vec!["endpoints[1].path must start with `/`"],
        ),
        (
            "same path",
            Some(with(r#", { "base": "http://h", "path": "/a" }"#)),
            vec!["endpoints[0].path and endpoints[1].path are the same"],
        ),
        (
            "unset variable",
            Some(auth(
                r#""header_name": "x-key", "expected_value_env": "RAPIG_RELOAD_UNSET""#,
            )),
            vec![
                "endpoints[1].auth.expected_value_env",
                "RAPIG_RELOAD_UNSET",
                "not set",
            ],
        ),
        (
            "missing file",
            Some(auth(
                r#""header_name": "x-key", "expected_value_file": "missing.txt""#,
            )),
            vec![
                "endpoints[1].auth.expected_value_file",
                "missing.txt",
                "cannot be read",
            ],
        ),
        (
            "empty file",
            Some(auth(
                r#""header_name": "x-key", "expected_value_file": "empty.txt""#,
            )),
            vec![
                "endpoints[1].auth.expected_value_file",
                "empty.txt",
                "is empty",
            ],
        ),
        (
            "large file",
            Some(auth(
                r#""header_name": "x-key", "expected_value_file": "large.txt""#,
            )),
            vec!["large.txt", "larger than 65536 bytes"],
        ),
        (
            "private key",
            Some(auth(
                r#""jwt": { "algorithm": "ES256", "key_file": "private.pem" }"#,
            )),
            vec!["endpoints[1].auth.jwt.key_file holds a private key"],
        ),
        (
            "two problems",
            Some(with(
                r#", { "base": "http://h", "path": "b", "methods": [] }"#,
            )),
            vec![
                "endpoints[1].path must start with `/`",
                "endpoints[1].methods must not be empty",
            ],
        ),
        (
            "first valid",
            Some(with(&format!(
                r#", {{ "base": "http://{upstream}", "path": "/new" }}, {{ "base": "http://h", "path": "z" }}"#
            ))),
            vec!["endpoints[2].path must start with `/`"],
        ),
    ];

    for (index, (name, text, parts)) in cases.iter().enumerate() {
        match (name, text) {
            (&"removed", _) => fs::remove_file(&config).unwrap(),
            (&"directory", _) => {
                fs::remove_file(&config).unwrap();
                fs::create_dir(&config).unwrap();
            }
            (_, Some(text)) => fs::write(&config, text).unwrap(),
            (_, None) => unreachable!(),
        }

        let line = signal_reload(&child);
        assert!(line.contains(RELOAD_FAILED), "{name}: {line}");
        assert!(line.contains(r#""level":"ERROR""#), "{name}: {line}");
        assert!(
            line.contains(r#""gateway.config_path":"./config.json""#),
            "{name}: {line}"
        );
        assert!(
            line.contains(r#""gateway.reload_trigger":"SIGHUP""#),
            "{name}: {line}"
        );
        for part in parts {
            assert!(line.contains(part), "{name}: {part} is missing in {line}");
        }
        let (code, startup) = run_gateway(&dir, &["--listen-addr", &free_addr()], &[]);
        assert_eq!(code, Some(1), "{name}: {startup}");
        assert_eq!(error_field(&line), error_field(startup.trim()), "{name}");
        assert_answers(&addr, "/a", &[], 200);
        assert_answers(&addr, "/new", &[], 404);
        assert!(!child.exited(), "{name}: the gateway exited");

        if config.is_dir() {
            fs::remove_dir(&config).unwrap();
        }
        let added = format!("/n{index}");
        routes_to(&dir, &upstream, &["/a", &added]);
        let line = signal_reload(&child);
        assert!(line.contains(RELOADED), "{name}: {line}");
        assert_answers(&addr, &added, &[], 200);
    }

    let output = output_of(child);
    assert_eq!(count_lines(&output, RELOAD_FAILED), cases.len(), "{output}");
    assert_eq!(count_lines(&output, RELOADED), cases.len(), "{output}");
    assert!(!output.contains("panicked"), "{output}");
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |value, (at, byte)| {
            value | u32::from(*byte) << (16 - 8 * at)
        });
        for at in 0..4 {
            if at <= chunk.len() {
                text.push(ALPHABET[(value >> (18 - 6 * at) & 63) as usize] as char);
            } else {
                text.push('=');
            }
        }
    }
    text
}

fn generated_es256_key() -> (String, jsonwebtoken::EncodingKey) {
    use aws_lc_rs::encoding::AsDer;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};

    let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
    let public = base64(pair.public_key().as_der().unwrap().as_ref());
    let lines: Vec<&str> = public
        .as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect();
    let pem = format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        lines.join("\n")
    );
    let private = pair.to_pkcs8v1().unwrap();
    (
        pem,
        jsonwebtoken::EncodingKey::from_ec_der(private.as_ref()),
    )
}

fn es256_bearer(key: &jsonwebtoken::EncodingKey) -> String {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256),
        &serde_json::json!({ "exp": exp }),
        key,
    )
    .unwrap();
    format!("authorization: Bearer {token}")
}

fn fixture_es256_key() -> jsonwebtoken::EncodingKey {
    jsonwebtoken::EncodingKey::from_ec_pem(&fs::read(fixture("jwt-es256-private.pem")).unwrap())
        .unwrap()
}

fn secret_routes(dir: &Path, upstream: &str) {
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "endpoints": [
                {{ "base": "http://{upstream}", "path": "/file",
                   "auth": {{ "header_name": "x-key", "expected_value_file": "key.txt" }} }},
                {{ "base": "http://{upstream}", "path": "/env",
                   "auth": {{ "header_name": "x-key", "expected_value_env": "RAPIG_RELOAD_KEY" }} }},
                {{ "base": "http://{upstream}", "path": "/jwt",
                   "auth": {{ "jwt": {{ "algorithm": "ES256", "key_file": "jwt.pem" }} }} }}
            ] }}"#
        ),
    )
    .unwrap();
}

#[test]
fn test_reload_reads_the_secret_and_key_files_again() {
    let dir = work_dir("reload-secrets");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    secret_routes(&dir, &upstream);
    let (first_pem, first_key) = generated_es256_key();
    fs::write(dir.join("key.txt"), "first\n").unwrap();
    fs::write(dir.join("jwt.pem"), &first_pem).unwrap();
    let addr = free_addr();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr],
        &[("RAPIG_RELOAD_KEY", "from-env")],
        &addr,
    );
    let (first_token, fixture_token) =
        (es256_bearer(&first_key), es256_bearer(&fixture_es256_key()));
    assert_answers(&addr, "/file", &["x-key: first"], 200);
    assert_answers(&addr, "/env", &["x-key: from-env"], 200);
    assert_answers(&addr, "/jwt", &[&first_token], 200);
    assert_answers(&addr, "/jwt", &[&fixture_token], 401);

    fs::write(dir.join("key.txt"), "second\n").unwrap();
    fs::copy(fixture("jwt-es256-public.pem"), dir.join("jwt.pem")).unwrap();
    let line = signal_reload(&child);
    assert!(line.contains(RELOADED), "{line}");
    assert_answers(&addr, "/file", &["x-key: second"], 200);
    assert_answers(&addr, "/file", &["x-key: first"], 401);
    assert_answers(&addr, "/env", &["x-key: from-env"], 200);
    assert_answers(&addr, "/jwt", &[&first_token], 401);
    assert_answers(&addr, "/jwt", &[&fixture_token], 200);

    fs::remove_file(dir.join("key.txt")).unwrap();
    let line = signal_reload(&child);
    assert!(line.contains(RELOAD_FAILED), "{line}");
    assert!(
        line.contains("endpoints[0].auth.expected_value_file names the file `key.txt`"),
        "{line}"
    );
    assert_answers(&addr, "/file", &["x-key: second"], 200);
    let output = output_of(child);
    assert!(!output.contains("second\\n"), "{output}");
}

#[test]
fn test_reload_lines_hold_no_secret() {
    let dir = work_dir("reload-markers");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    marker_config(&dir, &upstream);
    let config = fs::read_to_string(dir.join("config.json")).unwrap();
    let addr = free_addr();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--log-level", "trace"],
        &[
            ("RAPIG_MARKER_KEY", MARKERS[0]),
            ("RAPIG_MARKER_JWT", JWT_MARKER_KEY),
        ],
        &addr,
    );
    send_marker_requests(&addr);

    assert!(signal_reload(&child).contains(RELOADED));
    let doubled = config.replacen(
        r#""path": "/dead" }"#,
        r#""path": "/dead" }, { "base": "http://127.0.0.1:1", "path": "/dead" }"#,
        1,
    );
    assert_ne!(doubled, config);
    fs::write(dir.join("config.json"), doubled).unwrap();
    assert!(signal_reload(&child).contains(RELOAD_FAILED));
    fs::write(dir.join("config.json"), &config).unwrap();
    fs::write(dir.join("key.txt"), "hunter7\nsecond line").unwrap();
    let line = signal_reload(&child);
    assert!(line.contains(RELOAD_FAILED), "{line}");
    assert!(
        line.contains("endpoints[1].auth.expected_value_file"),
        "{line}"
    );
    send_marker_requests(&addr);

    let output = output_of(child);
    assert_eq!(count_lines(&output, RELOAD_LINE), 3, "{output}");
    assert_no_marker(&output);
    assert!(!output.contains("hunter7"), "{output}");
}

#[test]
fn test_reload_keeps_the_tls_files_of_the_start() {
    let dir = work_dir("reload-tls");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    fs::copy(fixture("tls-cert.pem"), &cert).unwrap();
    fs::copy(fixture("tls-key.pem"), &key).unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &tls_args(&addr, "cert.pem", "key.pem"), &[], &addr);

    fs::write(&cert, "garbage").unwrap();
    fs::write(&key, "garbage").unwrap();
    let line = signal_reload(&child);
    assert!(line.contains(RELOADED), "{line}");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let response = tls_client(&addr, true)
            .get(https_url(&addr, "/healthz"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
    });
    drop(child);
}

#[test]
fn test_signals_during_an_attempt_lead_to_one_more_attempt_at_most() {
    let dir = work_dir("reload-burst");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    routes_to(&dir, &upstream, &["/x"]);
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    let staged = work_dir("reload-burst-staged");
    routes_to(&staged, &upstream, &["/y"]);
    for _ in 0..20 {
        send_signal(&child, "HUP");
    }
    fs::rename(staged.join("config.json"), dir.join("config.json")).unwrap();
    send_signal(&child, "HUP");
    wait_for_line(&child, RELOADED, Duration::from_secs(5));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.lines.recv_timeout(Duration::from_millis(500)) {
            Ok(_) => assert!(Instant::now() < deadline, "the reloads did not stop"),
            Err(mpsc::RecvTimeoutError::Timeout) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the gateway exited"),
        }
    }
    assert_answers(&addr, "/y", &[], 200);
    assert_answers(&addr, "/x", &[], 404);
    let output = output_of(child);
    let reloads = count_lines(&output, RELOADED);
    assert!((2..=21).contains(&reloads), "{reloads}: {output}");
    assert_eq!(count_lines(&output, RELOAD_FAILED), 0, "{output}");
}

#[test]
fn test_sighup_during_the_drain_does_nothing() {
    let dir = work_dir("reload-drain");
    let (slow, accepted) = upstream(Some(Duration::from_secs(1)));
    config_to(&dir, &slow);
    let addr = free_addr();
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--shutdown-timeout", "20"],
        &[],
        &addr,
    );

    let client = request_in_flight(&addr, &accepted);
    send_signal(&child, "TERM");
    let signalled = Instant::now();
    wait_for_line(&child, "Shutdown signal received", Duration::from_secs(5));
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    for _ in 0..3 {
        send_signal(&child, "HUP");
        sleep(Duration::from_millis(100));
    }
    let response = client.join().unwrap();
    let (code, exited, output) = exit_within(child, Duration::from_secs(10));
    assert!(response.starts_with("HTTP/1.1 200"), "{response}{output}");
    assert!(response.ends_with("slow ok"), "{response}");
    assert_eq!(code, Some(0), "{output}");
    assert!(exited - signalled >= Duration::from_millis(500), "{output}");
    assert_eq!(count_lines(&output, RELOAD_LINE), 0, "{output}");
}

#[cfg(target_os = "linux")]
fn fd_count(child: &Gateway) -> usize {
    fs::read_dir(format!("/proc/{}/fd", child.child.id()))
        .unwrap()
        .count()
}

#[cfg(target_os = "linux")]
#[test]
fn test_many_reloads_leak_no_file_descriptor() {
    let dir = work_dir("reload-leaks");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    let form = |connect_ms: u32| {
        format!(
            r#"{{ "endpoints": [{{ "base": "http://{upstream}", "path": "/up",
                 "timeouts": {{ "connect_ms": {connect_ms} }} }}] }}"#
        )
    };
    fs::write(dir.join("config.json"), form(1000)).unwrap();
    let addr = free_addr();
    let mut child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);
    assert_answers(&addr, "/up", &[], 200);
    sleep(Duration::from_millis(200));
    let (files, sockets) = (fd_count(&child), socket_count(&child));

    for index in 1..=100 {
        fs::write(dir.join("config.json"), form(1000 + index % 2)).unwrap();
        assert!(signal_reload(&child).contains(RELOADED));
        if index % 10 == 0 {
            assert_answers(&addr, "/up", &[], 200);
        }
    }
    sleep(Duration::from_secs(2));
    assert!(
        fd_count(&child) <= files + 4,
        "{} > {files} + 4",
        fd_count(&child)
    );
    assert_eq!(socket_count(&child), sockets);
    assert_answers(&addr, "/healthz", &[], 200);
    assert!(!child.exited());
}

const FILE_CHANGE: &str = r#""gateway.reload_trigger":"file change""#;

fn assert_no_reload_line(child: &Gateway, limit: Duration) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        match child.lines.recv_timeout(Duration::from_millis(20)) {
            Ok(line) => assert!(!line.contains(RELOAD_LINE), "{line}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the gateway exited"),
        }
    }
}

fn file_change(child: &Gateway, message: &str) -> String {
    let line = wait_for_line(child, RELOAD_LINE, Duration::from_secs(10));
    assert!(line.contains(message), "{line}");
    assert!(line.contains(FILE_CHANGE), "{line}");
    line
}

fn assert_one_file_change(dir: &Path, change: impl FnOnce(&Path, &str)) {
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    routes_to(dir, &upstream, &["/a"]);
    let addr = free_addr();
    let child = serving_gateway(dir, &["--listen-addr", &addr], &[], &addr);
    assert_answers(&addr, "/a", &[], 200);

    change(dir, &upstream);
    file_change(&child, RELOADED);
    assert_answers(&addr, "/b", &[], 200);
    assert_answers(&addr, "/a", &[], 404);
    assert_no_reload_line(&child, Duration::from_secs(5));
    let output = output_of(child);
    assert_eq!(count_lines(&output, RELOAD_LINE), 1, "{output}");
}

#[test]
fn test_file_rewritten_in_place_is_loaded() {
    let dir = work_dir("watch-in-place");
    assert_one_file_change(&dir, |dir, upstream| {
        sleep(Duration::from_millis(500));
        routes_to(dir, upstream, &["/b", "/c"]);
    });
}

#[test]
fn test_file_rewritten_at_once_after_the_start_is_loaded() {
    let dir = work_dir("watch-at-once");
    assert_one_file_change(&dir, |dir, upstream| routes_to(dir, upstream, &["/b"]));
}

#[test]
fn test_file_rewritten_with_the_same_length_is_loaded() {
    let dir = work_dir("watch-same-length");
    assert_one_file_change(&dir, |dir, _| {
        let config = dir.join("config.json");
        let before = fs::read_to_string(&config).unwrap();
        let after = before.replace(r#""/a""#, r#""/b""#);
        assert_eq!(before.len(), after.len());
        fs::write(&config, after).unwrap();
    });
}

#[test]
fn test_file_renamed_over_the_config_is_loaded() {
    let dir = work_dir("watch-rename");
    assert_one_file_change(&dir, |dir, upstream| {
        let staged = work_dir("watch-rename-staged");
        routes_to(&staged, upstream, &["/b"]);
        fs::rename(staged.join("config.json"), dir.join("config.json")).unwrap();
    });
}

#[cfg(unix)]
#[test]
fn test_config_map_update_is_loaded() {
    use std::os::unix::fs::symlink;

    let dir = work_dir("watch-config-map");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    for (version, path) in [("..v1", "/a"), ("..v2", "/b")] {
        let versioned = dir.join(version);
        fs::create_dir_all(&versioned).unwrap();
        routes_to(&versioned, &upstream, &[path]);
    }
    symlink("..v1", dir.join("..data")).unwrap();
    symlink("..data/config.json", dir.join("config.json")).unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);
    assert_answers(&addr, "/a", &[], 200);

    symlink("..v2", dir.join("..data_tmp")).unwrap();
    fs::rename(dir.join("..data_tmp"), dir.join("..data")).unwrap();
    file_change(&child, RELOADED);
    assert_answers(&addr, "/b", &[], 200);
    assert_answers(&addr, "/a", &[], 404);
    assert_no_reload_line(&child, Duration::from_secs(5));
}

#[test]
fn test_new_modification_time_alone_is_not_a_change() {
    let dir = work_dir("watch-touch");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    routes_to(&dir, &upstream, &["/a"]);
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    let file = fs::File::options()
        .write(true)
        .open(dir.join("config.json"))
        .unwrap();
    file.set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    drop(file);
    assert_no_reload_line(&child, Duration::from_secs(6));
}

#[test]
fn test_file_caught_half_written_is_not_attempted() {
    let dir = work_dir("watch-half-written");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    routes_to(&dir, &upstream, &["/a"]);
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    let staged = work_dir("watch-half-written-staged");
    routes_to(&staged, &upstream, &["/b"]);
    let whole = fs::read(staged.join("config.json")).unwrap();
    sleep(Duration::from_millis(1900));
    fs::write(dir.join("config.json"), &whole[..whole.len() / 2]).unwrap();
    sleep(Duration::from_millis(300));
    fs::write(dir.join("config.json"), &whole).unwrap();

    file_change(&child, RELOADED);
    assert_no_reload_line(&child, Duration::from_secs(6));
    assert_answers(&addr, "/b", &[], 200);
    let output = output_of(child);
    assert_eq!(count_lines(&output, RELOAD_FAILED), 0, "{output}");
    assert_eq!(count_lines(&output, RELOADED), 1, "{output}");
}

#[test]
fn test_file_that_does_not_load_is_reported_once() {
    let dir = work_dir("watch-invalid");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    routes_to(&dir, &upstream, &["/a"]);
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    fs::write(dir.join("config.json"), "not json").unwrap();
    let line = file_change(&child, RELOAD_FAILED);
    assert!(line.contains("line 1 column"), "{line}");
    assert_no_reload_line(&child, Duration::from_secs(6));
    assert_answers(&addr, "/a", &[], 200);

    routes_to(&dir, &upstream, &["/b"]);
    file_change(&child, RELOADED);
    assert_answers(&addr, "/b", &[], 200);
}

#[test]
fn test_file_removed_and_written_again_unchanged_is_not_a_change() {
    let dir = work_dir("watch-recreated");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    routes_to(&dir, &upstream, &["/a"]);
    let config = dir.join("config.json");
    let bytes = fs::read(&config).unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    for _ in 0..2 {
        sleep(Duration::from_millis(1000));
        fs::remove_file(&config).unwrap();
        sleep(Duration::from_millis(300));
        fs::write(&config, &bytes).unwrap();
    }
    assert_no_reload_line(&child, Duration::from_secs(6));
    assert_answers(&addr, "/a", &[], 200);
}

fn secret_file_gateway(dir: &Path, upstream: &str) -> (Gateway, String) {
    locked_config(dir, upstream, r#""expected_value_file": "key.txt""#);
    fs::write(dir.join("key.txt"), "first\n").unwrap();
    let addr = free_addr();
    let child = serving_gateway(dir, &["--listen-addr", &addr], &[], &addr);
    assert_answers(&addr, "/up", &["x-key: first"], 200);
    (child, addr)
}

#[test]
fn test_changed_secret_file_is_loaded_by_itself() {
    let dir = work_dir("watch-secret");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    let (child, addr) = secret_file_gateway(&dir, &upstream);

    fs::write(dir.join("key.txt"), "second\n").unwrap();
    file_change(&child, RELOADED);
    assert_answers(&addr, "/up", &["x-key: second"], 200);
    assert_answers(&addr, "/up", &["x-key: first"], 401);
}

#[test]
fn test_removed_secret_file_is_reported_once() {
    let dir = work_dir("watch-secret-removed");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    let (child, addr) = secret_file_gateway(&dir, &upstream);

    fs::remove_file(dir.join("key.txt")).unwrap();
    let line = file_change(&child, RELOAD_FAILED);
    assert!(
        line.contains("endpoints[0].auth.expected_value_file names the file `key.txt`"),
        "{line}"
    );
    assert_answers(&addr, "/up", &["x-key: first"], 200);
    assert_no_reload_line(&child, Duration::from_secs(6));

    fs::write(dir.join("key.txt"), "second\n").unwrap();
    file_change(&child, RELOADED);
    assert_answers(&addr, "/up", &["x-key: second"], 200);
}

#[test]
fn test_replaced_jwt_key_file_is_loaded_by_itself() {
    let dir = work_dir("watch-jwt-key");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    let (pem, key) = generated_es256_key();
    fs::write(dir.join("jwt.pem"), pem).unwrap();
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "endpoints": [{{ "base": "http://{upstream}", "path": "/jwt",
                 "auth": {{ "jwt": {{ "algorithm": "ES256", "key_file": "jwt.pem" }} }} }}] }}"#
        ),
    )
    .unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);
    let token = es256_bearer(&key);
    assert_answers(&addr, "/jwt", &[&token], 200);

    fs::copy(fixture("jwt-es256-public.pem"), dir.join("jwt.pem")).unwrap();
    file_change(&child, RELOADED);
    assert_answers(&addr, "/jwt", &[&token], 401);
    assert_answers(&addr, "/jwt", &[&es256_bearer(&fixture_es256_key())], 200);
}

#[test]
fn test_files_the_config_no_longer_names_are_not_watched() {
    let dir = work_dir("watch-unnamed");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    let (child, addr) = secret_file_gateway(&dir, &upstream);

    fs::write(dir.join("other.txt"), "other\n").unwrap();
    locked_config(&dir, &upstream, r#""expected_value_file": "other.txt""#);
    file_change(&child, RELOADED);
    assert_answers(&addr, "/up", &["x-key: other"], 200);

    fs::write(dir.join("key.txt"), "changed\n").unwrap();
    assert_no_reload_line(&child, Duration::from_secs(6));
}

#[test]
fn test_tls_files_are_not_watched() {
    let dir = work_dir("watch-tls");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    fs::copy(fixture("tls-cert.pem"), dir.join("cert.pem")).unwrap();
    fs::copy(fixture("tls-key.pem"), dir.join("key.pem")).unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &tls_args(&addr, "cert.pem", "key.pem"), &[], &addr);

    sleep(Duration::from_millis(500));
    fs::write(dir.join("cert.pem"), "garbage").unwrap();
    assert_no_reload_line(&child, Duration::from_secs(6));
}

#[test]
fn test_sighup_attempts_at_once_and_the_poll_does_not_repeat_it() {
    let dir = work_dir("watch-sighup");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    routes_to(&dir, &upstream, &["/a"]);
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    routes_to(&dir, &upstream, &["/b"]);
    let line = signal_reload(&child);
    assert!(line.contains(RELOADED), "{line}");
    assert!(
        line.contains(r#""gateway.reload_trigger":"SIGHUP""#),
        "{line}"
    );
    assert_no_reload_line(&child, Duration::from_secs(6));

    fs::write(dir.join("config.json"), "not json").unwrap();
    let line = signal_reload(&child);
    assert!(line.contains(RELOAD_FAILED), "{line}");
    assert_no_reload_line(&child, Duration::from_secs(6));
    let line = signal_reload(&child);
    assert!(line.contains(RELOAD_FAILED), "{line}");
    assert!(
        line.contains(r#""gateway.reload_trigger":"SIGHUP""#),
        "{line}"
    );

    let output = output_of(child);
    assert_eq!(count_lines(&output, RELOADED), 1, "{output}");
    assert_eq!(count_lines(&output, RELOAD_FAILED), 2, "{output}");
}

#[cfg(unix)]
fn named_pipe(path: &Path) {
    let _ = fs::remove_file(path);
    let status = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success());
}

#[cfg(unix)]
fn assert_pipe_delays_nothing(dir: &Path, pipe: &str, field: &str) {
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    let (child, addr) = if pipe == "key.txt" {
        secret_file_gateway(dir, &upstream)
    } else {
        routes_to(dir, &upstream, &["/a"]);
        let addr = free_addr();
        let child = serving_gateway(dir, &["--listen-addr", &addr], &[], &addr);
        (child, addr)
    };

    named_pipe(&dir.join(pipe));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut failed = None;
    while Instant::now() < deadline {
        let asked = Instant::now();
        assert_answers(&addr, "/healthz", &[], 200);
        assert!(asked.elapsed() < Duration::from_secs(1));
        while let Ok(line) = child.lines.try_recv() {
            if line.contains(RELOAD_LINE) {
                assert!(failed.is_none(), "{line}");
                failed = Some(line);
            }
        }
        sleep(Duration::from_millis(200));
    }
    let line = failed.expect("no reload line");
    assert!(line.contains(RELOAD_FAILED), "{line}");
    assert!(line.contains(FILE_CHANGE), "{line}");
    assert!(line.contains(field), "{line}");
    assert!(line.contains("not a regular file"), "{line}");

    send_signal(&child, "TERM");
    let (code, _, output) = exit_within(child, Duration::from_secs(2));
    assert_eq!(code, Some(0), "{output}");
}

#[cfg(unix)]
#[test]
fn test_config_replaced_by_a_named_pipe_delays_nothing() {
    let dir = work_dir("watch-pipe-config");
    assert_pipe_delays_nothing(
        &dir,
        "config.json",
        r#""gateway.config_path":"./config.json""#,
    );
}

#[cfg(unix)]
#[test]
fn test_secret_replaced_by_a_named_pipe_delays_nothing() {
    let dir = work_dir("watch-pipe-secret");
    assert_pipe_delays_nothing(&dir, "key.txt", "endpoints[0].auth.expected_value_file");
}

#[test]
fn test_file_changed_during_the_drain_is_not_loaded() {
    let dir = work_dir("watch-drain");
    let (slow, accepted) = upstream(Some(Duration::from_secs(5)));
    config_to(&dir, &slow);
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    let client = request_in_flight(&addr, &accepted);
    send_signal(&child, "TERM");
    sleep(Duration::from_millis(500));
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let response = client.join().unwrap();
    let (code, _, output) = exit_within(child, Duration::from_secs(10));
    assert!(response.ends_with("slow ok"), "{response}{output}");
    assert_eq!(code, Some(0), "{output}");
    assert_eq!(count_lines(&output, RELOAD_LINE), 0, "{output}");
}

#[test]
fn test_sighup_before_the_gateway_listens_leads_to_one_reload() {
    let dir = work_dir("reload-early");
    let (upstream, _accepted) = upstream(Some(Duration::ZERO));
    let paths: Vec<String> = (0..300).map(|index| format!("/e{index}")).collect();
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    routes_to(&dir, &upstream, &paths);
    let addr = free_addr();

    let mut child = gateway(&dir, &["--listen-addr", &addr], &[]);
    sleep(Duration::from_millis(50));
    send_signal(&child, "HUP");
    wait_for_line(
        &child,
        &format!("Gateway listening on {addr}\""),
        Duration::from_secs(60),
    );
    let line = wait_for_line(&child, RELOAD_LINE, Duration::from_secs(30));
    assert!(line.contains(RELOADED), "{line}");
    assert!(
        line.contains(r#""gateway.reload_trigger":"SIGHUP""#),
        "{line}"
    );
    assert_answers(&addr, "/e299", &[], 200);
    assert_no_reload_line(&child, Duration::from_secs(1));
    assert!(!child.exited());
}

fn status_line(response: &str) -> &str {
    response.lines().next().unwrap_or_default()
}

fn assert_nothing_seen(seen: &mpsc::Receiver<String>, what: &str) {
    if let Ok(head) = seen.recv_timeout(Duration::from_millis(100)) {
        panic!("{what} saw {head}");
    }
}

fn lines_with_request_id(output: &str, request_id: &str) -> Vec<String> {
    let field = format!(r#""request_id":"{request_id}""#);
    output
        .lines()
        .filter(|line| line.contains(&field))
        .map(str::to_string)
        .collect()
}

fn stop(child: Gateway) -> String {
    send_signal(&child, "TERM");
    let (code, _, output) = exit_within(child, Duration::from_secs(10));
    assert_eq!(code, Some(0), "{output}");
    output
}

#[test]
fn test_longest_matching_endpoint_gets_the_request_through_the_binary() {
    let dir = work_dir("routing");
    let upstreams = [echo_upstream(), echo_upstream(), echo_upstream()];
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "endpoints": [
                {{ "base": "http://{}", "path": "/api" }},
                {{ "base": "http://{}", "path": "/api/v1" }},
                {{ "base": "http://{}", "path": "/api/v1/users" }}
            ] }}"#,
            upstreams[0].0, upstreams[1].0, upstreams[2].0
        ),
    )
    .unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    for (path, expected) in [
        ("/api/v1/users/7", Some(2)),
        ("/api/v1/usersx", Some(1)),
        ("/api/v2", Some(0)),
        ("/apix", None),
    ] {
        let response = get(&addr, path, &[]);
        match expected {
            Some(index) => {
                assert_eq!(status_line(&response), "HTTP/1.1 200 OK", "{path}");
                let head = upstreams[index]
                    .1
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                assert!(
                    head.starts_with(&format!("get {path} http/1.1\r\n")),
                    "{head}"
                );
            }
            None => assert_eq!(status_line(&response), "HTTP/1.1 404 Not Found"),
        }
        for (_, seen) in &upstreams {
            assert_nothing_seen(seen, path);
        }
    }
    stop(child);
}

#[test]
fn test_strip_prefix_sends_the_rest_of_the_path_and_the_query_through_the_binary() {
    let dir = work_dir("strip-prefix");
    let (upstream, seen) = echo_upstream();
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "endpoints": [
                {{ "base": "http://{upstream}/root", "path": "/svc", "strip_prefix": true }}
            ] }}"#
        ),
    )
    .unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    for (path, upstream_path) in [
        ("/svc/a/b?x=1", "/root/a/b?x=1"),
        ("/svc/", "/root/"),
        ("/svc", "/root"),
    ] {
        let response = get(&addr, path, &[]);
        assert_eq!(status_line(&response), "HTTP/1.1 200 OK", "{path}");
        let head = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            head.starts_with(&format!("get {upstream_path} http/1.1\r\n")),
            "{head}"
        );
    }
    stop(child);
}

#[test]
fn test_refused_requests_get_the_documented_answer_through_the_binary() {
    let dir = work_dir("refusals");
    let (methods_up, methods_seen) = echo_upstream();
    let (body_up, body_seen) = echo_upstream();
    let (limited_up, limited_seen) = echo_upstream();
    let (slow, accepted) = upstream(Some(Duration::from_secs(1)));
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "max_body_bytes": 8, "endpoints": [
                {{ "base": "http://{methods_up}", "path": "/methods", "methods": ["GET"] }},
                {{ "base": "http://{body_up}", "path": "/body" }},
                {{ "base": "http://{limited_up}", "path": "/limited",
                   "rate_limit": {{ "requests": 2, "per_seconds": 60 }} }},
                {{ "base": "http://{slow}", "path": "/busy", "max_concurrent_requests": 1 }}
            ] }}"#
        ),
    )
    .unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    let refused = exchange(
        &addr,
        b"POST /methods HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nx-request-id: c3-method\r\nContent-Length: 0\r\n\r\n",
    );
    assert_eq!(status_line(&refused), "HTTP/1.1 405 Method Not Allowed");
    assert!(refused.contains("\r\nallow: GET\r\n"), "{refused}");
    assert_nothing_seen(&methods_seen, "/methods");

    let declared = exchange(
        &addr,
        b"POST /body HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nx-request-id: c3-length\r\nContent-Length: 9\r\n\r\n123456789",
    );
    assert_eq!(status_line(&declared), "HTTP/1.1 413 Payload Too Large");
    assert_nothing_seen(&body_seen, "/body with Content-Length");
    let chunked = exchange(
        &addr,
        b"POST /body HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\nx-request-id: c3-chunked\r\nTransfer-Encoding: chunked\r\n\r\n9\r\n123456789\r\n0\r\n\r\n",
    );
    assert_eq!(status_line(&chunked), "HTTP/1.1 413 Payload Too Large");
    assert_nothing_seen(&body_seen, "/body chunked");

    for _ in 0..2 {
        assert_eq!(status_line(&get(&addr, "/limited", &[])), "HTTP/1.1 200 OK");
        limited_seen.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    let limited = get(&addr, "/limited", &["x-request-id: c3-rate"]);
    assert_eq!(status_line(&limited), "HTTP/1.1 429 Too Many Requests");
    assert!(limited.contains("\r\nretry-after: "), "{limited}");
    assert_nothing_seen(&limited_seen, "/limited");

    let held_addr = addr.clone();
    let held = thread::spawn(move || get(&held_addr, "/busy", &[]));
    accepted.recv_timeout(Duration::from_secs(5)).unwrap();
    let busy = get(&addr, "/busy", &["x-request-id: c3-busy"]);
    assert_eq!(status_line(&busy), "HTTP/1.1 503 Service Unavailable");
    assert!(accepted.try_recv().is_err());
    assert!(held.join().unwrap().ends_with("slow ok"));
    assert!(get(&addr, "/busy", &[]).ends_with("slow ok"));
    accepted.recv_timeout(Duration::from_secs(5)).unwrap();

    for response in [&refused, &declared, &chunked, &limited, &busy] {
        assert!(response.contains("\r\nx-request-id: c3-"), "{response}");
    }
    let output = stop(child);
    for (request_id, status) in [
        ("c3-method", 405),
        ("c3-length", 413),
        ("c3-chunked", 413),
        ("c3-rate", 429),
        ("c3-busy", 503),
    ] {
        let lines = lines_with_request_id(&output, request_id);
        assert_eq!(lines.len(), 1, "{request_id}: {output}");
        assert!(
            lines[0].contains(&format!(r#""http.status_code":{status}"#)),
            "{lines:?}"
        );
    }
}

type Backlog = (
    String,
    tokio::runtime::Runtime,
    tokio::net::TcpListener,
    Vec<tokio::net::TcpStream>,
);

fn full_backlog() -> Backlog {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (listener, fillers) = runtime.block_on(async {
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
        (listener, fillers)
    });
    let addr = listener.local_addr().unwrap().to_string();
    (addr, runtime, listener, fillers)
}

#[test]
fn test_each_timeout_answers_504_through_the_binary() {
    let dir = work_dir("timeouts");
    let (silent, _accepted) = upstream(None);
    let (full, _runtime, _listener, _fillers) = full_backlog();
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "endpoints": [
                {{ "base": "http://{silent}", "path": "/response", "timeouts": {{ "response_ms": 300 }} }},
                {{ "base": "http://{silent}", "path": "/total",
                   "timeouts": {{ "response_ms": 5000, "total_ms": 300 }} }},
                {{ "base": "http://{full}", "path": "/connect", "timeouts": {{ "connect_ms": 300 }} }}
            ] }}"#
        ),
    )
    .unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);

    let cases = ["response", "total", "connect"];
    for cause in cases {
        let started = Instant::now();
        let response = get(
            &addr,
            &format!("/{cause}"),
            &[&format!("x-request-id: c4-{cause}")],
        );
        let elapsed = started.elapsed();
        assert_eq!(status_line(&response), "HTTP/1.1 504 Gateway Timeout");
        assert!(elapsed >= Duration::from_millis(300), "{cause} {elapsed:?}");
        assert!(elapsed < Duration::from_millis(2300), "{cause} {elapsed:?}");
    }
    let output = stop(child);
    for cause in cases {
        let lines = lines_with_request_id(&output, &format!("c4-{cause}"));
        assert_eq!(lines.len(), 1, "{output}");
        assert!(lines[0].contains(r#""level":"ERROR""#), "{lines:?}");
        assert!(
            lines[0].contains(r#""message":"Upstream did not answer in time""#),
            "{lines:?}"
        );
        assert!(
            lines[0].contains(&format!(r#""gateway.timeout":"{cause}""#)),
            "{lines:?}"
        );
    }
}

#[cfg(target_os = "linux")]
fn client_connections(child: &Gateway, port: u16, peer: Option<u16>) -> usize {
    let pid = child.child.id();
    let inodes: Vec<String> = fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .filter_map(|entry| fs::read_link(entry.ok()?.path()).ok())
        .filter_map(|target| {
            let target = target.to_string_lossy().into_owned();
            Some(
                target
                    .strip_prefix("socket:[")?
                    .strip_suffix(']')?
                    .to_string(),
            )
        })
        .collect();
    let local_port = format!(":{port:04X}");
    let peer_port = peer.map(|peer| format!(":{peer:04X}"));
    ["tcp", "tcp6"]
        .iter()
        .filter_map(|table| fs::read_to_string(format!("/proc/{pid}/net/{table}")).ok())
        .flat_map(|table| {
            table
                .lines()
                .skip(1)
                .map(|line| {
                    line.split_whitespace()
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        })
        .filter(|fields| {
            fields
                .get(1)
                .is_some_and(|local| local.ends_with(&local_port))
        })
        .filter(|fields| {
            peer_port
                .as_ref()
                .is_none_or(|peer| fields.get(2).is_some_and(|remote| remote.ends_with(peer)))
        })
        .filter(|fields| fields.get(3).is_some_and(|state| state == "01"))
        .filter(|fields| fields.get(9).is_some_and(|inode| inodes.contains(inode)))
        .count()
}

fn read_response(stream: &mut TcpStream) -> String {
    let mut seen = Vec::new();
    let mut byte = [0u8; 1];
    while !seen.ends_with(b"\r\n\r\n") {
        assert_eq!(stream.read(&mut byte).unwrap(), 1, "the connection closed");
        seen.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&seen).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |value| value.trim().parse().unwrap());
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).unwrap();
    seen.extend_from_slice(&body);
    String::from_utf8_lossy(&seen).into_owned()
}

#[cfg(target_os = "linux")]
#[test]
fn test_one_client_connection_carries_many_requests_through_the_binary() {
    let dir = work_dir("keep-alive");
    let (upstream, _seen) = echo_upstream();
    locked_config(&dir, &upstream, r#""expected_value": "open""#);
    let addr = free_addr();
    let port: u16 = addr.rsplit(':').next().unwrap().parse().unwrap();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);
    let listening = socket_count(&child);
    assert_eq!(client_connections(&child, port, None), 0);

    let mut stream = TcpStream::connect(&addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let peer = stream.local_addr().unwrap().port();
    for index in 0..20 {
        let (key, expected) = if index % 2 == 0 {
            ("open", "HTTP/1.1 200 OK")
        } else {
            ("wrong", "HTTP/1.1 401 Unauthorized")
        };
        stream
            .write_all(
                format!("GET /up HTTP/1.1\r\nHost: gateway\r\nx-key: {key}\r\n\r\n").as_bytes(),
            )
            .unwrap();
        let response = read_response(&mut stream);
        assert_eq!(status_line(&response), expected, "request {index}");
        assert_eq!(
            client_connections(&child, port, Some(peer)),
            1,
            "request {index}"
        );
    }
    assert_eq!(socket_count(&child), listening);
    drop(stream);
    stop(child);
}

#[test]
fn test_a_refused_target_is_retried_and_counted_through_the_binary() {
    let dir = work_dir("refused-target");
    let (alive, seen) = echo_upstream();
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "endpoints": [
                {{ "targets": ["http://127.0.0.1:1", "http://{alive}"], "path": "/pair",
                   "circuit_breaker": {{ "failures": 1, "open_ms": 60000 }},
                   "retries": {{ "per_request": 1, "budget_percent": 100 }} }}
            ] }}"#
        ),
    )
    .unwrap();
    let (addr, metrics_addr) = (free_addr(), free_addr());
    let child = serving_gateway(
        &dir,
        &["--listen-addr", &addr, "--metrics-addr", &metrics_addr],
        &[],
        &addr,
    );

    let response = get(&addr, "/pair", &[]);
    assert_eq!(status_line(&response), "HTTP/1.1 200 OK", "{response}");
    assert!(response.ends_with("\r\n\r\nok"), "{response}");
    seen.recv_timeout(Duration::from_secs(5)).unwrap();
    let metrics = get(&metrics_addr, "/metrics", &[]);
    assert!(
        metrics.contains("\nrapig_upstream_errors_total{endpoint=\"/pair\",error=\"connect\"} 1\n"),
        "{metrics}"
    );
    assert!(
        metrics.contains("\nrapig_http_requests_total{endpoint=\"/pair\",status=\"200\"} 1\n"),
        "{metrics}"
    );
    stop(child);
}

fn storm_upstream() -> (String, tokio::runtime::Runtime) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    runtime.spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut chunk = [0u8; 4096];
                while !seen.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(read) if read > 0 => seen.extend_from_slice(&chunk[..read]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&seen).into_owned();
                if head.starts_with("GET /s/reset ") {
                    let _ = stream.set_zero_linger();
                } else if head.starts_with("GET /s/cut ") {
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhalf")
                        .await;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let _ = stream.set_zero_linger();
                } else if head.contains("/silent ") {
                    while matches!(stream.read(&mut chunk).await, Ok(read) if read > 0) {}
                } else {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                }
            });
        }
    });
    (addr, runtime)
}

#[cfg(target_os = "linux")]
#[test]
fn test_a_storm_of_failures_leaks_no_descriptor_through_the_binary() {
    let dir = work_dir("storm");
    let (upstream, _runtime) = storm_upstream();
    fs::write(
        dir.join("config.json"),
        format!(
            r#"{{ "endpoints": [
                {{ "base": "http://{upstream}", "path": "/s" }},
                {{ "base": "http://{upstream}", "path": "/n", "timeouts": {{ "response_ms": 100 }} }},
                {{ "base": "http://{upstream}", "path": "/g", "timeouts": {{ "response_ms": 10000 }} }},
                {{ "base": "http://127.0.0.1:1", "path": "/r" }}
            ] }}"#
        ),
    )
    .unwrap();
    let addr = free_addr();
    let child = serving_gateway(&dir, &["--listen-addr", &addr], &[], &addr);
    assert_answers(&addr, "/s/ok", &[], 200);
    sleep(Duration::from_millis(200));
    let before = fd_count(&child);

    let paths = [
        "/s/reset",
        "/s/cut",
        "/n/silent",
        "/r",
        "/s/ok",
        "/g/silent",
    ];
    let expected = [Some(502), Some(200), Some(504), Some(502), Some(200), None];
    for batch in 0..4 {
        let clients: Vec<_> = (0..25)
            .map(|index| {
                let slot = (batch * 25 + index) % paths.len();
                let (path, expected, addr) = (paths[slot], expected[slot], addr.clone());
                thread::spawn(move || match expected {
                    Some(status) => {
                        let response = get(&addr, path, &[]);
                        assert!(
                            response.starts_with(&format!("HTTP/1.1 {status}")),
                            "{path}: {response}"
                        );
                    }
                    None => {
                        let mut stream = TcpStream::connect(&addr).unwrap();
                        stream
                            .write_all(
                                format!("GET {path} HTTP/1.1\r\nHost: gateway\r\n\r\n").as_bytes(),
                            )
                            .unwrap();
                        sleep(Duration::from_millis(50));
                    }
                })
            })
            .collect();
        for client in clients {
            client.join().unwrap();
        }
    }
    sleep(Duration::from_secs(2));
    let after = fd_count(&child);
    assert!(after <= before + 1, "{after} > {before} + 1");
    assert_answers(&addr, "/healthz", &[], 200);
    stop(child);
}

fn large_body_upstream() -> (String, tokio::runtime::Runtime) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    runtime.spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let body = vec![b'x'; 1048576];
        let mut sequence = 0u64;
        while let Ok((mut stream, _)) = listener.accept().await {
            let body = body.clone();
            sequence += 1_000_000;
            let mut next = sequence;
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    while let Some(end) = seen.windows(4).position(|window| window == b"\r\n\r\n") {
                        seen.drain(..end + 4);
                        next += 1;
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nx-sequence: {next}\r\n\r\n",
                            body.len()
                        );
                        if stream.write_all(head.as_bytes()).await.is_err()
                            || stream.write_all(&body).await.is_err()
                        {
                            return;
                        }
                    }
                    match stream.read(&mut chunk).await {
                        Ok(read) if read > 0 => seen.extend_from_slice(&chunk[..read]),
                        _ => return,
                    }
                }
            });
        }
    });
    (addr, runtime)
}

#[cfg(target_os = "linux")]
fn resident_kb(child: &Gateway) -> u64 {
    fs::read_to_string(format!("/proc/{}/status", child.child.id()))
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.split_whitespace().next()?.parse().ok())
        .unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn test_one_http2_connection_of_large_downloads_holds_no_upstream_buffer() {
    let dir = work_dir("http2-downloads");
    let (upstream, _runtime) = large_body_upstream();
    up_config(&dir, &upstream);
    let addr = free_addr();
    let (cert, key) = (fixture("tls-cert.pem"), fixture("tls-key.pem"));
    let child = serving_gateway(
        &dir,
        &tls_args(&addr, &cert, &key),
        &[("MALLOC_ARENA_MAX", "1")],
        &addr,
    );

    let client = tls_client(&addr, false);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let download = |count: usize| {
        runtime.block_on(async {
            for _ in 0..count {
                let response = client.get(https_url(&addr, "/up")).send().await.unwrap();
                assert_eq!(response.version(), reqwest::Version::HTTP_2);
                assert_eq!(response.status(), 200);
                assert_eq!(response.bytes().await.unwrap().len(), 1048576);
            }
        })
    };
    download(10);
    let before = resident_kb(&child);
    download(40);
    let after = resident_kb(&child);
    assert!(
        after < before + 4096,
        "resident memory grew from {before} kB to {after} kB on one connection"
    );
    drop(client);
    stop(child);
}
