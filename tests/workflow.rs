#![cfg(unix)]
mod common;
#[path = "workflow/coverage.rs"]
mod coverage;
#[path = "workflow/review.rs"]
mod review;

use common::Fixture;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture() -> Fixture {
    let fixture = Fixture::new();
    let result = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=640x360:r=25:d=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=3",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(fixture.0.join("input.mp4"))
        .status()
        .unwrap();
    assert!(result.success());
    fs::write(fixture.0.join("source.srt"), "7\n00:00:00,123 --> 00:00:01,987\nWe invested $20 trillion.\n\n12\n00:00:02,000 --> 00:00:02,980\nHello world.\n\n").unwrap();
    let mock = fixture.0.join("mock-codex");
    fs::write(&mock, r#"#!/usr/bin/env python3
import json, os, pathlib, sys
if sys.argv[1:] == ['exec', '--help']:
    print('--ignore-user-config --sandbox --ephemeral --skip-git-repo-check --config --output-schema --output-last-message --model'); sys.exit(0)
if sys.argv[1:] == ['login', 'status']:
    print('Logged in using ChatGPT'); sys.exit(0)
args = sys.argv[1:]
payload = json.loads(sys.stdin.read().split('Input JSON:\n', 1)[1])
root = pathlib.Path(os.environ['WORKFLOW_FIXTURE'])
with (root / 'payloads.jsonl').open('a') as f:
    f.write(json.dumps(payload) + '\n')
with (root / 'requests').open('a') as f:
    f.write(payload['task'] + ':' + payload['stage'] + '\n')
if payload['task'] == 'translation' and (root / 'fail-translation').exists():
    sys.exit(7)
cues = []
for cue in payload['cues']:
    text = cue['source_text']
    if payload['task'] == 'translation':
        text = '译文：' + text
    cues.append({'cue_id': cue['cue_id'], 'text': text})
pathlib.Path(args[args.index('--output-last-message')+1]).write_text(json.dumps({'cues': list(reversed(cues)), 'issues': []}), encoding='utf-8')
"#).unwrap();
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(fixture.0.join("config.toml"), format!(
        "[runtime]\nhome = {:?}\n[agent]\nskill_path = {:?}\n[release]\n[transcribe.model]\nid = \"base\"\n[transcribe.cleanup]\ncommand = {:?}\nmodel = \"gpt-5.6-terra\"\n[translate]\ncommand = {:?}\nmodel = \"gpt-5.6-luna\"\n",
        fixture.0.join("runtime"), fixture.0.join("SKILL.md"), mock, mock,
    )).unwrap();
    let default_config = fixture.0.join(".lilac/lilaccaps/lilaccaps.toml");
    fs::create_dir_all(default_config.parent().unwrap()).unwrap();
    fs::copy(fixture.0.join("config.toml"), default_config).unwrap();
    fixture
}

fn run(fixture: &Fixture, args: &[&str]) -> Output {
    fixture
        .command()
        .env("HOME", &fixture.0)
        .env_remove("LILACCAPS_HOME")
        .env("WORKFLOW_FIXTURE", &fixture.0)
        .args(args)
        .output()
        .unwrap()
}

fn success(output: Output) -> Output {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn start(fixture: &Fixture, extra: &[&str]) -> Output {
    let mut args = vec![
        "workflow",
        "start",
        "input.mp4",
        "--project",
        "job",
        "--subs",
        "source.srt",
        "--to",
        "zh-hans",
        "--config-path",
        "config.toml",
    ];
    args.extend_from_slice(extra);
    run(fixture, &args)
}

fn status(fixture: &Fixture) -> Value {
    serde_json::from_slice(&success(run(fixture, &["workflow", "status", "job", "--json"])).stdout)
        .unwrap()
}

fn selected(fixture: &Fixture) -> PathBuf {
    PathBuf::from(status(fixture)["selected_subtitles"].as_str().unwrap())
}

fn accept(fixture: &Fixture) {
    success(run(
        fixture,
        &[
            "workflow",
            "accept",
            "job",
            "--note",
            "Reviewed fixture captions and acknowledged readability issues.",
        ],
    ));
}

fn request_count(fixture: &Fixture) -> usize {
    fs::read_to_string(fixture.0.join("requests"))
        .unwrap()
        .lines()
        .count()
}

#[test]
fn workflow_requires_current_acceptance_then_renders_and_verifies_without_clobbering() {
    let fixture = fixture();
    let original = fs::read(fixture.0.join("input.mp4")).unwrap();
    success(start(&fixture, &[]));
    assert_eq!(status(&fixture)["state"], "review_required");
    assert_eq!(request_count(&fixture), 4);
    let target = selected(&fixture);
    assert!(
        fs::read_to_string(&target)
            .unwrap()
            .contains("7\n00:00:00,123 --> 00:00:01,987")
    );
    assert!(
        !run(&fixture, &["workflow", "render", "job"])
            .status
            .success()
    );
    assert!(!fixture.0.join("job/final.mp4").exists());
    accept(&fixture);
    let revised = fs::read_to_string(&target)
        .unwrap()
        .replace("Hello world.", "Hello, world!");
    fs::write(&target, revised).unwrap();
    assert_eq!(status(&fixture)["state"], "review_required");
    assert!(
        !run(&fixture, &["workflow", "render", "job"])
            .status
            .success()
    );
    accept(&fixture);
    success(run(
        &fixture,
        &["workflow", "render", "job", "--size", "32"],
    ));
    assert_eq!(status(&fixture)["state"], "rendered");
    let report: Value = serde_json::from_slice(
        &fs::read(fixture.0.join("job/render-0001/verification.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["verification"]["full_decode_passed"], true);
    assert_eq!(
        report["verification"]["audio"][0]["packet_data_sha256_identical"],
        true
    );
    assert_eq!(report["review"]["manually_edited_selected"], true);
    let output = fs::read(fixture.0.join("job/final.mp4")).unwrap();
    assert!(
        !run(&fixture, &["workflow", "render", "job"])
            .status
            .success()
    );
    assert_eq!(fs::read(fixture.0.join("job/final.mp4")).unwrap(), output);
    assert_eq!(fs::read(fixture.0.join("input.mp4")).unwrap(), original);
}

#[test]
fn resume_preserves_completed_source_and_old_translations_after_manual_source_edits() {
    let fixture = fixture();
    fs::write(fixture.0.join("fail-translation"), "fail once").unwrap();
    assert!(!start(&fixture, &[]).status.success());
    assert_eq!(status(&fixture)["state"], "translation_pending");
    assert_eq!(request_count(&fixture), 3);
    let source = fs::read(fixture.0.join("job/source-0001/captions.srt")).unwrap();
    fs::remove_file(fixture.0.join("fail-translation")).unwrap();
    success(run(&fixture, &["workflow", "resume", "job"]));
    assert_eq!(request_count(&fixture), 5);
    assert_eq!(
        fs::read(fixture.0.join("job/source-0001/captions.srt")).unwrap(),
        source
    );
    let previous_target = selected(&fixture);
    let previous_text = fs::read_to_string(&previous_target)
        .unwrap()
        .replace("Hello world.", "Manually checked.");
    fs::write(&previous_target, &previous_text).unwrap();
    let source_path = PathBuf::from(status(&fixture)["source_subtitles"].as_str().unwrap());
    let source_text = fs::read_to_string(&source_path)
        .unwrap()
        .replace("Hello world.", "Hello everyone.");
    fs::write(source_path, source_text).unwrap();
    assert_eq!(status(&fixture)["state"], "translation_stale");
    assert!(
        !run(
            &fixture,
            &["workflow", "accept", "job", "--note", "Reviewed"]
        )
        .status
        .success()
    );
    success(run(&fixture, &["workflow", "resume", "job"]));
    assert_eq!(request_count(&fixture), 7);
    assert!(selected(&fixture).ends_with(Path::new("target-0002/captions.srt")));
    assert_eq!(fs::read_to_string(&previous_target).unwrap(), previous_text);
    success(run(
        &fixture,
        &["workflow", "resume", "job", "--retranslate"],
    ));
    assert_eq!(request_count(&fixture), 9);
    assert!(selected(&fixture).ends_with(Path::new("target-0003/captions.srt")));
    success(run(
        &fixture,
        &["workflow", "resume", "job", "--review-source"],
    ));
    assert_eq!(request_count(&fixture), 11);
    assert!(
        PathBuf::from(status(&fixture)["source_subtitles"].as_str().unwrap())
            .ends_with(Path::new("source-0002/captions.srt"))
    );
    assert!(selected(&fixture).ends_with(Path::new("target-0003/captions.srt")));
    assert_eq!(fs::read_to_string(previous_target).unwrap(), previous_text);
    success(run(&fixture, &["workflow", "resume", "job"]));
    assert_eq!(request_count(&fixture), 11);
}

#[test]
fn watermark_snapshot_survives_preset_removal_and_edits_invalidate_acceptance() {
    let fixture = fixture();
    success(run(
        &fixture,
        &[
            "watermark-preset",
            "save",
            "lilac",
            "--text",
            "LILAC",
            "--position",
            "top-right",
            "--size",
            "48",
            "--config-path",
            "config.toml",
        ],
    ));
    success(start(&fixture, &["--watermark", "lilac"]));
    success(run(
        &fixture,
        &[
            "watermark-preset",
            "remove",
            "lilac",
            "--config-path",
            "config.toml",
        ],
    ));
    accept(&fixture);
    let manifest = fixture.0.join("job/watermark/preset.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    value["style"]["size"] = 40.into();
    value["style"]["colour"] = " white ".into();
    value["source"]["text"] = " LILAC ".into();
    fs::write(&manifest, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    assert_eq!(status(&fixture)["state"], "review_required");
    assert!(
        !run(&fixture, &["workflow", "render", "job"])
            .status
            .success()
    );
    accept(&fixture);
    success(run(&fixture, &["workflow", "render", "job"]));
    assert_eq!(status(&fixture)["state"], "rendered");
}

#[test]
fn altered_media_and_out_of_sync_translation_timing_cannot_be_accepted() {
    let fixture = fixture();
    success(start(&fixture, &[]));
    let target = selected(&fixture);
    let original = fs::read_to_string(&target).unwrap();
    fs::write(&target, original.replace("00:00:00,123", "00:00:00,124")).unwrap();
    assert!(
        !run(
            &fixture,
            &["workflow", "accept", "job", "--note", "Reviewed"]
        )
        .status
        .success()
    );
    fs::write(target, original).unwrap();
    fs::write(fixture.0.join("input.mp4"), "different media").unwrap();
    assert!(
        !run(&fixture, &["workflow", "status", "job", "--json"])
            .status
            .success()
    );
    assert!(
        !run(
            &fixture,
            &["workflow", "accept", "job", "--note", "Reviewed"]
        )
        .status
        .success()
    );
}

#[test]
fn invalid_glossary_fails_before_creating_a_project_or_calling_agents() {
    let fixture = fixture();
    fs::write(fixture.0.join("context.txt"), "a".repeat(32_001)).unwrap();
    let result = start(&fixture, &["--context-file", "context.txt"]);
    assert!(!result.status.success());
    assert!(!fixture.0.join("job").exists());
    assert!(!fixture.0.join("requests").exists());
}

#[test]
fn recovery_uses_the_requested_import_and_requires_a_choice_for_ambiguous_legacy_projects() {
    let fixture = fixture();
    success(start(&fixture, &[]));
    let manifest = fixture.0.join("job/project.json");
    let mut project: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(project["raw_source"], "imported");
    assert!(project["raw_sha256"].as_str().is_some());
    fs::remove_file(fixture.0.join("job/raw.srt")).unwrap();
    let missing = run(&fixture, &["workflow", "resume", "job"]);
    assert!(!missing.status.success());
    assert!(!String::from_utf8_lossy(&missing.stderr).contains("workflow_stage = transcribe"));
    project["format_version"] = 1.into();
    project.as_object_mut().unwrap().remove("raw_source");
    project["raw_sha256"] = Value::Null;
    project["source"] = Value::Null;
    project["target"] = Value::Null;
    fs::write(&manifest, serde_json::to_vec(&project).unwrap()).unwrap();
    assert_eq!(status(&fixture)["state"], "input_required");
    let before = request_count(&fixture);
    let ambiguous = run(&fixture, &["workflow", "resume", "job"]);
    assert!(!ambiguous.status.success());
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("--subs"));
    assert!(!String::from_utf8_lossy(&ambiguous.stderr).contains("workflow_stage = transcribe"));
    assert_eq!(request_count(&fixture), before);
    success(run(
        &fixture,
        &["workflow", "resume", "job", "--subs", "source.srt"],
    ));
    assert_eq!(
        fs::read(fixture.0.join("job/raw.srt")).unwrap(),
        fs::read(fixture.0.join("source.srt")).unwrap()
    );
    assert_eq!(status(&fixture)["state"], "review_required");
    let protected = run(&fixture, &["workflow", "resume", "job", "--transcribe"]);
    assert!(!protected.status.success());
}

#[test]
fn resumed_projects_use_only_local_execution_authority_including_legacy_revisions() {
    let fixture = fixture();
    success(start(&fixture, &[]));
    let manifest = fixture.0.join("job/project.json");
    let mut project: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    project["format_version"] = 1.into();
    project.as_object_mut().unwrap().remove("raw_source");
    for name in ["source", "target"] {
        project[name]
            .as_object_mut()
            .unwrap()
            .remove("settings_sha256");
        project[name]
            .as_object_mut()
            .unwrap()
            .remove("authority_sha256");
    }
    fs::write(&manifest, serde_json::to_vec(&project).unwrap()).unwrap();
    let settings = fixture.0.join("job/config.toml");
    let original = fs::read_to_string(&settings).unwrap();
    let untrusted_command = fixture.0.join("absent-agent");
    fs::write(
        &settings,
        original.replace(
            fixture.0.join("mock-codex").to_str().unwrap(),
            untrusted_command.to_str().unwrap(),
        ),
    )
    .unwrap();
    assert_eq!(status(&fixture)["state"], "review_required");
    accept(&fixture);
    // Rendering uses no agent. Changes to the project's command cannot require or invoke one.
    success(run(&fixture, &["workflow", "render", "job"]));
    let before = request_count(&fixture);
    let refused = run(&fixture, &["workflow", "resume", "job", "--retranslate"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("translate.command"));
    let inside = run(
        &fixture,
        &[
            "workflow",
            "resume",
            "job",
            "--config-path",
            "job/config.toml",
            "--review-source",
        ],
    );
    assert!(!inside.status.success());
    let untrusted_runtime = fixture.0.join("unused-runtime");
    let modified = fs::read_to_string(&settings).unwrap().replace(
        fixture.0.join("runtime").to_str().unwrap(),
        untrusted_runtime.to_str().unwrap(),
    );
    fs::write(&settings, modified).unwrap();
    let refused = run(&fixture, &["workflow", "resume", "job", "--review-source"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("runtime.home"));
    assert_eq!(before, request_count(&fixture));
    success(run(
        &fixture,
        &[
            "workflow",
            "resume",
            "job",
            "--review-source",
            "--retranslate",
            "--config-path",
            "config.toml",
        ],
    ));
    assert_eq!(before + 4, request_count(&fixture));
    assert!(!untrusted_runtime.exists());

    let alias = fixture.0.join("config-alias.toml");
    fs::hard_link(&settings, &alias).unwrap();
    let aliased = run(
        &fixture,
        &[
            "workflow",
            "resume",
            "job",
            "--review-source",
            "--config-path",
            "config-alias.toml",
        ],
    );
    assert!(!aliased.status.success());
    assert!(String::from_utf8_lossy(&aliased.stderr).contains("outside the caption project"));
    let default = fixture.0.join(".lilac/lilaccaps/lilaccaps.toml");
    fs::remove_file(&default).unwrap();
    std::os::unix::fs::symlink(&settings, default).unwrap();
    let implicit = run(&fixture, &["workflow", "resume", "job", "--review-source"]);
    assert!(!implicit.status.success());
    assert!(String::from_utf8_lossy(&implicit.stderr).contains("outside the caption project"));
    assert_eq!(before + 4, request_count(&fixture));
}

#[test]
fn legacy_asr_recovery_checks_model_paths_against_local_settings_before_starting_a_backend() {
    let fixture = fixture();
    success(start(&fixture, &[]));
    let manifest = fixture.0.join("job/project.json");
    let mut project: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    project["format_version"] = 1.into();
    project.as_object_mut().unwrap().remove("raw_source");
    project["raw_sha256"] = Value::Null;
    project["source"] = Value::Null;
    project["target"] = Value::Null;
    fs::write(&manifest, serde_json::to_vec(&project).unwrap()).unwrap();
    fs::remove_file(fixture.0.join("job/raw.srt")).unwrap();
    let snapshot = fixture.0.join("job/config.toml");
    let mut config: toml::Value = toml::from_str(&fs::read_to_string(&snapshot).unwrap()).unwrap();
    config["transcribe"]["engine"] = "faster-whisper".into();
    config["transcribe"]["model"]["id"] = "local-directory-only".into();
    let untrusted_model = fixture.0.join("unexpected-model-path");
    config["transcribe"]["model"]
        .as_table_mut()
        .unwrap()
        .insert("path".into(), untrusted_model.to_str().unwrap().into());
    fs::write(&snapshot, toml::to_string(&config).unwrap()).unwrap();
    let before = request_count(&fixture);
    let denied = run(&fixture, &["workflow", "resume", "job", "--transcribe"]);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("transcribe.model.path"));
    let updated: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(updated["raw_source"], "transcription");
    let retry = run(
        &fixture,
        &["workflow", "resume", "job", "--config-path", "config.toml"],
    );
    assert!(!retry.status.success());
    let error = String::from_utf8_lossy(&retry.stderr);
    assert!(
        error.contains("unsupported faster-whisper model id"),
        "{error}"
    );
    assert!(!error.contains("workflow_stage = transcribe"));
    assert!(!untrusted_model.exists());
    assert_eq!(request_count(&fixture), before);
}

#[test]
fn uncertain_wording_survives_revisions_and_current_target_edits_require_fresh_review() {
    let fixture = fixture();
    fs::write(
        fixture.0.join("source.srt"),
        "7\n00:00:00,123 --> 00:00:01,987\nMara paid $20.\n\n",
    )
    .unwrap();
    fs::write(fixture.0.join("mock-codex"), r#"#!/usr/bin/env python3
import json, os, pathlib, sys
if sys.argv[1:] == ['exec', '--help']:
    print('--ignore-user-config --sandbox --ephemeral --skip-git-repo-check --config --output-schema --output-last-message --model'); sys.exit(0)
if sys.argv[1:] == ['login', 'status']:
    print('Logged in using ChatGPT'); sys.exit(0)
root = pathlib.Path(os.environ["WORKFLOW_FIXTURE"])
data = json.loads(sys.stdin.read().split("Input JSON:\n", 1)[1])
log = root / "quality-prompts"
first = not log.exists()
with log.open("a") as f:
    f.write(json.dumps(data) + "\n")
cue = data["cues"][0]
issues = []
if data["task"] == "transcription":
    text = cue["source_text"].replace("Mara", "Nara")
    if first:
        issues = [{"cue_id":7, "kind":"uncertain_transcript", "message":"Check the name against the recording."}]
else:
    text = "玛拉支付20美元" + ("。" if data["stage"] == "verify" else "")
    if data["stage"] == "generate" and not (root / "second").exists():
        issues = [{"cue_id":7, "kind":"number_mismatch", "message":"Check which person paid this amount."}]
response = {"cues":[{"cue_id":7,"text":text}],"issues":issues}
pathlib.Path(sys.argv[sys.argv.index("--output-last-message")+1]).write_text(json.dumps(response))
"#).unwrap();
    success(start(&fixture, &[]));
    let source = PathBuf::from(status(&fixture)["source_subtitles"].as_str().unwrap());
    let srt = fs::read_to_string(&source).unwrap();
    assert!(srt.contains("Mara paid $20."));
    fs::write(&source, srt.replace("paid", "already paid")).unwrap();
    fs::write(fixture.0.join("second"), "").unwrap();
    success(run(
        &fixture,
        &["workflow", "resume", "job", "--review-source"],
    ));

    let prompts: Vec<Value> = fs::read_to_string(fixture.0.join("quality-prompts"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(prompts.len(), 8);
    for prompt in &prompts[1..] {
        assert_eq!(prompt["cues"][0]["original_text"], "Mara paid $20.");
        assert!(
            prompt["known_issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|issue| issue["kind"] == "uncertain_transcript")
        );
        if prompt["stage"] == "verify" {
            assert!(prompt["cues"][0]["draft_text"].is_string());
        }
    }
    assert_eq!(
        prompts[4]["cues"][0]["source_text"],
        "Mara already paid $20."
    );
    let state = status(&fixture);
    let messages = state["issues"].as_array().unwrap();
    assert!(messages.iter().any(|issue| issue["stage"] == "target"
        && issue["message"] == "Check which person paid this amount."));
    assert_eq!(
        messages
            .iter()
            .filter(|issue| issue["kind"] == "uncertain_transcript")
            .count(),
        1
    );
    let report: Value =
        serde_json::from_slice(&fs::read(fixture.0.join("job/source-0002/review.json")).unwrap())
            .unwrap();
    assert_eq!(report["original_wording"]["7"], "Mara paid $20.");
    let target_report: Value =
        serde_json::from_slice(&fs::read(fixture.0.join("job/target-0002/review.json")).unwrap())
            .unwrap();
    assert!(
        target_report["source_issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["kind"] == "uncertain_transcript")
    );
    assert_eq!(target_report["original_wording"]["7"], "Mara paid $20.");

    accept(&fixture);
    let target = selected(&fixture);
    let old = fs::read_to_string(&target).unwrap();
    fs::write(&target, old.replace("20美元", "200欧元")).unwrap();
    let changed = status(&fixture);
    assert_eq!(changed["state"], "review_required");
    assert!(changed["issues"].as_array().unwrap().iter().any(|issue| {
        issue["stage"] == "target"
            && issue["message"]
                .as_str()
                .unwrap()
                .contains("numeric values")
    }));
    accept(&fixture);
    assert_eq!(status(&fixture)["state"], "accepted");
    let mut manifest: Value =
        serde_json::from_slice(&fs::read(fixture.0.join("job/project.json")).unwrap()).unwrap();
    assert_eq!(
        manifest["acceptance"]["issues_acknowledged"]
            .as_u64()
            .unwrap() as usize,
        changed["issues"].as_array().unwrap().len()
    );
    // Older checkpoints recorded the count alone. Preserve a matching
    // acknowledgement, and request a new one when current checks find more.
    manifest["acceptance"]
        .as_object_mut()
        .unwrap()
        .remove("issues_sha256");
    let project = fixture.0.join("job/project.json");
    fs::write(&project, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert_eq!(status(&fixture)["state"], "accepted");
    manifest["acceptance"]["issues_acknowledged"] = 0.into();
    fs::write(&project, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert_eq!(status(&fixture)["state"], "review_required");
    fs::write(target, old).unwrap();
    let corrected = status(&fixture);
    assert!(
        !corrected["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["message"]
                .as_str()
                .unwrap()
                .contains("numeric values"))
    );
}

#[test]
fn raw_confidence_survives_a_failed_review_and_protects_the_retried_source() {
    let fixture = fixture();
    common::mock_uv(
        &fixture.0.join("uv"),
        r#"echo '{"language":"en","duration":3,"duration_after_vad":2,"segments":[{"text":"Mara paid.","start":0.1,"end":1.8,"words":[{"text":"Mara","start":0.1,"end":0.8,"confidence":0.31},{"text":" paid.","start":0.8,"end":1.8,"confidence":0.99}]}],"second_listens":[{"start":0.1,"end":1.8,"text":"Nara paid."}]}'"#,
    );
    let mock = fixture.0.join("mock-codex");
    fs::write(&mock, "#!/bin/sh\nexit 7\n").unwrap();
    let mut search = vec![fixture.0.clone()];
    search.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let failed = fixture
        .command()
        .env("PATH", std::env::join_paths(search).unwrap())
        .env("HOME", &fixture.0)
        .env_remove("LILACCAPS_HOME")
        .args([
            "workflow",
            "start",
            "input.mp4",
            "--project",
            "job",
            "--engine",
            "faster-whisper",
            "--model",
            "large-v3-turbo",
            "--config-path",
            "config.toml",
        ])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    let project: Value =
        serde_json::from_slice(&fs::read(fixture.0.join("job/project.json")).unwrap()).unwrap();
    assert!(
        project["raw_sha256"].is_string(),
        "{}",
        String::from_utf8_lossy(&failed.stderr)
    );
    let issue = &project["raw_review_issues"][0];
    assert_eq!(issue["kind"], "uncertain_transcript");
    assert!(issue["message"].as_str().unwrap().contains("31%"));
    assert!(issue["message"].as_str().unwrap().contains("Nara paid."));
    // Crash after publishing raw.srt but before confirming its digest. A
    // syntactically valid partial is insufficient evidence to resume review.
    let manifest = fixture.0.join("job/project.json");
    let raw = fixture.0.join("job/raw.srt");
    let complete = fs::read(&raw).unwrap();
    let mut interrupted = project.clone();
    interrupted["pending_raw_sha256"] = interrupted["raw_sha256"].take();
    fs::write(&manifest, serde_json::to_vec(&interrupted).unwrap()).unwrap();
    fs::write(&raw, "1\n00:00:00,100 --> 00:00:01,000\nMara.\n\n").unwrap();
    let partial = run(&fixture, &["workflow", "resume", "job"]);
    assert!(!partial.status.success());
    assert!(String::from_utf8_lossy(&partial.stderr).contains("uncheckpointed raw.srt"));
    fs::write(raw, complete).unwrap();
    fs::write(mock, r#"#!/usr/bin/env python3
import json, pathlib, sys
if sys.argv[1:] == ['exec', '--help']:
    print('--ignore-user-config --sandbox --ephemeral --skip-git-repo-check --config --output-schema --output-last-message --model'); sys.exit(0)
if sys.argv[1:] == ['login', 'status']:
    print('Logged in using ChatGPT'); sys.exit(0)
p = json.loads(sys.stdin.read().split("Input JSON:\n",1)[1])
assert any("31%" in i["message"] and "Nara paid." in i["message"] for i in p["known_issues"])
r = {"cues":[{"cue_id":x["cue_id"],"text":x["source_text"].replace("Mara","Nara")} for x in p["cues"]],"issues":[]}
pathlib.Path(sys.argv[sys.argv.index("--output-last-message")+1]).write_text(json.dumps(r))
"#).unwrap();
    success(run(&fixture, &["workflow", "resume", "job"]));
    let selected = fs::read_to_string(selected(&fixture)).unwrap();
    assert!(selected.contains("Mara paid."));
    assert!(!selected.contains("Nara"));
    assert!(status(&fixture)["issues"].as_array().unwrap().iter().any(|i| i == &serde_json::json!({"stage":"source","cue_id":issue["cue_id"],"kind":issue["kind"],"message":issue["message"]})));
}

#[test]
fn source_only_legacy_workflow_checks_current_facts_and_allows_an_intentional_correction() {
    let fixture = fixture();
    fs::write(
        fixture.0.join("source.srt"),
        "7\n00:00:00,123 --> 00:00:01,987\nWe did not approve $20.\n\n",
    )
    .unwrap();
    success(run(
        &fixture,
        &[
            "workflow",
            "start",
            "input.mp4",
            "--project",
            "job",
            "--subs",
            "source.srt",
            "--config-path",
            "config.toml",
        ],
    ));
    accept(&fixture);
    let path = fixture.0.join("job/project.json");
    let mut legacy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    legacy["format_version"] = 1.into();
    legacy.as_object_mut().unwrap().remove("raw_source");
    legacy["acceptance"]
        .as_object_mut()
        .unwrap()
        .remove("issues_sha256");
    fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert_eq!(status(&fixture)["state"], "accepted");
    let source = selected(&fixture);
    let text = fs::read_to_string(&source).unwrap();
    fs::write(
        &source,
        text.replace("We did not approve $20.", "we did not approve $20!"),
    )
    .unwrap();
    let protected = |s: &Value| {
        s["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["stage"] == "source" && i["kind"] == "meaning_alignment")
    };
    assert!(!protected(&status(&fixture)));
    for edit in ["We did approve $20.", "We did not approve $200."] {
        fs::write(&source, text.replace("We did not approve $20.", edit)).unwrap();
        let s = status(&fixture);
        assert_eq!(s["state"], "review_required");
        assert!(protected(&s));
        accept(&fixture);
        assert_eq!(status(&fixture)["state"], "accepted");
    }
}

#[test]
fn workflow_no_speech_is_durable_and_recovers_only_with_explicit_input() {
    let fixture = fixture();
    let reviewer = fixture.0.join("mock-codex");
    let offline = fixture.0.join("offline-codex");
    fs::rename(&reviewer, &offline).unwrap();
    let silent = fixture.0.join("silent.mp4");
    let result = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(fixture.0.join("input.mp4"))
        .args(["-c:v", "copy", "-af", "volume=0", "-c:a", "aac"])
        .arg(&silent)
        .output()
        .unwrap();
    assert!(result.status.success());
    let start = success(run(
        &fixture,
        &[
            "workflow",
            "start",
            "silent.mp4",
            "--project",
            "job",
            "--config-path",
            "config.toml",
        ],
    ));
    assert!(String::from_utf8_lossy(&start.stdout).contains("state = no_speech"));
    assert_eq!(status(&fixture)["state"], "no_speech");
    assert!(!fixture.0.join("job/raw.srt").exists());
    let resumed = success(run(&fixture, &["workflow", "resume", "job"]));
    assert!(!String::from_utf8_lossy(&resumed.stderr).contains("workflow_stage = transcribe"));
    assert!(
        !run(
            &fixture,
            &["workflow", "accept", "job", "--note", "No cues"]
        )
        .status
        .success()
    );
    let retried = success(run(
        &fixture,
        &["workflow", "resume", "job", "--transcribe"],
    ));
    assert!(String::from_utf8_lossy(&retried.stderr).contains("workflow_stage = transcribe"));
    assert_eq!(status(&fixture)["state"], "no_speech");
    assert!(!fixture.0.join("requests").exists());

    let raw = fixture.0.join("job/raw.srt");
    fs::write(&raw, "uncheckpointed fragment").unwrap();
    success(run(&fixture, &["workflow", "resume", "job"]));
    let refused = run(
        &fixture,
        &["workflow", "resume", "job", "--subs", "source.srt"],
    );
    assert!(!refused.status.success());
    assert_eq!(fs::read_to_string(&raw).unwrap(), "uncheckpointed fragment");
    fs::rename(raw, fixture.0.join("fragment.srt")).unwrap();
    fs::rename(offline, reviewer).unwrap();
    success(run(
        &fixture,
        &["workflow", "resume", "job", "--subs", "source.srt"],
    ));
    assert_eq!(status(&fixture)["state"], "review_required");
    assert_eq!(request_count(&fixture), 2);
}
