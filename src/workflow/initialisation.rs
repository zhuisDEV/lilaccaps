//! Stage a complete project before publication and resume interrupted filesystem fallbacks.
use super::*;
use crate::runtime::rename_new;

pub(super) fn initialise(path: &Path, write: impl FnOnce(&Path) -> Result<()>) -> Result<File> {
    if fs::symlink_metadata(path).is_ok() {
        if !path.join(MANIFEST).is_file() {
            check_initial_recovery(path)?;
        }
        bail!("project directory must be new: {}", path.display());
    }
    let parent = fs::canonicalize(parent_dir(path))?;
    let stage = ScopedTempPath::directory(&parent, &start_prefix(path)?)?;
    let prepared = stage.path().join("project");
    create_private_directory(&prepared)?;
    let lock = lock_project(&prepared)?;
    write(&prepared)?;
    sync_tree(&prepared)?;
    match rename_new(&prepared, path) {
        Ok(()) => {
            // The lock inode moves into the visible project and covers its first resume.
            sync_directory(&parent)?;
            Ok(lock)
        }
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
            fallback_start(stage, path, copy_initial_project)
        }
        Err(error) => {
            Err(error).with_context(|| format!("could not publish new project {}", path.display()))
        }
    }
}

fn start_prefix(destination: &Path) -> Result<String> {
    let name = destination
        .file_name()
        .context("project path requires a directory name")?;
    Ok(format!(
        "workflow-start-{}",
        crate::runtime::sha256_bytes(name.as_encoded_bytes())
    ))
}

// On filesystems without exclusive directory rename, prepare an independently
// resumable, checksummed project before making the destination visible.
fn fallback_start(
    stage: ScopedTempPath,
    destination: &Path,
    publish: impl FnOnce(&Path, &Path) -> Result<File>,
) -> Result<File> {
    let prepared = stage.path().join("project");
    let proof = stage.path().join("ready.sha256");
    atomic_write(&proof, directory_sha256(&prepared)?)?;
    File::open(&proof)?.sync_all()?;
    sync_directory(stage.path())?;
    sync_directory(parent_dir(stage.path()))?;
    eprintln!("initial_project_recovery = {}", prepared.display());
    match publish(&prepared, destination) {
        Ok(lock) => Ok(lock),
        Err(error) => {
            stage.keep();
            Err(error).with_context(|| format!(
                "could not finish creating {}; its contents were preserved. To continue, run `lilaccaps workflow resume` with the prepared project {}",
                destination.display(), prepared.display()
            ))
        }
    }
}

fn create_private_directory(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn copy_initial_project(prepared: &Path, destination: &Path) -> Result<File> {
    create_private_directory(destination)?;
    let mut lock = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(destination.join(".lock"))?;
    lock.try_lock()?;
    use std::io::Write;
    lock.write_all(reservation_claim(prepared)?.as_bytes())?;
    lock.sync_all()?;
    sync_directory(destination)?;
    finish_initial_copy(prepared, destination, &lock)?;
    Ok(lock)
}

fn reservation_claim(prepared: &Path) -> Result<String> {
    let stage = parent_dir(prepared);
    let name = stage
        .file_name()
        .and_then(|name| name.to_str())
        .context("invalid recovery directory name")?;
    let digest = read_text_bounded(&stage.join("ready.sha256"), 64)?;
    Ok(format!("lilaccaps-start {name} {digest}"))
}

fn finish_initial_copy(prepared: &Path, destination: &Path, lock: &File) -> Result<()> {
    for entry in watermark_presets::data_entries(prepared)? {
        let name = entry.file_name();
        if name != MANIFEST && name != ".lock" {
            copy_new_entry(&entry, &destination.join(name))?;
        }
    }
    // Make every referenced caption/config/asset durable before exposing the
    // manifest. A failed exclusive copy leaves the complete private project usable.
    sync_directory(destination)?;
    let manifest = prepared.join(MANIFEST);
    copy_missing_file(&manifest, &destination.join(MANIFEST))?;
    sync_directory(destination)?;
    sync_directory(parent_dir(destination))?;
    lock.set_len(0)?;
    lock.sync_all()?;
    Ok(())
}

fn copy_new_entry(entry: &fs::DirEntry, target: &Path) -> Result<()> {
    let kind = entry.file_type()?;
    if kind.is_file() {
        copy_missing_file(&entry.path(), target)?;
    } else if kind.is_dir() {
        match create_private_directory(target) {
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && fs::symlink_metadata(target)?.is_dir() => {}
            result => result?,
        }
        for child in watermark_presets::data_entries(&entry.path())? {
            copy_new_entry(&child, &target.join(child.file_name()))?;
        }
        sync_directory(target)?;
    } else {
        bail!(
            "unsupported entry in staged project {}",
            entry.path().display()
        );
    }
    Ok(())
}

fn copy_missing_file(source: &Path, target: &Path) -> Result<()> {
    let hash = file_sha256(source)?;
    match copy_verified_video(source, target, &hash) {
        Err(error)
            if error.kind() == std::io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(target)?.is_file()
                && file_sha256(target)? == hash =>
        {
            Ok(())
        }
        result => Ok(result?),
    }
}

// Before repairing an owned reservation, check every visible entry. Never
// replace a partial file: another program may have substituted that pathname.
fn matches_partial(prepared: &Path, destination: &Path, root: bool) -> Result<bool> {
    for entry in watermark_presets::data_entries(destination)? {
        let name = entry.file_name();
        if root && name == ".lock" {
            continue;
        }
        let source = prepared.join(name);
        let Ok(expected) = fs::symlink_metadata(&source) else {
            return Ok(false);
        };
        let actual = entry.file_type()?;
        if actual.is_dir() && expected.is_dir() {
            if !matches_partial(&source, &entry.path(), false)? {
                return Ok(false);
            }
        } else if !actual.is_file()
            || !expected.is_file()
            || file_sha256(&source)? != file_sha256(&entry.path())?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn initial_recoveries(destination: &Path) -> Result<Vec<(PathBuf, PathBuf)>> {
    let prefix = format!(".{}-", start_prefix(destination)?);
    let mut candidates = Vec::new();
    for entry in fs::read_dir(parent_dir(destination))? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with(&prefix) || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let proof = entry.path().join("ready.sha256");
        let prepared = entry.path().join("project");
        if !fs::symlink_metadata(&prepared).is_ok_and(|meta| meta.is_dir())
            || regular_file(&proof).is_err()
        {
            continue;
        }
        if let Ok(expected) = read_text_bounded(&proof, 64)
            && directory_sha256(&prepared).is_ok_and(|digest| digest == expected)
            && let Ok(project) = load_project(&prepared)
        {
            candidates.push((prepared, project.media));
        }
    }
    candidates.sort();
    Ok(candidates)
}

fn recovery_choices(destination: &Path, candidates: &[(PathBuf, PathBuf)]) -> anyhow::Error {
    let options = candidates
        .iter()
        .map(|(path, media)| format!("{} (source {})", path.display(), media.display()))
        .collect::<Vec<_>>();
    anyhow::anyhow!(
        "initial project publication was interrupted. To continue without modifying {}, run `lilaccaps workflow resume` with a verified prepared project: {}",
        destination.display(),
        options.join(", ")
    )
}

pub(super) fn check_initial_recovery(destination: &Path) -> Result<()> {
    let candidates = initial_recoveries(destination)?;
    if !candidates.is_empty() {
        return Err(recovery_choices(destination, &candidates));
    }
    Ok(())
}

pub(super) struct ResumeLock {
    pub(super) path: PathBuf,
    _lock: File,
    receipt: Option<(PathBuf, String)>,
}

impl ResumeLock {
    fn new(path: PathBuf, lock: File) -> Self {
        Self {
            path,
            _lock: lock,
            receipt: None,
        }
    }

    pub(super) fn finish(self) {
        if let Some((proof, expected)) = self.receipt
            && regular_file(&proof).is_ok()
            && read_text_bounded(&proof, 64).is_ok_and(|actual| actual == expected)
            && let Err(error) = fs::remove_file(&proof)
        {
            eprintln!(
                "could not retire the completed initialisation receipt {}: {error}",
                proof.display()
            );
        }
    }
}

pub(super) fn lock_for_resume(requested: &Path) -> Result<ResumeLock> {
    let destination = if requested.try_exists()? {
        fs::canonicalize(requested)?
    } else {
        fs::canonicalize(parent_dir(requested))?.join(
            requested
                .file_name()
                .context("project path requires a name")?,
        )
    };
    let lock_path = destination.join(".lock");
    let claim = fs::symlink_metadata(&lock_path)
        .ok()
        .filter(|m| m.is_file() && m.len() > 0 && m.len() <= 512)
        .and_then(|_| read_text_bounded(&lock_path, 512).ok())
        .unwrap_or_default();
    if claim.is_empty() && destination.join(MANIFEST).is_file() {
        let lock = lock_project(&destination)?;
        return Ok(ResumeLock::new(destination, lock));
    }
    let candidates = initial_recoveries(&destination)?;
    let owned = candidates
        .iter()
        .find(|(prepared, _)| reservation_claim(prepared).is_ok_and(|receipt| receipt == claim));
    if owned.is_none() && destination.join(MANIFEST).is_file() && load_project(&destination).is_ok()
    {
        let lock = lock_project(&destination)?;
        return Ok(ResumeLock::new(destination, lock));
    }
    let recovery = match (owned, candidates.as_slice()) {
        (Some((prepared, _)), _) | (None, [(prepared, _)]) => prepared,
        (None, []) => {
            let path = project_path(requested)?;
            load_project(&path)?;
            let lock = lock_project(&path)?;
            return Ok(ResumeLock::new(path, lock));
        }
        _ => return Err(recovery_choices(&destination, &candidates)),
    };
    let stage_lock = lock_project(recovery)?;
    let stage = parent_dir(recovery);
    let proof = stage.join("ready.sha256");
    let expected = read_text_bounded(&proof, 64)?;
    if directory_sha256(recovery)? != expected {
        bail!("prepared project changed during recovery");
    }
    if owned.is_some() {
        let dest_lock = lock_project(&destination)?;
        if read_text_bounded(&lock_path, 512)? == claim
            && matches_partial(recovery, &destination, true)?
        {
            match finish_initial_copy(recovery, &destination, &dest_lock) {
                Err(error) => eprintln!(
                    "could not complete the reserved destination {}: {error}",
                    destination.display()
                ),
                Ok(()) => {
                    // Only remove our verified snapshot. Extra files in the surrounding
                    // staging directory survive the non-recursive final rmdir.
                    if directory_sha256(&destination)? == expected
                        && directory_sha256(recovery)? == expected
                    {
                        let cleanup =
                            fs::remove_dir_all(recovery).and_then(|_| fs::remove_file(proof));
                        if let Err(error) = cleanup {
                            eprintln!(
                                "could not clean the completed recovery snapshot {}: {error}",
                                recovery.display()
                            );
                        }
                        let _ = fs::remove_dir(stage);
                    }
                    return Ok(ResumeLock::new(destination, dest_lock));
                }
            }
        }
    }
    // No trustworthy claim, or a substituted/partial file: this verified sibling
    // is itself a complete project. Continue there and report its actual path.
    eprintln!("recovered_project = {}", recovery.display());
    Ok(ResumeLock {
        path: recovery.clone(),
        _lock: stage_lock,
        receipt: Some((proof, expected)),
    })
}

fn sync_tree(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_tree(&entry.path())?;
        } else {
            File::open(entry.path())?.sync_all()?;
        }
    }
    sync_directory(path)?;
    Ok(())
}

#[cfg(test)]
mod tests;
