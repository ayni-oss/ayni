use ayni_adapters_common::collector::{CollectorError, CollectorResult};
use ayni_adapters_common::exec::run_command_for_context_structured;
use ayni_adapters_common::failure::command_failure_from_output;
use ayni_adapters_common::mutation::{Outcome, Scratch, Summary, failed};
use ayni_adapters_common::paths::to_repo_relative_path;
use ayni_core::{Language, RunContext, SignalKind};
use serde::Deserialize;
use std::path::Path;

const ENGINE: &str = "cargo-mutants";

pub(super) fn collect(context: &RunContext) -> CollectorResult {
    if !context.policy.checks.mutation {
        return Err(CollectorError::Adapter("mutation requires opt-in".into()));
    }
    let scratch = Scratch::new(context)?;
    let owner = &context.execution.exec_cwd;
    let (program, mut args) = command(context)?;
    args.extend([
        "--output".to_owned(),
        scratch.path().to_string_lossy().into_owned(),
    ]);
    let mut child = scratch.context(context);
    let target = Path::new(&child.execution.environment["TMPDIR"]).join("target");
    child.execution.environment.insert(
        "CARGO_TARGET_DIR".into(),
        target.to_string_lossy().into_owned(),
    );
    let output = run_command_for_context_structured(&child, &program, &args)?;
    let code = output.status.code();
    if !matches!(code, Some(0 | 2 | 3)) {
        return Ok(failed(
            context,
            Language::Rust,
            ENGINE,
            command_failure_from_output(context, SignalKind::Mutation, &program, &args, &output),
        ));
    }
    let data = read_report(scratch.path()).map_err(CollectorError::Adapter)?;
    let summary = parse(&data, &context.repo_root, owner, code).map_err(CollectorError::Adapter)?;
    summary.finish(context, Language::Rust, ENGINE)
}

fn read_report(reports: &Path) -> Result<Vec<u8>, String> {
    let path = reports.join("mutants.out/outcomes.json");
    if !path.symlink_metadata().is_ok_and(|m| m.is_file())
        || path.canonicalize().ok().as_ref() != Some(&path)
    {
        return Err("cargo-mutants did not write a regular outcomes.json".into());
    }
    std::fs::read(path).map_err(|error| format!("cannot read cargo-mutants outcomes: {error}"))
}

fn command(context: &RunContext) -> Result<(String, Vec<String>), CollectorError> {
    if let Some(tool) = context
        .policy
        .tool_override_for(Language::Rust, SignalKind::Mutation)
    {
        if tool.args.iter().any(|arg| {
            matches!(arg.as_str(), "--in-place" | "-o" | "--output" | "--")
                || arg.starts_with("--output=")
        }) {
            return Err(CollectorError::Adapter(
                "Ayni controls mutation output and workspace isolation".into(),
            ));
        }
        return Ok((tool.command.clone(), tool.args.clone()));
    }
    let mut args = vec!["mutants".into(), "--jobs".into(), "1".into()];
    args.extend(super::default_cargo_scope(context, true).map_err(CollectorError::Adapter)?);
    Ok(("cargo".into(), args))
}

#[derive(Deserialize)]
struct Report {
    total_mutants: u64,
    caught: u64,
    missed: u64,
    timeout: u64,
    unviable: u64,
    outcomes: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    scenario: Scenario,
    summary: String,
}

#[derive(Deserialize)]
enum Scenario {
    Baseline,
    Mutant(Mutant),
}

#[derive(Deserialize)]
struct Mutant {
    name: String,
    file: String,
    genre: String,
    span: Span,
}
#[derive(Deserialize)]
struct Span {
    start: Position,
}
#[derive(Deserialize)]
struct Position {
    line: u64,
}

fn parse(data: &[u8], root: &Path, owner: &Path, code: Option<i32>) -> Result<Summary, String> {
    let report: Report = serde_json::from_slice(data)
        .map_err(|error| format!("invalid cargo-mutants report: {error}"))?;
    let mut summary = Summary::default();
    let mut counts = [0u64; 4];
    let mut entries = report.outcomes.into_iter();
    if !matches!(entries.next(), Some(Entry {scenario: Scenario::Baseline, summary}) if summary == "Success")
    {
        return Err("cargo-mutants requires a passing baseline".into());
    }
    for entry in entries {
        let Scenario::Mutant(m) = entry.scenario else {
            return Err("duplicate baseline".into());
        };
        let (index, status) = classify(&entry.summary)?;
        validate_location(&m)?;
        counts[index] += 1;
        summary.record(
            status,
            Some(to_repo_relative_path(root, &owner.join(m.file))),
            Some(m.span.start.line),
            Some(m.genre),
            m.name,
        );
    }
    let expected = if report.timeout > 0 {
        3
    } else if report.missed > 0 {
        2
    } else {
        0
    };
    if counts
        != [
            report.caught,
            report.missed,
            report.timeout,
            report.unviable,
        ]
        || counts.iter().sum::<u64>() != report.total_mutants
        || code != Some(expected)
    {
        return Err("cargo-mutants counts or exit status disagree with outcomes".into());
    }
    Ok(summary)
}

fn classify(summary: &str) -> Result<(usize, Outcome), String> {
    match summary {
        "CaughtMutant" => Ok((0, Outcome::Killed)),
        "MissedMutant" => Ok((1, Outcome::Survived)),
        "Timeout" => Ok((2, Outcome::Timeout)),
        "Unviable" => Ok((3, Outcome::Ignored)),
        other => Err(format!("unknown cargo-mutants outcome: {other}")),
    }
}

fn validate_location(m: &Mutant) -> Result<(), String> {
    use std::path::Component;
    if m.file.is_empty()
        || m.span.start.line == 0
        || m.name.is_empty()
        || m.genre.is_empty()
        || Path::new(&m.file)
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err("invalid cargo-mutants source location".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_survivors_require_a_complete_report_and_consistent_status() {
        let mut report = json!({"total_mutants":1,"caught":0,"missed":1,"timeout":0,"unviable":0,
            "outcomes":[{"scenario":"Baseline","summary":"Success"},
                {"scenario":{"Mutant":{"name":"replace +","file":"src/lib.rs","genre":"BinaryOperator","span":{"start":{"line":2}}}},"summary":"MissedMutant"}]});
        let root = Path::new("/repo");
        let read = |r: &serde_json::Value, code| {
            parse(&serde_json::to_vec(r).unwrap(), root, root, Some(code))
        };
        read(&report, 2).unwrap();
        assert!(read(&report, 0).is_err());
        report["outcomes"][1]["summary"] = json!("Timeout");
        report["timeout"] = json!(1);
        report["missed"] = json!(0);
        read(&report, 3).unwrap();
        report["outcomes"][1]["summary"] = json!("Unknown");
        assert!(read(&report, 3).is_err());
        report["outcomes"].as_array_mut().unwrap().pop();
        assert!(read(&report, 3).is_err());
    }
}
