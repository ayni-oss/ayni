use ayni_core::ProjectDiscovery;
use std::path::Path;

pub fn discover_roots(repo_root: &Path) -> Vec<String> {
    discover_project_roots(repo_root).analyzable_roots()
}

pub fn discover_project_roots(repo_root: &Path) -> ProjectDiscovery {
    let mut roots = Vec::new();
    let walker = walkdir::WalkDir::new(repo_root)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !matches!(
                    entry.file_name().to_str(),
                    Some(".git" | ".ayni" | ".gradle" | "build" | "node_modules" | "target")
                )
        });
    let mut builds = std::collections::BTreeSet::new();
    let mut controllers = std::collections::BTreeSet::new();
    for entry in walker.flatten().filter(|entry| entry.file_type().is_file()) {
        let Some(dir) = entry.path().parent() else {
            continue;
        };
        match entry.file_name().to_str() {
            Some("settings.gradle.kts" | "settings.gradle") => {
                controllers.insert(dir.to_path_buf());
            }
            Some("build.gradle.kts" | "build.gradle") => {
                builds.insert(dir.to_path_buf());
            }
            _ => {}
        }
    }
    for path in controllers.iter().chain(builds.iter().filter(|path| {
        !path
            .ancestors()
            .any(|ancestor| controllers.contains(ancestor))
    })) {
        if let Ok(name) = ayni_adapters_common::repository::repository_relative(repo_root, path) {
            roots.push(name);
        }
    }
    ProjectDiscovery::from_analyzable_roots(roots)
}

#[cfg(test)]
mod tests {
    use super::discover_roots;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn keeps_nested_gradle_builds_but_omits_controller_members() {
        let dir = TempDir::new().expect("tempdir");
        fs::write(
            dir.path().join("settings.gradle.kts"),
            "include(\":app\")\n",
        )
        .expect("settings");
        fs::create_dir_all(dir.path().join("app")).expect("app dir");
        fs::write(dir.path().join("app/build.gradle.kts"), "plugins {}\n").expect("app build");

        fs::create_dir_all(dir.path().join("tools/other")).unwrap();
        fs::write(dir.path().join("tools/other/settings.gradle"), "").unwrap();
        assert_eq!(discover_roots(dir.path()), [".", "tools/other"]);
        fs::remove_file(dir.path().join("settings.gradle.kts")).unwrap();
        assert_eq!(discover_roots(dir.path()), ["app", "tools/other"]);
    }
}
