use super::*;
use ayni_core::{AyniPolicy, ExecutionResolution, Offenders, Scope, SignalResult};

const MODULE: &str = "example.org/gremlins-fixture";
const JSON: &str = include_str!("../../../tests/fixtures/tooling/gremlins/gremlins.json");
const POLICY: &str = include_str!("../../../tests/fixtures/tooling/gremlins/.ayni.toml");

fn context(repo: &Path) -> RunContext {
    let policy: AyniPolicy = toml::from_str(POLICY).unwrap();
    let module = repo.join("app");
    fs::create_dir(&module).unwrap();
    RunContext {
        repo_root: repo.to_owned(),
        target_root: module.clone(),
        workdir: module.clone(),
        policy: policy.into(),
        scope: Scope {
            path: Some("app".into()),
            ..Default::default()
        },
        execution: ExecutionResolution::direct("go", module, "go.mod", 100),
        cancellation: Default::default(),
        debug: false,
    }
}

fn report() -> Report {
    serde_json::from_str(JSON).unwrap()
}

#[test]
fn command_controls_workers_complete_execution_and_output() {
    let repo = tempfile::tempdir().unwrap();
    let mut context = context(repo.path());
    let report = repo.path().join("gremlins.json");
    let (program, args) = command(&context, &report).unwrap();
    assert_eq!(program, "gremlins");
    assert_eq!(
        args,
        [
            "unleash",
            "--workers=1",
            "--timeout-coefficient=30",
            "--integration",
            "--dry-run=false",
            "--diff=",
            &format!("--output={}", report.display())
        ]
    );
    for arg in [
        "--output=stale.json",
        "-oother.json",
        "--diff=HEAD",
        "--dry-run",
        "--integration=false",
        "--",
    ] {
        let config = format!(
            "{POLICY}\n[go.tooling.mutation]\ncommand = 'custom'\nargs = ['unleash', '{arg}']\n"
        );
        let policy: AyniPolicy = toml::from_str(&config).unwrap();
        context.policy = policy.into();
        assert!(command(&context, &report).is_err());
    }
}

#[test]
fn duplicate_mutants_or_source_files_cannot_inflate_the_score() {
    let repo = tempfile::tempdir().unwrap();
    let context = context(repo.path());
    let mut result = report();
    result.files[0]
        .mutations
        .push(report().files[0].mutations.remove(1));
    result.counts.mutants_total += 1;
    result.counts.mutants_killed += 1;
    assert!(result.finish(&context, MODULE).is_err());
    let mut result = report();
    result.files.push(report().files.remove(0));
    result.counts.mutants_total *= 2;
    result.counts.mutants_killed *= 2;
    result.counts.mutants_lived *= 2;
    result.counts.mutants_not_covered *= 2;
    assert!(result.finish(&context, MODULE).is_err());
}

#[test]
fn native_report_scores_uncovered_as_survived_and_preserves_paths() {
    let repo = tempfile::tempdir().unwrap();
    let context = context(repo.path());
    let row = report().finish(&context, MODULE).unwrap();
    assert!(!row.pass);
    assert_eq!(row.language, Language::Go);
    let SignalResult::Mutation(result) = row.result else {
        panic!("mutation result")
    };
    assert_eq!((result.killed, result.survived, result.timeout), (1, 2, 0));
    assert!((result.score.unwrap() - 100.0 / 3.0).abs() < 1e-8);
    let Offenders::Mutation(offenders) = row.offenders else {
        panic!("offenders")
    };
    assert_eq!(offenders.len(), 2);
    assert_eq!(offenders[0].file.as_deref(), Some("app/counter.go"));
    assert_eq!(offenders[0].line, Some(4));
    assert_eq!(offenders[0].mutation_kind, "CONDITIONALS_BOUNDARY");
    assert!(offenders[1].message.contains("NOT COVERED"));
}

#[test]
fn timeouts_fail_and_unmeasured_mutants_do_not_count_as_kills() {
    let repo = tempfile::tempdir().unwrap();
    let context = context(repo.path());
    let mut result = report();
    result.files[0].mutations[0].status = "NOT VIABLE".into();
    result.files[0].mutations[2].status = "TIMED OUT".into();
    result.counts.mutants_lived = 0;
    result.counts.mutants_not_viable = 1;
    result.counts.mutants_not_covered = 0;
    let row = result.finish(&context, MODULE).unwrap();
    assert!(!row.pass);
    let SignalResult::Mutation(result) = row.result else {
        panic!("mutation result")
    };
    assert_eq!((result.killed, result.survived, result.timeout), (1, 0, 1));
    assert_eq!(result.score, Some(50.0));
}

#[test]
fn only_complete_reports_with_viable_kills_pass() {
    let repo = tempfile::tempdir().unwrap();
    let context = context(repo.path());
    let mut result = report();
    result.files[0].mutations[0].status = "SKIPPED".into();
    result.files[0].mutations[2].status = "SKIPPED".into();
    result.counts = Counts {
        mutants_total: 1,
        mutants_killed: 1,
        ..Counts::default()
    };
    assert!(result.finish(&context, MODULE).unwrap().pass);
    let mut result = report();
    result.files.clear();
    result.counts = Counts::default();
    assert!(result.finish(&context, MODULE).is_err());
    let mut result = report();
    result.counts.mutants_total += 1;
    assert!(result.finish(&context, MODULE).is_err());
    for invalid in ["RUNNABLE", "UNKNOWN"] {
        let mut result = report();
        result.files[0].mutations[0].status = invalid.into();
        assert!(result.finish(&context, MODULE).is_err());
    }
}

#[test]
fn wrong_module_or_invalid_location_is_rejected() {
    let repo = tempfile::tempdir().unwrap();
    let context = context(repo.path());
    assert!(report().finish(&context, "other").is_err());
    for invalid in [
        "../counter.go",
        "/counter.go",
        "C:\\counter.go",
        "pkg/../counter.go",
    ] {
        let mut result = report();
        result.files[0].file_name = invalid.into();
        assert!(result.finish(&context, MODULE).is_err());
    }
    let mut result = report();
    result.files[0].mutations[0].line = 0;
    assert!(result.finish(&context, MODULE).is_err());
}

#[cfg(unix)]
fn fake_context(repo: &Path) -> RunContext {
    use std::os::unix::fs::PermissionsExt;
    let mut context = context(repo);
    context
        .execution
        .environment
        .insert("WORKSPACE".into(), String::new());
    let go = repo.join("go");
    fs::write(
        &go,
        r#"#!/bin/sh
case "$*" in
  "env GOWORK") echo "$WORKSPACE" ;;
  "mod edit -json") cat module.json ;;
  *) exit 3 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&go, fs::Permissions::from_mode(0o755)).unwrap();
    context
        .execution
        .environment
        .insert("PATH".into(), format!("{}:/usr/bin:/bin", repo.display()));
    fs::write(
        context.workdir.join("module.json"),
        r#"{"Module":{"Path":"example.org/gremlins-fixture"}}"#,
    )
    .unwrap();
    fs::write(context.workdir.join("gremlins.json"), JSON).unwrap();
    let policy: AyniPolicy = toml::from_str(&format!(
        "{POLICY}\n[go.tooling.mutation]\ncommand = 'sh'\nargs = ['wrapper.sh']\n"
    ))
    .unwrap();
    context.policy = policy.into();
    context
}

#[cfg(unix)]
#[test]
fn override_only_reads_fresh_reports_and_cleans_work_on_failure() {
    let repo = tempfile::tempdir().unwrap();
    let context = fake_context(repo.path());
    let wrapper = context.workdir.join("wrapper.sh");
    fs::write(
        &wrapper,
        r#"set -eu
test "$1" = --integration
test "$2" = --dry-run=false
test "$3" = --diff=
test "$4" = "--output=$AYNI_WORK_DIR/gremlins.json"
test ! -e "$AYNI_WORK_DIR/gremlins.json"
printf '%s' "$TMPDIR" > tmpdir
cp gremlins.json "$AYNI_WORK_DIR/gremlins.json"
"#,
    )
    .unwrap();
    let row = collect(&context).unwrap();
    assert!(row.result.command_failure().is_none());
    let scratch = fs::read_to_string(context.workdir.join("tmpdir")).unwrap();
    assert!(!scratch.is_empty() && !Path::new(&scratch).exists());
    for body in [
        "exit 0",
        "ln -s \"$PWD/gremlins.json\" \"$AYNI_WORK_DIR/gremlins.json\"",
        "echo '{' > \"$AYNI_WORK_DIR/gremlins.json\"",
    ] {
        fs::write(&wrapper, body).unwrap();
        assert!(collect(&context).is_err());
    }
    fs::write(&wrapper, "printf '%s' \"$TMPDIR\" > tmpdir\nexit 7").unwrap();
    let failed = collect(&context).unwrap();
    assert_eq!(failed.result.command_failure().unwrap().exit_code, Some(7));
    let scratch = fs::read_to_string(context.workdir.join("tmpdir")).unwrap();
    assert!(!Path::new(&scratch).exists());
    assert_eq!(
        fs::read_to_string(context.workdir.join("gremlins.json")).unwrap(),
        JSON
    );
}

#[cfg(unix)]
#[test]
fn active_workspace_or_external_replacement_cannot_be_mistaken_for_kills() {
    let repo = tempfile::tempdir().unwrap();
    let mut context = fake_context(repo.path());
    context
        .execution
        .environment
        .insert("WORKSPACE".into(), "/project/go.work".into());
    assert!(
        matches!(collect(&context), Err(CollectorError::Adapter(message)) if message.contains("go.work"))
    );
    context
        .execution
        .environment
        .insert("WORKSPACE".into(), "off".into());
    fs::write(
        context.workdir.join("module.json"),
        r#"{"Module":{"Path":"example.org/demo"},"Replace":[{"New":{"Path":"../shared"}}]}"#,
    )
    .unwrap();
    assert!(
        matches!(collect(&context), Err(CollectorError::Adapter(message)) if message.contains("local replacements"))
    );
}
