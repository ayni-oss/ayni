//! mutmut 2 mutates source in place and keeps a database in its cwd. Give
//! both phases the same private copy, including uncommitted source edits.
use super::util::package_manager_for_context;
use crate::package_manager::PackageManager;
use ayni_adapters_common::reports::{ensure_work_dir, work_dir};
use ayni_adapters_common::workspace::{
    git_workspace_entries, has_git_ancestor, is_universal_workspace_state,
};
use ayni_core::RunContext;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use walkdir::WalkDir;

pub(super) fn pytest_context(context: &RunContext) -> RunContext {
    let mut scoped = context.clone();
    if let Some(dir) = work_dir(context) {
        scoped.execution.environment.insert(
            "COVERAGE_FILE".into(),
            dir.join(".coverage").display().to_string(),
        );
    }
    scoped
}

pub(super) fn mutation_context(context: &RunContext) -> Result<RunContext, String> {
    let mut scoped = pytest_context(context);
    let work = ensure_work_dir(context, "python")?;
    let owner = context
        .execution
        .install_cwd
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let root = context
        .execution
        .exec_cwd
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if !owner.starts_with(
        context
            .repo_root
            .canonicalize()
            .map_err(|e| e.to_string())?,
    ) {
        return Err("mutation package owner escapes the repository".into());
    }
    let relative = root
        .strip_prefix(&owner)
        .map_err(|_| "mutation root escapes its package owner")?;
    let copy = work.join("mutmut");
    fs::create_dir(&copy).map_err(|e| format!("cannot create isolated mutmut workspace: {e}"))?;
    copy_sources(context, &owner, &copy)?;
    scoped.workdir = copy.join(relative);
    scoped.execution.install_cwd = copy.clone();
    scoped.execution.exec_cwd = scoped.workdir.clone();
    scoped.target_root = scoped.workdir.clone();
    if package_manager_for_context(context) == PackageManager::Uv {
        // A prepared editable installation can refer to the original source.
        // Recreate it from the locked cache inside the copied workspace.
        let env = &mut scoped.execution.environment;
        env.insert(
            "UV_PROJECT_ENVIRONMENT".into(),
            copy.join(".venv").display().to_string(),
        );
        env.insert("UV_NO_SYNC".into(), "false".into());
    }
    Ok(scoped)
}

fn excluded(name: &str) -> bool {
    is_universal_workspace_state(name)
        || matches!(
            name,
            ".venv"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".ruff_cache"
                | ".tox"
                | ".nox"
                | ".coverage"
                | "node_modules"
                | ".env"
        )
        || name.starts_with(".mutmut-cache")
}

fn source_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    if has_git_ancestor(root) {
        let files = git_workspace_entries(root, Duration::from_secs(60))?;
        return Ok(files
            .into_iter()
            .filter(|path| !path.iter().any(|name| excluded(&name.to_string_lossy())))
            .collect());
    }
    WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !excluded(&e.file_name().to_string_lossy()))
        .filter_map(|entry| match entry {
            Ok(entry) if entry.file_type().is_dir() => None,
            Ok(entry) => Some(Ok(entry
                .path()
                .strip_prefix(root)
                .expect("workspace entry")
                .into())),
            Err(error) => Some(Err(error.to_string())),
        })
        .collect()
}

fn copy_sources(context: &RunContext, root: &Path, copy: &Path) -> Result<(), String> {
    for relative in source_files(root)? {
        if context.cancellation.is_cancelled() {
            return Err("mutmut workspace preparation cancelled".into());
        }
        let source = root.join(&relative);
        if !fs::symlink_metadata(&source).is_ok_and(|meta| meta.is_file())
            || source.canonicalize().ok().as_ref() != Some(&source)
        {
            return Err(format!(
                "mutmut requires regular source files: {}",
                relative.display()
            ));
        }
        let destination = copy.join(relative);
        fs::create_dir_all(destination.parent().expect("copy parent"))
            .map_err(|e| e.to_string())?;
        // Never hard-link mutable source to the checkout.
        fs::copy(&source, &destination)
            .map_err(|e| format!("failed to copy {}: {e}", source.display()))?;
    }
    Ok(())
}
