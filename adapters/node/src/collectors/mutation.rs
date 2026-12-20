use super::util::command_failure_from_output;
use ayni_adapters_common::collector::{CollectorError, CollectorResult};
use ayni_adapters_common::exec::run_command_for_context_structured;
use ayni_adapters_common::mutation::{Outcome, Scratch, Summary, failed};
use ayni_adapters_common::repository::repository_relative;
use ayni_core::{Language, RunContext, SignalKind};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::BufReader;
use std::path::{Component, Path};

const ENGINE: &str = "stryker";

pub(super) fn collect(context: &RunContext) -> CollectorResult {
    if !context.policy.checks.mutation {
        return Err(CollectorError::Adapter("mutation requires opt-in".into()));
    }
    let scratch = Scratch::new(context)?;
    let child = scratch.context(context);
    let (program, args) = command(&child)?;
    let output = run_command_for_context_structured(&child, &program, &args)?;
    if !output.status.success() {
        return Ok(failed(
            context,
            Language::Node,
            ENGINE,
            command_failure_from_output(context, SignalKind::Mutation, &program, &args, &output),
        ));
    }
    let summary = read_report(context, &scratch.path().join("mutation.json")).map_err(|error| {
        CollectorError::Adapter(format!("invalid Stryker mutation.json: {error}"))
    })?;
    summary.finish(context, Language::Node, ENGINE)
}

fn command(context: &RunContext) -> Result<(String, Vec<String>), CollectorError> {
    if let Some(tool) = context
        .policy
        .tool_override_for(Language::Node, SignalKind::Mutation)
    {
        return Ok((tool.command.clone(), tool.args.clone()));
    }
    let path = Path::new(&context.execution.environment["TMPDIR"]).join("stryker.mjs");
    fs::write(&path, include_str!("stryker.mjs")).map_err(|error| {
        CollectorError::Adapter(format!("cannot prepare Stryker runner: {error}"))
    })?;
    Ok(("node".into(), vec![path.to_string_lossy().into_owned()]))
}

// The reporter also embeds every source file and the test suite. Deserialize
// just the evidence needed to score mutants and identify the affected lines.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    schema_version: String,
    files: BTreeMap<String, Source>,
}

#[derive(Deserialize)]
struct Source {
    mutants: Vec<Mutant>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Mutant {
    id: String,
    mutator_name: String,
    location: Location,
    status: String,
}

#[derive(Deserialize)]
struct Location {
    start: Position,
}

#[derive(Deserialize)]
struct Position {
    line: std::num::NonZeroU64,
}

fn read_report(context: &RunContext, path: &Path) -> Result<Summary, String> {
    if !fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err("missing or non-regular report in AYNI_WORK_DIR".into());
    }
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let report: Report =
        serde_json::from_reader(BufReader::new(file)).map_err(|error| error.to_string())?;
    if report.schema_version != "1.0" {
        return Err(format!(
            "unsupported schema version {}",
            report.schema_version
        ));
    }
    let mut summary = Summary::default();
    let mut ids = HashSet::new();
    for (name, source) in report.files {
        let file = source_path(context, &name)?;
        for mutant in source.mutants {
            if mutant.id.trim().is_empty() || mutant.mutator_name.trim().is_empty() {
                return Err("empty mutant id or mutator name".into());
            }
            if !ids.insert(mutant.id.clone()) {
                return Err(format!("duplicate mutant id {}", mutant.id));
            }
            summary.record(
                outcome(&mutant.status)?,
                Some(file.clone()),
                Some(mutant.location.start.line.get()),
                Some(mutant.mutator_name),
                format!("Stryker mutant {}: {}", mutant.id, mutant.status),
            );
        }
    }
    Ok(summary)
}

fn source_path(context: &RunContext, name: &str) -> Result<String, String> {
    let path = Path::new(name);
    if name.is_empty()
        || name.contains('\\')
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err("expected a target-relative source path".into());
    }
    repository_relative(&context.repo_root, &context.execution.exec_cwd.join(path))
}

fn outcome(status: &str) -> Result<Outcome, String> {
    match status {
        "Killed" => Ok(Outcome::Killed),
        "Survived" | "NoCoverage" => Ok(Outcome::Survived),
        "Timeout" => Ok(Outcome::Timeout),
        "Ignored" | "CompileError" => Ok(Outcome::Ignored),
        _ => Err(format!("incomplete or unknown mutant status {status}")),
    }
}

#[cfg(test)]
#[path = "mutation_tests.rs"]
mod tests;
