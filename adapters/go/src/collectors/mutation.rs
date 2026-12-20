//! Gremlins 0.6 JSON protocol. Only a complete, fresh module report is evidence.
use super::util::run_tool_for_context;
use ayni_adapters_common::collector::{CollectorError, CollectorResult};
use ayni_adapters_common::failure::{command_failure_from_output, concise_failure_message};
use ayni_adapters_common::mutation::{Outcome, Scratch, Summary, failed};
use ayni_adapters_common::repository::repository_relative;
use ayni_core::{Language, RunContext, SignalKind};
use serde::Deserialize;
use std::fs;
use std::io::BufReader;
use std::path::{Component, Path};

const ENGINE: &str = "gremlins";

pub(super) fn collect(context: &RunContext) -> CollectorResult {
    if !context.policy.checks.mutation {
        return Err(CollectorError::Adapter(
            "Go mutation testing requires checks.mutation".into(),
        ));
    }
    let scratch = Scratch::new(context)?;
    let context = scratch.context(context);
    let module = standalone_module(&context)?;
    let report = scratch.path().join("gremlins.json");
    let (program, args) = command(&context, &report)?;
    let output = run_tool_for_context(&context, &program, &args)?;
    if !output.status.success() {
        return Ok(failed(
            &context,
            Language::Go,
            ENGINE,
            command_failure_from_output(&context, SignalKind::Mutation, &program, &args, &output),
        ));
    }
    if !report
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
    {
        return Err(CollectorError::Adapter(
            "gremlins did not write a regular JSON report".into(),
        ));
    }
    let file = fs::File::open(&report).map_err(|error| {
        CollectorError::Adapter(format!("cannot read gremlins report: {error}"))
    })?;
    let result: Report = serde_json::from_reader(BufReader::new(file))
        .map_err(|error| CollectorError::Adapter(format!("invalid gremlins report: {error}")))?;
    result.finish(&context, &module)
}

fn command(context: &RunContext, report: &Path) -> Result<(String, Vec<String>), CollectorError> {
    let configured = context
        .policy
        .tool_override_for(Language::Go, SignalKind::Mutation);
    let program = configured.map_or_else(|| ENGINE.to_owned(), |command| command.command.clone());
    // Each worker copies the module. A warm baseline can take much less time
    // than compiling a mutant, so leave room for that inside Ayni's timeout.
    let mut args = match configured {
        Some(command) if !command.args.is_empty() => command.args.clone(),
        _ => vec![
            "unleash".into(),
            "--workers=1".into(),
            "--timeout-coefficient=30".into(),
        ],
    };
    if args.iter().any(|arg| {
        let flag = arg.split('=').next().unwrap_or_default();
        matches!(
            flag,
            "--" | "--output" | "--diff" | "--dry-run" | "--integration" | "-d" | "-D" | "-i"
        ) || flag.starts_with("-o")
    }) {
        return Err(CollectorError::Adapter(
            "Ayni controls gremlins output and complete module execution".into(),
        ));
    }
    // Package-only mode can count package resolution errors as kills in
    // nested packages. Run ./... from each worker's copied module instead.
    args.extend([
        "--integration".into(),
        "--dry-run=false".into(),
        "--diff=".into(),
        format!("--output={}", report.display()),
    ]);
    Ok((program, args))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ModuleFile {
    module: Module,
    replace: Option<Vec<Replacement>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Replacement {
    new: Module,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Module {
    path: String,
    version: Option<String>,
}

// Gremlins copies only the module. If a sibling dependency disappears in
// that copy, Go exits 1 and Gremlins incorrectly reports a killed mutant.
fn standalone_module(context: &RunContext) -> Result<String, CollectorError> {
    let inspect = |args: &[String]| -> Result<Vec<u8>, CollectorError> {
        let output = run_tool_for_context(context, "go", args)?;
        if !output.status.success() {
            return Err(CollectorError::Adapter(format!(
                "cannot inspect Go mutation target: {}",
                concise_failure_message(&output)
            )));
        }
        Ok(output.stdout)
    };
    let work = inspect(&["env".into(), "GOWORK".into()])?;
    if !matches!(work.trim_ascii(), b"" | b"off") {
        return Err(CollectorError::Adapter(
            "gremlins requires a standalone module without an active go.work".into(),
        ));
    }
    let manifest = inspect(&["mod".into(), "edit".into(), "-json".into()])?;
    let module: ModuleFile = serde_json::from_slice(&manifest)
        .map_err(|error| CollectorError::Adapter(format!("invalid Go module metadata: {error}")))?;
    for replacement in module.replace.into_iter().flatten() {
        if replacement.new.version.is_none()
            && Path::new(&replacement.new.path)
                .components()
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return Err(CollectorError::Adapter(
                "gremlins cannot copy local replacements outside the module".into(),
            ));
        }
    }
    Ok(module.module.path)
}

#[derive(Deserialize)]
struct Report {
    go_module: String,
    files: Vec<ReportFile>,
    #[serde(flatten)]
    counts: Counts,
}

#[derive(Deserialize, Default, PartialEq)]
struct Counts {
    mutants_total: u64,
    mutants_killed: u64,
    mutants_lived: u64,
    mutants_not_viable: u64,
    mutants_not_covered: u64,
}

#[derive(Deserialize)]
struct ReportFile {
    file_name: String,
    mutations: Vec<Mutation>,
}

#[derive(Deserialize)]
struct Mutation {
    #[serde(rename = "type")]
    kind: String,
    status: String,
    line: u64,
    column: u64,
}

impl Mutation {
    fn key(&self) -> (u64, u64, &str) {
        (self.line, self.column, &self.kind)
    }
}

impl Counts {
    fn record(&mut self, status: &str) -> Result<Outcome, CollectorError> {
        // Gremlins excludes uncovered, skipped and timed out mutants from
        // mutants_total. Ayni counts uncovered mutants as survivors.
        let outcome = match status {
            "KILLED" => {
                self.mutants_killed += 1;
                Outcome::Killed
            }
            "LIVED" => {
                self.mutants_lived += 1;
                Outcome::Survived
            }
            "NOT VIABLE" => {
                self.mutants_not_viable += 1;
                Outcome::Ignored
            }
            "NOT COVERED" => {
                self.mutants_not_covered += 1;
                return Ok(Outcome::Survived);
            }
            "TIMED OUT" => return Ok(Outcome::Timeout),
            "SKIPPED" => return Ok(Outcome::Ignored),
            other => {
                return Err(CollectorError::Adapter(format!(
                    "incomplete or unknown gremlins mutation status: {other}"
                )));
            }
        };
        self.mutants_total += 1;
        Ok(outcome)
    }
}

impl Report {
    fn finish(mut self, context: &RunContext, module: &str) -> CollectorResult {
        if module.is_empty() || self.go_module != module {
            return Err(CollectorError::Adapter(
                "gremlins report is for a different Go module".into(),
            ));
        }
        let mut counts = Counts::default();
        let mut summary = Summary::default();
        // Files are emitted from a Go map, mutations in worker completion order.
        self.files
            .sort_unstable_by(|a, b| a.file_name.cmp(&b.file_name));
        if self
            .files
            .windows(2)
            .any(|pair| pair[0].file_name == pair[1].file_name)
        {
            return Err(CollectorError::Adapter(
                "duplicate gremlins source file".into(),
            ));
        }
        for file in self.files {
            file.record(context, &mut counts, &mut summary)?;
        }
        if counts != self.counts {
            return Err(CollectorError::Adapter(
                "gremlins mutation counts disagree with its findings".into(),
            ));
        }
        summary.finish(context, Language::Go, ENGINE)
    }
}

impl ReportFile {
    fn record(
        mut self,
        context: &RunContext,
        counts: &mut Counts,
        summary: &mut Summary,
    ) -> Result<(), CollectorError> {
        let path = self.source(context)?;
        self.mutations
            .sort_unstable_by(|a, b| a.key().cmp(&b.key()));
        if self.mutations.is_empty()
            || self
                .mutations
                .windows(2)
                .any(|pair| pair[0].key() == pair[1].key())
        {
            return Err(CollectorError::Adapter(
                "missing or duplicate gremlins mutation".into(),
            ));
        }
        for mutation in self.mutations {
            if mutation.line == 0 || mutation.column == 0 || mutation.kind.trim().is_empty() {
                return Err(CollectorError::Adapter(
                    "invalid gremlins mutation location or type".into(),
                ));
            }
            summary.record(
                counts.record(&mutation.status)?,
                Some(path.clone()),
                Some(mutation.line),
                Some(mutation.kind),
                format!("{} at column {}", mutation.status, mutation.column),
            );
        }
        Ok(())
    }

    fn source(&self, context: &RunContext) -> Result<String, CollectorError> {
        let name = self.file_name.replace('\\', "/");
        if !name.ends_with(".go")
            || name.contains(':')
            || name.split('/').any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(CollectorError::Adapter(
                "invalid gremlins source path".into(),
            ));
        }
        repository_relative(&context.repo_root, &context.workdir.join(name))
            .map_err(CollectorError::Adapter)
    }
}

#[cfg(test)]
mod tests;
