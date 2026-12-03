//! Durable caption projects. Agent output is a reviewable draft; rendering is an
//! explicit operation bound to the exact captions and assets that were accepted.
mod initialisation;
mod publication;
mod review_settings;
use review_settings::{StageSettings, authority, read_context};

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::caption_agent::{self, ReviewContext, ReviewIssue, ReviewReport, ReviewedCaptions};
use crate::cli::{WorkflowProjectArgs, WorkflowRenderArgs, WorkflowStartArgs};
use crate::config::{
    Config, LoadedConfig, TranscribeCueConfig, load_config, validate_transcribe_config,
};
use crate::pipelines::{burnin, transcribe};
use crate::render::burn_in_subtitles_with_watermark;
use crate::runtime::{
    ScopedTempPath, atomic_write, copy_verified_video, ensure_parent_dir, file_sha256,
    finish_sha256, parent_dir, publish_new_file, sync_directory,
};
use crate::subtitles::{SrtCue, parse_srt_file, write_srt_file};
use crate::verification::{probe_video, verify_rendered_video};
use crate::watermark_presets;

const FORMAT_VERSION: u32 = 3;
const MANIFEST: &str = "project.json";
const CONFIG: &str = "config.toml";
const RAW: &str = "raw.srt";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    format_version: u32,
    created_with: String,
    media: PathBuf,
    media_sha256: String,
    duration_seconds: f64,
    target_language: Option<String>,
    context: String,
    #[serde(default)]
    source_context: String,
    #[serde(default)]
    translation_context: String,
    #[serde(default)]
    source_pre_reviewed: bool,
    watermark: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    raw_source: Option<RawSource>,
    raw_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_raw_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    raw_review_issues: Vec<ReviewIssue>,
    #[serde(default, skip_serializing_if = "transcribe::CoverageGaps::is_empty")]
    raw_coverage_gaps: transcribe::CoverageGaps,
    source: Option<Stage>,
    target: Option<Stage>,
    acceptance: Option<Acceptance>,
    renders: Vec<RenderRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_render: Option<publication::PendingRender>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawSource {
    Imported,
    Transcription,
    NoSpeech,
    CoverageReviewRequired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    directory: String,
    input_sha256: String,
    generated_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_report_sha256: Option<String>,
    report_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authority_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewFingerprint {
    source_sha256: String,
    selected_sha256: String,
    source_report_sha256: String,
    target_report_sha256: Option<String>,
    watermark_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    qa_policy_sha256: Option<String>,
}

impl ReviewFingerprint {
    fn matches_current(&self, current: &Self) -> bool {
        // Previously accepted revisions did not always bind cue policy. They
        // still have to pass current issue, caption and asset checks.
        let mut expected = self.clone();
        if expected.qa_policy_sha256.is_none() {
            expected
                .qa_policy_sha256
                .clone_from(&current.qa_policy_sha256);
        }
        expected == *current
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Acceptance {
    reviewed_at_unix_seconds: u64,
    note: String,
    issues_acknowledged: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issues_sha256: Option<String>,
    manually_edited_source: bool,
    manually_edited_selected: bool,
    fingerprint: ReviewFingerprint,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RenderRecord {
    output: PathBuf,
    sha256: String,
    verification: String,
    fingerprint: ReviewFingerprint,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkflowStatus {
    #[serde(skip)]
    fingerprint: Option<ReviewFingerprint>,
    pub project: PathBuf,
    pub state: String,
    pub media: PathBuf,
    pub raw_subtitles: Option<PathBuf>,
    pub source_subtitles: Option<PathBuf>,
    pub selected_subtitles: Option<PathBuf>,
    pub review_file: PathBuf,
    pub issues: Vec<WorkflowIssue>,
    #[serde(skip_serializing_if = "transcribe::CoverageGaps::is_empty")]
    pub(crate) coverage_gaps: transcribe::CoverageGaps,
    pub manually_edited_source: bool,
    pub manually_edited_selected: bool,
    pub next_action: String,
    pub last_output: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkflowIssue {
    pub stage: String,
    pub cue_id: usize,
    pub kind: String,
    pub message: String,
}

pub fn start(args: WorkflowStartArgs) -> Result<WorkflowStatus> {
    let media = fs::canonicalize(&args.video)
        .with_context(|| format!("cannot open video {}", args.video.display()))?;
    let metadata = probe_video(&media)?;
    let local = load_config(args.config_path.clone())?;
    let mut config = local.config.clone();
    transcribe::apply_transcribe_overrides(&mut config.transcribe, args.engine, args.model, None)?;
    if let Some(language) = args.lang {
        config.transcribe.language = language;
    }
    // The project retains the raw ASR output before its mandatory agent pass.
    config.transcribe.cleanup.enabled = false;
    let target_language = args.to.map(|value| value.trim().to_owned());
    if target_language.as_ref().is_some_and(String::is_empty) {
        bail!("target language must not be empty");
    }
    let context = read_context(args.context_file)?;
    let source_context = read_context(args.source_context_file)?;
    let translation_context = read_context(args.translation_context_file)?;
    review_settings::combine(&context, &source_context)?;
    review_settings::combine(&context, &translation_context)?;
    if !args.subs_reviewed {
        crate::translate::validate_agent_config(
            &config.transcribe.cleanup.command,
            &config.transcribe.cleanup.model,
            &config.transcribe.cleanup.reasoning_effort,
            "transcribe.cleanup",
        )?;
        caption_agent::validate_batch_config(&config.transcribe.cleanup.batch)?;
    }
    if target_language.is_some() {
        crate::translate::validate_config(&config.translate)?;
        caption_agent::validate_batch_config(&config.translate.batch)?;
    }
    let imported = match args.subs {
        Some(path) => {
            let cues = parse_srt_file(&path)?;
            check_cues(
                &cues,
                metadata.duration_seconds,
                &config.transcribe.cues,
                "source",
            )?;
            Some(cues)
        }
        None => None,
    };
    // A new transcription can produce an offline zero-cue outcome or important
    // raw QA evidence. Only preflight before project creation for known text.
    if imported.is_some() {
        if !args.subs_reviewed {
            crate::translate::preflight_agent(
                &config.transcribe.cleanup.command,
                config.transcribe.cleanup.codex_home.as_deref(),
                "transcribe.cleanup",
            )?;
        }
        if target_language.is_some() {
            crate::translate::preflight_agent(
                &config.translate.command,
                config.translate.codex_home.as_deref(),
                "translate",
            )?;
        }
    }
    let watermark = args
        .watermark
        .as_ref()
        .map(|name| watermark_presets::load(&config.runtime.home, name))
        .transpose()?;
    let path = args.project.unwrap_or_else(|| {
        media.with_file_name(format!(
            "{}.lilaccaps",
            media
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("video")
        ))
    });
    ensure_parent_dir(&path)?;
    let _lock = initialisation::initialise(&path, |path| {
        let mut project = Project {
            format_version: FORMAT_VERSION,
            created_with: env!("CARGO_PKG_VERSION").to_owned(),
            media_sha256: file_sha256(&media)?,
            media,
            duration_seconds: metadata.duration_seconds,
            target_language,
            context,
            source_context,
            translation_context,
            source_pre_reviewed: args.subs_reviewed,
            watermark: args.watermark,
            raw_source: Some(if imported.is_some() {
                RawSource::Imported
            } else {
                RawSource::Transcription
            }),
            raw_sha256: None,
            pending_raw_sha256: None,
            raw_review_issues: Vec::new(),
            raw_coverage_gaps: Default::default(),
            source: None,
            target: None,
            acceptance: None,
            renders: Vec::new(),
            pending_render: None,
        };
        if let Some(preset) = watermark {
            watermark_presets::snapshot(&preset, &path.join("watermark"))?;
        }
        atomic_write(&path.join(CONFIG), toml::to_string_pretty(&config)?)?;
        if let Some(cues) = imported {
            write_srt_file(&path.join(RAW), &cues)?;
            project.raw_sha256 = Some(file_sha256(&path.join(RAW))?);
        }
        save_project(path, &project)
    })?;
    let path = fs::canonicalize(path)?;
    let options = WorkflowProjectArgs {
        project: path.clone(),
        config_path: args.config_path,
        subs: None,
        subs_reviewed: false,
        transcribe: false,
        review_source: false,
        retranslate: false,
    };
    resume_project(&path, &options, &local).with_context(|| {
        format!(
            "project retained at {}; use `lilaccaps workflow resume` with this path to continue",
            path.display()
        )
    })
}

pub fn resume(args: WorkflowProjectArgs) -> Result<WorkflowStatus> {
    let locked = initialisation::lock_for_resume(&args.project)?;
    let local = local_execution_config(&locked.path, args.config_path.as_deref())?;
    let status = resume_project(&locked.path, &args, &local)
        .with_context(|| format!("could not resume project {}", locked.path.display()))?;
    locked.finish();
    Ok(status)
}

fn resume_project(
    path: &Path,
    args: &WorkflowProjectArgs,
    local: &LoadedConfig,
) -> Result<WorkflowStatus> {
    let (mut project, _) = publication::load_for_update(path)?;
    if args.retranslate && project.target_language.is_none() {
        bail!("this project has no target language to translate");
    }
    verify_media(&project)?;
    let config = project_config(path)?;
    let explicit_config = args.config_path.is_some();
    let raw_path = path.join(RAW);
    let legacy_input_missing =
        project.raw_source.is_none() && project.raw_sha256.is_none() && !raw_path.try_exists()?;
    let empty_checkpoint = matches!(
        project.raw_source,
        Some(RawSource::NoSpeech | RawSource::CoverageReviewRequired)
    );
    if args.subs.is_some() || args.transcribe {
        if !legacy_input_missing && !empty_checkpoint {
            bail!(
                "--subs and --transcribe require a zero-cue ASR result or a legacy project whose raw input is unknown and missing"
            );
        }
        let raw_exists = fs::symlink_metadata(&raw_path).is_ok();
        if empty_checkpoint && raw_exists {
            regular_file(&raw_path)?;
            // An interrupted explicit import may already have written the SRT.
            // Adopting it requires the user to select that exact file.
            let selected = args.subs.as_ref().map(fs::canonicalize).transpose()?;
            if selected.as_ref() != Some(&fs::canonicalize(&raw_path)?) {
                bail!(
                    "an uncheckpointed raw.srt exists; inspect it and explicitly select it with --subs or move it aside before retrying"
                );
            }
        }
        if let Some(subs) = &args.subs {
            let cues = parse_srt_file(subs)?;
            check_cues(
                &cues,
                project.duration_seconds,
                &config.transcribe.cues,
                "raw",
            )?;
            if !raw_exists {
                write_srt_file(&raw_path, &cues)?;
            }
            project.raw_sha256 = Some(file_sha256(&raw_path)?);
            project.raw_source = Some(RawSource::Imported);
            project.source_pre_reviewed = args.subs_reviewed;
            project
                .raw_coverage_gaps
                .reanchor(&mut project.raw_review_issues, &cues);
        } else {
            project.raw_source = Some(RawSource::Transcription);
            project.source_pre_reviewed = false;
            project.raw_review_issues.clear();
            project.raw_coverage_gaps = Default::default();
        }
        project.format_version = FORMAT_VERSION;
        project.pending_raw_sha256 = None;
        // A failed explicit retry must leave the prior zero-cue evidence available.
        if args.subs.is_some() || !empty_checkpoint {
            save_project(path, &project)?;
        }
    } else if empty_checkpoint {
        let status = status_for(path, &project)?;
        write_review(path, &project, &status)?;
        return Ok(status);
    } else if legacy_input_missing {
        bail!("{LEGACY_INPUT_RECOVERY}");
    }
    if project.raw_sha256.is_none() {
        if !raw_path.try_exists()? {
            if project.raw_source != Some(RawSource::Transcription) {
                bail!("the imported raw.srt checkpoint is missing; restore the imported captions");
            }
            require_trusted_runtime(&config, local, explicit_config)?;
            let mut asr = local.clone();
            asr.config.transcribe = config.transcribe.clone();
            // Project model IDs are validated below. A custom writable model path
            // must come from this invocation's trusted local settings.
            if asr.config.transcribe.model.path.is_some() {
                require_matching_setting(
                    explicit_config,
                    asr.config.transcribe.model.path == local.config.transcribe.model.path,
                    "transcribe.model.path",
                )?;
                asr.config
                    .transcribe
                    .model
                    .path
                    .clone_from(&local.config.transcribe.model.path);
            }
            asr.config.transcribe.cleanup = local.config.transcribe.cleanup.clone();
            asr.config.transcribe.cleanup.enabled = false;
            validate_transcribe_config(&asr.config.transcribe)?;
            crate::media::ensure_ffmpeg_available()?;
            eprintln!("workflow_stage = transcribe");
            // Checkpoint confidence before making raw.srt visible. After an interruption
            // either ASR restarts, or its captions and confidence evidence are both available.
            let staging = ScopedTempPath::directory(path, "raw-transcription")?;
            let staged = staging.path().join(RAW);
            let output = match transcribe::run_configured(
                project.media.clone(),
                &asr,
                Some(staged.clone()),
                None,
                true,
            ) {
                Ok(output) => output,
                Err(error)
                    if error.is::<transcribe::NoSpeech>()
                        || error.is::<transcribe::CoverageGaps>() =>
                {
                    if let Some(gaps) = error.downcast_ref::<transcribe::CoverageGaps>() {
                        project.raw_source = Some(RawSource::CoverageReviewRequired);
                        project.raw_coverage_gaps = gaps.clone();
                    } else {
                        project.raw_source = Some(RawSource::NoSpeech);
                    }
                    project.raw_review_issues.clear();
                    project.pending_raw_sha256 = None;
                    save_project(path, &project)?;
                    let status = status_for(path, &project)?;
                    write_review(path, &project, &status)?;
                    return Ok(status);
                }
                Err(error) => return Err(error),
            };
            if !staged.try_exists()? {
                bail!("transcription produced no caption cues; the source review cannot start");
            }
            project.raw_review_issues = output.review_issues;
            project.raw_coverage_gaps = output.coverage_gaps;
            project.pending_raw_sha256 = Some(file_sha256(&staged)?);
            save_project(path, &project)?;
            fs::rename(staged, &raw_path)?;
            sync_directory(path)?;
        }
        regular_file(&raw_path)?;
        let digest = file_sha256(&raw_path)?;
        if project
            .pending_raw_sha256
            .as_ref()
            .is_some_and(|expected| expected != &digest)
            || (project.format_version >= 3 && project.pending_raw_sha256.is_none())
        {
            bail!(
                "uncheckpointed raw.srt differs from the completed transcription; move it aside and resume to transcribe again"
            );
        }
        check_cues(
            &parse_srt_file(&path.join(RAW))?,
            project.duration_seconds,
            &config.transcribe.cues,
            "raw",
        )?;
        project.raw_sha256 = Some(digest);
        project.pending_raw_sha256 = None;
        save_project(path, &project)?;
    }
    verify_raw(path, &project)?;
    let source_settings = StageSettings::source(&project, &config)?;
    if project.source.is_none()
        || args.review_source
        || source_settings.stale(project.source.as_ref())?
    {
        eprintln!("workflow_stage = review_source");
        let input = if let Some(stage) = &project.source {
            captions_path(path, stage, "source")?
        } else {
            path.join(RAW)
        };
        let (cues, input_hash) = reviewed_input(&input)?;
        check_cues(
            &cues,
            project.duration_seconds,
            &config.transcribe.cues,
            "source",
        )?;
        let raw = parse_srt_file(&path.join(RAW))?;
        let mut prior = project.raw_review_issues.clone();
        let mut context = ReviewContext::new(&source_settings.context, &raw);
        let previous = project
            .source
            .as_ref()
            .map(|stage| stage_report(path, stage, "source"))
            .transpose()?;
        if let Some(report) = &previous {
            prior.extend(report.persistent_issues().cloned());
            context.include_original_wording(report);
        }
        if let (Some(stage), Some(target)) = (&project.source, &mut project.target) {
            // Preserve the source-review binding of older target revisions.
            target
                .source_report_sha256
                .get_or_insert_with(|| stage.report_sha256.clone());
        }
        project.raw_coverage_gaps.reanchor(&mut prior, &cues);
        context.prior_issues = &prior;
        let (reviewed, execution) = if project.source_pre_reviewed && !args.review_source {
            let mut report = caption_agent::provided_reviewed_source();
            report.issues = prior;
            (ReviewedCaptions { cues, report }, authority(None)?)
        } else {
            let runtime = require_trusted_runtime(&config, local, explicit_config)?;
            let mut cleanup = review_settings::trusted_source(&config, local, explicit_config)?;
            let execution = authority(Some((
                runtime,
                &cleanup.command,
                cleanup.codex_home.as_deref(),
                &cleanup.batch,
            )))?;
            if args.review_source {
                cleanup.batch.checkpoint = false;
            }
            let reviewed = caption_agent::review_transcript(runtime, &cleanup, &cues, context)?;
            project.source_pre_reviewed = false;
            (reviewed, execution)
        };
        check_cues(
            &reviewed.cues,
            project.duration_seconds,
            &config.transcribe.cues,
            "source",
        )?;
        let same_evidence = previous
            .as_ref()
            .map(|before| review_settings::same_evidence(before, &reviewed.report))
            .transpose()?
            .unwrap_or(false);
        let next = save_stage(
            path,
            "source",
            &input_hash,
            reviewed,
            &source_settings,
            execution,
        )?;
        if same_evidence
            && let (Some(previous), Some(target)) = (&project.source, &mut project.target)
            && target.source_report_sha256.as_ref() == Some(&previous.report_sha256)
        {
            // Preserve the existing translation (including manual edits) when
            // only request timings/cache metrics differ. Its source SRT hash
            // must still match separately before the target can be reused.
            target.source_report_sha256 = Some(next.report_sha256.clone());
        }
        project.source = Some(next);
        project.acceptance = None;
        save_project(path, &project)?;
    }
    let source_stage = project.source.as_ref().expect("source checkpoint");
    let source_path = captions_path(path, source_stage, "source")?;
    let (source_cues, source_hash) = reviewed_input(&source_path)?;
    check_cues(
        &source_cues,
        project.duration_seconds,
        &config.transcribe.cues,
        "source",
    )?;
    let target_settings = StageSettings::target(&project, &config)?;
    if let Some(language) = &project.target_language
        && (args.retranslate
            || target_settings.stale(project.target.as_ref())?
            || project
                .target
                .as_ref()
                .is_none_or(|stage| !target_is_current(stage, source_stage, &source_hash)))
    {
        eprintln!("workflow_stage = translate_and_review");
        let runtime = require_trusted_runtime(&config, local, explicit_config)?;
        let mut translate = review_settings::trusted_target(&config, local, explicit_config)?;
        let execution = authority(Some((
            runtime,
            &translate.command,
            translate.codex_home.as_deref(),
            &translate.batch,
        )))?;
        if args.retranslate {
            translate.batch.checkpoint = false;
        }
        let raw = parse_srt_file(&path.join(RAW))?;
        let source_report = stage_report(path, source_stage, "source")?;
        let previous = project
            .target
            .as_ref()
            .map(|target| stage_report(path, target, "target"))
            .transpose()?;
        let mut context = ReviewContext::new(&target_settings.context, &raw);
        context.include_original_wording(&source_report);
        let mut prior = Vec::new();
        if let Some(report) = &previous {
            context.include_original_wording(report);
            prior.extend(report.persistent_issues().cloned());
        }
        context.prior_issues = &prior;
        let mut source_issues: Vec<_> = source_report.persistent_issues().cloned().collect();
        source_issues.extend(context.source_fact_issues(&source_cues));
        project
            .raw_coverage_gaps
            .reanchor(&mut source_issues, &source_cues);
        context.source_issues = &source_issues;
        let reviewed =
            caption_agent::translate_cues(runtime, &translate, language, &source_cues, context)?;
        ensure_alignment(&source_cues, &reviewed.cues)?;
        check_cues(
            &reviewed.cues,
            project.duration_seconds,
            &config.transcribe.cues,
            "target",
        )?;
        // Every refresh gets a new directory. Older translations and user edits stay intact.
        let mut target = save_stage(
            path,
            "target",
            &source_hash,
            reviewed,
            &target_settings,
            execution,
        )?;
        target.source_report_sha256 = Some(source_stage.report_sha256.clone());
        project.target = Some(target);
        project.acceptance = None;
        save_project(path, &project)?;
    }
    let status = status_for(path, &project)?;
    write_review(path, &project, &status)?;
    Ok(status)
}

pub fn status(path: &Path) -> Result<WorkflowStatus> {
    let path = project_path(path)?;
    let mut project = load_project(&path)?;
    publication::recover(&path, &mut project)?;
    verify_media(&project)?;
    status_for(&path, &project)
}

pub fn accept(path: &Path, note: &str) -> Result<WorkflowStatus> {
    if note.trim().is_empty() {
        bail!("review note must describe what was checked");
    }
    let path = project_path(path)?;
    let _lock = lock_project(&path)?;
    let mut project = load_project(&path)?;
    verify_media(&project)?;
    let current = status_for(&path, &project)?;
    if !matches!(
        current.state.as_str(),
        "review_required" | "accepted" | "rendered"
    ) {
        bail!("workflow is {}; {}", current.state, current.next_action);
    }
    let fingerprint = current
        .fingerprint
        .context("review fingerprint is not ready")?;
    if self::fingerprint(&path, &project)? != fingerprint {
        bail!("captions or watermark changed during acceptance; review and accept them again");
    }
    project.acceptance = Some(Acceptance {
        reviewed_at_unix_seconds: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        note: note.trim().to_owned(),
        issues_acknowledged: current.issues.len(),
        issues_sha256: Some(issues_sha256(&current.issues)?),
        manually_edited_source: current.manually_edited_source,
        manually_edited_selected: current.manually_edited_selected,
        fingerprint,
    });
    save_project(&path, &project)?;
    let status = status_for(&path, &project)?;
    write_review(&path, &project, &status)?;
    Ok(status)
}

pub fn render(args: WorkflowRenderArgs) -> Result<WorkflowStatus> {
    let path = project_path(&args.project)?;
    let _lock = lock_project(&path)?;
    let (mut project, recovered) = publication::load_for_update(&path)?;
    verify_media(&project)?;
    let current = status_for(&path, &project)?;
    if !matches!(current.state.as_str(), "accepted" | "rendered") {
        bail!("workflow is {}; {}", current.state, current.next_action);
    }
    let expected = current
        .fingerprint
        .clone()
        .context("captions have not been accepted")?;
    if fingerprint(&path, &project)? != expected {
        bail!("captions or watermark changed after acceptance; review and accept them again");
    }
    let output = args.output.unwrap_or_else(|| path.join("final.mp4"));
    ensure_parent_dir(&output)?;
    let output = fs::canonicalize(parent_dir(&output))?.join(
        output
            .file_name()
            .context("output must name a video file")?,
    );
    if recovered.is_some_and(|pending| {
        pending.record.output == output
            && pending.record.fingerprint.matches_current(&expected)
            && pending.font == args.font
            && pending.size == args.size
    }) {
        write_review(&path, &project, &current)?;
        return Ok(current);
    }
    if fs::symlink_metadata(&output).is_ok() {
        bail!(
            "output already exists; choose a new --output path: {}",
            output.display()
        );
    }
    let selected = current.selected_subtitles.context("no selected captions")?;
    let config = project_config(&path)?;
    let local = local_execution_config(&path, args.config_path.as_deref())?;
    let runtime = require_trusted_runtime(&config, &local, args.config_path.is_some())?;
    let style = burnin::configured_style(&config, args.font.clone(), args.size);
    let preset = if project.watermark.is_some() {
        Some(watermark_presets::load_snapshot(&path.join("watermark"))?)
    } else {
        None
    };
    let temporary = ScopedTempPath::directory(parent_dir(&output), "workflow-render")?;
    let frozen_subs = temporary.path().join("captions.srt");
    fs::copy(&selected, &frozen_subs)?;
    if file_sha256(&frozen_subs)? != expected.selected_sha256 {
        bail!("captions changed while preparing the render; review and accept them again");
    }
    let preset = preset
        .as_ref()
        .map(|_| {
            let frozen = temporary.path().join("watermark");
            copy_directory(&path.join("watermark"), &frozen)?;
            watermark_presets::load_snapshot(&frozen)
        })
        .transpose()?;
    if preset.is_some()
        && Some(directory_sha256(&temporary.path().join("watermark"))?) != expected.watermark_sha256
    {
        bail!("watermark changed while preparing the render; review and accept it again");
    }
    let candidate = temporary.path().join(format!(
        "candidate.{}",
        output.extension().and_then(|s| s.to_str()).unwrap_or("mp4")
    ));
    let mut create = OpenOptions::new();
    create.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        create.mode(0o600);
    }
    drop(create.open(&candidate)?);
    eprintln!("workflow_stage = render");
    let renderer = burn_in_subtitles_with_watermark(
        runtime,
        &project.media,
        &frozen_subs,
        &candidate,
        &style,
        preset.as_ref().map(|saved| (&saved.source, &saved.style)),
    )?;
    eprintln!("workflow_stage = verify_video");
    let verification = verify_rendered_video(&project.media, &candidate, runtime)?;
    verify_media(&project)?;
    if fingerprint(&path, &project)? != expected {
        bail!("captions or watermark changed during rendering; review and accept them again");
    }
    let hash = file_sha256(&candidate)?;
    let directory = reserve_revision(&path, "render")?;
    let evidence = serde_json::json!({
        "format_version": 1, "output": output, "sha256": hash,
        "verified_candidate_if_publication_interrupted": candidate,
        "captions": selected, "review": project.acceptance,
        "renderer": renderer.renderer, "renderer_reasons": renderer.reasons,
        "font": style.font_label(), "size": style.size,
        "verification": verification,
        "visual_review": "Inspect the rendered video for caption placement, clipping and watermark appearance. Decode and stream checks do not establish visual or linguistic correctness."
    });
    let verification_path = path.join(&directory).join("verification.json");
    let evidence = serde_json::to_vec_pretty(&evidence)?;
    atomic_write(&verification_path, &evidence)?;
    let record = RenderRecord {
        output: output.clone(),
        sha256: hash.clone(),
        verification: format!("{directory}/verification.json"),
        fingerprint: expected,
    };
    project.pending_render = Some(publication::PendingRender {
        record: record.clone(),
        verification_sha256: crate::runtime::sha256_bytes(&evidence),
        font: args.font,
        size: args.size,
    });
    // A published video must always have a durable intent and verification record.
    File::open(&candidate)?.sync_all()?;
    File::open(&verification_path)?.sync_all()?;
    sync_directory(parent_dir(&verification_path))?;
    publication::save_durably(&path, &project)?;
    match publish_new_file(&candidate, &output) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
            eprintln!("workflow_stage = copy_verified_video");
            let copied = (|| -> std::io::Result<()> {
                // Only the completed candidate is needed for recovery. Persist
                // it and its evidence before creating a possibly partial output.
                fs::remove_file(&frozen_subs)?;
                if preset.is_some() {
                    fs::remove_dir_all(temporary.path().join("watermark"))?;
                }
                sync_directory(temporary.path())?;
                sync_directory(parent_dir(&output))?;
                copy_verified_video(&candidate, &output, &hash)
            })();
            if let Err(error) = copied {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    return Err(error)
                        .with_context(|| format!("output already exists: {}", output.display()));
                }
                temporary.keep();
                return Err(error).with_context(|| format!(
                    "could not finish copying to {}; inspect that destination before using it. The complete verified video is retained at {} (SHA-256 {})",
                    output.display(), candidate.display(), hash
                ));
            }
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("could not publish new output {}", output.display()));
        }
    }
    sync_directory(parent_dir(&output))?;
    project.renders.push(record);
    project.pending_render = None;
    publication::save_durably(&path, &project)?;
    let status = status_for(&path, &project)?;
    write_review(&path, &project, &status)?;
    Ok(status)
}

fn status_for(path: &Path, project: &Project) -> Result<WorkflowStatus> {
    let config = project_config(path)?;
    verify_raw(path, project)?;
    let mut status = WorkflowStatus {
        fingerprint: None,
        project: path.to_path_buf(),
        state: "transcription_pending".to_owned(),
        media: project.media.clone(),
        raw_subtitles: project.raw_sha256.as_ref().map(|_| path.join(RAW)),
        source_subtitles: None,
        selected_subtitles: None,
        review_file: path.join("review.md"),
        issues: Vec::new(),
        coverage_gaps: project.raw_coverage_gaps.clone(),
        manually_edited_source: false,
        manually_edited_selected: false,
        next_action: "Run `lilaccaps workflow resume <project>`.".to_owned(),
        last_output: project.renders.last().map(|item| item.output.clone()),
    };
    let Some(source) = &project.source else {
        if project.raw_source == Some(RawSource::NoSpeech) {
            status.state = "no_speech".to_owned();
            status.next_action = "No speech was detected. Supply captions with `lilaccaps workflow resume <project> --subs <file>` or explicitly retry with `--transcribe`.".to_owned();
        } else if project.raw_source == Some(RawSource::CoverageReviewRequired) {
            status.state = "coverage_review_required".to_owned();
            status.next_action = "Listen to the indicated intervals for possible missed speech. Import checked captions with `lilaccaps workflow resume <project> --subs <file>` or explicitly retry ASR with `--transcribe`.".to_owned();
        } else if project.raw_source.is_none()
            && project.raw_sha256.is_none()
            && !path.join(RAW).try_exists()?
        {
            status.state = "input_required".to_owned();
            status.next_action = LEGACY_INPUT_RECOVERY.to_owned();
        } else if project.raw_sha256.is_some() {
            status.state = "source_review_pending".to_owned();
            status.issues.extend(
                project
                    .raw_review_issues
                    .iter()
                    .filter(|issue| issue.kind == "coverage_gap")
                    .cloned()
                    .map(|issue| WorkflowIssue::from_review("raw", issue)),
            );
        }
        return Ok(status);
    };
    let source_path = captions_path(path, source, "source")?;
    let (source_cues, source_hash) = reviewed_input(&source_path)?;
    let source_report = stage_report(path, source, "source")?;
    let raw = if project.raw_sha256.is_some() {
        parse_srt_file(&path.join(RAW))?
    } else {
        Vec::new()
    };
    let mut evidence = ReviewContext::new("", &raw);
    evidence.include_original_wording(&source_report);
    let mut source_issues: Vec<_> = source_report.persistent_issues().cloned().collect();
    source_issues.extend(evidence.source_fact_issues(&source_cues));
    project
        .raw_coverage_gaps
        .reanchor(&mut source_issues, &source_cues);
    status.issues.extend(
        source_issues
            .into_iter()
            .map(|issue| WorkflowIssue::from_review("source", issue)),
    );
    status.issues.extend(check_cues(
        &source_cues,
        project.duration_seconds,
        &config.transcribe.cues,
        "source",
    )?);
    status.manually_edited_source = source.generated_sha256 != source_hash;
    status.source_subtitles = Some(source_path.clone());
    if StageSettings::source(project, &config)?.stale(Some(source))? {
        status.state = "source_review_stale".into();
        status.next_action = "Source-review settings or context changed. Run `lilaccaps workflow resume <project>` for a new revision.".into();
        return Ok(status);
    }
    let selected_hash;
    if let Some(language) = &project.target_language {
        let Some(target) = &project.target else {
            status.state = "translation_pending".to_owned();
            return Ok(status);
        };
        if !target_is_current(target, source, &source_hash)
            || StageSettings::target(project, &config)?.stale(Some(target))?
        {
            status.state = "translation_stale".to_owned();
            status.next_action = "Source captions, translation settings or context changed. Run `lilaccaps workflow resume <project>` to create a new translation revision.".to_owned();
            return Ok(status);
        }
        let target_path = captions_path(path, target, "target")?;
        let (target_cues, target_hash) = reviewed_input(&target_path)?;
        ensure_alignment(&source_cues, &target_cues)?;
        let report = stage_report(path, target, "target")?;
        // Repeat deterministic checks against the editable files, including during
        // acceptance. Agent-reported uncertainty remains part of the revision.
        let mut issues = report.persistent_issues().cloned().collect();
        caption_agent::append_translation_checks(&mut issues, &source_cues, &target_cues, language);
        status.issues.extend(
            issues
                .into_iter()
                .map(|issue| WorkflowIssue::from_review("target", issue)),
        );
        status.issues.extend(check_cues(
            &target_cues,
            project.duration_seconds,
            &config.transcribe.cues,
            "target",
        )?);
        status.manually_edited_selected = target.generated_sha256 != target_hash;
        selected_hash = target_hash;
        status.selected_subtitles = Some(target_path);
    } else {
        status.manually_edited_selected = status.manually_edited_source;
        selected_hash = source_hash.clone();
        status.selected_subtitles = Some(source_path);
    }
    status.state = "review_required".to_owned();
    status.next_action = "Review the SRT and review.md. After edits, read current findings with `lilaccaps workflow status <project> --json`. Resolve or acknowledge the issues, then run `lilaccaps workflow accept <project> --note <review-note>`.".to_owned();
    let current = fingerprint(path, project)?;
    if current.source_sha256 != source_hash || current.selected_sha256 != selected_hash {
        bail!("caption files changed during review; check the current files again");
    }
    status.fingerprint = Some(current.clone());
    let issues_digest = issues_sha256(&status.issues)?;
    if let Some(review) = &project.acceptance
        && review.fingerprint.matches_current(&current)
        && review.issues_acknowledged == status.issues.len()
        && review
            .issues_sha256
            .as_ref()
            .is_none_or(|digest| *digest == issues_digest)
    {
        status.state = "accepted".to_owned();
        status.next_action =
            "Run `lilaccaps workflow render <project>`; font and size can be set for this render."
                .to_owned();
        if project.renders.last().is_some_and(|item| {
            item.fingerprint.matches_current(&current)
                && file_sha256(&item.output).is_ok_and(|hash| hash == item.sha256)
        }) {
            status.state = "rendered".to_owned();
            status.next_action =
                "Inspect the rendered video and its saved verification report.".to_owned();
        }
    }
    Ok(status)
}

fn reviewed_input(path: &Path) -> Result<(Vec<SrtCue>, String)> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("cannot read captions {}", path.display()))?;
    Ok((
        crate::subtitles::parse_srt(&raw)?,
        crate::runtime::sha256_bytes(raw.as_bytes()),
    ))
}

fn issues_sha256(issues: &[WorkflowIssue]) -> Result<String> {
    Ok(crate::runtime::sha256_bytes(&serde_json::to_vec(issues)?))
}

fn check_cues(
    cues: &[SrtCue],
    duration: f64,
    policy: &TranscribeCueConfig,
    stage: &str,
) -> Result<Vec<WorkflowIssue>> {
    if cues.is_empty() {
        bail!("{stage} captions contain no cues");
    }
    let mut indexes = HashSet::new();
    let mut previous_end = 0;
    let mut issues = Vec::new();
    for cue in cues {
        if cue.index == 0 || !indexes.insert(cue.index) {
            bail!(
                "{stage} captions have an invalid or duplicate cue ID {}",
                cue.index
            );
        }
        if cue.text.trim().is_empty() || cue.start_ms < previous_end || cue.end_ms <= cue.start_ms {
            bail!(
                "{stage} cue {} has empty text, invalid timing or overlaps the previous cue",
                cue.index
            );
        }
        if cue.end_ms as f64 > duration * 1_000.0 + 50.0 {
            bail!("{stage} cue {} extends beyond the video", cue.index);
        }
        previous_end = cue.end_ms;
        let mut warn = |kind: &str, message: String| {
            issues.push(WorkflowIssue {
                stage: stage.to_owned(),
                cue_id: cue.index,
                kind: kind.to_owned(),
                message,
            })
        };
        let length = (cue.end_ms - cue.start_ms) as u64;
        if length < policy.min_duration_ms {
            warn(
                "short_cue",
                format!("Cue lasts {length}ms; check whether it can be read comfortably."),
            );
        }
        if length > policy.max_duration_ms {
            warn("long_cue", format!("Cue lasts {length}ms."));
        }
        if cue.text.lines().count() > policy.max_lines {
            warn(
                "line_count",
                "Too many caption lines; check placement and wrapping.".to_owned(),
            );
        }
        for line in cue.text.lines() {
            let cjk = line.chars().any(|c| matches!(c, '\u{3400}'..='\u{9fff}' | '\u{3040}'..='\u{30ff}' | '\u{ac00}'..='\u{d7af}'));
            let limit = if cjk {
                policy.max_cjk_chars_per_line
            } else {
                policy.max_chars_per_line
            };
            if line.chars().count() > limit {
                warn(
                    "line_length",
                    format!(
                        "Line exceeds {limit} characters; inspect wrapping at the chosen font size."
                    ),
                );
            }
        }
    }
    Ok(issues)
}

fn ensure_alignment(source: &[SrtCue], target: &[SrtCue]) -> Result<()> {
    if source.len() != target.len()
        || source
            .iter()
            .zip(target)
            .any(|(a, b)| a.index != b.index || a.start_ms != b.start_ms || a.end_ms != b.end_ms)
    {
        bail!(
            "translation cue IDs or timestamps differ from source captions; restore alignment before acceptance"
        );
    }
    Ok(())
}

fn save_stage(
    path: &Path,
    kind: &str,
    input_hash: &str,
    reviewed: ReviewedCaptions,
    settings: &StageSettings,
    authority: String,
) -> Result<Stage> {
    let directory = reserve_revision(path, kind)?;
    let dir = path.join(&directory);
    write_srt_file(&dir.join("captions.srt"), &reviewed.cues)?;
    atomic_write(
        &dir.join("review.json"),
        serde_json::to_vec_pretty(&reviewed.report)?,
    )?;
    Ok(Stage {
        directory,
        input_sha256: input_hash.to_owned(),
        source_report_sha256: None,
        generated_sha256: file_sha256(&dir.join("captions.srt"))?,
        report_sha256: file_sha256(&dir.join("review.json"))?,
        settings_sha256: Some(settings.digest(&authority)?),
        authority_sha256: Some(authority),
    })
}

fn reserve_revision(path: &Path, kind: &str) -> Result<String> {
    for index in 1..1_000_000 {
        let name = format!("{kind}-{index:04}");
        match fs::create_dir(path.join(&name)) {
            Ok(()) => return Ok(name),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    bail!("no available revision directory")
}

fn stage_directory(path: &Path, stage: &Stage, kind: &str) -> Result<PathBuf> {
    let Some(number) = stage.directory.strip_prefix(&format!("{kind}-")) else {
        bail!("invalid {kind} revision directory");
    };
    if number.is_empty() || !number.bytes().all(|c| c.is_ascii_digit()) {
        bail!("invalid {kind} revision directory");
    }
    let dir = path.join(&stage.directory);
    if !fs::symlink_metadata(&dir)?.file_type().is_dir() {
        bail!(
            "revision directory must not be a symlink: {}",
            dir.display()
        );
    }
    Ok(dir)
}

fn captions_path(path: &Path, stage: &Stage, kind: &str) -> Result<PathBuf> {
    let result = stage_directory(path, stage, kind)?.join("captions.srt");
    regular_file(&result)?;
    Ok(result)
}

fn target_is_current(target: &Stage, source: &Stage, source_hash: &str) -> bool {
    target.input_sha256 == source_hash
        && target
            .source_report_sha256
            .as_ref()
            .is_none_or(|hash| *hash == source.report_sha256)
}

impl WorkflowIssue {
    fn from_review(stage: &str, issue: ReviewIssue) -> Self {
        Self {
            stage: stage.to_owned(),
            cue_id: issue.cue_id,
            kind: issue.kind,
            message: issue.message,
        }
    }
}

fn stage_report(path: &Path, stage: &Stage, kind: &str) -> Result<ReviewReport> {
    let report_path = stage_directory(path, stage, kind)?.join("review.json");
    regular_file(&report_path)?;
    let raw = read_text_bounded(&report_path, 16 * 1024 * 1024)?;
    if crate::runtime::sha256_bytes(raw.as_bytes()) != stage.report_sha256 {
        bail!("saved {kind} agent report changed; edit captions instead of the review evidence");
    }
    Ok(serde_json::from_str(&raw)?)
}

fn fingerprint(path: &Path, project: &Project) -> Result<ReviewFingerprint> {
    let source = project
        .source
        .as_ref()
        .context("source review is not ready")?;
    stage_report(path, source, "source")?;
    let source_hash = file_sha256(&captions_path(path, source, "source")?)?;
    let (selected_sha256, target_report_sha256) = if project.target_language.is_some() {
        let target = project
            .target
            .as_ref()
            .context("translation is not ready")?;
        stage_report(path, target, "target")?;
        if !target_is_current(target, source, &source_hash) {
            bail!("translation needs refreshing after source edits");
        }
        (
            file_sha256(&captions_path(path, target, "target")?)?,
            Some(target.report_sha256.clone()),
        )
    } else {
        (source_hash.clone(), None)
    };
    Ok(ReviewFingerprint {
        source_sha256: source_hash,
        selected_sha256,
        source_report_sha256: source.report_sha256.clone(),
        target_report_sha256,
        qa_policy_sha256: Some(crate::runtime::sha256_bytes(&serde_json::to_vec(
            &project_config(path)?.transcribe.cues,
        )?)),
        watermark_sha256: if project.watermark.is_some() {
            watermark_presets::load_snapshot(&path.join("watermark"))?;
            Some(directory_sha256(&path.join("watermark"))?)
        } else {
            None
        },
    })
}

fn project_path(path: &Path) -> Result<PathBuf> {
    let result = fs::canonicalize(path)
        .with_context(|| format!("cannot open project {}", path.display()))?;
    if !result.is_dir() {
        bail!("project must be a directory");
    }
    if !result.join(MANIFEST).try_exists()? {
        initialisation::check_initial_recovery(&result)?;
    }
    Ok(result)
}

fn regular_file(path: &Path) -> Result<()> {
    if !fs::symlink_metadata(path)
        .with_context(|| format!("missing project file {}", path.display()))?
        .file_type()
        .is_file()
    {
        bail!(
            "project file must be a regular file, not a symlink: {}",
            path.display()
        );
    }
    Ok(())
}

fn lock_project(path: &Path) -> Result<File> {
    let lock = path.join(".lock");
    if fs::symlink_metadata(&lock).is_ok() {
        regular_file(&lock)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)?;
    file.try_lock()
        .context("another command is using this caption project")?;
    Ok(file)
}

fn load_project(path: &Path) -> Result<Project> {
    let file = path.join(MANIFEST);
    regular_file(&file)?;
    let project: Project = match serde_json::from_str(&read_text_bounded(&file, 16 * 1024 * 1024)?)
    {
        Ok(project) => project,
        Err(error) => {
            initialisation::check_initial_recovery(path)?;
            return Err(error.into());
        }
    };
    if !matches!(project.format_version, 1 | 2 | FORMAT_VERSION) {
        bail!(
            "unsupported caption project version {}",
            project.format_version
        );
    }
    if project.format_version >= 2
        && (project.raw_source.is_none()
            || (project.raw_source == Some(RawSource::Imported) && project.raw_sha256.is_none()))
    {
        bail!("project is missing its raw input provenance or imported checkpoint");
    }
    if matches!(
        project.raw_source,
        Some(RawSource::NoSpeech | RawSource::CoverageReviewRequired)
    ) && (project.raw_sha256.is_some()
        || project.pending_raw_sha256.is_some()
        || project.source.is_some()
        || project.target.is_some())
    {
        bail!("a zero-cue project cannot contain an active caption checkpoint");
    }
    if project.source_pre_reviewed
        && project
            .raw_source
            .is_some_and(|source| source != RawSource::Imported)
    {
        bail!("pre-reviewed source must be an imported SRT");
    }
    if !project.raw_coverage_gaps.valid()
        || (project.raw_source == Some(RawSource::CoverageReviewRequired)
            && project.raw_coverage_gaps.is_empty())
        || (project.raw_source == Some(RawSource::NoSpeech)
            && !project.raw_coverage_gaps.is_empty())
    {
        bail!("invalid ASR coverage evidence in project");
    }
    if !project.media.is_absolute()
        || !project.duration_seconds.is_finite()
        || project.duration_seconds <= 0.0
    {
        bail!("invalid project media metadata");
    }
    Ok(project)
}

fn save_project(path: &Path, project: &Project) -> Result<()> {
    atomic_write(&path.join(MANIFEST), serde_json::to_vec_pretty(project)?)
}

const LEGACY_INPUT_RECOVERY: &str = "This legacy project has no raw captions or record of its input source. Use `workflow resume <project> --subs <original.srt>` to import captions or `--transcribe` to start ASR.";

fn local_execution_config(project: &Path, config_path: Option<&Path>) -> Result<LoadedConfig> {
    let local = load_config(config_path.map(Path::to_path_buf))?;
    let path = &local.paths.config_path;
    if path.try_exists()?
        && (path.canonicalize()?.starts_with(project)
            || crate::runtime::paths_refer_to_same_file(path, &project.join(CONFIG))?)
    {
        bail!("--config-path must name a trusted local configuration outside the caption project");
    }
    Ok(local)
}

fn require_matching_setting(explicit_config: bool, matches: bool, field: &str) -> Result<()> {
    if !explicit_config && !matches {
        bail!(
            "the project {field} differs from your local configuration. Pass --config-path <trusted-local-config> to use its settings for this invocation"
        );
    }
    Ok(())
}

fn require_trusted_runtime<'a>(
    config: &Config,
    local: &'a LoadedConfig,
    explicit_config: bool,
) -> Result<&'a Path> {
    require_matching_setting(
        explicit_config,
        config.runtime.home == local.paths.runtime_home,
        "runtime.home",
    )?;
    Ok(&local.paths.runtime_home)
}

fn project_config(path: &Path) -> Result<Config> {
    regular_file(&path.join(CONFIG))?;
    Ok(load_config(Some(path.join(CONFIG)))?.config)
}

fn verify_media(project: &Project) -> Result<()> {
    if file_sha256(&project.media)? != project.media_sha256 {
        bail!("source video changed; start a new caption project for the changed media");
    }
    Ok(())
}

fn verify_raw(path: &Path, project: &Project) -> Result<()> {
    if let Some(expected) = &project.raw_sha256 {
        regular_file(&path.join(RAW))?;
        if &file_sha256(&path.join(RAW))? != expected {
            bail!(
                "raw.srt changed; keep this checkpoint intact and edit the source revision instead"
            );
        }
    }
    Ok(())
}

fn read_text_bounded(path: &Path, limit: u64) -> Result<String> {
    let mut value = String::new();
    File::open(path)?
        .take(limit + 1)
        .read_to_string(&mut value)?;
    if value.len() as u64 > limit {
        bail!("text file is too large: {}", path.display());
    }
    Ok(value)
}

fn directory_sha256(path: &Path) -> Result<String> {
    let mut entries = watermark_presets::data_entries(path)?;
    entries.sort_by_key(|entry| entry.file_name());
    let mut hash = Sha256::new();
    for entry in entries {
        let metadata = entry.file_type()?;
        hash.update(entry.file_name().to_string_lossy().as_bytes());
        hash.update([0]);
        if metadata.is_file() {
            if entry.file_name() == "preset.json" {
                // Snapshotting normalises JSON formatting. Bind the definition's
                // values and every asset's bytes, rather than JSON key order.
                let definition: serde_json::Value =
                    serde_json::from_str(&read_text_bounded(&entry.path(), 64 * 1024)?)?;
                hash.update(serde_json::to_vec(&definition)?);
            } else {
                hash.update(file_sha256(&entry.path())?.as_bytes());
            }
        } else if metadata.is_dir() {
            hash.update(directory_sha256(&entry.path())?.as_bytes());
        } else {
            bail!("watermark snapshot contains a symlink or unsupported file");
        }
    }
    Ok(finish_sha256(hash))
}

fn copy_directory(source: &Path, destination: &Path) -> Result<()> {
    // Preserve the accepted definition verbatim: loading a preset may normalise
    // strings, so reserialising it here would change its fingerprint.
    fs::create_dir(destination)?;
    for entry in watermark_presets::data_entries(source)? {
        let target = destination.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_directory(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target)?;
        } else {
            bail!("watermark snapshot contains a symlink or unsupported file");
        }
    }
    Ok(())
}

fn write_review(path: &Path, project: &Project, status: &WorkflowStatus) -> Result<()> {
    let mut text = format!(
        "# Caption review\n\nState: **{}**\n\nSource media: `{}`\n\n",
        status.state,
        project.media.display()
    );
    if matches!(
        status.state.as_str(),
        "no_speech" | "coverage_review_required"
    ) {
        for warning in status.coverage_gaps.warnings() {
            text.push_str(&format!("- {warning}\n"));
        }
        text.push('\n');
        text.push_str(&status.next_action);
        text.push('\n');
        return atomic_write(&path.join("review.md"), text);
    }
    for (label, file) in [
        ("Raw transcript", &status.raw_subtitles),
        ("Reviewed source", &status.source_subtitles),
        ("Selected captions", &status.selected_subtitles),
    ] {
        if let Some(file) = file {
            text.push_str(&format!(
                "- {label}: [{}]({})\n",
                file.file_name().unwrap_or_default().to_string_lossy(),
                file.display()
            ));
        }
    }
    let source_label = if project.source_pre_reviewed {
        text.push_str("\nThe supplied source SRT was marked as already reviewed. Its source revision records that choice and has zero source-agent passes.\n");
        "Source edited after import"
    } else {
        text.push_str("\nThe source agent reviewed caption text and neighbouring cues.\n");
        "Source edited after its agent pass"
    };
    text.push_str("Check uncertain phrases against the recording, then review names, numbers, meaning and reading speed. Each revision has a JSON report. Edit the selected SRT to make corrections and use `workflow status <project> --json` for current findings. After editing a translated source, run `workflow resume <project>` to create a new target revision. Previous files stay in the project.\n");
    text.push_str(&format!(
        "\n{source_label}: **{}**. Selected captions edited after generation or import: **{}**.\n",
        status.manually_edited_source, status.manually_edited_selected
    ));
    if let Some(name) = &project.watermark {
        text.push_str(&format!(
            "\nWatermark: `{name}` (a project copy with its own assets).\n"
        ));
    }
    text.push_str("\n## Review issues\n\n");
    if status.issues.is_empty() {
        text.push_str("No automated issues were found. This does not establish transcription or translation accuracy.\n");
    }
    for issue in &status.issues {
        text.push_str(&format!(
            "- {} cue {} / {}: {}\n",
            issue.stage,
            issue.cue_id,
            issue.kind,
            issue.message.replace('\n', " ")
        ));
    }
    if let Some(review) = &project.acceptance {
        text.push_str(&format!("\n## Last acceptance\n\n{}\n\nAcknowledged issues: {}. The acceptance applies only while the captions and watermark match the recorded fingerprints.\n", review.note, review.issues_acknowledged));
    }
    text.push_str(&format!("\n## Next action\n\n{}\n", status.next_action));
    if let Some(record) = project.renders.last() {
        text.push_str(&format!(
            "\nOutput: [{}]({})\n\nVerification: [{}]({})\n",
            record.output.display(),
            record.output.display(),
            record.verification,
            path.join(&record.verification).display()
        ));
    }
    atomic_write(&path.join("review.md"), text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn millisecond_alignment_is_not_rounded() {
        let source = vec![SrtCue {
            index: 7,
            start_ms: 123,
            end_ms: 1987,
            text: "Hello".into(),
        }];
        let mut target = source.clone();
        target[0].text = "你好".into();
        assert!(ensure_alignment(&source, &target).is_ok());
        target[0].start_ms += 1;
        assert!(ensure_alignment(&source, &target).is_err());
    }

    #[test]
    fn structural_checks_reject_empty_duplicate_overlap_and_out_of_bounds_cues() {
        let policy = TranscribeCueConfig::default();
        let cue = SrtCue {
            index: 7,
            start_ms: 123,
            end_ms: 1987,
            text: "Hello".into(),
        };
        assert!(check_cues(&[], 2.0, &policy, "source").is_err());
        assert!(check_cues(&[cue.clone(), cue.clone()], 3.0, &policy, "source").is_err());
        assert!(check_cues(std::slice::from_ref(&cue), 1.0, &policy, "source").is_err());
        assert!(check_cues(&[cue], 2.0, &policy, "source").is_ok());
    }

    #[test]
    fn revision_paths_cannot_escape_project() {
        let stage = Stage {
            directory: "source-../../secret".into(),
            source_report_sha256: None,
            input_sha256: String::new(),
            generated_sha256: String::new(),
            report_sha256: String::new(),
            settings_sha256: None,
            authority_sha256: None,
        };
        assert!(stage_directory(Path::new("/tmp"), &stage, "source").is_err());
    }
}
