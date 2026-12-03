//! Bind each revision to its text context and the settings used to review it.
//! Offline status can recompute that binding without running a project-selected program.
use super::*;
use crate::config::{CaptionBatchConfig, TranscribeCleanupConfig, TranslateConfig};
use crate::runtime::sha256_bytes;
use serde_json::{Value, json};

pub(super) fn read_context(path: Option<PathBuf>) -> Result<String> {
    path.map(|file| read_text_bounded(&file, 64 * 1024))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(super) fn combine(shared: &str, specific: &str) -> Result<String> {
    let context = if shared.is_empty() {
        specific.to_owned()
    } else if specific.is_empty() {
        shared.to_owned()
    } else {
        format!("Shared terminology and context:\n{shared}\n\nStage-specific context:\n{specific}")
    };
    if context.chars().count() > caption_agent::MAX_CONTEXT_CHARACTERS {
        bail!("combined stage context is too long; use at most 32,000 characters");
    }
    Ok(context)
}

pub(super) fn same_evidence(before: &ReviewReport, after: &ReviewReport) -> Result<bool> {
    let evidence = |report: &ReviewReport| -> Result<Value> {
        let mut value = serde_json::to_value(report)?;
        value
            .as_object_mut()
            .expect("serialised review report")
            .remove("metrics");
        Ok(value)
    };
    Ok(evidence(before)? == evidence(after)?)
}

pub(super) struct StageSettings {
    pub context: String,
    language: Option<String>,
    config: Value,
    legacy_version: bool,
}

impl StageSettings {
    pub fn source(project: &Project, config: &Config) -> Result<Self> {
        Ok(Self {
            context: combine(&project.context, &project.source_context)?,
            language: None,
            config: serde_json::to_value(&config.transcribe.cleanup)?,
            legacy_version: project.format_version == 1,
        })
    }

    pub fn target(project: &Project, config: &Config) -> Result<Self> {
        Ok(Self {
            context: combine(&project.context, &project.translation_context)?,
            language: project.target_language.clone(),
            config: serde_json::to_value(&config.translate)?,
            legacy_version: project.format_version == 1,
        })
    }

    pub fn digest(&self, authority: &str) -> Result<String> {
        // Bind both the requested project settings and the local authority
        // actually used. These values are evidence, never execution inputs.
        Ok(sha256_bytes(&serde_json::to_vec(&json!({
            "workflow_review_version": caption_agent::PROMPT_VERSION,
            "config": self.config,
            "authority": authority,
            "context": self.context,
            "target_language": self.language,
        }))?))
    }

    pub fn stale(&self, stage: Option<&Stage>) -> Result<bool> {
        let Some(stage) = stage else { return Ok(false) };
        let Some(saved) = &stage.settings_sha256 else {
            return Ok(false);
        };
        let digest = match &stage.authority_sha256 {
            Some(executed) => self.digest(executed)?,
            // Development v1 projects hashed the full snapshotted config with
            // prompt version 2. Interpret that historical receipt as written.
            None if self.legacy_version => sha256_bytes(&serde_json::to_vec(&json!({
                "workflow_review_version": 2,
                "config": self.config,
                "context": self.context,
                "target_language": self.language
            }))?),
            None => return Ok(true),
        };
        Ok(saved != &digest)
    }
}

type Execution<'a> = (&'a Path, &'a str, Option<&'a Path>, &'a CaptionBatchConfig);
pub(super) fn authority(settings: Option<Execution<'_>>) -> Result<String> {
    let value = settings.map(|(runtime, command, profile, batch)| {
        let home = profile
            .map(Path::to_owned)
            .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from));
        json!({"runtime_home":runtime,"command":command,"codex_home":home,"batch":batch})
    });
    Ok(sha256_bytes(&serde_json::to_vec(&value)?))
}

pub(super) fn trusted_source(
    config: &Config,
    local: &LoadedConfig,
    explicit: bool,
) -> Result<TranscribeCleanupConfig> {
    let project = &config.transcribe.cleanup;
    let trusted = &local.config.transcribe.cleanup;
    require_matching_setting(
        explicit,
        project.command == trusted.command,
        "transcribe.cleanup.command",
    )?;
    require_matching_setting(
        explicit,
        project.codex_home == trusted.codex_home,
        "transcribe.cleanup.codex_home",
    )?;
    require_matching_setting(
        explicit,
        project.batch == trusted.batch,
        "transcribe.cleanup.batch",
    )?;
    Ok(TranscribeCleanupConfig {
        command: trusted.command.clone(),
        codex_home: trusted.codex_home.clone(),
        batch: trusted.batch.clone(),
        ..project.clone()
    })
}

pub(super) fn trusted_target(
    config: &Config,
    local: &LoadedConfig,
    explicit: bool,
) -> Result<TranslateConfig> {
    let project = &config.translate;
    let trusted = &local.config.translate;
    require_matching_setting(
        explicit,
        project.command == trusted.command,
        "translate.command",
    )?;
    require_matching_setting(
        explicit,
        project.codex_home == trusted.codex_home,
        "translate.codex_home",
    )?;
    require_matching_setting(explicit, project.batch == trusted.batch, "translate.batch")?;
    Ok(TranslateConfig {
        command: trusted.command.clone(),
        codex_home: trusted.codex_home.clone(),
        batch: trusted.batch.clone(),
        ..project.clone()
    })
}
