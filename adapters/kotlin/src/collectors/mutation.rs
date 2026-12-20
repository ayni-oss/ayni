use super::util::{find_reports, gradle_command, prepare_gradle_execution, report_root};
use ayni_adapters_common::collector::{CollectorError, CollectorResult};
use ayni_adapters_common::exec::{format_command, run_command_for_context_structured};
use ayni_adapters_common::failure::{command_failure_from_output, setup_failure};
use ayni_adapters_common::xml::{XmlDocument, decode_xml};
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
            language: Language::Kotlin,
            scope: context.scope.clone(),
            pass: true,
            result: SignalResult::Mutation(MutationResult {
                engine: String::from("pitest"),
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

    prepare_gradle_execution(context, SignalKind::Mutation).map_err(CollectorError::Adapter)?;
    let (program, args) = gradle_command(context, SignalKind::Mutation, "pitest");
    let engine = format_command(&program, &args);
    let output = run_command_for_context_structured(context, &program, &args)?;
    if !output.status.success() {
        return Ok(error_row(
            context,
            engine,
            command_failure_from_output(context, SignalKind::Mutation, &program, &args, &output),
        ));
    }
    let mut report_paths = find_reports(
        &report_root(context, SignalKind::Mutation),
        &["build", "reports", "pitest"],
        "xml",
    );
    report_paths.retain(|path| path.file_name().is_some_and(|name| name == "mutations.xml"));
    if report_paths.is_empty() {
        return Ok(error_row(
            context,
            engine,
            setup_failure(
                context,
                format_command(&program, &args),
                "pitest did not produce mutations.xml under build/reports/pitest",
            ),
        ));
    }
    let mut report = PitestReport::default();
    for path in &report_paths {
        let next = parse_pitest_xml(path).map_err(CollectorError::Adapter)?;
        report.killed += next.killed;
        report.survived += next.survived;
        report.timeout += next.timeout;
        report.offenders.extend(next.offenders);
    }
    let killed = report.killed;
    let survived = report.survived;
    let timeout = report.timeout;
    let total = killed + survived + timeout;
    if total == 0 {
        return Ok(error_row(
            context,
            engine,
            setup_failure(
                context,
                String::from("pitest"),
                "pitest evaluated zero mutants",
            ),
        ));
    }
    let score = Some((killed as f64 / total as f64) * 100.0);

    Ok(SignalRow {
        kind: SignalKind::Mutation,
        language: Language::Kotlin,
        scope: context.scope.clone(),
        pass: survived == 0 && timeout == 0,
        result: SignalResult::Mutation(MutationResult {
            engine,
            killed,
            survived,
            timeout,
            score,
            failure: None,
        }),
        budget: Budget::Mutation(MutationBudget {
            enabled: Some(true),
        }),
        offenders: Offenders::Mutation(report.offenders),
    })
}

fn error_row(
    context: &RunContext,
    engine: String,
    failure: ayni_core::CommandFailure,
) -> SignalRow {
    SignalRow {
        kind: SignalKind::Mutation,
        language: Language::Kotlin,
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

#[derive(Default)]
struct PitestReport {
    killed: u64,
    survived: u64,
    timeout: u64,
    offenders: Vec<MutationOffender>,
}

fn parse_pitest_xml(path: &Path) -> Result<PitestReport, String> {
    let content = fs::read_to_string(path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    parse_pitest_content(&content)
}

fn parse_pitest_content(content: &str) -> Result<PitestReport, String> {
    let document = XmlDocument::parse(content)?;
    if document.elements[0].name != "mutations" {
        return Err("PIT XML must contain a mutations root".into());
    }
    let mut report = PitestReport::default();
    for (index, mutation) in document.children(0) {
        if mutation.name != "mutation" {
            return Err(format!("unexpected PIT report element {}", mutation.name));
        }
        let status = mutation.attrs.get("status");
        let detected = mutation.attrs.get("detected");
        match (status, detected) {
            (Some("KILLED"), Some("true")) => {
                report.killed += 1;
                continue;
            }
            (Some("TIMED_OUT"), Some("true" | "false")) => report.timeout += 1,
            (Some("SURVIVED" | "NO_COVERAGE"), Some("false")) => report.survived += 1,
            _ => {
                return Err(format!(
                    "invalid or incomplete PIT result: status={status:?}, detected={detected:?}"
                ));
            }
        }
        let mut fields = std::collections::BTreeMap::new();
        for (_, element) in document.children(index) {
            fields.insert(
                element.name.as_str(),
                decode_xml(&document.text(content, element)),
            );
        }
        let message = if status == Some("TIMED_OUT") {
            String::from("mutation timed out before the test suite killed it")
        } else {
            fields
                .remove("description")
                .unwrap_or_else(|| "PIT mutation survived or was not covered".into())
        };
        report.offenders.push(MutationOffender {
            file: fields.remove("sourceFile"),
            line: fields
                .get("lineNumber")
                .and_then(|value| value.parse::<u64>().ok()),
            mutation_kind: fields
                .remove("mutator")
                .unwrap_or_else(|| status.unwrap_or_default().into()),
            message,
            level: Level::Fail,
        });
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::parse_pitest_content;

    #[test]
    fn parses_real_pitest_1_19_0_report() {
        let report = parse_pitest_content(include_str!(
            "../../tests/fixtures/tooling/gradle/mutations.xml"
        ))
        .unwrap();
        assert_eq!(report.killed, 2);
        assert_eq!(report.survived + report.timeout, 0);
        assert!(report.offenders.is_empty());
    }

    #[test]
    fn rejects_partial_malformed_and_non_scoring_pit_outcomes() {
        for report in [
            "<mutations><mutation detected='true' status='KILLED'/>",
            "<mutations><mutation detected='true' status='SURVIVED'/></mutations>",
            "<mutations><mutation detected='true' status='RUN_ERROR'/></mutations>",
            "<mutations><mutation detected='true'/></mutations>",
            "<other><mutation detected='true' status='KILLED'/></other>",
        ] {
            assert!(parse_pitest_content(report).is_err(), "{report}");
        }
    }

    #[test]
    fn parses_pitest_mutations() {
        let report = parse_pitest_content(
            r#"<mutations>
<mutation detected="true" status="KILLED"><sourceFile>A.kt</sourceFile><lineNumber>1</lineNumber><mutator>x</mutator></mutation>
<mutation detected="false" status="SURVIVED"><sourceFile>B.kt</sourceFile><lineNumber>2</lineNumber><mutator>y</mutator><description>survived</description></mutation>
<mutation detected="false" status="TIMED_OUT"><sourceFile>C.kt</sourceFile><lineNumber>3</lineNumber><mutator>z</mutator></mutation>
</mutations>"#,
        )
        .expect("pitest");

        assert_eq!(report.killed, 1);
        assert_eq!(report.survived, 1);
        assert_eq!(report.timeout, 1);
        assert_eq!(report.offenders[0].file.as_deref(), Some("B.kt"));
        assert_eq!(report.offenders[1].file.as_deref(), Some("C.kt"));
    }
}
