//! Two public paths cannot be replaced in a single rename. Detach the old review
//! first, install the SRT, then expose its matching report. A private journal
//! and staged files let the next invocation finish any interrupted rename.
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::runtime::{
    ScopedTempPath, atomic_write, file_sha256, is_appledouble, parent_dir,
    preserve_destination_permissions, sync_directory,
};

const PREFIX: &str = ".lilac-tx-";
const LOCK_MARKER: &[u8] = b"lilaccaps translation publication v1\n";
const RECORD: &str = "publication.json";
const SRT: &str = "next.srt";
const REPORT: &str = "next.review";
const OLD_REPORT: &str = "previous.review";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Pair {
    srt: Option<String>,
    report: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    output_name: String,
    request_sha256: String,
    issues: usize,
    before: Pair,
    srt_sha256: String,
    report_sha256: String,
}

pub(super) struct Publication<'a> {
    output: &'a Path,
    report: &'a Path,
    state: PathBuf,
    lock: File,
}

impl Drop for Publication<'_> {
    fn drop(&mut self) {
        // Another thread can fork while we hold the lock. Closing our file
        // alone can leave the lock held by the child until it execs or exits.
        let _ = self.lock.unlock();
    }
}

impl<'a> Publication<'a> {
    pub fn open(input: &Path, output: &'a Path, report: &'a Path) -> Result<Self> {
        let name = output
            .file_name()
            .and_then(|name| name.to_str())
            .context("translation output needs a UTF-8 filename")?;
        // A second translation must never use another pair's report or journal as its SRT.
        let parent = parent_dir(output).canonicalize()?;
        ensure!(
            !name.to_ascii_lowercase().ends_with(".review.json")
                && !name.to_ascii_lowercase().starts_with(PREFIX)
                && !parent.components().any(|part| part
                    .as_os_str()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with(PREFIX)),
            "translation output uses a reserved publication path"
        );
        let state = parent.join(format!("{PREFIX}{name}"));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&state) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        private_directory(&state)?;
        ensure!(
            !input.canonicalize()?.starts_with(state.canonicalize()?),
            "translation input is inside its publication directory"
        );

        let lock_path = state.join("lock");
        if !lock_path.try_exists()? {
            for entry in fs::read_dir(&state)? {
                let entry = entry?;
                ensure!(
                    entry.file_name() == "lock" || is_appledouble(&entry.path())?,
                    "unrecognised translation publication directory"
                );
            }
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let mut lock = options.open(&lock_path)?;
        let meta = lock.metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= LOCK_MARKER.len() as u64,
            "invalid translation lock"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                meta.nlink() == 1 && meta.uid() == fs::metadata(&state)?.uid(),
                "translation lock has an unexpected owner or alias"
            );
        }
        lock.try_lock()
            .context("another translation is using this output")?;
        let mut marker = Vec::new();
        lock.read_to_end(&mut marker)?;
        if marker != LOCK_MARKER {
            // A crash can interrupt first-time initialisation. Only complete our own
            // marker prefix, in a directory that contains nothing except the lock.
            ensure!(
                LOCK_MARKER.starts_with(&marker),
                "unrecognised translation publication lock"
            );
            for entry in fs::read_dir(&state)? {
                let entry = entry?;
                ensure!(
                    entry.file_name() == "lock" || is_appledouble(&entry.path())?,
                    "unrecognised translation publication directory"
                );
            }
            lock.write_all(&LOCK_MARKER[marker.len()..])?;
            lock.sync_all()?;
        }
        sync_directory(&state)?;
        sync_directory(&parent)?;
        Ok(Self {
            output,
            report,
            state,
            lock,
        })
    }

    pub fn current_pair(&self) -> Result<Pair> {
        Ok(Pair {
            srt: digest(self.output)?,
            report: digest(self.report)?,
        })
    }

    pub fn staging(&self) -> Result<ScopedTempPath> {
        ScopedTempPath::directory(&self.state, "stage")
    }

    pub fn srt_path(stage: &ScopedTempPath) -> PathBuf {
        stage.path().join(SRT)
    }

    pub fn prepare(
        &self,
        stage: ScopedTempPath,
        request_sha256: &str,
        before: Pair,
        srt_sha256: String,
        report: &[u8],
        issues: usize,
    ) -> Result<()> {
        ensure!(
            self.current_pair()? == before,
            "translation destinations changed during processing; existing edits were preserved"
        );
        let next_srt = Self::srt_path(&stage);
        let next_report = stage.path().join(REPORT);
        atomic_write(&next_report, report)?;
        preserve_destination_permissions(&next_srt, self.output)?;
        preserve_destination_permissions(&next_report, self.report)?;
        let record = Record {
            version: 1,
            output_name: self
                .output
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            request_sha256: request_sha256.to_owned(),
            issues,
            before,
            srt_sha256,
            report_sha256: file_sha256(&next_report)?,
        };
        let journal = stage.path().join(RECORD);
        atomic_write(&journal, serde_json::to_vec(&record)?)?;
        for path in [next_srt, next_report, journal] {
            File::open(path)?.sync_all()?;
        }
        sync_directory(stage.path())?;
        stage.persist(&self.state.join("pending"))?;
        sync_directory(&self.state)?;
        Ok(())
    }

    pub fn recover(&self) -> Result<Option<(String, usize)>> {
        let pending = self.state.join("pending");
        match fs::symlink_metadata(&pending) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => {
                other?;
            }
        }
        private_directory(&pending)?;
        let entries: Vec<_> = fs::read_dir(&pending)?.collect::<std::io::Result<_>>()?;
        if entries.is_empty() {
            // A prior run finished publication and removed the journal before exiting.
            fs::remove_dir(&pending)?;
            sync_directory(&self.state)?;
            return Ok(None);
        }
        for entry in entries {
            ensure!(
                matches!(
                    entry.file_name().to_str(),
                    Some(RECORD | SRT | REPORT | OLD_REPORT)
                ) || is_appledouble(&entry.path())?,
                "unexpected file in translation recovery directory"
            );
        }
        let journal = pending.join(RECORD);
        let meta = fs::symlink_metadata(&journal)?;
        ensure!(
            meta.is_file() && meta.len() <= 8192,
            "invalid translation publication journal"
        );
        let record: Record = serde_json::from_slice(&fs::read(&journal)?)?;
        ensure!(
            record.version == 1
                && Some(std::ffi::OsStr::new(&record.output_name)) == self.output.file_name(),
            "translation publication journal belongs to a different output"
        );
        let live = self.current_pair()?;
        let srt = pending.join(SRT);
        let report = pending.join(REPORT);
        let backup = pending.join(OLD_REPORT);
        let next_srt = digest(&srt)?;
        let next_report = digest(&report)?;
        let old_report = digest(&backup)?;

        // A missing staged file means its atomic rename already succeeded. Check
        // every participating file before touching anything, including on resume.
        let new_srt = Some(&record.srt_sha256);
        let new_report = Some(&record.report_sha256);
        let staged_files_intact = next_srt.as_ref().is_none_or(|hash| Some(hash) == new_srt)
            && next_report
                .as_ref()
                .is_none_or(|hash| Some(hash) == new_report);
        let expected = match (next_srt.is_some(), next_report.is_some()) {
            (true, true) => {
                // Before the first rename, or just after detaching the old report.
                live.srt == record.before.srt
                    && ((old_report.is_none() && live.report == record.before.report)
                        || (old_report == record.before.report && live.report.is_none()))
            }
            (false, true) => {
                live.srt.as_ref() == new_srt
                    && live.report.is_none()
                    && old_report == record.before.report
            }
            (false, false) => {
                live.srt.as_ref() == new_srt
                    && live.report.as_ref() == new_report
                    && (old_report.is_none() || old_report == record.before.report)
            }
            (true, false) => false,
        };
        ensure!(
            staged_files_intact && expected,
            "translation publication conflicts with edits; existing files and recovery data were preserved at {}",
            pending.display()
        );

        if next_srt.is_some() {
            if live.report.is_some() {
                fs::rename(self.report, &backup)?;
            }
            // Persist the detached legacy report before exposing replacement captions,
            // including on recovery after a prior process died just after the rename.
            sync_directory(&pending)?;
            sync_directory(parent_dir(self.output))?;
            if let Err(error) = fs::rename(&srt, self.output) {
                // An ordinary commit error can leave the original pair available
                // while its prepared replacement waits for a subsequent retry.
                if backup.try_exists()?
                    && digest(self.report)?.is_none()
                    && digest(self.output)? == record.before.srt
                {
                    fs::rename(&backup, self.report).context(
                        "subtitle replacement failed and the original report could not be restored",
                    )?;
                    sync_directory(parent_dir(self.report))?;
                    sync_directory(&pending)?;
                }
                return Err(error).context("could not replace translated subtitles");
            }
        }
        if next_report.is_some() {
            // Captions must be durable before their review becomes visible.
            sync_directory(parent_dir(self.output))?;
            sync_directory(&pending)?;
            fs::rename(&report, self.report)?;
        }
        sync_directory(parent_dir(self.output))?;
        sync_directory(&pending)?;
        if backup.exists() {
            fs::remove_file(backup)?;
        }
        sync_directory(&pending)?;
        fs::remove_file(journal)?;
        sync_directory(&pending)?;
        fs::remove_dir(pending)?;
        sync_directory(&self.state)?;
        Ok(Some((record.request_sha256, record.issues)))
    }
}

fn digest(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(
                    metadata.nlink() == 1,
                    "translation destination or staged asset has a hard-link alias: {}",
                    path.display()
                );
            }
            file_sha256(path).map(Some)
        }
        Ok(_) => bail!(
            "translation destination or staged asset must be a regular file: {}",
            path.display()
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn private_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir(),
        "invalid translation publication directory: {}",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no arguments or failure conditions.
        ensure!(
            metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0,
            "translation publication directory must be private and owned by the current user: {}",
            path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::sha256_bytes;

    fn prepare(publication: &Publication<'_>, request: &str) {
        let stage = publication.staging().unwrap();
        let srt = b"new captions";
        let hash = sha256_bytes(srt);
        let review = serde_json::json!({"output_sha256": hash});
        atomic_write(&Publication::srt_path(&stage), srt).unwrap();
        publication
            .prepare(
                stage,
                request,
                publication.current_pair().unwrap(),
                hash,
                review.to_string().as_bytes(),
                1,
            )
            .unwrap();
    }

    #[test]
    fn every_interrupted_rename_resumes_without_a_stale_report() {
        for existing in [false, true] {
            for step in 0..=4 {
                let fixture =
                    ScopedTempPath::directory(&std::env::temp_dir(), "translation-publish")
                        .unwrap();
                let input = fixture.path().join("input.srt");
                let output = fixture.path().join("output.srt");
                let report = fixture.path().join("output.srt.review.json");
                fs::write(&input, "source").unwrap();
                if existing {
                    fs::write(&output, "old captions").unwrap();
                    fs::write(&report, "legacy review with no hash").unwrap();
                }
                let publisher = Publication::open(&input, &output, &report).unwrap();
                prepare(&publisher, "request");
                let pending = publisher.state.join("pending");
                if step >= 1 && existing {
                    fs::rename(&report, pending.join(OLD_REPORT)).unwrap();
                }
                if step >= 2 {
                    fs::rename(pending.join(SRT), &output).unwrap();
                }
                if step >= 3 {
                    fs::rename(pending.join(REPORT), &report).unwrap();
                }
                if step == 4 && existing {
                    fs::remove_file(pending.join(OLD_REPORT)).unwrap();
                }
                drop(publisher);
                if step == 2 {
                    assert!(!report.exists());
                }
                let resumed = Publication::open(&input, &output, &report).unwrap();
                assert_eq!(resumed.recover().unwrap(), Some(("request".into(), 1)));
                assert_eq!(fs::read(&output).unwrap(), b"new captions");
                let report: serde_json::Value =
                    serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
                assert_eq!(report["output_sha256"], file_sha256(&output).unwrap());
                assert!(!pending.exists());
            }
        }
    }

    #[test]
    fn identical_request_recovers_via_translation_without_an_agent_call() {
        let fixture =
            ScopedTempPath::directory(&std::env::temp_dir(), "translation-resume").unwrap();
        let input = fixture.path().join("in.srt");
        let output = fixture.path().join("out.srt");
        let report = fixture.path().join("out.srt.review.json");
        let config_path = fixture.path().join("config.toml");
        fs::write(&input, "1\n00:00:00,000 --> 00:00:01,000\nHello\n").unwrap();
        let mut config = crate::config::default_config().unwrap();
        config.runtime.home = fixture.path().join("runtime");
        config.translate.command = fixture.path().join("no-such-agent").display().to_string();
        fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
        let config = crate::config::load_config(Some(config_path.clone()))
            .unwrap()
            .config;
        let targets = vec!["fr".into()];
        let request = super::super::request_hash(
            &input,
            &file_sha256(&input).unwrap(),
            &targets,
            true,
            &config.translate,
        )
        .unwrap();
        let publication = Publication::open(&input, &output, &report).unwrap();
        prepare(&publication, &request);
        drop(publication);
        let result =
            super::super::run(input, Some(config_path), Some(output), targets, Some(true)).unwrap();
        assert_eq!(result.status, "recovered");
        assert_eq!(result.review_issues, 1);
    }

    #[test]
    fn concurrent_publishers_and_conflicting_manual_edits_are_preserved() {
        let fixture =
            ScopedTempPath::directory(&std::env::temp_dir(), "translation-conflict").unwrap();
        let input = fixture.path().join("input.srt");
        let output = fixture.path().join("output.srt");
        let report = fixture.path().join("output.srt.review.json");
        fs::write(&input, "source").unwrap();
        fs::write(&output, "old captions").unwrap();
        fs::write(&report, "legacy review").unwrap();
        let publisher = Publication::open(&input, &output, &report).unwrap();
        assert!(Publication::open(&input, &output, &report).is_err());
        let inherited_handle = publisher.lock.try_clone().unwrap();
        prepare(&publisher, "request");
        let pending = publisher.state.join("pending");
        fs::rename(&report, pending.join(OLD_REPORT)).unwrap();
        fs::write(&output, "manually edited captions").unwrap();
        drop(publisher);
        let next = Publication::open(&input, &output, &report).unwrap();
        drop(inherited_handle);
        assert!(
            next.recover()
                .unwrap_err()
                .to_string()
                .contains("conflicts with edits")
        );
        assert_eq!(
            fs::read_to_string(&output).unwrap(),
            "manually edited captions"
        );
        assert_eq!(
            fs::read_to_string(pending.join(OLD_REPORT)).unwrap(),
            "legacy review"
        );
        assert!(!report.exists());
    }
}
