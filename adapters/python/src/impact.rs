use ayni_core::{
    AdapterError, ImpactCapability, ImpactConfidence, ImpactContribution, ImpactReason,
    ImpactReasonKind, ImpactRequest, ImpactUncertainty, ImpactUncertaintyKind, Language,
    SelectedCheck,
};

pub struct PythonImpactCapability;

impl ImpactCapability for PythonImpactCapability {
    fn language(&self) -> Language {
        Language::Python
    }

    fn analyze(&self, request: &ImpactRequest) -> Result<ImpactContribution, AdapterError> {
        let mut contribution = ImpactContribution {
            language: Language::Python,
            configured_root: request.configured_root.clone(),
            selected_checks: Vec::new(),
            uncertainties: Vec::new(),
        };
        let boundary = ayni_adapters_common::impact::governing_workspace(
            request,
            &["uv.lock", "pyproject.toml"],
        );
        let relevant = request.changes.iter().any(|change| {
            change_paths(change).any(|path| {
                path_in_root(path, boundary)
                    || is_governing_ancestor_input(path, &request.configured_root)
            })
        });
        if relevant {
            contribution.uncertainties.push(ImpactUncertainty {
                kind: ImpactUncertaintyKind::MissingTopology,
                detail: String::from(
                    "uv Python package topology is not yet mapped; checks broaden to configured root",
                ),
            });
            for signal in &request.enabled_signals {
                contribution.selected_checks.push(SelectedCheck::root(
                    Language::Python,
                    request.configured_root.clone(),
                    *signal,
                    ImpactReason {
                        kind: ImpactReasonKind::ConservativeBroadening,
                        detail:
                            "python impact capability conservatively uses configured-root execution"
                                .into(),
                    },
                    ImpactConfidence::Medium,
                ));
            }
        }
        Ok(contribution)
    }
}

fn is_governing_ancestor_input(path: &str, configured_root: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    [
        "pyproject.toml",
        "uv.lock",
        "poetry.lock",
        "pdm.lock",
        "Pipfile",
        "Pipfile.lock",
        "requirements.txt",
        "hatch.toml",
        ".python-version",
    ]
    .contains(&name)
        && path_parent_governs_root(path, configured_root)
}

fn path_parent_governs_root(path: &str, configured_root: &str) -> bool {
    let parent = path.rsplit_once('/').map_or(".", |(parent, _)| parent);
    parent == "." || configured_root == parent || configured_root.starts_with(&format!("{parent}/"))
}

fn change_paths(change: &ayni_core::ChangedPath) -> impl Iterator<Item = &str> {
    std::iter::once(change.path.as_str()).chain(change.previous_path.as_deref())
}

fn path_in_root(path: &str, configured_root: &str) -> bool {
    configured_root == "."
        || path == configured_root
        || path.starts_with(&format!("{configured_root}/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayni_core::{ChangeKind, ChangedPath, SignalKind};

    #[test]
    fn sibling_change_broadens_under_the_shared_controller() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("ws/app")).unwrap();
        std::fs::write(root.join("ws/uv.lock"), "").unwrap();
        let mut request = ImpactRequest::new(
            root,
            Language::Python,
            "ws/app".into(),
            vec![ChangedPath {
                kind: ChangeKind::Modified,
                path: "ws/library/source".into(),
                previous_path: None,
            }],
            [SignalKind::Test],
        )
        .unwrap();
        let plan = PythonImpactCapability.analyze(&request).unwrap();
        assert_eq!(plan.selected_checks.len(), 1);
        assert_eq!(plan.selected_checks[0].configured_root, "ws/app");
        request.changes[0].path = "other/library/source".into();
        assert!(
            PythonImpactCapability
                .analyze(&request)
                .unwrap()
                .selected_checks
                .is_empty()
        );
    }

    #[test]
    fn relevant_change_is_deterministic_and_records_missing_topology() {
        let directory = tempfile::tempdir().expect("fixture");
        std::fs::create_dir_all(directory.path().join("service")).expect("root");
        let request = ImpactRequest::new(
            directory.path().canonicalize().expect("canonical"),
            Language::Python,
            String::from("service"),
            vec![ChangedPath {
                kind: ChangeKind::Modified,
                path: String::from("requirements.txt"),
                previous_path: None,
            }],
            [SignalKind::Test],
        )
        .expect("request");

        let contribution = ayni_adapters_common::impact::assert_impact_capability_conformance(
            &PythonImpactCapability,
            &request,
        )
        .expect("impact");

        assert_eq!(contribution.selected_checks.len(), 1);
        assert_eq!(
            contribution.uncertainties[0].kind,
            ImpactUncertaintyKind::MissingTopology
        );
    }
}
