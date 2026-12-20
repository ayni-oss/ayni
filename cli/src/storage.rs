//! Repository-local raw quality reports. The open marker doubles as a lease:
//! a killed process releases it without relying on process IDs or wall clocks.
use crate::analysis::AnalyzeTarget;
use crate::application::{OutputFormat, StorageAction};
use crate::application_error::{ApplicationError, render_error};
use ayni_adapters_common::reports::WORK_DIR;
use serde::Serialize;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const OWNER: &str = ".ayni-owner";
const PREFIX: &str = "run-";
const RANDOM_LENGTH: usize = 16;

pub(crate) struct Work {
    path: PathBuf,
    marker: File,
    keep: bool,
    clean_on_drop: bool,
}

impl Work {
    pub(crate) fn start(
        root: &Path,
        targets: &mut [AnalyzeTarget],
        keep: bool,
    ) -> Result<Self, String> {
        Self::create(root, targets, keep)
            .map_err(|error| format!("cannot prepare Ayni work directory: {error}"))
    }

    fn create(root: &Path, targets: &mut [AnalyzeTarget], keep: bool) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let work = root.join(".ayni/work");
        ensure_directory(&root.join(".ayni"))?;
        ensure_directory(&work)?;
        recover(&work)?;
        let temp = tempfile::Builder::new()
            .prefix(PREFIX)
            .rand_bytes(RANDOM_LENGTH)
            .tempdir_in(&work)?;
        let mut marker = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(temp.path().join(OWNER))?;
        marker.lock()?;
        marker.write_all(owner_record(temp.path(), keep)?.as_bytes())?;
        for target in targets {
            let hash = ayni_core::sha256_hex(&target.root);
            let dir = temp.path().join(format!("{}-{hash}", target.language));
            fs::create_dir(&dir)?;
            let dir = dir
                .to_str()
                .ok_or_else(|| io::Error::other("quality work requires a UTF-8 repository path"))?;
            target
                .run_context
                .execution
                .environment
                .insert(WORK_DIR.into(), dir.into());
        }
        let path = temp.keep();
        if keep {
            eprintln!("Keeping raw Ayni work in {}", path.display());
        }
        Ok(Self {
            path,
            marker,
            keep,
            clean_on_drop: !keep,
        })
    }

    fn remove(&self) -> io::Result<()> {
        // Re-check the tree and marker after collectors have run. Never trust a
        // directory name, symlink, copied marker or replaced lock by itself.
        if self.path.canonicalize()? != self.path
            || !same_file(&self.marker, &self.path.join(OWNER))?
            || !valid_owner(&self.marker, &self.path, self.keep)?
        {
            return Err(io::Error::other("Ayni work directory changed while in use"));
        }
        fs::remove_dir_all(&self.path)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if self.clean_on_drop
            && let Err(error) = self.remove()
        {
            eprintln!("Could not clean Ayni work {}: {error}", self.path.display());
        }
        // Concurrent forks can briefly hold a copy of the file description.
        let _ = self.marker.unlock();
    }
}

pub(crate) fn ensure_directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => require_directory(path),
        Err(error) => Err(error),
    }
}

pub(crate) fn require_directory(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(io::Error::other(format!(
            "expected a real directory at {}",
            path.display()
        )));
    }
    Ok(())
}

fn same_file(file: &File, path: &Path) -> io::Result<bool> {
    let open = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    Ok(named.is_file()
        && named.nlink() == 1
        && named.dev() == open.dev()
        && named.ino() == open.ino())
}

fn owner_record(path: &Path, keep: bool) -> io::Result<String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // A checked-in fixture or a copied debug tree must not become a cleanup
    // candidate simply because it has the same relative path and marker.
    let identity = fs::symlink_metadata(path)?.ino();
    Ok(format!(
        "ayni-quality-work-v1\n{name}\ninode={identity}\nkeep={keep}\n"
    ))
}

fn valid_owner(file: &File, path: &Path, keep: bool) -> io::Result<bool> {
    use std::os::unix::fs::FileExt;
    let expected = owner_record(path, keep)?;
    if file.metadata()?.len() != expected.len() as u64 {
        return Ok(false);
    }
    let mut buffer = vec![0; expected.len()];
    file.read_exact_at(&mut buffer, 0)?;
    Ok(buffer == expected.as_bytes())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Active,
    Interrupted,
    Retained,
    Evidence,
    Environment,
    Other,
}

fn has_marker(path: &Path) -> io::Result<bool> {
    let id = path
        .file_name()
        .and_then(|v| v.to_str())
        .and_then(|v| v.strip_prefix(PREFIX));
    if !id.is_some_and(|id| {
        id.len() == RANDOM_LENGTH && id.bytes().all(|b| b.is_ascii_alphanumeric())
    }) || !fs::symlink_metadata(path)?.is_dir()
    {
        return Ok(false);
    }
    let location = path.join(OWNER);
    match fs::symlink_metadata(&location) {
        Ok(meta) if !meta.is_file() || meta.nlink() != 1 => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    Ok(true)
}

/// Keep an exclusive lease from classification through deletion. A missing or
/// incomplete marker can also mean another process is still starting its run.
fn classify(path: &Path) -> io::Result<(Kind, Option<Work>)> {
    if !has_marker(path)? {
        return Ok((Kind::Other, None));
    }
    let location = path.join(OWNER);
    let marker = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&location)?;
    match marker.try_lock() {
        Err(TryLockError::WouldBlock) => return Ok((Kind::Active, None)),
        Err(TryLockError::Error(error)) => return Err(error),
        Ok(()) => {}
    }
    if !same_file(&marker, &location)? {
        return Ok((Kind::Other, None));
    }
    let keep = valid_owner(&marker, path, true)?;
    if !keep && !valid_owner(&marker, path, false)? {
        return Ok((Kind::Other, None));
    }
    let kind = if keep {
        Kind::Retained
    } else {
        Kind::Interrupted
    };
    Ok((
        kind,
        Some(Work {
            path: path.into(),
            marker,
            keep,
            clean_on_drop: false,
        }),
    ))
}

fn recover(work: &Path) -> io::Result<()> {
    for entry in fs::read_dir(work)? {
        let path = entry?.path();
        match classify(&path) {
            Ok((Kind::Interrupted, Some(work))) => {
                if let Err(error) = work.remove() {
                    eprintln!(
                        "Cannot recover interrupted Ayni work {}: {error}",
                        path.display()
                    );
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => eprintln!("Cannot inspect {}: {error}", path.display()),
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct Entry {
    path: String,
    kind: Kind,
    logical_bytes: u64,
    reclaimable: bool,
    removed: bool,
}

#[derive(Default, Serialize)]
struct Report {
    entries: Vec<Entry>,
    logical_bytes: u64,
    reclaimable_bytes: u64,
    removed_bytes: u64,
    failures: Vec<String>,
}

impl Report {
    fn add(
        &mut self,
        root: &Path,
        path: &Path,
        kind: Kind,
        lease: Option<Work>,
        apply: bool,
    ) -> io::Result<()> {
        let logical_bytes = logical_size(path)?;
        let reclaimable = lease.is_some();
        let mut removed = false;
        if let Some(work) = lease {
            self.reclaimable_bytes += logical_bytes;
            if apply {
                match work.remove() {
                    Ok(()) => {
                        self.removed_bytes += logical_bytes;
                        removed = true;
                    }
                    Err(error) => self.failures.push(format!("{}: {error}", path.display())),
                }
            }
        }
        self.logical_bytes += logical_bytes;
        self.entries.push(Entry {
            path: path
                .strip_prefix(root)
                .expect("repository state")
                .display()
                .to_string(),
            kind,
            logical_bytes,
            reclaimable,
            removed,
        });
        Ok(())
    }
}

fn logical_size(path: &Path) -> io::Result<u64> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Ok(metadata.len());
    }
    let mut size = 0u64;
    for entry in fs::read_dir(path)? {
        match logical_size(&entry?.path()) {
            Ok(bytes) => size = size.saturating_add(bytes),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(size)
}

fn inspect_work(root: &Path, path: &Path, result: &mut Report, apply: bool) -> io::Result<()> {
    require_directory(path)?;
    for run in fs::read_dir(path)? {
        let child = run?.path();
        let inspected =
            classify(&child).and_then(|(kind, lease)| result.add(root, &child, kind, lease, apply));
        if let Err(error) = inspected
            && error.kind() != ErrorKind::NotFound
        {
            result
                .failures
                .push(format!("{}: {error}", child.display()));
        }
    }
    Ok(())
}

fn inspect_entry(root: &Path, path: &Path, result: &mut Report, apply: bool) -> io::Result<()> {
    let kind = match path.file_name().and_then(|name| name.to_str()) {
        Some("work") => {
            return inspect_work(root, path, result, apply);
        }
        Some("last" | "impact" | "verify") => Kind::Evidence,
        Some("environment" | "prepared") => Kind::Environment,
        _ => Kind::Other,
    };
    result.add(root, path, kind, None, apply)
}

fn report(root: &Path, apply: bool) -> io::Result<Report> {
    let mut result = Report::default();
    let root = root.canonicalize()?;
    require_directory(&root)?;
    let state = root.join(".ayni");
    match require_directory(&state) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(result),
        other => other?,
    }
    for entry in fs::read_dir(&state)? {
        let path = entry?.path();
        inspect_entry(&root, &path, &mut result, apply)?;
    }
    result.entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(result)
}

pub(crate) fn run(root: &Path, output: OutputFormat, action: StorageAction) -> ExitCode {
    let report = match report(root, action == StorageAction::Apply) {
        Ok(report) => report,
        Err(error) => {
            return render_error(ApplicationError::execution(format!(
                "cannot inspect quality storage: {error}"
            )));
        }
    };
    if output == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).expect("serializable storage report")
        );
    } else {
        for entry in &report.entries {
            println!(
                "{:>12} bytes  {:<12?} {:<12} {}",
                entry.logical_bytes,
                entry.kind,
                if entry.removed {
                    "removed"
                } else if entry.reclaimable {
                    "reclaimable"
                } else {
                    "preserved"
                },
                entry.path
            );
        }
        println!(
            "{} logical bytes, {} reclaimable, {} removed",
            report.logical_bytes, report.reclaimable_bytes, report.removed_bytes
        );
        if action == StorageAction::Preview {
            println!(
                "Preview only. Use ayni prune --apply to remove inactive retained and interrupted work."
            );
        }
        for failure in &report.failures {
            eprintln!("{failure}");
        }
    }
    if report.failures.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    #[test]
    fn concurrent_runs_are_protected_even_during_explicit_prune() {
        let repo = tempdir().unwrap();
        let first = Work::start(repo.path(), &mut [], false).unwrap();
        let second = Work::start(repo.path(), &mut [], true).unwrap();
        assert_ne!(first.path, second.path);
        let running = report(repo.path(), true).unwrap();
        assert_eq!(running.entries.len(), 2);
        assert!(
            running
                .entries
                .iter()
                .all(|e| e.kind == Kind::Active && !e.removed)
        );
        let path = first.path.clone();
        drop(first);
        assert!(!path.exists());
        drop(second);
        let preview = report(repo.path(), false).unwrap();
        assert_eq!(preview.entries[0].kind, Kind::Retained);
        assert!(preview.reclaimable_bytes > 0);
        let applied = report(repo.path(), true).unwrap();
        assert_eq!(applied.removed_bytes, preview.reclaimable_bytes);
        assert_eq!(report(repo.path(), true).unwrap().removed_bytes, 0);
    }

    #[test]
    fn interrupted_runs_survive_inspection_then_recover_on_next_run() {
        let repo = tempdir().unwrap();
        let mut interrupted = Work::start(repo.path(), &mut [], false).unwrap();
        let path = interrupted.path.clone();
        fs::write(path.join("raw"), "partial report").unwrap();
        interrupted.clean_on_drop = false;
        drop(interrupted);
        let preview = report(repo.path(), false).unwrap();
        assert_eq!(preview.entries[0].kind, Kind::Interrupted);
        assert!(path.join("raw").exists());
        let next = Work::start(repo.path(), &mut [], false).unwrap();
        assert!(!path.exists());
        assert!(next.path.is_dir());
    }

    #[test]
    fn prune_only_removes_owned_work_and_does_not_follow_links() {
        let repo = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let path = outside.path().join("evidence");
        fs::write(&path, "protected").unwrap();
        let saved = Work::start(repo.path(), &mut [], true).unwrap();
        symlink(outside.path(), saved.path.join("redirect")).unwrap();
        let work = repo.path().join(".ayni/work");
        let fake = work.join("run-1122334455667788");
        fs::create_dir(&fake).unwrap();
        fs::copy(saved.path.join(OWNER), fake.join(OWNER)).unwrap();
        let invalid = work.join("run-0000000000000000");
        fs::create_dir(&invalid).unwrap();
        symlink(saved.path.join(OWNER), invalid.join(OWNER)).unwrap();
        symlink(outside.path(), work.join("run-1234567890abcdef")).unwrap();
        let retained = saved.path.clone();
        drop(saved);
        let result = report(repo.path(), true).unwrap();
        assert!(result.failures.is_empty());
        assert!(!retained.exists());
        assert!(fake.join(OWNER).is_file());
        assert!(invalid.join(OWNER).is_symlink());
        assert_eq!(fs::read_to_string(path).unwrap(), "protected");
    }

    #[test]
    fn unsafe_work_parent_is_rejected_without_touching_its_target() {
        let repo = tempdir().unwrap();
        let outside = tempdir().unwrap();
        fs::create_dir(repo.path().join(".ayni")).unwrap();
        symlink(outside.path(), repo.path().join(".ayni/work")).unwrap();
        assert!(Work::start(repo.path(), &mut [], false).is_err());
        assert!(report(repo.path(), true).is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}
