use ayni_adapters_common::collector::{CollectorError, CollectorResult, CoverageBackedTestResult};
use ayni_adapters_common::exec::{
    format_command, run_command_for_context_streaming_structured,
    run_command_for_context_structured,
};
use ayni_adapters_common::failure::{concise_failure_message, coverage_metric_failure};
use ayni_core::{
    Budget, CommandFailure, ConfiguredMetricEvaluation, CoverageBudget, CoverageOffender,
    CoveragePolicy, CoverageResult, Level, Offenders, RunContext, SignalKind, SignalResult,
    SignalRow, evaluate_configured_metric,
};
use serde_json::Value as JsonValue;

pub fn collect(context: &RunContext) -> CollectorResult {
    let (program, args, engine_label) =
        coverage_command(context).map_err(CollectorError::Adapter)?;
    let output = run_command_for_context_structured(context, &program, &args)?;
    Ok(build_coverage_row(
        context,
        &program,
        &args,
        engine_label,
        &output,
    ))
}

pub fn collect_with_test_lines<F>(context: &RunContext, on_line: F) -> CoverageBackedTestResult
where
    F: FnMut(&str),
{
    let (program, args, engine_label) =
        coverage_command(context).map_err(CollectorError::Adapter)?;
    let runner = format_command(&program, &args);
    let output = run_command_for_context_streaming_structured(context, &program, &args, on_line)?;
    let combined_test_output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let test = super::test::build_test_row(
        context,
        output.status.success(),
        output.status.code(),
        &combined_test_output,
        &String::from_utf8_lossy(&output.stderr),
        &runner,
    );
    let coverage = build_coverage_row(context, &program, &args, engine_label, &output);
    Ok((test, coverage))
}

fn build_coverage_row(
    context: &RunContext,
    program: &str,
    args: &[String],
    engine_label: String,
    output: &std::process::Output,
) -> SignalRow {
    let mut report_failure = None;
    let (raw_line_percent, raw_branch_percent) = if output.status.success() {
        let parsed = serde_json::from_slice::<JsonValue>(&output.stdout)
            .map_err(|error| format!("failed to parse cargo llvm-cov coverage report: {error}"))
            .and_then(|payload| validated_totals(&payload));
        parsed.unwrap_or_else(|message| {
            report_failure = Some(CommandFailure {
                category: String::from("repo_setup_issue"),
                classification: String::from("unparseable_coverage_report"),
                command: engine_label.clone(),
                cwd: context.execution.exec_cwd.display().to_string(),
                exit_code: None,
                message,
            });
            (None, None)
        })
    } else {
        (None, None)
    };
    let status = if output.status.success() && report_failure.is_none() {
        String::from("ok")
    } else {
        String::from("error")
    };
    let line_percent = raw_line_percent;
    let branch_percent = raw_branch_percent;
    let percent = line_percent.or(branch_percent);

    let coverage_config = context.policy.rust.coverage.as_ref();
    let coverage_budget = CoverageBudget {
        line_percent_warn: coverage_config.and_then(|config| config.line_percent.map(|v| v.warn)),
        line_percent_fail: coverage_config.and_then(|config| config.line_percent.map(|v| v.fail)),
        branch_percent_warn: coverage_config
            .and_then(|config| config.branch_percent.map(|v| v.warn)),
        branch_percent_fail: coverage_config
            .and_then(|config| config.branch_percent.map(|v| v.fail)),
    };

    let assessment = assess_coverage(raw_line_percent, raw_branch_percent, coverage_config);
    let metric_failure = coverage_metric_failure(
        context,
        engine_label.clone(),
        "line_percent",
        assessment.line,
    )
    .or_else(|| {
        coverage_metric_failure(
            context,
            engine_label.clone(),
            "branch_percent",
            assessment.branch,
        )
    });
    let pass = status == "ok" && metric_failure.is_none() && !assessment.has_fail;

    SignalRow {
        kind: SignalKind::Coverage,
        language: ayni_core::Language::Rust,
        scope: context.scope.clone(),
        pass,
        result: SignalResult::Coverage(CoverageResult {
            percent,
            line_percent,
            branch_percent,
            engine: engine_label,
            status,
            failure: (!output.status.success())
                .then(|| command_failure(context, program, args, output, "repo_code_issue"))
                .or(report_failure)
                .or(metric_failure),
        }),
        budget: Budget::Coverage(coverage_budget),
        offenders: Offenders::Coverage(assessment.offenders),
    }
}

fn command_failure(
    context: &RunContext,
    program: &str,
    args: &[String],
    output: &std::process::Output,
    category: &str,
) -> CommandFailure {
    CommandFailure {
        category: category.to_string(),
        classification: String::from("command_error"),
        command: format_command(program, args),
        cwd: context.execution.exec_cwd.display().to_string(),
        exit_code: output.status.code(),
        message: concise_failure_message(output),
    }
}

fn coverage_command(context: &RunContext) -> Result<(String, Vec<String>, String), String> {
    let custom = context
        .policy
        .tool_override_for(ayni_core::Language::Rust, SignalKind::Coverage);
    let command = custom.map_or("cargo", |spec| &spec.command).to_string();
    let args = if let Some(spec) = custom.filter(|spec| !spec.args.is_empty()) {
        spec.args.clone()
    } else {
        let mut args = vec!["llvm-cov".into(), "--no-cfg-coverage".into()];
        args.extend(super::default_cargo_scope(context, true)?);
        args.extend(["--json".into(), "--summary-only".into()]);
        args
    };
    let engine = if custom.is_some() || context.target_root != context.execution.exec_cwd {
        format_command(&command, &args)
    } else {
        String::from("cargo-llvm-cov")
    };
    Ok((command, args, engine))
}

struct CoverageAssessment {
    line: ConfiguredMetricEvaluation,
    branch: ConfiguredMetricEvaluation,
    offenders: Vec<CoverageOffender>,
    has_fail: bool,
}

fn assess_coverage(
    line_percent: Option<f64>,
    branch_percent: Option<f64>,
    policy: Option<&CoveragePolicy>,
) -> CoverageAssessment {
    let line =
        evaluate_configured_metric(line_percent, policy.and_then(|policy| policy.line_percent));
    let branch = evaluate_configured_metric(
        branch_percent,
        policy.and_then(|policy| policy.branch_percent),
    );
    let mut offenders = Vec::new();
    for evaluation in [line, branch] {
        if let ConfiguredMetricEvaluation::Present {
            value,
            level: Some(level),
        } = evaluation
        {
            offenders.push(CoverageOffender {
                file: String::from("<workspace>"),
                line: None,
                value,
                level,
            });
        }
    }
    let has_fail = offenders
        .iter()
        .any(|offender| offender.level == Level::Fail);
    CoverageAssessment {
        line,
        branch,
        offenders,
        has_fail,
    }
}

fn validated_totals(value: &JsonValue) -> Result<(Option<f64>, Option<f64>), String> {
    let (line, branch) = find_coverage_percents(value);
    if line.is_none() && branch.is_none() {
        return Err("cargo llvm-cov did not report line or branch coverage totals".into());
    }
    if [line, branch]
        .into_iter()
        .flatten()
        .any(|v| !(0.0..=100.0).contains(&v))
    {
        return Err("cargo llvm-cov reported an invalid coverage percentage".into());
    }
    Ok((line, branch))
}

fn find_coverage_percents(value: &JsonValue) -> (Option<f64>, Option<f64>) {
    // A file summary must never stand in for the configured target's totals.
    let totals = match value.get("data") {
        Some(data) => match data.as_array().map(Vec::as_slice) {
            Some([record]) => record.get("totals"),
            _ => None,
        },
        None => Some(value.get("totals").unwrap_or(value)),
    };
    let Some(map) = totals.and_then(JsonValue::as_object) else {
        return (None, None);
    };
    (
        read_percent(map, &["line_percent", "lines", "line"], &["percent", "pct"]),
        read_percent(
            map,
            &["branch_percent", "branches", "branch"],
            &["percent", "pct"],
        ),
    )
}

fn read_percent(
    map: &serde_json::Map<String, JsonValue>,
    direct_keys: &[&str],
    nested_keys: &[&str],
) -> Option<f64> {
    for key in direct_keys {
        if let Some(value) = map.get(*key) {
            if value.is_number() {
                return Some(value.as_f64().unwrap_or(f64::NAN));
            }
            if let Some(obj) = value.as_object() {
                for nested in nested_keys {
                    if let Some(value) = obj.get(*nested) {
                        return Some(value.as_f64().unwrap_or(f64::NAN));
                    }
                }
            }
            return Some(f64::NAN);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{assess_coverage, coverage_command, find_coverage_percents};
    use ayni_core::{
        AyniPolicy, ConfiguredMetricEvaluation, CoveragePolicy, ExecutionResolution, Level,
        RunContext, Scope, ThresholdFloat,
    };
    use serde_json::json;
    use std::path::PathBuf;

    fn context_with_policy(document: &str) -> RunContext {
        let policy: AyniPolicy = toml::from_str(document).expect("policy");
        RunContext {
            repo_root: PathBuf::from("."),
            target_root: PathBuf::from("."),
            workdir: PathBuf::from("."),
            policy: policy.into(),
            scope: Scope::default(),
            execution: ExecutionResolution::direct("cargo", PathBuf::from("."), "test", 100),
            cancellation: Default::default(),
            debug: false,
        }
    }

    #[test]
    fn parses_workspace_totals_not_first_file() {
        let payload = json!({
          "data": [{
            "files": [{
              "filename": "/x.rs",
              "summary": {
                "lines": { "percent": 0.0 },
                "branches": { "percent": 0.0 }
              }
            }],
            "totals": {
              "lines": { "percent": 42.5 },
              "branches": { "percent": 12.25 }
            }
          }]
        });
        let (line, branch) = find_coverage_percents(&payload);
        assert_eq!(line, Some(42.5));
        assert_eq!(branch, Some(12.25));
    }

    #[test]
    fn rejects_missing_or_invalid_totals_even_without_thresholds() {
        for report in [
            json!({}),
            json!({"data": []}),
            json!({"data": [{"files":[{"summary":{"lines":{"percent":100}}}]}]}),
            json!({"data": [{"totals":{"line_percent":1}}, {"totals":{"line_percent":100}}]}),
            json!({"totals":{"lines":{"percent":-1}}}),
            json!({"line_percent":101}),
            json!({"line_percent":98,"branches":{}}),
            json!({"line_percent":"100"}),
        ] {
            assert!(super::validated_totals(&report).is_err(), "{report}");
        }
        assert_eq!(
            super::validated_totals(&json!({"line_percent":0})).unwrap(),
            (Some(0.0), None)
        );
    }

    #[test]
    fn workspace_and_member_are_measured_at_their_declared_scope() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = ['app']").unwrap();
        std::fs::create_dir(root.join("app")).unwrap();
        std::fs::write(root.join("app/Cargo.toml"), "[package]\nname = 'service'").unwrap();
        let mut ctx = context_with_policy("[checks]\ntest = true\n[languages]\nenabled = ['rust']");
        ctx.execution.exec_cwd = root.into();
        ctx.repo_root = root.into();
        ctx.target_root = root.into();
        assert_eq!(
            super::super::default_cargo_scope(&ctx, false).unwrap(),
            ["--workspace"]
        );
        ctx.target_root = root.join("app");
        assert_eq!(
            super::super::default_cargo_scope(&ctx, false).unwrap(),
            ["--package", "service"]
        );
        let (_, args, _) = coverage_command(&ctx).unwrap();
        assert_eq!(
            args,
            [
                "llvm-cov",
                "--no-cfg-coverage",
                "--package",
                "service",
                "--json",
                "--summary-only"
            ]
        );
    }

    fn policy(warn: f64, fail: f64) -> CoveragePolicy {
        CoveragePolicy {
            line_percent: Some(ThresholdFloat { warn, fail }),
            branch_percent: None,
        }
    }

    #[test]
    fn enforces_line_and_branch_threshold_boundaries() {
        let policy = CoveragePolicy {
            line_percent: Some(ThresholdFloat {
                warn: 80.0,
                fail: 70.0,
            }),
            branch_percent: Some(ThresholdFloat {
                warn: 60.0,
                fail: 50.0,
            }),
        };
        let equal_warn = assess_coverage(Some(80.0), Some(60.0), Some(&policy));
        assert!(equal_warn.offenders.is_empty());
        assert!(!equal_warn.has_fail);

        let equal_fail = assess_coverage(Some(70.0), Some(50.0), Some(&policy));
        assert_eq!(equal_fail.offenders.len(), 2);
        assert!(
            equal_fail
                .offenders
                .iter()
                .all(|offender| offender.level == Level::Warn)
        );

        let below_fail = assess_coverage(Some(69.0), Some(49.0), Some(&policy));
        assert!(below_fail.has_fail);
        assert!(
            below_fail
                .offenders
                .iter()
                .all(|offender| offender.level == Level::Fail)
        );
    }

    #[test]
    fn preserves_zero_and_rejects_missing_or_non_finite_configured_evidence() {
        let configured = policy(70.0, 50.0);
        let zero = assess_coverage(Some(0.0), None, Some(&configured));
        assert_eq!(zero.offenders[0].value, 0.0);
        assert!(zero.has_fail);
        assert!(matches!(
            assess_coverage(None, None, Some(&configured)).line,
            ConfiguredMetricEvaluation::Missing
        ));
        assert!(matches!(
            assess_coverage(Some(f64::NAN), None, Some(&configured)).line,
            ConfiguredMetricEvaluation::Unparseable
        ));
    }

    #[test]
    fn default_coverage_command_is_cargo_llvm_cov() {
        let context = context_with_policy(
            r#"
[checks]
test = false
coverage = true
size = false
complexity = false
deps = false
mutation = false

[languages]
enabled = ["rust"]
"#,
        );
        let (program, args, engine) = coverage_command(&context).unwrap();
        assert_eq!(program, "cargo");
        assert_eq!(
            args,
            vec![
                "llvm-cov",
                "--no-cfg-coverage",
                "--workspace",
                "--json",
                "--summary-only",
            ]
        );
        assert_eq!(engine, "cargo-llvm-cov");
    }

    #[test]
    fn coverage_command_uses_rust_tooling_override() {
        let context = context_with_policy(
            r#"
[checks]
test = false
coverage = true
size = false
complexity = false
deps = false
mutation = false

[languages]
enabled = ["rust"]

[rust.tooling.coverage]
command = "cargo"
args = ["llvm-cov", "--json"]
"#,
        );
        let (program, args, engine) = coverage_command(&context).unwrap();
        assert_eq!(program, "cargo");
        assert_eq!(args, vec!["llvm-cov", "--json"]);
        assert_eq!(engine, "cargo llvm-cov --json");
    }
}
