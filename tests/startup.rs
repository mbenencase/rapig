use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{Mutex, MutexGuard},
    thread::sleep,
    time::{Duration, Instant},
};

fn work_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("startup-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn gateway(dir: &Path, args: &[&str], variables: &[(&str, &str)]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_rapig"))
        .current_dir(dir)
        .args(args)
        .env_remove("RAPIG_LISTEN_ADDR")
        .env_remove("RAPIG_CONFIG")
        .env_remove("RAPIG_LOG_LEVEL")
        .envs(variables.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn gateway_output(dir: &Path, args: &[&str], variables: &[(&str, &str)]) -> Output {
    let mut child = gateway(dir, args, variables);

    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            break;
        }
        sleep(Duration::from_millis(20));
    }

    child.wait_with_output().unwrap()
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
    while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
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

    let _ = child.kill();
    let output = child.wait_with_output().unwrap();
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (response, text)
}

fn free_addr() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().to_string()
}

fn hold_port_3000() -> MutexGuard<'static, ()> {
    static PORT_3000: Mutex<()> = Mutex::new(());
    PORT_3000.lock().unwrap_or_else(|e| e.into_inner())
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
        "{\n  \"endpoints\": [\n    { \"path\": \"/todos\" }\n  ]\n}\n",
    )
    .unwrap();

    let (code, output) = run_gateway(&dir, &[], &[]);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &["./config.json", "missing field `base`", "line 3 column"],
    );
}

#[test]
fn test_busy_address_exits_with_one_error_line() {
    let dir = work_dir("busy-address");
    fs::write(dir.join("config.json"), EMPTY_CONFIG).unwrap();
    let _port_3000 = hold_port_3000();
    let _held = TcpListener::bind("0.0.0.0:3000");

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
    let _held = TcpListener::bind("0.0.0.0:3000");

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
    let _held = TcpListener::bind("0.0.0.0:3000");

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
