use super::util::{
    command_failure_from_output, command_for_override_or_default, format_command,
    prepare_report_path, run_command_for_context_structured,
};
use ayni_adapters_common::collector::{CollectorError, CollectorResult};
use ayni_adapters_common::xml::{Attributes, XmlDocument, decode_xml};
use ayni_core::{
    Budget, Language, Level, MutationBudget, MutationOffender, MutationResult, Offenders,
    RunContext, SignalKind, SignalResult, SignalRow,
};
use std::fs;
use std::path::Path;

pub fn collect(context: &RunContext) -> CollectorResult {
    if !context.policy.checks.mutation {
        return Ok(SignalRow {
            kind: SignalKind::Mutation,
            language: Language::Python,
            scope: context.scope.clone(),
            pass: true,
            result: SignalResult::Mutation(MutationResult {
                engine: String::from("mutmut"),
                killed: 0,
                survived: 0,
                timeout: 0,
                score: None,
                failure: None,
            }),
            budget: Budget::Mutation(MutationBudget {
                enabled: Some(false),
            }),
            offenders: Offenders::Mutation(Vec::new()),
        });
    }

    let isolated = super::work::mutation_context(context).map_err(CollectorError::Adapter)?;
    let context = &isolated;
    let (program, args) = run_command(context);
    let junit_args = report_args(&args).map_err(CollectorError::Adapter)?;
    let run_output = run_command_for_context_structured(context, &program, &args)?;
    if !run_output.status.success() {
        return Ok(error_row(
            context,
            format_command(&program, &args),
            command_failure_from_output(
                context,
                SignalKind::Mutation,
                &program,
                &args,
                &run_output,
            ),
        ));
    }

    let junit_path =
        prepare_report_path(context, "mutmut-junit.xml").map_err(CollectorError::Adapter)?;
    let junit_output = run_command_for_context_structured(context, &program, &junit_args)?;
    if !junit_output.status.success() {
        return Ok(error_row(
            context,
            format_command(&program, &junit_args),
            command_failure_from_output(
                context,
                SignalKind::Mutation,
                &program,
                &junit_args,
                &junit_output,
            ),
        ));
    }
    fs::write(&junit_path, &junit_output.stdout).map_err(|error| {
        CollectorError::Adapter(format!("failed to write {}: {error}", junit_path.display()))
    })?;
    let report = parse_junit_report(&junit_path).map_err(CollectorError::Adapter)?;
    if report.tests == 0 || report.skipped > 0 {
        return Ok(error_row(
            context,
            String::from("mutmut"),
            ayni_adapters_common::failure::setup_failure(
                context,
                format_command(&program, &junit_args),
                if report.tests == 0 {
                    "mutmut evaluated zero mutants"
                } else {
                    "mutmut skipped mutants and did not provide a complete score"
                },
            ),
        ));
    }
    Ok(scored_row(context, report))
}

fn run_command(context: &RunContext) -> (String, Vec<String>) {
    // mutmut 2.x normally returns a bit mask for survivors, timeouts and
    // suspicious mutants. CI mode reserves a nonzero exit for fatal errors,
    // leaving the JUnit report authoritative for completed runs.
    let defaults: &[&str] = if context
        .policy
        .tool_override_for(Language::Python, SignalKind::Mutation)
        .is_some()
    {
        &["run"]
    } else {
        &["run", "--CI"]
    };
    command_for_override_or_default(context, SignalKind::Mutation, "mutmut", defaults)
}

fn scored_row(context: &RunContext, report: JunitReport) -> SignalRow {
    // Each timed-out mutant is also included in JUnit's error count.
    let survived = report.failures + (report.errors - report.timeout);
    let killed = report.tests - survived - report.timeout;
    let score = Some((killed as f64 / report.tests as f64) * 100.0);

    SignalRow {
        kind: SignalKind::Mutation,
        language: Language::Python,
        scope: context.scope.clone(),
        pass: survived == 0 && report.timeout == 0,
        result: SignalResult::Mutation(MutationResult {
            engine: String::from("mutmut"),
            killed,
            survived,
            timeout: report.timeout,
            score,
            failure: None,
        }),
        budget: Budget::Mutation(MutationBudget {
            enabled: Some(true),
        }),
        offenders: Offenders::Mutation(report.offenders),
    }
}

/// Preserve the runner prefix (for example `uv run mutmut`) while
/// replacing the run subcommand and its flags with the report operation.
fn report_args(args: &[String]) -> Result<Vec<String>, String> {
    let start = args
        .iter()
        .position(|arg| arg == "mutmut")
        .map_or(0, |index| index + 1);
    let run = args
        .iter()
        .enumerate()
        .skip(start)
        .find_map(|(index, arg)| (arg == "run").then_some(index))
        .ok_or_else(|| {
            "Python mutation overrides must invoke the mutmut run subcommand".to_string()
        })?;
    let mut report = args[..run].to_vec();
    report.extend([
        "junitxml".into(),
        "--suspicious-policy=failure".into(),
        "--untested-policy=failure".into(),
    ]);
    Ok(report)
}

fn error_row(
    context: &RunContext,
    engine: String,
    failure: ayni_core::CommandFailure,
) -> SignalRow {
    SignalRow {
        kind: SignalKind::Mutation,
        language: Language::Python,
        scope: context.scope.clone(),
        pass: false,
        result: SignalResult::Mutation(MutationResult {
            engine,
            killed: 0,
            survived: 0,
            timeout: 0,
            score: None,
            failure: Some(failure),
        }),
        budget: Budget::Mutation(MutationBudget {
            enabled: Some(true),
        }),
        offenders: Offenders::Mutation(Vec::new()),
    }
}

#[derive(Debug, Default)]
struct JunitReport {
    tests: u64,
    failures: u64,
    errors: u64,
    timeout: u64,
    skipped: u64,
    offenders: Vec<MutationOffender>,
}

fn parse_junit_report(path: &Path) -> Result<JunitReport, String> {
    let content = fs::read_to_string(path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    parse_junit_xml(&content)
}

fn parse_junit_xml(content: &str) -> Result<JunitReport, String> {
    let document = XmlDocument::parse(content)?;
    let mut report = JunitReport::default();
    match document.elements[0].name.as_str() {
        "testsuites" => {
            for (index, suite) in document.children(0) {
                if suite.name != "testsuite" {
                    return Err(format!("unexpected JUnit element {}", suite.name));
                }
                read_suite(&mut report, &document, index, content)?;
            }
            validate_counts(&document.elements[0].attrs, &report)?;
        }
        "testsuite" => read_suite(&mut report, &document, 0, content)?,
        "testcase" => read_case(&mut report, &document, 0, content)?,
        _ => return Err("unrecognized mutmut JUnit document".into()),
    }
    Ok(report)
}

fn read_suite(
    report: &mut JunitReport,
    doc: &XmlDocument,
    index: usize,
    content: &str,
) -> Result<(), String> {
    let mut suite = JunitReport::default();
    for (child, element) in doc.children(index) {
        match element.name.as_str() {
            "testcase" => read_case(&mut suite, doc, child, content)?,
            "properties" | "system-out" | "system-err" => (),
            _ => return Err(format!("unexpected mutmut suite element {}", element.name)),
        }
    }
    validate_counts(&doc.elements[index].attrs, &suite)?;
    report.tests += suite.tests;
    report.failures += suite.failures;
    report.errors += suite.errors;
    report.timeout += suite.timeout;
    report.skipped += suite.skipped;
    report.offenders.extend(suite.offenders);
    Ok(())
}

fn validate_counts(attrs: &Attributes, report: &JunitReport) -> Result<(), String> {
    for (name, actual) in [
        ("tests", report.tests),
        ("failures", report.failures),
        ("errors", report.errors),
        ("skipped", report.skipped),
    ] {
        if attrs.get(name).is_some() && attrs.u64(name) != Some(actual) {
            return Err(format!(
                "mutmut JUnit {name} did not match testcase evidence"
            ));
        }
    }
    Ok(())
}

fn read_case(
    report: &mut JunitReport,
    doc: &XmlDocument,
    index: usize,
    content: &str,
) -> Result<(), String> {
    let attrs = &doc.elements[index].attrs;
    let mut outcome_seen = false;
    report.tests += 1;
    for (_, child) in doc.children(index) {
        let kind = child.name.as_str();
        match kind {
            "system-out" | "system-err" | "properties" => continue,
            _ if outcome_seen => return Err("multiple outcomes for one mutant".into()),
            "skipped" => {
                report.skipped += 1;
                outcome_seen = true;
                continue;
            }
            "failure" => report.failures += 1,
            "error" => report.errors += 1,
            _ => return Err(format!("unexpected mutmut testcase element {kind}")),
        }
        outcome_seen = true;
        let kind = if kind == "error" && child.attrs.get("type") == Some("timeout") {
            report.timeout += 1;
            "timeout"
        } else {
            kind
        };
        let text = doc.text(content, child);
        let message = if text.is_empty() {
            child.attrs.string("message").unwrap_or_else(|| {
                format!("mutmut {kind}: {}", attrs.get("name").unwrap_or("mutant"))
            })
        } else {
            decode_xml(&text)
        };
        report.offenders.push(MutationOffender {
            file: attrs
                .string("file")
                .or_else(|| attrs.string("classname"))
                .filter(|value| value.ends_with(".py")),
            line: attrs.u64("line"),
            mutation_kind: kind.into(),
            message,
            level: Level::Fail,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_junit_xml, run_command, scored_row};
    use ayni_core::{AyniPolicy, ExecutionResolution, RunContext, SignalResult};

    fn context(policy: &str) -> RunContext {
        let policy: AyniPolicy = toml::from_str(policy).unwrap();
        RunContext {
            repo_root: ".".into(),
            target_root: ".".into(),
            workdir: ".".into(),
            policy: policy.into(),
            scope: Default::default(),
            execution: ExecutionResolution::direct("uv", ".".into(), "fixture", 100),
            cancellation: Default::default(),
            debug: false,
        }
    }

    #[test]
    fn only_native_mutmut_invocations_request_ci_exit_status() {
        let (program, args) = run_command(&context(""));
        assert_eq!(program, "uv");
        assert_eq!(args, ["run", "mutmut", "run", "--CI"]);
        let override_cmd = "[python.tooling.mutation]\ncommand = './wrapper'";
        let (program, args) = run_command(&context(override_cmd));
        assert_eq!(program, "./wrapper");
        assert_eq!(args, ["run"]);
        let (_, args) = run_command(&context(&format!(
            "{override_cmd}\nargs = ['run', '--no-progress']"
        )));
        assert_eq!(args, ["run", "--no-progress"]);
    }

    #[test]
    fn timeout_errors_are_separate_from_survivors_and_fail_the_quality_gate() {
        for (extra, survived, score) in [
            ("<testcase/>", 0, 50.0),
            (
                "<testcase><failure message='bad_survived'>diff</failure></testcase>",
                1,
                0.0,
            ),
        ] {
            let xml = format!(
                r#"<testsuites tests="2" errors="1" failures="{survived}">
                <testsuite tests="2" errors="1" failures="{survived}">
                    <testcase file="src/counter.py" line="2">
                        <error type="timeout" message="bad_timeout">diff</error>
                    </testcase>
                    {extra}
                </testsuite>
            </testsuites>"#
            );
            let report = parse_junit_xml(&xml).unwrap();
            assert_eq!(report.offenders[0].mutation_kind, "timeout");
            let row = scored_row(&context(""), report);
            assert!(!row.pass);
            row.validate_payloads().unwrap();
            let SignalResult::Mutation(result) = row.result else {
                panic!("expected mutation row")
            };
            assert!(result.failure.is_none());
            assert_eq!(
                (result.killed, result.survived, result.timeout),
                (1 - survived, survived, 1)
            );
            assert_eq!(result.score, Some(score));
        }
    }

    #[test]
    fn parses_real_mutmut_2_5_1_report() {
        let report = parse_junit_xml(include_str!(
            "../../tests/fixtures/tooling/mutmut/junit.xml"
        ))
        .unwrap();
        assert_eq!(report.tests, 2);
        assert_eq!(report.failures + report.errors + report.skipped, 0);
        assert!(report.offenders.is_empty());
    }

    #[test]
    fn rejects_missing_or_inconsistent_mutant_evidence() {
        for report in [
            "<testsuite tests='1' failures='0' errors='0' skipped='1'/>",
            "<testsuite tests='1'><testcase/></testsuite>truncated",
            "<testsuite tests='1'><testcase/>",
            "<testsuite failures='1'><testcase/></testsuite>",
            "<testsuite tests='1'><testcase><skipped/><error/></testcase></testsuite>",
            "<testsuites tests='5'><testsuite><testcase/></testsuite></testsuites>",
        ] {
            assert!(parse_junit_xml(report).is_err(), "{report}");
        }
    }

    #[test]
    fn report_invocation_preserves_the_override_runner_and_drops_run_options() {
        let args = ["run", "mutmut", "run", "--paths-to-mutate", "src"].map(String::from);
        assert_eq!(
            super::report_args(&args).unwrap(),
            [
                "run",
                "mutmut",
                "junitxml",
                "--suspicious-policy=failure",
                "--untested-policy=failure"
            ]
        );
        assert!(super::report_args(&["mutate".into()]).is_err());
        assert!(super::report_args(&["run".into(), "mutmut".into()]).is_err());
    }

    #[test]
    fn rejects_duplicate_and_unquoted_report_attributes() {
        for content in [
            r#"<testsuite tests="1" tests="2"></testsuite>"#,
            r#"<testcase name=mutant><failure>diff</failure></testcase>"#,
        ] {
            assert!(parse_junit_xml(content).is_err());
        }
    }

    #[test]
    fn parses_single_quoted_testcase_failure_attributes() {
        let report = parse_junit_xml(
            "<testcase name='mutant' file='src/app.py' line='7'><failure message='survived'></failure></testcase>"
        ).unwrap();
        let offender = &report.offenders[0];
        assert_eq!(offender.file.as_deref(), Some("src/app.py"));
        assert_eq!(offender.line, Some(7));
        assert_eq!(offender.message, "survived");
    }

    #[test]
    fn parses_mutmut_junit_failures() {
        let report = parse_junit_xml(
            r#"<testsuite tests="2" failures="1" errors="0" skipped="0">
<testcase classname="src/app.py" name="mutant 1"><failure message="survived">diff</failure></testcase>
<testcase classname="src/app.py" name="mutant 2"></testcase>
</testsuite>"#,
        )
        .expect("report");
        assert_eq!(report.tests, 2);
        assert_eq!(report.failures, 1);
        assert_eq!(report.offenders.len(), 1);
    }

    #[test]
    fn suite_skipped_count_is_not_double_counted_from_testcases() {
        let report = parse_junit_xml(
            r#"<testsuite tests="2" failures="0" errors="0" skipped="1">
<testcase name="mutant 1"><skipped/></testcase>
<testcase name="mutant 2"></testcase>
</testsuite>"#,
        )
        .expect("report");
        assert_eq!(report.tests, 2);
        assert_eq!(report.skipped, 1);
    }
}
