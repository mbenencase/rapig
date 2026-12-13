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

const CI: &str = include_str!("../.github/workflows/ci.yml");
const CHECK_WORKFLOWS: &str = include_str!("../scripts/check-workflows.sh");
const LOCK: &str = include_str!("../Cargo.lock");
const ALLOWED_ACTIONS: [&str; 3] = [
    "actions/checkout@v4",
    "dtolnay/rust-toolchain@stable",
    "Swatinem/rust-cache@v2",
];

use yaml_rust2::{Yaml, YamlLoader};

fn workflow(text: &str) -> Yaml {
    let mut documents = YamlLoader::load_from_str(text).unwrap();
    assert_eq!(documents.len(), 1);
    documents.remove(0)
}

fn workflow_files() -> Vec<(String, String)> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/.github/workflows");
    let mut files: Vec<(String, String)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            (
                path.file_name().unwrap().to_string_lossy().into_owned(),
                std::fs::read_to_string(&path).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

fn keys(yaml: &Yaml) -> Vec<&str> {
    yaml.as_hash()
        .unwrap()
        .keys()
        .map(|key| key.as_str().unwrap())
        .collect()
}

fn strings(yaml: &Yaml) -> Vec<&str> {
    yaml.as_vec()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect()
}

fn map(pairs: &[(&str, &str)]) -> Yaml {
    YamlLoader::load_from_str(
        &pairs
            .iter()
            .map(|(key, value)| format!("{key}: {value}\n"))
            .collect::<String>(),
    )
    .unwrap()
    .remove(0)
}

fn collect<'a>(yaml: &'a Yaml, key: &str, found: &mut Vec<&'a Yaml>) {
    match yaml {
        Yaml::Hash(hash) => {
            for (name, value) in hash {
                if name.as_str() == Some(key) {
                    found.push(value);
                }
                collect(value, key, found);
            }
        }
        Yaml::Array(items) => items.iter().for_each(|item| collect(item, key, found)),
        _ => {}
    }
}

fn found<'a>(yaml: &'a Yaml, key: &str) -> Vec<&'a Yaml> {
    let mut found = Vec::new();
    collect(yaml, key, &mut found);
    found
}

fn runs(job: &Yaml) -> Vec<&str> {
    job["steps"]
        .as_vec()
        .unwrap()
        .iter()
        .filter_map(|step| step["run"].as_str())
        .collect()
}

#[test]
fn test_every_workflow_is_one_yaml_document_without_comments() {
    let files = workflow_files();
    assert!(files.iter().any(|(name, _)| name == "ci.yml"), "{files:?}");
    for (name, text) in &files {
        assert!(name.ends_with(".yml"), "{name}");
        workflow(text);
        assert!(
            !text.lines().any(|line| line.trim_start().starts_with('#')),
            "{name} holds a comment line"
        );
    }
    assert!(YamlLoader::load_from_str("a: 1\na: 2\n").is_err());
    assert!(YamlLoader::load_from_str("a: [1, 2\n").is_err());
}

#[test]
fn test_every_workflow_uses_only_the_three_actions() {
    for (name, text) in workflow_files() {
        let yaml = workflow(&text);
        for uses in found(&yaml, "uses") {
            let uses = uses.as_str().unwrap();
            assert!(ALLOWED_ACTIONS.contains(&uses), "{name} uses {uses}");
        }
        assert!(found(&yaml, "continue-on-error").is_empty(), "{name}");
        for run in found(&yaml, "run") {
            assert!(!run.as_str().unwrap().contains("${{"), "{name}: {run:?}");
        }
    }
}

#[test]
fn test_ci_runs_for_pull_requests_and_pushes_to_development_and_by_dispatch() {
    let ci = workflow(CI);
    let on = &ci["on"];
    assert_eq!(keys(on), ["pull_request", "push", "workflow_dispatch"]);
    assert_eq!(keys(&on["pull_request"]), ["branches"]);
    assert_eq!(strings(&on["pull_request"]["branches"]), ["development"]);
    assert_eq!(keys(&on["push"]), ["branches"]);
    assert_eq!(strings(&on["push"]["branches"]), ["development"]);
    assert!(on["push"]["tags"].is_badvalue());
    assert!(
        on["workflow_dispatch"].is_null(),
        "{:?}",
        on["workflow_dispatch"]
    );

    let jobs = &ci["jobs"];
    assert_eq!(keys(jobs), ["ci", "audit", "auto-merge"]);
    for job in ["ci", "audit"] {
        assert!(jobs[job]["if"].is_badvalue(), "{job}");
        assert!(jobs[job]["permissions"].is_badvalue(), "{job}");
    }
    assert!(
        jobs["auto-merge"]["if"]
            .as_str()
            .unwrap()
            .starts_with("github.event_name == 'pull_request'")
    );
}

#[test]
fn test_ci_token_reads_except_in_the_auto_merge_job() {
    let ci = workflow(CI);
    assert_eq!(ci["permissions"], map(&[("contents", "read")]));
    let merge = &ci["jobs"]["auto-merge"];
    assert_eq!(
        merge["permissions"],
        map(&[
            ("contents", "write"),
            ("pull-requests", "write"),
            ("actions", "write"),
        ])
    );
    assert_eq!(found(&ci, "actions").len(), 1);
    assert_eq!(strings(&merge["needs"]), ["ci", "audit"]);
    assert_eq!(
        merge["if"].as_str(),
        Some(
            "github.event_name == 'pull_request' && github.event.pull_request.base.ref == 'development'"
        )
    );

    let steps = merge["steps"].as_vec().unwrap();
    assert_eq!(steps.len(), 2);
    let env = map(&[
        ("PR_URL", "${{ github.event.pull_request.html_url }}"),
        ("GH_TOKEN", "${{ secrets.GITHUB_TOKEN }}"),
    ]);
    assert_eq!(steps[0]["name"].as_str(), Some("Enable auto-merge"));
    assert_eq!(
        steps[0]["run"].as_str(),
        Some(r#"gh pr merge --auto --squash "$PR_URL""#)
    );
    assert_eq!(steps[0]["env"], env);
    let second = steps[1]["run"].as_str().unwrap();
    let (looked, started) = (
        second
            .find(r#"gh pr view "$PR_URL" --json state --jq .state"#)
            .unwrap(),
        second
            .find(r#"gh workflow run ci.yml --repo "$GITHUB_REPOSITORY" --ref development"#)
            .unwrap(),
    );
    assert!(looked < second.find(r#"= "MERGED""#).unwrap());
    assert!(second.find("MERGED").unwrap() < started);
    assert_eq!(steps[1]["env"], env);
}

#[test]
fn test_audit_job_fails_on_a_vulnerability_without_an_ignore_list() {
    let ci = workflow(CI);
    let audit = &ci["jobs"]["audit"];
    assert_eq!(
        runs(audit),
        [
            "cargo install cargo-audit --locked --version 0.23.0",
            "cargo audit"
        ]
    );
    let uses: Vec<&str> = audit["steps"]
        .as_vec()
        .unwrap()
        .iter()
        .filter_map(|step| step["uses"].as_str())
        .collect();
    assert_eq!(uses[0], "actions/checkout@v4");
    for file in [".cargo/audit.toml", "audit.toml"] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
        assert!(!path.exists(), "{file} exists");
    }
}

type Step<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Option<&'a str>);

#[test]
fn test_ci_job_keeps_its_six_steps() {
    let ci = workflow(CI);
    let steps = ci["jobs"]["ci"]["steps"].as_vec().unwrap();
    let expected: [Step; 6] = [
        (
            "Checkout repository",
            Some("actions/checkout@v4"),
            None,
            None,
        ),
        (
            "Set up Rust toolchain",
            Some("dtolnay/rust-toolchain@stable"),
            Some("rustfmt, clippy"),
            None,
        ),
        (
            "Cache dependencies",
            Some("Swatinem/rust-cache@v2"),
            None,
            None,
        ),
        (
            "Check Formatting",
            None,
            None,
            Some("cargo fmt --all -- --check"),
        ),
        (
            "Run Clippy (Linter)",
            None,
            None,
            Some("cargo clippy --all-targets --all-features -- -D warnings"),
        ),
        ("Run Tests", None, None, Some("cargo test --verbose")),
    ];
    assert_eq!(steps.len(), expected.len());
    for (step, (name, uses, components, run)) in steps.iter().zip(expected) {
        assert_eq!(step["name"].as_str(), Some(name));
        assert_eq!(step["uses"].as_str(), uses, "{name}");
        assert_eq!(step["run"].as_str(), run, "{name}");
        match components {
            Some(components) => {
                assert_eq!(step["with"], map(&[("components", components)]), "{name}")
            }
            None => assert!(step["with"].is_badvalue(), "{name}"),
        }
        let mut fields = keys(step);
        fields.sort();
        let mut allowed = vec!["name"];
        allowed.extend(uses.map(|_| "uses"));
        allowed.extend(components.map(|_| "with"));
        allowed.extend(run.map(|_| "run"));
        allowed.sort();
        assert_eq!(fields, allowed, "{name}");
    }
}

#[test]
fn test_lock_file_holds_hyper_at_the_version_the_framing_check_needs() {
    assert!(LOCK.contains("name = \"hyper\"\nversion = \"1.10.1\"\n"));
    assert!(!LOCK.contains("name = \"notify\""));
    assert!(!LOCK.contains("name = \"arc-swap\""));
}

#[test]
fn test_workflow_check_script_runs_actionlint_from_the_path_or_its_image() {
    assert_script("check-workflows.sh", CHECK_WORKFLOWS);
    assert!(CHECK_WORKFLOWS.contains("command -v actionlint"));
    assert!(CHECK_WORKFLOWS.contains("rhysd/actionlint:1.7.12"));
}

const RELEASE: &str = include_str!("../.github/workflows/release.yml");

fn in_order(text: &str, parts: &[&str]) {
    let mut from = 0;
    for part in parts {
        let at = text[from..]
            .find(part)
            .unwrap_or_else(|| panic!("{part} is missing after the parts before it"));
        from += at + part.len();
    }
}

#[test]
fn test_release_runs_only_for_a_pushed_version_tag() {
    let release = workflow(RELEASE);
    assert_eq!(keys(&release["on"]), ["push"]);
    assert_eq!(keys(&release["on"]["push"]), ["tags"]);
    assert_eq!(strings(&release["on"]["push"]["tags"]), ["v*"]);
    for word in ["workflow_dispatch", "pull_request", "schedule", "branches"] {
        assert!(!RELEASE.contains(word), "{word}");
    }
    let jobs = &release["jobs"];
    assert_eq!(keys(jobs), ["verify", "publish"]);
    for job in ["verify", "publish"] {
        assert_eq!(
            jobs[job]["if"].as_str(),
            Some("github.ref_type == 'tag'"),
            "{job}"
        );
    }
}

#[test]
fn test_release_token_holds_only_what_each_job_uses() {
    let release = workflow(RELEASE);
    assert!(release["permissions"].as_hash().unwrap().is_empty());
    assert_eq!(
        release["jobs"]["verify"]["permissions"],
        map(&[("contents", "read")])
    );
    assert_eq!(
        release["jobs"]["publish"]["permissions"],
        map(&[("contents", "write"), ("packages", "write")])
    );
    for word in ["id-token", "secrets.", "pull-requests"] {
        assert!(!RELEASE.contains(word), "{word}");
    }
    assert_eq!(
        release["concurrency"]["group"].as_str(),
        Some("release-${{ github.ref }}")
    );
    assert_eq!(
        release["concurrency"]["cancel-in-progress"].as_bool(),
        Some(false)
    );
    let tokens = found(&release, "GH_TOKEN");
    assert!(!tokens.is_empty());
    for token in tokens {
        assert_eq!(token.as_str(), Some("${{ github.token }}"));
    }
}

#[test]
fn test_release_verifies_the_tag_the_branch_the_release_the_tests_and_the_audit() {
    let release = workflow(RELEASE);
    let verify = &release["jobs"]["verify"];
    let checkout = &verify["steps"][0];
    assert_eq!(checkout["uses"].as_str(), Some("actions/checkout@v4"));
    assert_eq!(checkout["with"]["fetch-depth"].as_i64(), Some(0));
    in_order(
        &runs(verify).join("\n"),
        &[
            r#"test "$GITHUB_REF_NAME" = "v$version""#,
            r#"git branch -r --format='%(refname:short)' --contains "$GITHUB_SHA""#,
            "grep -qxE 'origin/(development|main)'",
            r#"gh release view "$GITHUB_REF_NAME""#,
            "cargo test --locked",
            "cargo install cargo-audit --locked --version 0.23.0",
            "cargo audit",
        ],
    );
    assert_eq!(release["jobs"]["publish"]["needs"].as_str(), Some("verify"));
}

#[test]
fn test_release_publishes_the_image_once_and_then_the_release() {
    let release = workflow(RELEASE);
    let publish = runs(&release["jobs"]["publish"]).join("\n");
    for part in [
        "${GITHUB_REPOSITORY,,}",
        "${GITHUB_REF_NAME#v}",
        "org.opencontainers.image.source",
        "org.opencontainers.image.revision",
        "org.opencontainers.image.version",
        "--verify-tag",
        "--generate-notes",
    ] {
        assert!(publish.contains(part), "{part}");
    }
    in_order(
        &publish,
        &[
            "docker build",
            "docker create",
            "docker cp",
            "README.md",
            "tar -czf",
            "sha256sum",
            "--version",
            "docker login",
            r#"docker manifest inspect "$IMAGE""#,
            "exit 1",
            "grep -qE 'manifest unknown|name unknown'",
            "docker push",
            r#"gh release create "$GITHUB_REF_NAME""#,
        ],
    );
    let push = release["jobs"]["publish"]["steps"]
        .as_vec()
        .unwrap()
        .iter()
        .filter_map(|step| step["run"].as_str())
        .find(|run| run.contains("docker push"))
        .unwrap();
    in_order(
        push,
        &[
            "docker login",
            r#"docker manifest inspect "$IMAGE""#,
            "2> manifest.txt",
            "exit 1",
            "grep -qE 'manifest unknown|name unknown' manifest.txt",
            "docker push",
        ],
    );
    for word in ["latest", "--platform"] {
        assert!(!RELEASE.contains(word), "{word}");
    }
}

fn files_under(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, found);
        } else {
            found.push(path);
        }
    }
}

#[test]
fn test_every_script_is_strict_and_holds_no_comment() {
    let mut files = Vec::new();
    files_under(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts"),
        &mut files,
    );
    let names: Vec<String> = files
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert!(names.contains(&"load-test.sh".to_string()), "{names:?}");
    assert!(names.contains(&"load.js".to_string()), "{names:?}");
    for path in &files {
        let name = path.display().to_string();
        let text = std::fs::read_to_string(path).unwrap();
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("sh") => assert_script(&name, &text),
            Some("js") => assert!(
                !text.lines().any(|line| {
                    let line = line.trim_start();
                    line.starts_with("//") || line.starts_with("/*")
                }),
                "{name} holds a comment line"
            ),
            _ => panic!("{name} is neither a shell script nor a k6 file"),
        }
    }
}

#[test]
fn test_no_workflow_runs_the_battle_scripts() {
    for (name, text) in workflow_files() {
        for word in ["load-test", "soak-test", "sustained-run", "k6"] {
            assert!(!text.contains(word), "{name} names {word}");
        }
    }
}

const SAMPLE_HEADER: &str = "time_s,rss_kb,fds,threads,client_conns,upstream_conns,in_flight,requests_total,responses_5xx,upstream_errors";

fn samples(lines: usize, row: impl Fn(usize) -> (String, String, String)) -> String {
    let mut text = format!("{SAMPLE_HEADER}\n");
    for index in 0..lines {
        let (rss, fds, threads) = row(index);
        text.push_str(&format!(
            "{},{rss},{fds},{threads},3,2,0,{},0,0\n",
            index * 10,
            index * 100
        ));
    }
    text
}

fn level(rss: u64, fds: &str) -> impl Fn(usize) -> (String, String, String) + '_ {
    move |_| (rss.to_string(), fds.to_string(), "10".to_string())
}

fn grown(column: usize, from: u64, to: u64) -> impl Fn(usize) -> (String, String, String) {
    move |index| {
        let value = if index < 40 { from } else { to };
        let mut row = [20000, 40, 10];
        row[column] = value;
        (row[0].to_string(), row[1].to_string(), row[2].to_string())
    }
}

fn check_samples(name: &str, text: &str) -> (i32, String) {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("check-samples");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{name}.csv"));
    std::fs::write(&file, text).unwrap();
    let output = std::process::Command::new("bash")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/check-samples.sh"
        ))
        .arg(&file)
        .output()
        .unwrap();
    let mut printed = String::from_utf8_lossy(&output.stdout).into_owned();
    printed.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.code().unwrap(), printed)
}

#[test]
fn test_check_samples_applies_the_growth_rule() {
    let cases: Vec<(&str, String, i32, Option<&str>)> = vec![
        ("level", samples(50, level(20000, "40")), 0, None),
        (
            "rss-4200",
            samples(50, grown(0, 20000, 24200)),
            1,
            Some("rss_kb"),
        ),
        ("rss-3000", samples(50, grown(0, 20000, 23000)), 0, None),
        ("rss-4096", samples(50, grown(0, 20000, 24096)), 0, None),
        (
            "rss-large-4200",
            samples(50, grown(0, 100000, 104200)),
            0,
            None,
        ),
        (
            "rss-large-10100",
            samples(50, grown(0, 100000, 110100)),
            1,
            Some("rss_kb"),
        ),
        ("fds-9", samples(50, grown(1, 40, 49)), 1, Some("fds")),
        ("fds-8", samples(50, grown(1, 40, 48)), 0, None),
        (
            "threads-3",
            samples(50, grown(2, 10, 13)),
            1,
            Some("threads"),
        ),
        ("threads-2", samples(50, grown(2, 10, 12)), 0, None),
        ("nine", samples(9, level(20000, "40")), 2, None),
        (
            "fds-na",
            samples(50, level(20000, "NA")),
            0,
            Some("skipped"),
        ),
    ];
    for (name, text, expected, word) in cases {
        let (code, printed) = check_samples(name, &text);
        assert_eq!(code, expected, "{name}: {printed}");
        if let Some(word) = word {
            assert!(printed.contains(word), "{name}: {printed}");
        }
        if expected == 0 && word.is_none() {
            assert!(printed.contains("rss_kb: median"), "{name}: {printed}");
        }
    }
    let (code, printed) = check_samples("missing", "");
    assert_eq!(code, 2, "{printed}");
}
