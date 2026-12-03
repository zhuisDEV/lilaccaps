//! Reconcile a render interrupted after its verified output appeared.
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingRender {
    pub record: RenderRecord,
    pub verification_sha256: String,
    pub font: Option<String>,
    pub size: Option<u32>,
}

pub(super) fn save_durably(path: &Path, project: &Project) -> Result<()> {
    save_project(path, project)?;
    File::open(path.join(MANIFEST))?.sync_all()?;
    sync_directory(path)?;
    Ok(())
}

pub(super) fn load_for_update(path: &Path) -> Result<(Project, Option<PendingRender>)> {
    let mut project = load_project(path)?;
    let recovered = recover(path, &mut project)?;
    if recovered.is_some() {
        save_durably(path, &project)?;
    }
    Ok((project, recovered))
}

pub(super) fn recover(path: &Path, project: &mut Project) -> Result<Option<PendingRender>> {
    let Some(pending) = &project.pending_render else {
        return Ok(None);
    };
    let record = &pending.record;
    // Never follow an output symlink, adopt another file, or alter a partial copy.
    match fs::symlink_metadata(&record.output) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    if file_sha256(&record.output)? != record.sha256 {
        return Ok(None);
    }
    let number = record
        .verification
        .strip_prefix("render-")
        .and_then(|name| name.strip_suffix("/verification.json"))
        .filter(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .context("invalid pending render verification path")?;
    let dir = path.join(format!("render-{number}"));
    if !fs::symlink_metadata(&dir)?.is_dir() {
        bail!("pending render verification directory must be a real directory");
    }
    let evidence = dir.join("verification.json");
    regular_file(&evidence)?;
    if file_sha256(&evidence)? != pending.verification_sha256 {
        bail!(
            "pending render verification report changed; restore it before recovering the published video"
        );
    }
    let pending = project
        .pending_render
        .take()
        .expect("checked pending render");
    project.renders.push(pending.record.clone());
    Ok(Some(pending))
}
