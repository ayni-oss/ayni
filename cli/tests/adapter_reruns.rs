//! Run every generated test selector through the public CLI and check the
//! arguments observed by a deterministic stand-in for the language runner.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn round_trip(language: &str, marker: &str, manifest: &str, report: &str, expected: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let service = dir.path().join("services/api");
    fs::create_dir_all(service.join("tests")).unwrap();
    fs::write(service.join(marker), manifest).unwrap();
    fs::write(service.join("tests/test_case.py"), "").unwrap();
    fs::write(service.join("tests/case.test.ts"), "").unwrap();
    fs::write(
        dir.path().join(".ayni.toml"),
        format!(
            r#"
[checks]
test = true
coverage = false
size = false
complexity = false
deps = false
mutation = false
[languages]
enabled = ["{language}"]
[{language}]
roots = ["services/api"]
[{language}.tooling.test]
command = "./runner"
args = []
"#
        ),
    )
    .unwrap();
    let runner = service.join("runner");
    fs::write(
        &runner,
        format!("#!/bin/sh\nset -eu\nprintf '%s\\n' \"$@\" > observed\n{report}\nexit 1\n"),
    )
    .unwrap();
    fs::set_permissions(&runner, fs::Permissions::from_mode(0o755)).unwrap();

    let ayni = env!("CARGO_BIN_EXE_ayni");
    let check = Command::new(ayni)
        .env_remove("AYNI_WORK_DIR")
        .env_remove("AYNI_GRADLE_OUTPUT_ROOT")
        .current_dir(dir.path())
        .arg("check")
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(1), "{check:?}");
    let listing = Command::new(ayni)
        .current_dir(dir.path())
        .args(["verify", "list"])
        .output()
        .unwrap();
    assert!(listing.status.success(), "{listing:?}");
    let text = String::from_utf8(listing.stdout).unwrap();
    let arguments = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("ayni "))
        .unwrap_or_else(|| panic!("{text}: {check:?}"));
    // Only the test fixture supplies reports or selectors to the shell.
    let verify = Command::new("sh")
        .env_remove("AYNI_WORK_DIR")
        .env_remove("AYNI_GRADLE_OUTPUT_ROOT")
        .current_dir(dir.path())
        .env("AYNI", ayni)
        .args(["-c", &format!("exec \"$AYNI\" {arguments}")])
        .output()
        .unwrap();
    assert_eq!(verify.status.code(), Some(1), "{arguments}: {verify:?}");
    let observed = fs::read_to_string(service.join("observed")).unwrap();
    let args: Vec<_> = observed.lines().collect();
    assert!(args.ends_with(expected), "{arguments}: {args:?}");
}

#[test]
fn pytest_uses_the_node_id_even_if_the_crash_is_in_source_code() {
    round_trip(
        "python",
        "pyproject.toml",
        "[project]\nname = 'service'\nversion = '0.1.0'",
        r#"for arg in "$@"; do
    case "$arg" in --json-report-file=*) output="${arg#*=}" ;; esac
done
cat > "$output" <<'JSON'
{"summary":{"total":1,"failed":1},"tests":[{"nodeid":"tests/test_case.py::TestApi::test_create[a+b]","outcome":"failed","call":{"outcome":"failed","crash":{"path":"src/app.py","message":"error"}}}]}
JSON"#,
        &["tests/test_case.py::TestApi::test_create[a+b]"],
    );
}

#[test]
fn vitest_uses_a_relative_file_and_a_literal_name() {
    round_trip(
        "node",
        "package.json",
        r#"{"name":"service"}"#,
        r#"cat <<JSON
{"numTotalTests":1,"numPassedTests":0,"numFailedTests":1,"testResults":[{"name":"$PWD/tests/case.test.ts","status":"failed","assertionResults":[{"status":"failed","fullName":"creates [a+b]"}]}]}
JSON"#,
        &[
            "tests/case.test.ts",
            "--testNamePattern",
            r"creates \[a\+b\]",
        ],
    );
}

#[test]
fn go_uses_the_import_path_and_a_literal_subtest() {
    round_trip(
        "go",
        "go.mod",
        "module example.com/api\n\ngo 1.22\n",
        r#"cat <<'JSON'
{"Action":"start","Package":"example.com/api/db"}
{"Action":"run","Package":"example.com/api/db","Test":"TestCreate/a+b"}
{"Action":"fail","Package":"example.com/api/db","Test":"TestCreate/a+b"}
{"Action":"fail","Package":"example.com/api/db"}
JSON"#,
        &[
            "test",
            "example.com/api/db",
            "-json",
            "-run",
            r"^TestCreate$/^a\+b$",
        ],
    );
}

#[test]
fn gradle_combines_the_junit_class_and_method() {
    round_trip(
        "kotlin",
        "build.gradle.kts",
        "",
        r#"out=build/test-results/test
root="${AYNI_WORK_DIR:-${AYNI_GRADLE_OUTPUT_ROOT:-}}"
if [ -n "$root" ]; then out="$root/test/root/$out"; fi
mkdir -p "$out"
cat > "$out/TEST-Service.xml" <<'XML'
<testsuite tests="1" failures="1" errors="0" skipped="0"><testcase classname="org.demo.ServiceTest" name="creates()"><failure message="broken"/></testcase></testsuite>
XML"#,
        &["--tests", "org.demo.ServiceTest.creates"],
    );
}

#[test]
fn cargo_uses_the_failed_test_name() {
    round_trip(
        "rust",
        "Cargo.toml",
        "[package]\nname = 'service'\nversion = '0.1.0'",
        r#"echo 'test api::creates ... FAILED'
echo 'test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out'"#,
        &["test", "api::creates"],
    );
}
