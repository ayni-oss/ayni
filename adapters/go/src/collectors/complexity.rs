use super::util::run_tool_for_context;
use ayni_adapters_common::collector::{CollectorError, CollectorResult};
use ayni_adapters_common::failure::command_failure_from_output;
use ayni_adapters_common::paths::{resolve_repo_path, to_repo_relative_path};
use ayni_core::{
    Budget, ComplexityBudget, ComplexityOffender, ComplexityResult, FloatThresholdBudget, Language,
    Level, Offenders, RunContext, SignalKind, SignalResult, SignalRow, classify_maximum,
};
use regex::Regex;
use std::path::Path;

pub fn collect(context: &RunContext) -> CollectorResult {
    let config =
        context.policy.go.complexity.as_ref().ok_or_else(|| {
            CollectorError::Adapter(String::from("missing [go.complexity] policy"))
        })?;
    let cyclomatic = config.fn_cyclomatic.ok_or_else(|| {
        CollectorError::Adapter(String::from("missing go.complexity.fn_cyclomatic"))
    })?;

    let args = complexity_args(context);
    let output = run_tool_for_context(context, "gocyclo", &args)?;
    let status_ok = output.status.success();
    let stdout = String::from_utf8_lossy(&output.stdout);

    let mut offenders = Vec::<ComplexityOffender>::new();
    let mut measured_functions = 0_u64;
    let mut max_fn_cyclomatic = 0.0_f64;
    let mut warn_count = 0_u64;
    let mut fail_count = 0_u64;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !status_ok {
            break;
        }
        let (complexity, function, raw_file, line_number) =
            parse_measurement(trimmed).ok_or_else(|| {
                CollectorError::Adapter("gocyclo produced an unrecognized measurement".into())
            })?;
        let file = to_repo_relative_path(
            &context.repo_root,
            &resolve_reported_path(context, raw_file),
        );

        measured_functions += 1;
        max_fn_cyclomatic = max_fn_cyclomatic.max(complexity);

        let level = classify_complexity(
            complexity,
            cyclomatic.warn,
            cyclomatic.fail,
            &mut warn_count,
            &mut fail_count,
        );

        if let Some(level) = level {
            offenders.push(ComplexityOffender {
                file,
                line: line_number,
                function: function.to_string(),
                cyclomatic: complexity,
                cognitive: None,
                level,
            });
        }
    }

    offenders.sort_by(|left, right| {
        right
            .level
            .cmp(&left.level)
            .then_with(|| right.cyclomatic.total_cmp(&left.cyclomatic))
            .then_with(|| left.file.cmp(&right.file))
            .then_with(|| left.line.cmp(&right.line))
    });

    let budget = ComplexityBudget {
        fn_cyclomatic: Some(FloatThresholdBudget {
            warn: cyclomatic.warn,
            fail: cyclomatic.fail,
        }),
        fn_cognitive: config.fn_cognitive.map(|threshold| FloatThresholdBudget {
            warn: threshold.warn,
            fail: threshold.fail,
        }),
    };

    Ok(SignalRow {
        kind: SignalKind::Complexity,
        language: Language::Go,
        scope: context.scope.clone(),
        pass: status_ok && fail_count == 0,
        result: SignalResult::Complexity(ComplexityResult {
            engine: String::from("gocyclo"),
            method: String::from("cyclomatic"),
            measured_functions,
            max_fn_cyclomatic,
            max_fn_cognitive: None,
            warn_count,
            fail_count,
            failure: (!status_ok).then(|| {
                command_failure_from_output(
                    context,
                    SignalKind::Complexity,
                    "gocyclo",
                    &args,
                    &output,
                )
            }),
        }),
        budget: Budget::Complexity(budget),
        offenders: Offenders::Complexity(offenders),
    })
}

fn parse_measurement(line: &str) -> Option<(f64, &str, &str, u64)> {
    static MEASUREMENT: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^([0-9]+)\s+\S+\s+(\S+)\s+(.+):([0-9]+):[0-9]+$").expect("gocyclo pattern")
    });
    let fields = MEASUREMENT.captures(line)?;
    Some((
        fields[1].parse::<u64>().ok()? as f64,
        fields.get(2)?.as_str(),
        fields.get(3)?.as_str(),
        fields[4].parse().ok()?,
    ))
}

fn classify_complexity(
    value: f64,
    warn: f64,
    fail: f64,
    warn_count: &mut u64,
    fail_count: &mut u64,
) -> Option<Level> {
    let level = classify_maximum(value, warn, fail);
    match level {
        Some(Level::Warn) => *warn_count += 1,
        Some(Level::Fail) => *fail_count += 1,
        None => {}
    }
    level
}

fn complexity_args(context: &RunContext) -> Vec<String> {
    context.scope.file.as_ref().map_or_else(
        || vec![String::from(".")],
        |file| {
            vec![
                resolve_repo_path(&context.repo_root, file)
                    .to_string_lossy()
                    .into_owned(),
            ]
        },
    )
}

fn resolve_reported_path(context: &RunContext, raw_file: &str) -> std::path::PathBuf {
    let path = Path::new(raw_file);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        context.execution.exec_cwd.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::{classify_complexity, complexity_args};
    use ayni_core::{AyniPolicy, ExecutionResolution, Level, RunContext, Scope};
    use std::path::PathBuf;

    #[test]
    fn file_scope_is_passed_as_the_only_gocyclo_target() {
        let context = RunContext {
            repo_root: PathBuf::from("/repo"),
            target_root: PathBuf::from("/repo"),
            workdir: PathBuf::from("/repo"),
            policy: AyniPolicy::default().into(),
            scope: Scope {
                file: Some(String::from("internal/api/handler.go")),
                ..Scope::default()
            },
            execution: ExecutionResolution::direct("go", PathBuf::from("/repo"), "go.mod", 100),
            cancellation: Default::default(),
            debug: false,
        };

        assert_eq!(
            complexity_args(&context),
            vec![String::from("/repo/internal/api/handler.go")]
        );
    }

    #[test]
    fn gocyclo_requires_an_actual_measurement_and_position() {
        assert_eq!(
            super::parse_measurement("13 api (*Store).Add app data/db.go:17:8"),
            Some((13.0, "(*Store).Add", "app data/db.go", 17))
        );
        assert_eq!(super::parse_measurement("not a score"), None);
        assert_eq!(super::parse_measurement("13 api func app.go:14"), None);
    }

    #[test]
    fn maximum_threshold_equality() {
        let mut warn_count = 0;
        let mut fail_count = 0;
        assert_eq!(
            classify_complexity(9.0, 10.0, 15.0, &mut warn_count, &mut fail_count),
            None
        );
        assert_eq!(
            classify_complexity(10.0, 10.0, 15.0, &mut warn_count, &mut fail_count),
            Some(Level::Warn)
        );
        assert_eq!(
            classify_complexity(15.0, 10.0, 15.0, &mut warn_count, &mut fail_count),
            Some(Level::Fail)
        );
        assert_eq!((warn_count, fail_count), (1, 1));
    }
}
