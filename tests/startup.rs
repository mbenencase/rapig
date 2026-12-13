use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

fn work_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("startup-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_gateway(dir: &Path) -> (Option<i32>, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rapig"))
        .current_dir(dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            break;
        }
        sleep(Duration::from_millis(20));
    }

    let output = child.wait_with_output().unwrap();
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.code(), text)
}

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

    let (code, output) = run_gateway(&dir);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["./config.json", "No such file or directory"]);
}

#[test]
fn test_invalid_config_exits_with_one_error_line() {
    let dir = work_dir("invalid-config");
    fs::write(dir.join("config.json"), "{\n  \"endpoints\": oops\n}\n").unwrap();

    let (code, output) = run_gateway(&dir);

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

    let (code, output) = run_gateway(&dir);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(
        &output,
        &["./config.json", "missing field `base`", "line 3 column"],
    );
}

#[test]
fn test_busy_address_exits_with_one_error_line() {
    let dir = work_dir("busy-address");
    fs::write(dir.join("config.json"), r#"{ "endpoints": [] }"#).unwrap();
    let _held = TcpListener::bind("0.0.0.0:3000");

    let (code, output) = run_gateway(&dir);

    assert_eq!(code, Some(1), "{output}");
    assert_one_error_line(&output, &["0.0.0.0:3000", "Address already in use"]);
}
