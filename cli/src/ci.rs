//! Generate local, reviewable CI configuration. No provider API or Git writes.
use crate::application::{CiSetupOperation, EnvLockOperation, SetupMode};
use crate::application_error::{ApplicationError as Error, render_error};
use crate::{environment_backend, environment_lock, init};
use ayni_core::AdapterRegistry;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod templates;

const POLICY: &str = ".ayni.toml";
const LOCK: &str = ".ayni.lock";

pub(crate) fn run(operation: CiSetupOperation, registry: &AdapterRegistry) -> ExitCode {
    match setup(operation, registry) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => render_error(error),
    }
}

fn setup(operation: CiSetupOperation, registry: &AdapterRegistry) -> Result<bool, Error> {
    let root = operation
        .repo_root
        .canonicalize()
        .map_err(|error| Error::input(format!("cannot resolve repository root: {error}")))?;
    if !root.is_dir() {
        return Err(Error::input("repository root must be a directory"));
    }

    // Check ownership and all destinations before creating even a new policy.
    let mut changes = templates::changes(&root, operation.provider, operation.image.as_deref())?;
    let needs_lock = read(&root.join(LOCK))?.is_none();
    let needs_policy = read(&root.join(POLICY))?.is_none();
    if !needs_lock {
        validate_environment(&root, registry)?;
    } else if needs_policy {
        let policy = init::init(&root, false, registry).map_err(Error::input)?;
        changes.insert(0, Change::new(root.join(POLICY), None, policy));
    }
    if changes.is_empty() && !needs_lock {
        println!("Ayni CI configuration is current.");
        return Ok(true);
    }
    if operation.mode == SetupMode::Write {
        return apply(&root, registry, changes, needs_lock).map(|()| true);
    }
    show_changes(changes, needs_lock, operation.mode);
    Ok(operation.mode == SetupMode::Preview)
}

fn show_changes(changes: Vec<Change>, needs_lock: bool, mode: SetupMode) {
    for change in changes {
        let action = if change.before.is_some() {
            "update"
        } else {
            "create"
        };
        println!("{action} {}", change.path.display());
        if mode == SetupMode::Preview {
            println!("{}", change.preview());
        }
    }
    if needs_lock {
        println!("create {LOCK} with `ayni env lock` resolution during --write (requires Mise)");
    }
}

fn validate_environment(root: &Path, registry: &AdapterRegistry) -> Result<(), Error> {
    let lock = ayni_environment::read_lock(root)?;
    if lock.repository().contract_path != POLICY {
        return Err(Error::input("CI setup requires a lock for .ayni.toml"));
    }
    let (_, plan) = environment_backend::current_plan(root, registry)?;
    environment_backend::dependency_preparations(root, registry, &plan)?;
    Ok(())
}

fn apply(
    root: &Path,
    registry: &AdapterRegistry,
    mut changes: Vec<Change>,
    needs_lock: bool,
) -> Result<(), Error> {
    let mut applied = Vec::new();
    let result = (|| {
        if needs_lock {
            // The real lock resolver reads its contract from the repository.
            // Roll back our new policy if resolution or a later write fails.
            if changes
                .first()
                .is_some_and(|change| change.path == root.join(POLICY))
            {
                commit_change(changes.remove(0), &mut applied)?;
            }
            let operation = EnvLockOperation {
                repo_root: root.to_path_buf(),
                config: POLICY.into(),
                base: None,
            };
            let json = environment_lock::resolve_new(&operation, registry)?;
            commit_change(Change::new(root.join(LOCK), None, json), &mut applied)?;
            validate_environment(root, registry)?;
        }
        for change in changes {
            commit_change(change, &mut applied)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        for change in applied.iter().rev() {
            if let Err(problem) = change.undo() {
                eprintln!(
                    "could not roll back {}: {}",
                    change.path.display(),
                    problem.message
                );
            }
        }
        return Err(error);
    }
    for change in applied {
        println!("wrote {}", change.path.display());
    }
    println!("Review these files and commit them with the policy and lock.");
    Ok(())
}

fn commit_change(change: Change, applied: &mut Vec<Change>) -> Result<(), Error> {
    change.publish(change.before.as_deref(), &change.after)?;
    applied.push(change);
    Ok(())
}

fn read(path: &Path) -> Result<Option<String>, Error> {
    for parent in path.ancestors().skip(1) {
        match fs::symlink_metadata(parent) {
            Ok(metadata) if metadata.is_dir() => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            _ => {
                return Err(Error::input(format!(
                    "unsafe CI directory {}",
                    parent.display()
                )));
            }
        }
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => fs::read_to_string(path)
            .map(Some)
            .map_err(|error| io_error(path, error)),
        Ok(_) => Err(Error::input(format!(
            "expected a regular file at {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(path, error)),
    }
}

fn io_error(path: &Path, error: impl std::fmt::Display) -> Error {
    Error::execution(format!("cannot prepare {}: {error}", path.display()))
}

struct Change {
    path: PathBuf,
    before: Option<String>,
    after: String,
}

impl Change {
    fn new(path: PathBuf, before: Option<String>, after: String) -> Self {
        Self {
            path,
            before,
            after,
        }
    }

    fn preview(&self) -> &str {
        // Never echo unrelated jobs or user-supplied settings from GitLab CI.
        if self.path.ends_with(templates::GITLAB) {
            return templates::job(&self.after);
        }
        &self.after
    }

    fn require_unchanged(&self, expected: Option<&str>) -> Result<(), Error> {
        if read(&self.path)?.as_deref() != expected {
            return Err(Error::input(format!(
                "{} changed during setup",
                self.path.display()
            )));
        }
        Ok(())
    }

    fn publish(&self, expected: Option<&str>, content: &str) -> Result<(), Error> {
        let path = &self.path;
        self.require_unchanged(expected)?;
        let parent = path.parent().expect("fixed relative CI destination");
        fs::create_dir_all(parent).map_err(|error| io_error(path, error))?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(parent).map_err(|error| io_error(path, error))?;
        temporary
            .write_all(content.as_bytes())
            .map_err(|error| io_error(path, error))?;
        if expected.is_some() {
            let permissions = fs::metadata(path)
                .map_err(|error| io_error(path, error))?
                .permissions();
            temporary
                .as_file()
                .set_permissions(permissions)
                .map_err(|error| io_error(path, error))?;
        }
        temporary
            .as_file()
            .sync_all()
            .map_err(|error| io_error(path, error))?;
        self.require_unchanged(expected)?;
        if expected.is_some() {
            temporary.persist(path)
        } else {
            temporary.persist_noclobber(path)
        }
        .map_err(|error| io_error(path, error))?;
        Ok(())
    }

    fn undo(&self) -> Result<(), Error> {
        if let Some(before) = &self.before {
            return self.publish(Some(&self.after), before);
        }
        self.require_unchanged(Some(&self.after))?;
        fs::remove_file(&self.path).map_err(|error| io_error(&self.path, error))
    }
}
