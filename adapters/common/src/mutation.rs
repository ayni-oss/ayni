//! Shared mutation workspace and score semantics. Each adapter owns its tool protocol.
use crate::collector::{CollectorError, CollectorResult};
use ayni_core::{
    Budget, Language, Level, MutationBudget, MutationOffender, MutationResult, Offenders,
    RunContext, SignalKind, SignalResult, SignalRow,
};
use std::path::{Path, PathBuf};

/// Engines copy the source tree into their temporary directory. Nesting that
/// directory in the tree can recursively copy the entire build into itself.
pub struct Scratch {
    _temporary: tempfile::TempDir,
    root: PathBuf,
    reports: PathBuf,
}

impl Scratch {
    pub fn new(context: &RunContext) -> Result<Self, CollectorError> {
        let create = || -> std::io::Result<Self> {
            let temporary = tempfile::Builder::new()
                .prefix("ayni-mutation-")
                .tempdir()?;
            let root = temporary.path().canonicalize()?;
            if root.starts_with(context.repo_root.canonicalize()?) {
                return Err(std::io::Error::other("set TMPDIR outside the repository"));
            }
            let reports = match context.execution.environment.get("AYNI_WORK_DIR") {
                Some(work) => {
                    let dir = Path::new(work);
                    if !dir.is_absolute()
                        || dir.canonicalize()? != dir
                        || !dir.starts_with(context.repo_root.canonicalize()?)
                    {
                        return Err(std::io::Error::other("invalid mutation report directory"));
                    }
                    // CLI leases remove the report subtree unless --keep-work was requested.
                    tempfile::Builder::new()
                        .prefix("mutation-")
                        .tempdir_in(dir)?
                        .keep()
                }
                None => root.join("reports"),
            };
            std::fs::create_dir_all(&reports)?;
            Ok(Self {
                _temporary: temporary,
                root,
                reports,
            })
        };
        create().map_err(|error| {
            CollectorError::Adapter(format!("cannot prepare mutation workspace: {error}"))
        })
    }

    pub fn path(&self) -> &Path {
        &self.reports
    }

    pub fn context(&self, parent: &RunContext) -> RunContext {
        let mut context = parent.clone();
        let env = &mut context.execution.environment;
        for key in ["TMPDIR", "TMP", "TEMP"] {
            env.insert(key.into(), self.root.to_string_lossy().into_owned());
        }
        env.insert(
            "AYNI_WORK_DIR".into(),
            self.reports.to_string_lossy().into_owned(),
        );
        context
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Killed,
    Survived,
    Timeout,
    Ignored,
}

#[derive(Default, Debug)]
pub struct Summary {
    killed: u64,
    survived: u64,
    timeout: u64,
    offenders: Vec<MutationOffender>,
}

impl Summary {
    pub fn record(
        &mut self,
        status: Outcome,
        file: Option<String>,
        line: Option<u64>,
        kind: Option<String>,
        message: String,
    ) {
        match status {
            Outcome::Killed => {
                self.killed += 1;
                return;
            }
            Outcome::Ignored => return,
            Outcome::Survived => self.survived += 1,
            Outcome::Timeout => self.timeout += 1,
        }
        self.offenders.push(MutationOffender {
            file,
            line,
            mutation_kind: kind.unwrap_or_else(|| format!("{status:?}")),
            message,
            level: Level::Fail,
        });
    }

    pub fn finish(self, context: &RunContext, language: Language, engine: &str) -> CollectorResult {
        let total = self.killed + self.survived + self.timeout;
        if total == 0 {
            return Err(CollectorError::Adapter(format!(
                "{engine} reported no viable mutants"
            )));
        }
        Ok(SignalRow {
            language,
            scope: context.scope.clone(),
            kind: SignalKind::Mutation,
            pass: self.killed == total,
            result: SignalResult::Mutation(MutationResult {
                engine: engine.into(),
                killed: self.killed,
                survived: self.survived,
                timeout: self.timeout,
                score: Some(100.0 * self.killed as f64 / total as f64),
                failure: None,
            }),
            budget: Budget::Mutation(MutationBudget {
                enabled: Some(true),
            }),
            offenders: Offenders::Mutation(self.offenders),
        })
    }
}

pub fn failed(
    context: &RunContext,
    language: Language,
    engine: &str,
    failure: ayni_core::CommandFailure,
) -> SignalRow {
    SignalRow {
        language,
        scope: context.scope.clone(),
        kind: SignalKind::Mutation,
        pass: false,
        result: SignalResult::Mutation(MutationResult {
            engine: engine.into(),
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
