const DOCKERFILE: &str = include_str!("../Dockerfile");
const DOCKERIGNORE: &str = include_str!("../.dockerignore");
const CHECK_CONTAINER: &str = include_str!("../scripts/check-container.sh");

fn pinned(image: &str) -> bool {
    image.split_once("@sha256:").is_some_and(|(_, digest)| {
        let digest = digest.split_whitespace().next().unwrap_or_default();
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn instructions(text: &str, keyword: &str) -> Vec<String> {
    let prefix = format!("{keyword} ");
    text.lines()
        .filter(|line| line.starts_with(&prefix))
        .map(str::to_string)
        .collect()
}

#[test]
fn test_dockerfile_builds_in_a_pinned_rust_image_and_runs_in_a_pinned_distroless_one() {
    let from = instructions(DOCKERFILE, "FROM");
    assert_eq!(from.len(), 2, "{from:?}");
    assert!(from.iter().all(|line| pinned(line)), "{from:?}");
    assert!(
        from[0].starts_with("FROM rust:1.92.0-bookworm@sha256:") && from[0].ends_with(" AS build"),
        "{}",
        from[0]
    );
    assert!(
        from[1].starts_with("FROM gcr.io/distroless/cc-debian12:nonroot@sha256:"),
        "{}",
        from[1]
    );
    let (build, last) = DOCKERFILE.split_once(&from[1]).unwrap();
    assert_eq!(
        instructions(build, "RUN"),
        ["RUN cargo build --release --locked"]
    );
    assert_eq!(
        instructions(last, "COPY"),
        ["COPY --from=build /build/target/release/rapig /usr/local/bin/rapig"]
    );
    assert_eq!(
        instructions(last, "ENV"),
        ["ENV RAPIG_CONFIG=/etc/rapig/config.json"]
    );
    assert_eq!(
        instructions(DOCKERFILE, "USER").last().map(String::as_str),
        Some("USER 65532:65532")
    );
    assert_eq!(instructions(last, "EXPOSE"), ["EXPOSE 3000"]);
    assert_eq!(instructions(last, "STOPSIGNAL"), ["STOPSIGNAL SIGTERM"]);
    let entrypoint = instructions(last, "ENTRYPOINT");
    assert_eq!(entrypoint.len(), 1, "{entrypoint:?}");
    let exec: Vec<String> =
        serde_json::from_str(entrypoint[0].trim_start_matches("ENTRYPOINT ")).unwrap();
    assert_eq!(exec, ["/usr/local/bin/rapig"]);
}

#[test]
fn test_dockerfile_holds_no_shell_command_health_check_comment_or_config() {
    for word in ["CMD", "HEALTHCHECK", "SHELL", "ADD", ":latest"] {
        assert!(!DOCKERFILE.contains(word), "the Dockerfile holds {word}");
    }
    let with_config: Vec<&str> = DOCKERFILE
        .lines()
        .filter(|line| line.contains("config.json"))
        .collect();
    assert_eq!(with_config, ["ENV RAPIG_CONFIG=/etc/rapig/config.json"]);
    assert!(
        !DOCKERFILE
            .lines()
            .any(|line| line.trim_start().starts_with('#'))
    );
}

#[test]
fn test_dockerignore_lets_in_only_the_manifest_the_lock_file_and_the_sources() {
    let lines: Vec<&str> = DOCKERIGNORE.lines().collect();
    assert_eq!(lines, ["*", "!Cargo.toml", "!Cargo.lock", "!src/"]);
}

fn assert_script(name: &str, text: &str) {
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("#!/usr/bin/env bash"), "{name}");
    assert!(
        text.lines().any(|line| line == "set -euo pipefail"),
        "{name}"
    );
    assert!(
        !lines.any(|line| line.trim_start().starts_with('#')),
        "{name} holds a comment line"
    );
}

#[test]
fn test_container_check_script_is_a_strict_bash_script_without_comments() {
    assert_script("check-container.sh", CHECK_CONTAINER);
    assert!(CHECK_CONTAINER.contains("container check passed"));
    assert!(CHECK_CONTAINER.contains("trap cleanup EXIT"));
}
