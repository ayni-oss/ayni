use serde_json::Value;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};
use tempfile::{TempDir, tempdir};

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ayni"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn json(root: &Path, args: &[&str]) -> Value {
    let output = invoke(root, args);
    assert!(output.status.success(), "{args:?} {output:?}");
    serde_json::from_slice(&output.stdout).expect("one JSON document")
}

fn file(path: impl AsRef<Path>, content: &str) {
    fs::create_dir_all(path.as_ref().parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn executable(path: impl AsRef<Path>, script: &str) {
    file(&path, script);
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn python_test_project() -> TempDir {
    let repo = tempdir().unwrap();
    file(
        repo.path().join(".ayni.toml"),
        r#"
[checks]
test = true
coverage = false
size = false
complexity = false
deps = false
mutation = false
[languages]
enabled = ["python"]
[python]
roots = ["a/b", "a__b"]
[python.tooling.test]
command = "./pytest"
"#,
    );
    for root in ["a/b", "a__b"] {
        let path = repo.path().join(root);
        file(path.join("pyproject.toml"), "[project]\nname='app'\n");
        executable(
            path.join("pytest"),
            r#"#!/bin/sh
set -eu
test "$2" = "--json-report-file=$AYNI_WORK_DIR/pytest-report.json"
echo '{"duration":1,"summary":{"total":1,"passed":1,"failed":0,"error":0},"tests":[{"outcome":"passed"}]}' > "$AYNI_WORK_DIR/pytest-report.json"
"#,
        );
    }
    repo
}

#[test]
fn raw_work_is_isolated_and_debug_retention_is_explicit() {
    let repo = python_test_project();
    let root = repo.path();
    let inspect = ["storage", "--output", "json"];
    assert_eq!(json(root, &inspect)["logical_bytes"], 0);
    assert!(!root.join(".ayni").exists());

    json(root, &["check", "--output", "json", "--keep-work"]);
    let report = json(root, &inspect);
    let entry = report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "retained")
        .unwrap();
    let work = root.join(entry["path"].as_str().unwrap());
    assert_eq!(
        fs::read_dir(&work)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|f| f.path().join("pytest-report.json").is_file())
            .count(),
        2
    );

    json(
        root,
        &["verify", "test", "--language", "python", "--output", "json"],
    );
    file(root.join(".ayni/work/python/workspace/legacy"), "user data");
    let preview = json(root, &["prune", "--output", "json"]);
    assert_eq!(preview["removed_bytes"], 0);
    assert_eq!(preview["reclaimable_bytes"], report["reclaimable_bytes"]);
    assert!(work.is_dir());
    let applied = json(root, &["prune", "--apply", "--output", "json"]);
    assert_eq!(applied["removed_bytes"], report["reclaimable_bytes"]);
    assert!(!work.exists());
    for name in [
        "last/signals.json",
        "verify/last/signals.json",
        "work/python/workspace/legacy",
    ] {
        assert!(root.join(".ayni").join(name).is_file(), "{name}");
    }
    assert_eq!(json(root, &inspect)["reclaimable_bytes"], 0);
}

#[test]
fn failed_tests_drop_raw_work_but_keep_their_normalized_evidence() {
    let repo = python_test_project();
    executable(
        repo.path().join("a/b/pytest"),
        "#!/bin/sh\necho 'broken' > \"$AYNI_WORK_DIR/pytest-report.json\"\nexit 1\n",
    );
    let output = invoke(repo.path(), &["check", "--output", "json"]);
    assert!(!output.status.success());
    assert_eq!(
        fs::read_dir(repo.path().join(".ayni/work"))
            .unwrap()
            .count(),
        0
    );
    assert!(repo.path().join(".ayni/last/signals.json").is_file());
}

#[test]
fn mutmut_writes_only_to_a_private_source_copy() {
    let repo = tempdir().unwrap();
    let root = repo.path();
    let policy = include_str!("../../adapters/python/tests/fixtures/tooling/mutmut/.ayni.toml");
    file(
        root.join(".ayni.toml"),
        &format!("{policy}\n[python.tooling.mutation]\ncommand='./mutmut'\n"),
    );
    file(root.join("pyproject.toml"), "[project]\nname='example'\n");
    file(root.join("src/source.py"), "source");
    file(root.join(".mutmut-cache"), "project cache");
    executable(
        root.join("mutmut"),
        r#"#!/bin/sh
set -eu
if [ "$1" = run ]; then
    test ! -f .mutmut-cache
    test "$(cat src/source.py)" = source
    echo mutant > src/source.py
    echo current > .mutmut-cache
else
    test "$1" = junitxml
    test "$(cat .mutmut-cache)" = current
    echo '<testsuite tests="1" failures="0" errors="0"><testcase name="Mutant #1"></testcase></testsuite>'
fi
"#,
    );
    json(
        root,
        &[
            "verify",
            "mutation",
            "--language",
            "python",
            "--output",
            "json",
        ],
    );
    assert_eq!(
        fs::read_to_string(root.join("src/source.py")).unwrap(),
        "source"
    );
    assert_eq!(
        fs::read_to_string(root.join(".mutmut-cache")).unwrap(),
        "project cache"
    );
    assert_eq!(fs::read_dir(root.join(".ayni/work")).unwrap().count(), 0);
    symlink("source.py", root.join("src/link.py")).unwrap();
    let unsafe_run = invoke(root, &["check", "--output", "json"]);
    assert!(!unsafe_run.status.success());
    assert_eq!(fs::read_dir(root.join(".ayni/work")).unwrap().count(), 0);
}

#[test]
fn kotlin_mutation_only_accepts_current_run_reports() {
    let repo = tempdir().unwrap();
    let root = repo.path();
    file(
        root.join(".ayni.toml"),
        r#"
[checks]
test=false
coverage=false
size=false
complexity=false
deps=false
mutation=true
[languages]
enabled=["kotlin"]
[kotlin]
roots=["."]
"#,
    );
    file(root.join("build.gradle.kts"), "plugins {}");
    let old = root.join("build/reports/pitest/old/mutations.xml");
    file(
        &old,
        "<mutations><mutation status='SURVIVED' detected='false'><sourceFile>B.kt</sourceFile></mutation></mutations>",
    );
    executable(
        root.join("gradlew"),
        r#"#!/bin/sh
set -eu
test "$1" = pitest
test -f "$AYNI_WORK_DIR/mutation/output.init.gradle"
mkdir -p "$AYNI_WORK_DIR/mutation/root/build/reports/pitest"
echo '<mutations><mutation status="KILLED" detected="true"><sourceFile>A.kt</sourceFile></mutation></mutations>' > "$AYNI_WORK_DIR/mutation/root/build/reports/pitest/mutations.xml"
"#,
    );
    json(
        root,
        &[
            "verify",
            "mutation",
            "--language",
            "kotlin",
            "--output",
            "json",
        ],
    );
    assert!(old.is_file());
    assert_eq!(fs::read_dir(root.join(".ayni/work")).unwrap().count(), 0);
}

#[test]
fn symlinked_evidence_parent_never_invalidates_another_checkout() {
    let repo = python_test_project();
    let outside = tempdir().unwrap();
    let evidence = outside.path().join("last/signals.json");
    file(&evidence, "existing");
    symlink(outside.path(), repo.path().join(".ayni")).unwrap();
    let output = invoke(repo.path(), &["check", "--output", "json"]);
    assert!(!output.status.success());
    assert_eq!(fs::read_to_string(evidence).unwrap(), "existing");
    assert!(!outside.path().join("work").exists());
}

#[test]
fn node_combined_reports_do_not_replace_project_outputs() {
    let repo = tempdir().unwrap();
    let root = repo.path();
    file(
        root.join(".ayni.toml"),
        r#"
[checks]
test=true
coverage=true
size=false
complexity=false
deps=false
mutation=false
[languages]
enabled=["node"]
[node]
roots=["."]
[node.tooling]
coverage_satisfies_test=true
[node.tooling.coverage]
command="./vitest"
"#,
    );
    file(
        root.join("package.json"),
        r#"{"name":"fixture","version":"1.0.0"}"#,
    );
    for name in [".vitest/json/output.json", "coverage/coverage-summary.json"] {
        file(root.join(name), "project evidence");
    }
    executable(
        root.join("vitest"),
        r#"#!/bin/sh
set -eu
case "$*" in *"--coverage.reportsDirectory=$AYNI_WORK_DIR/coverage"*) ;; *) exit 2 ;; esac
case "$*" in *"--outputFile=$AYNI_WORK_DIR/.vitest/json/output.json"*) ;; *) exit 2 ;; esac
mkdir -p "$AYNI_WORK_DIR/coverage" "$AYNI_WORK_DIR/.vitest/json"
echo '{"total":{"lines":{"pct":84.0},"branches":{"pct":72.0}}}' > "$AYNI_WORK_DIR/coverage/coverage-summary.json"
echo '{"numTotalTests":9,"numPassedTests":9,"numFailedTests":0,"testResults":[]}' > "$AYNI_WORK_DIR/.vitest/json/output.json"
"#,
    );
    json(root, &["check", "--output", "json"]);
    for name in [".vitest/json/output.json", "coverage/coverage-summary.json"] {
        assert_eq!(
            fs::read_to_string(root.join(name)).unwrap(),
            "project evidence"
        );
    }
    assert_eq!(fs::read_dir(root.join(".ayni/work")).unwrap().count(), 0);
}

#[test]
fn cooperative_cancellation_releases_the_lease_and_removes_partial_output() {
    use std::time::{Duration, Instant};
    let repo = python_test_project();
    let root = repo.path();
    executable(
        root.join("a/b/pytest"),
        r#"#!/bin/sh
set -eu
echo partial > "$AYNI_WORK_DIR/pytest-report.json"
touch ready
exec sleep 10
"#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_ayni"))
        .current_dir(root)
        .args([
            "verify",
            "test",
            "--language",
            "python",
            "--root",
            "a/b",
            "--output",
            "json",
        ])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !root.join("a/b/ready").is_file() {
        assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(10));
    }
    let report = json(root, &["prune", "--apply", "--output", "json"]);
    assert_eq!(report["removed_bytes"], 0);
    // SAFETY: this is our own live, unreaped child process.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(4), "{result:?}");
    assert_eq!(fs::read_dir(root.join(".ayni/work")).unwrap().count(), 0);
}
