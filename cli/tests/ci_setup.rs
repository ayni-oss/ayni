#![cfg(unix)]
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const GITHUB: &str = ".github/workflows/ayni.yml";
const GITLAB: &str = ".gitlab-ci.yml";
const SCRIPT: &str = "ci/ayni.sh";

fn executable(path: &Path, contents: &str) {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{contents}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn fixture() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("bin")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = 'fixture'\nversion = '0.1.0'\nrust-version = '1.93.0'\n",
    )
    .unwrap();
    fs::write(root.join("Cargo.lock"), "version = 4\n").unwrap();
    fs::write(
        root.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = '1.93.0'\n",
    )
    .unwrap();
    executable(
        &root.join("bin/mise"),
        r#"test "$*" = "--no-config version"
echo '2026.8.7 linux-x64'"#,
    );
    dir
}

fn setup(dir: &TempDir, provider: &str, args: &[&str]) -> Output {
    let bin = dir.path().join("bin");
    Command::new(env!("CARGO_BIN_EXE_ayni"))
        .args(["ci", "setup", "--provider", provider, "--repo-root"])
        .arg(dir.path())
        .args(args)
        .env("PATH", &bin)
        .output()
        .unwrap()
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn read(root: &Path, name: &str) -> String {
    fs::read_to_string(root.join(name)).unwrap()
}

#[test]
fn preview_check_write_and_recheck_are_local_and_preserve_repository_files() {
    let dir = fixture();
    let root = dir.path();
    let original = "lint:\n  script: echo lint";
    fs::write(root.join(GITLAB), original).unwrap();
    let preview = success(setup(&dir, "both", &[]));
    assert_eq!(preview, success(setup(&dir, "both", &["--dry-run"])));
    for name in [GITHUB, GITLAB, SCRIPT, ".ayni.toml", ".ayni.lock"] {
        assert!(preview.contains(name));
    }
    assert!(!preview.contains("echo lint"));
    assert_eq!(setup(&dir, "both", &["--check"]).status.code(), Some(1));
    assert!(!root.join(".ayni.toml").exists());
    assert!(!root.join(".ayni.lock").exists());
    assert!(!root.join(".github").exists());
    assert!(!root.join("ci").exists());
    assert_eq!(read(root, GITLAB), original);

    success(setup(&dir, "both", &["--write"]));
    let lock = read(root, ".ayni.lock");
    let policy = read(root, ".ayni.toml");
    assert!(policy.contains("test = true"));
    assert!(policy.contains("mutation = false"));
    let parsed: ayni_core::EnvironmentLock = serde_json::from_str(&lock).unwrap();
    assert_eq!(parsed.targets().len(), 1);
    let github = read(root, GITHUB);
    let gitlab = read(root, GITLAB);
    assert!(gitlab.starts_with(original));
    assert!(gitlab.contains("merge_request_event") && gitlab.contains("CI_DEFAULT_BRANCH"));
    assert!(github.contains("pull_request:") && github.contains("default_branch"));
    assert!(github.contains("persist-credentials: false"));
    assert!(!github.contains("pull_request_target"));
    for job in [&github, &gitlab] {
        assert!(job.contains(".ayni/last/signals.json"));
        assert!(job.contains(".ayni/ci-report.md"));
        assert!(job.contains("bash ci/ayni.sh docker"));
        assert!(job.contains(".ayni/ci-cache"));
        assert!(job.contains(".ayni.lock"));
    }
    for line in github.lines().filter(|line| line.contains("uses:")) {
        let hash = line
            .split_once('@')
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap();
        assert_eq!(hash.len(), 40);
        assert!(hash.bytes().all(|c| c.is_ascii_hexdigit()));
    }
    let script = read(root, SCRIPT);
    assert!(script.contains(env!("CARGO_PKG_VERSION")));
    assert!(script.contains("sha256sum -c"));
    assert!(script.contains("GITHUB_STEP_SUMMARY"));
    assert!(script.contains("--cache-from") && script.contains("--cache-to"));
    assert!(!script.contains("docker push"));
    assert!(
        Command::new("bash")
            .arg("-n")
            .arg(root.join(SCRIPT))
            .status()
            .unwrap()
            .success()
    );
    fs::remove_file(root.join("bin/mise")).unwrap();
    success(setup(&dir, "both", &["--check"]));
    assert!(success(setup(&dir, "both", &["--write"])).contains("current"));
    for (name, unchanged) in [
        (GITHUB, github),
        (GITLAB, gitlab),
        (SCRIPT, script),
        (".ayni.toml", policy),
        (".ayni.lock", lock),
    ] {
        assert_eq!(read(root, name), unchanged);
    }
    assert!(!root.join(".ayni").exists());
}

#[test]
fn provider_selection_and_digest_updates_preserve_other_jobs() {
    let dir = fixture();
    let root = dir.path();
    let image = format!(
        "registry.example.org:5000/org/repo@sha256:{}",
        "a".repeat(64)
    );
    let options = ["--write", "--image", &image];
    success(setup(&dir, "gitlab", &options));
    assert!(!root.join(GITHUB).exists());
    let gitlab = read(root, GITLAB);
    assert!(gitlab.contains(&image) && gitlab.contains("entrypoint: [\"\"]"));
    assert!(gitlab.contains("bash ci/ayni.sh prebuilt"));
    assert!(!gitlab.contains("cache:"));
    let extra = "after:\n  script: echo after\n";
    fs::write(root.join(GITLAB), format!("{gitlab}{extra}")).unwrap();
    success(setup(&dir, "github", &options));
    let github = read(root, GITHUB);
    assert!(github.contains(&image));
    assert!(!github.contains("actions/cache"));
    assert_eq!(read(root, GITLAB), format!("{gitlab}{extra}"));
    success(setup(&dir, "both", &["--image", &image, "--check"]));
    assert_eq!(setup(&dir, "both", &["--check"]).status.code(), Some(1));
    success(setup(&dir, "gitlab", &["--write"]));
    assert_eq!(github, read(root, GITHUB));
    let updated = read(root, GITLAB);
    assert!(updated.ends_with(extra));
    assert!(!updated.contains(&image));
    assert_eq!(updated.matches("ayni-quality:").count(), 1);
}

#[test]
fn existing_gitlab_test_stage_and_default_runner_tags_are_preserved() {
    for stages in [
        "stages: [build, test]",
        "stages:\n  - build\n  - 'test' # quality",
    ] {
        let dir = fixture();
        let original = format!("{stages}\ndefault:\n  tags: [linux]\n");
        fs::write(dir.path().join(GITLAB), &original).unwrap();
        success(setup(&dir, "gitlab", &["--write"]));
        success(setup(&dir, "gitlab", &["--check"]));
        let content = read(dir.path(), GITLAB);
        assert!(content.starts_with(&original));
        assert!(content.contains("default: [tags]"));
    }
}

#[test]
fn conflicts_and_resolution_failures_prevent_partial_setup() {
    let dir = fixture();
    let root = dir.path();
    for content in [
        "ayni-quality:\n  script: other\n",
        "workflow:\n  rules: []\n",
        "stages: [custom]\n",
        "# AYNI:CI:BEGIN sha256:edited\n",
    ] {
        fs::write(root.join(GITLAB), content).unwrap();
        assert!(!setup(&dir, "both", &["--write"]).status.success());
        assert_eq!(read(root, GITLAB), content);
        assert!(!root.join(".ayni.toml").exists());
        assert!(!root.join(GITHUB).exists());
    }
    let outside = TempDir::new().unwrap();
    symlink(outside.path(), root.join(".github")).unwrap();
    assert!(!setup(&dir, "github", &["--write"]).status.success());
    assert!(!outside.path().join("workflows").exists());
    fs::remove_file(root.join(".github")).unwrap();
    fs::remove_file(root.join("Cargo.lock")).unwrap();
    assert!(!setup(&dir, "github", &["--write"]).status.success());
    for name in [GITHUB, SCRIPT, ".ayni.toml", ".ayni.lock"] {
        assert!(!root.join(name).exists());
    }
}

#[test]
fn stale_locks_and_edited_ci_are_never_silently_refreshed() {
    let dir = fixture();
    let root = dir.path();
    let policy = "[checks]\ntest = true\ncoverage = false\nsize = false\ncomplexity = false\ndeps = false\nmutation = false\n[languages]\nenabled = [\"rust\"]\n# team policy\n";
    fs::write(root.join(".ayni.toml"), policy).unwrap();
    success(setup(&dir, "github", &["--write"]));
    let lock = read(root, ".ayni.lock");
    let original = read(root, GITHUB);
    let edited = original.replace("timeout-minutes: 60", "timeout-minutes: 90");
    for content in [&edited, &String::from("name: team\n")] {
        fs::write(root.join(GITHUB), content).unwrap();
        assert!(!setup(&dir, "both", &["--write"]).status.success());
        assert_eq!(read(root, GITHUB), *content);
    }
    fs::write(root.join(GITHUB), original).unwrap();
    fs::write(root.join("Cargo.lock"), "version = 3\n").unwrap();
    for mode in ["--write", "--check"] {
        let result = setup(&dir, "both", &[mode]);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("stale"));
    }
    assert_eq!(read(root, ".ayni.toml"), policy);
    assert_eq!(read(root, ".ayni.lock"), lock);
    assert!(!root.join(GITLAB).exists());
}

#[test]
fn malformed_inputs_are_rejected_without_writing() {
    let dir = fixture();
    for image in [
        "repo:latest",
        "repo@sha256:bad",
        &format!("repo'\n@sha256:{}", "a".repeat(64)),
    ] {
        assert_eq!(
            setup(&dir, "both", &["--image", image, "--write"])
                .status
                .code(),
            Some(2)
        );
    }
    for pair in [
        ["--write", "--dry-run"],
        ["--check", "--write"],
        ["--dry-run", "--check"],
    ] {
        assert_eq!(setup(&dir, "both", &pair).status.code(), Some(2));
    }
    assert_eq!(setup(&dir, "other", &["--write"]).status.code(), Some(2));
    assert!(!dir.path().join(".ayni.toml").exists());
}

fn evidence(root: &Path) -> String {
    use ayni_core::{
        ArtifactToolVersion, Budget, CompletionScope, EnvironmentLock, ExecutionMode, Language,
        Offenders, RunArtifact, RunArtifactMetadata, RunCompletion, Scope, SignalKind,
        SignalResult, SignalRow, TestBudget, TestResult,
    };
    let lock: EnvironmentLock = serde_json::from_str(&read(root, ".ayni.lock")).unwrap();
    let artifact = RunArtifact {
        metadata: RunArtifactMetadata {
            execution_mode: ExecutionMode::Managed,
            environment_lock_fingerprint: Some(lock.fingerprint().into()),
            tool_versions: vec![ArtifactToolVersion {
                tool: "rust".into(),
                version: "1.93.0".into(),
            }],
            ..RunArtifactMetadata::default()
        },
        completion: RunCompletion::complete(CompletionScope::Repository, 1),
        rows: vec![SignalRow {
            kind: SignalKind::Test,
            language: Language::Rust,
            scope: Scope {
                workspace_root: ".".into(),
                file: None,
                package: None,
                path: None,
            },
            pass: true,
            result: SignalResult::Test(TestResult {
                total_tests: 1,
                passed: 1,
                failed: 0,
                runner: "fixture".into(),
                failure: None,
                duration_ms: None,
            }),
            budget: Budget::Test(TestBudget::default()),
            offenders: Offenders::Test(Vec::new()),
        }],
        ..RunArtifact::default()
    };
    serde_json::to_string_pretty(&artifact).unwrap()
}

#[test]
fn prebuilt_job_checks_fresh_evidence_after_checkout_and_preserves_failures() {
    let dir = fixture();
    let root = dir.path();
    success(setup(&dir, "both", &["--write"]));
    let script = read(root, SCRIPT).replace("/usr/local/bin/", "./bin/");
    symlink(env!("CARGO_BIN_EXE_ayni"), root.join("bin/ayni")).unwrap();
    executable(
        &root.join("bin/ayni-entrypoint"),
        r#"test -f .ayni.lock
test "$*" = "./bin/ayni check --output markdown"
test ! -e .ayni/last/signals.json
echo '# Current report'
mkdir -p .ayni/last
if test -f candidate; then cp candidate .ayni/last/signals.json; fi
exit "$OUTCOME""#,
    );
    let run = |status: &str| {
        Command::new("bash")
            .args(["-c", &script, "check.sh", "prebuilt"])
            .current_dir(root)
            .env("OUTCOME", status)
            .env("GITHUB_STEP_SUMMARY", root.join("summary"))
            .output()
            .unwrap()
    };
    let candidate = root.join("candidate");
    let valid = evidence(root);
    fs::write(&candidate, &valid).unwrap();
    success(run("0"));
    assert_eq!(read(root, "summary"), "# Current report\n");
    assert_eq!(run("4").status.code(), Some(4));
    assert_eq!(read(root, ".ayni/ci-report.md"), "# Current report\n");
    assert_eq!(read(root, ".ayni/last/signals.json"), valid);
    fs::remove_file(&candidate).unwrap();
    assert!(!run("0").status.success());
    assert!(!root.join(".ayni/last/signals.json").exists());
    for bad in [
        valid.replace("repository", "requested"),
        valid.replace("\"completed_targets\": 1", "\"completed_targets\": 0"),
        valid.replace(
            "\"execution_mode\": \"managed\"",
            "\"execution_mode\": \"host\"",
        ),
        valid.replace("\"status\": \"pass\"", "\"status\": \"fail\""),
        valid.replace(
            "\"environment_lock_fingerprint\": \"sha256:",
            "\"environment_lock_fingerprint\": \"sha256:f",
        ),
    ] {
        fs::write(&candidate, bad).unwrap();
        assert!(!run("0").status.success());
    }
}

#[test]
fn docker_job_verifies_the_release_and_uses_the_locked_build_cache() {
    let dir = fixture();
    let root = dir.path();
    success(setup(&dir, "both", &["--write"]));
    fs::write(root.join("candidate"), evidence(root)).unwrap();
    executable(
        &root.join("bin/release"),
        r#"if test "$1 ${2:-}" = "env build"; then
    echo "$*" > build-args
    exit 0
fi
exec "$REAL_CLI" "$@""#,
    );
    // Keep the entire test offline. The fake engine can only emulate the
    // small, read-only inspect path and run the fixed managed command.
    let fixture = r#"
uname() { echo 'Linux x86_64'; }
curl() {
  case "$5" in
    */SHA256SUMS) printf '%064d  ayni-ayni-v%s-x86_64-unknown-linux-gnu.tar.gz\n' 0 "$version" > "$7" ;;
    */ayni-ayni-v*.tar.gz) touch "$7" ;;
    *) exit 99 ;;
  esac
}
sha256sum() { cat >/dev/null; test "$*" = "-c -" && test "$CHECKSUM" = valid; }
tar() { cat bin/release; }
docker() {
    case "$1" in
        buildx) echo 'Driver: docker-container' ;;
        image) echo '{}' ;;
        create) echo 'test-container' ;;
        cp) cp bin/release "$3" ;;
        rm) test "$2" = test-container ;;
        run)
            echo "$*" > run-args
            echo '# Docker report'
            mkdir -p .ayni/last
            cp candidate .ayni/last/signals.json ;;
        *) exit 98 ;;
    esac
}
jq() {
    if test "$1" = -er; then printf 'sha256:%064d\n' 0; else cat >/dev/null; fi
}
source ci/ayni.sh docker
"#;
    let run = |checksum: &str| {
        Command::new("bash")
            .args(["-c", fixture])
            .current_dir(root)
            .env("REAL_CLI", env!("CARGO_BIN_EXE_ayni"))
            .env("CHECKSUM", checksum)
            .env_remove("GITHUB_STEP_SUMMARY")
            .env_remove("AYNI_CACHE_POLICY")
            .output()
            .unwrap()
    };
    assert!(!run("invalid").status.success());
    assert!(!root.join("build-args").exists());
    success(run("valid"));
    assert!(read(root, "build-args").contains("--cache-to type=local"));
    assert!(read(root, "run-args").contains("sha256:"));
    assert!(read(root, "run-args").ends_with("/usr/local/bin/ayni check --output markdown\n"));
    fs::create_dir(root.join(".ayni/ci-cache")).unwrap();
    fs::write(root.join(".ayni/ci-cache/index.json"), "{}").unwrap();
    success(run("valid"));
    assert!(read(root, "build-args").contains("--cache-from type=local"));
}
