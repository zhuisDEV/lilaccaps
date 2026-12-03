use super::*;

#[test]
fn known_import_checks_agent_before_project_creation() {
    let fixture = fixture();
    let path = fixture.0.join("config.toml");
    let config = fs::read_to_string(&path)
        .unwrap()
        .replace("mock-codex", "missing-codex");
    fs::write(path, config).unwrap();
    let output = run(
        &fixture,
        &[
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
        ],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("transcribe.cleanup"));
    assert!(!fixture.0.join("job").exists());
    assert!(!fixture.0.join("requests").exists());
}

#[test]
fn invalid_batch_settings_fail_before_asr_or_project_creation() {
    for stage in ["transcribe.cleanup", "translate"] {
        let fixture = fixture();
        let path = fixture.0.join("config.toml");
        let mut config = fs::read_to_string(&path).unwrap();
        config.push_str(&format!("\n[{stage}.batch]\nconcurrency = 0\n"));
        fs::write(path, config).unwrap();
        let output = run(
            &fixture,
            &[
                "workflow",
                "start",
                "input.mp4",
                "--project",
                "job",
                "--to",
                "zh-hans",
                "--config-path",
                "config.toml",
            ],
        );
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("concurrency"));
        assert!(!fixture.0.join("job").exists());
        assert!(!fixture.0.join("requests").exists());
    }
}

#[test]
fn stage_contexts_are_isolated_and_changes_invalidate_only_dependents() {
    let fixture = fixture();
    fs::write(fixture.0.join("shared.txt"), "shared-terminology").unwrap();
    fs::write(fixture.0.join("source.txt"), "source-only-marker").unwrap();
    fs::write(fixture.0.join("target.txt"), "target-only-marker").unwrap();
    success(start(
        &fixture,
        &[
            "--context-file",
            "shared.txt",
            "--source-context-file",
            "source.txt",
            "--translation-context-file",
            "target.txt",
        ],
    ));
    let payloads = fs::read_to_string(fixture.0.join("payloads.jsonl")).unwrap();
    for line in payloads.lines() {
        let data: Value = serde_json::from_str(line).unwrap();
        let context = data["context_and_glossary"].as_str().unwrap();
        assert!(context.contains("shared-terminology"));
        if data["task"] == "transcription" {
            assert!(context.contains("source-only-marker"));
            assert!(!context.contains("target-only-marker"));
        } else {
            assert!(context.contains("target-only-marker"));
            assert!(!context.contains("source-only-marker"));
        }
    }
    let source = fs::read(fixture.0.join("job/source-0001/captions.srt")).unwrap();
    let manifest = fixture.0.join("job/project.json");
    let mut project: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    project["translation_context"] = Value::String("revised-target-context".into());
    fs::write(manifest, serde_json::to_vec_pretty(&project).unwrap()).unwrap();
    assert_eq!(status(&fixture)["state"], "translation_stale");
    success(run(&fixture, &["workflow", "resume", "job"]));
    assert_eq!(request_count(&fixture), 6);
    assert_eq!(
        fs::read(fixture.0.join("job/source-0001/captions.srt")).unwrap(),
        source
    );
    assert!(fixture.0.join("job/target-0002/captions.srt").exists());
}

#[test]
fn reviewed_import_is_explicit_and_translation_remains_verified() {
    let fixture = fixture();
    success(start(&fixture, &["--subs-reviewed"]));
    assert_eq!(request_count(&fixture), 2);
    let report: Value =
        serde_json::from_slice(&fs::read(fixture.0.join("job/source-0001/review.json")).unwrap())
            .unwrap();
    assert_eq!(report["model"], "provided-reviewed-source");
    assert_eq!(report["generation_passes"], 0);
    let target: Value =
        serde_json::from_slice(&fs::read(fixture.0.join("job/target-0001/review.json")).unwrap())
            .unwrap();
    assert_eq!(target["verification_passes"], 1);
}

#[test]
fn new_qa_findings_require_reacceptance_without_rerunning_models() {
    let fixture = fixture();
    success(start(&fixture, &[]));
    accept(&fixture);
    assert_eq!(status(&fixture)["state"], "accepted");
    let path = fixture.0.join("job/config.toml");
    let config = fs::read_to_string(&path).unwrap();
    let revised = config.replace("min_duration_ms = 800", "min_duration_ms = 1200");
    assert_ne!(revised, config);
    fs::write(path, revised).unwrap();
    assert_eq!(status(&fixture)["state"], "review_required");
    assert!(
        !run(&fixture, &["workflow", "render", "job"])
            .status
            .success()
    );
    success(run(&fixture, &["workflow", "resume", "job"]));
    assert_eq!(request_count(&fixture), 4);
    accept(&fixture);
    assert_eq!(status(&fixture)["state"], "accepted");
}

#[test]
fn old_project_without_new_context_and_settings_fields_still_loads() {
    let fixture = fixture();
    success(start(&fixture, &[]));
    let manifest = fixture.0.join("job/project.json");
    let mut project: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    for key in [
        "source_context",
        "translation_context",
        "source_pre_reviewed",
    ] {
        project.as_object_mut().unwrap().remove(key);
    }
    for stage in ["source", "target"] {
        project[stage]
            .as_object_mut()
            .unwrap()
            .remove("settings_sha256");
    }
    fs::write(manifest, serde_json::to_vec_pretty(&project).unwrap()).unwrap();
    assert_eq!(status(&fixture)["state"], "review_required");
    success(run(&fixture, &["workflow", "resume", "job"]));
    assert_eq!(request_count(&fixture), 4);
}

#[test]
fn reviewed_import_needs_no_agent_until_an_explicit_source_pass() {
    let fixture = fixture();
    let agent = fixture.0.join("mock-codex");
    let offline = fixture.0.join("offline");
    fs::rename(&agent, &offline).unwrap();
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
            "--subs-reviewed",
            "--config-path",
            "config.toml",
        ],
    ));
    assert!(!fixture.0.join("requests").exists());
    assert_eq!(status(&fixture)["state"], "review_required");
    accept(&fixture);
    assert_eq!(status(&fixture)["state"], "accepted");
    fs::rename(offline, agent).unwrap();
    success(run(
        &fixture,
        &["workflow", "resume", "job", "--review-source"],
    ));
    assert_eq!(request_count(&fixture), 2);
    assert_eq!(status(&fixture)["state"], "review_required");
    let project: Value =
        serde_json::from_slice(&fs::read(fixture.0.join("job/project.json")).unwrap()).unwrap();
    assert_eq!(project["source_pre_reviewed"], false);
}

#[test]
fn project_cannot_select_a_different_agent_home_or_batch_budget_on_resume() {
    let fixture = fixture();
    let trusted = fixture.0.join("profile");
    fs::create_dir(&trusted).unwrap();
    let local = fixture.0.join("config.toml");
    let mut config = fs::read_to_string(&local).unwrap().replace(
        "[translate]",
        &format!("[translate]\ncodex_home = {trusted:?}"),
    );
    config.push_str("\n[translate.batch]\nmax_requests = 8\n");
    fs::write(&local, &config).unwrap();
    fs::copy(&local, fixture.0.join(".lilac/lilaccaps/lilaccaps.toml")).unwrap();
    let mock = fixture.0.join("mock-codex");
    let script = fs::read_to_string(&mock).unwrap().replace(
        "cues = []",
        "if payload['task'] == 'translation': assert pathlib.Path(os.environ['CODEX_HOME']) == root / 'profile'\ncues = []",
    );
    fs::write(mock, script).unwrap();
    success(start(&fixture, &[]));
    let file = fixture.0.join("job/config.toml");
    let original = fs::read_to_string(&file).unwrap();
    let requested = fixture.0.join("project-untrusted-profile");
    let tampered = original.replace(
        &format!("codex_home = {trusted:?}"),
        &format!("codex_home = {requested:?}"),
    );
    assert_ne!(tampered, original);
    fs::write(&file, &tampered).unwrap();
    let n = request_count(&fixture);
    let denied = run(&fixture, &["workflow", "resume", "job", "--retranslate"]);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("translate.codex_home"));
    let over_budget = original.replace("max_requests = 8", "max_requests = 1024");
    assert_ne!(over_budget, original);
    fs::write(&file, &over_budget).unwrap();
    let denied = run(&fixture, &["workflow", "resume", "job", "--retranslate"]);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("translate.batch"));
    assert_eq!(request_count(&fixture), n);
    fs::write(
        file,
        tampered.replace("max_requests = 8", "max_requests = 1"),
    )
    .unwrap();
    success(run(
        &fixture,
        &[
            "workflow",
            "resume",
            "job",
            "--retranslate",
            "--config-path",
            "config.toml",
        ],
    ));
    assert_eq!(request_count(&fixture), n + 2);
    assert!(!requested.exists());
}
