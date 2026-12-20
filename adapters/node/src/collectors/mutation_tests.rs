use super::*;
use crate::collectors::NodeCollector;
use ayni_core::{AyniPolicy, ExecutionResolution, Offenders, Scope, SignalCollector, SignalResult};
use serde_json::{Value, json};

fn context(root: &Path, policy: &str) -> RunContext {
    let member = root.join("member");
    fs::create_dir_all(&member).unwrap();
    let policy: AyniPolicy = toml::from_str(policy).unwrap();
    RunContext {
        repo_root: root.to_owned(),
        target_root: member.clone(),
        workdir: member.clone(),
        policy: policy.into(),
        scope: Scope::default(),
        execution: ExecutionResolution::direct("npm", member, "fixture", 100),
        cancellation: Default::default(),
        debug: false,
    }
}

fn report(statuses: &[&str]) -> Value {
    let mutants: Vec<_> = statuses
        .iter()
        .enumerate()
        .map(|(index, status)| {
            json!({
                "id": index.to_string(),
                "status": status,
                "mutatorName": "ArithmeticOperator",
                "location": { "start": { "line": index + 1, "column": 7 } }
            })
        })
        .collect();
    json!({
        "schemaVersion": "1.0",
        "files": {"src/math.js": {"source":"export const x = 1", "mutants":mutants}}
    })
}

#[test]
fn node_uses_the_local_api_only_on_opt_in() {
    let directory = tempfile::tempdir().unwrap();
    let context = context(directory.path(), "[checks]\nmutation=false");
    assert_eq!(
        NodeCollector.required_host_executables(SignalKind::Mutation, &context),
        ["node"]
    );
    let scratch = Scratch::new(&context).unwrap();
    let child = scratch.context(&context);
    let (program, args) = command(&child).unwrap();
    assert_eq!(program, "node");
    let script = Path::new(&args[0]);
    assert!(script.starts_with(&child.execution.environment["TMPDIR"]));
    assert!(
        fs::read_to_string(script)
            .unwrap()
            .contains("@stryker-mutator/core")
    );
    let error = NodeCollector
        .collect(SignalKind::Mutation, &context)
        .unwrap_err();
    assert!(error.message.contains("opt-in"));
}

#[test]
fn invalid_or_incomplete_reports_cannot_pass() {
    let directory = tempfile::tempdir().unwrap();
    let context = context(directory.path(), "[checks]\nmutation=true");
    let path = directory.path().join("mutation.json");
    let mut duplicates = report(&["Killed", "Killed"]);
    duplicates["files"]["src/math.js"]["mutants"][1]["id"] = json!("0");
    let mut bad_path = report(&["Killed"]);
    bad_path["files"] = json!({"../outside": bad_path["files"]["src/math.js"]});
    for invalid in [
        json!({}),
        duplicates,
        bad_path,
        report(&["Killed", "Pending"]),
        report(&["Killed", "RuntimeError"]),
        report(&["Unknown"]),
    ] {
        fs::write(&path, invalid.to_string()).unwrap();
        assert!(read_report(&context, &path).is_err(), "{invalid}");
    }
    for invalid in [report(&[]), report(&["Ignored", "CompileError"])] {
        fs::write(&path, invalid.to_string()).unwrap();
        let summary = read_report(&context, &path).unwrap();
        assert!(summary.finish(&context, Language::Node, ENGINE).is_err());
    }
}

#[cfg(unix)]
fn override_context(root: &Path) -> RunContext {
    context(
        root,
        r#"
[checks]
mutation = true
[languages]
enabled = ["node"]
[node.tooling.mutation]
command = "sh"
args = ["run.sh"]
"#,
    )
}

#[cfg(unix)]
#[test]
fn override_scores_fresh_results_and_cleans_private_sandbox() {
    let directory = tempfile::tempdir().unwrap();
    let context = override_context(directory.path());
    assert_eq!(
        NodeCollector.required_host_executables(SignalKind::Mutation, &context),
        ["sh"]
    );
    fs::write(
        context.workdir.join("run.sh"),
        r#"set -eu
printf '%s' "$TMPDIR" > scratch-path
mkdir "$TMPDIR/sandbox"
cp fixture.json "$AYNI_WORK_DIR/mutation.json"
"#,
    )
    .unwrap();
    let input = context.workdir.join("fixture.json");
    fs::write(
        &input,
        report(&["Killed", "Ignored", "NoCoverage", "Survived", "Timeout"]).to_string(),
    )
    .unwrap();
    let row = NodeCollector
        .collect(SignalKind::Mutation, &context)
        .unwrap();
    assert!(!row.pass);
    let SignalResult::Mutation(result) = row.result else {
        panic!("mutation row")
    };
    assert_eq!(result.engine, "stryker");
    assert_eq!((result.killed, result.survived, result.timeout), (1, 2, 1));
    assert_eq!(result.score, Some(25.0));
    let Offenders::Mutation(offenders) = row.offenders else {
        panic!("mutation offenders")
    };
    assert_eq!(offenders.len(), 3);
    assert_eq!(offenders[0].file.as_deref(), Some("member/src/math.js"));
    assert_eq!(offenders[0].line, Some(3));
    assert_eq!(offenders[0].mutation_kind, "ArithmeticOperator");
    assert!(offenders[0].message.contains("NoCoverage"));
    let scratch = fs::read_to_string(context.workdir.join("scratch-path")).unwrap();
    assert!(!Path::new(&scratch).exists());

    fs::write(input, report(&["Killed", "Ignored"]).to_string()).unwrap();
    assert!(
        NodeCollector
            .collect(SignalKind::Mutation, &context)
            .unwrap()
            .pass
    );
}

#[cfg(unix)]
#[test]
fn stale_reports_and_failed_commands_are_never_success_evidence() {
    let directory = tempfile::tempdir().unwrap();
    let context = override_context(directory.path());
    fs::write(
        context.workdir.join("mutation.json"),
        report(&["Killed"]).to_string(),
    )
    .unwrap();
    let script = context.workdir.join("run.sh");
    for command in [
        "cat mutation.json",
        r#"ln -s "$PWD/mutation.json" "$AYNI_WORK_DIR/mutation.json""#,
    ] {
        fs::write(&script, command).unwrap();
        let error = NodeCollector
            .collect(SignalKind::Mutation, &context)
            .unwrap_err();
        assert!(error.message.contains("missing or non-regular report"));
    }

    fs::write(
        script,
        r#"cp mutation.json "$AYNI_WORK_DIR/mutation.json"
exit 5
"#,
    )
    .unwrap();
    let row = NodeCollector
        .collect(SignalKind::Mutation, &context)
        .unwrap();
    assert!(!row.pass);
    assert_eq!(row.result.command_failure().unwrap().exit_code, Some(5));
}
