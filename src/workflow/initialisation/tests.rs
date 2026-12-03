use super::*;

fn staged_fallback(destination: &Path) -> ScopedTempPath {
    let stage =
        ScopedTempPath::directory(parent_dir(destination), &start_prefix(destination).unwrap())
            .unwrap();
    let project = stage.path().join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join(".lock"), "").unwrap();
    fs::write(project.join(CONFIG), "project config").unwrap();
    fs::write(project.join(RAW), "imported captions").unwrap();
    let media = parent_dir(destination).join("recording");
    fs::write(&media, "recording").unwrap();
    let manifest = serde_json::json!({
        "format_version": 2, "created_with": "test", "media": media,
        "media_sha256": file_sha256(&media).unwrap(), "duration_seconds": 1.0,
        "target_language": null, "context": "", "watermark": null, "raw_source": "imported",
        "raw_sha256": file_sha256(&project.join(RAW)).unwrap(),
        "source": null, "target": null, "acceptance": null, "renders": []
    });
    atomic_write(
        &project.join(MANIFEST),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    stage
}

#[test]
fn interrupted_fallback_retains_a_verified_resumable_project_without_touching_the_reservation() {
    let tmp = ScopedTempPath::directory(&std::env::temp_dir(), "fallback-project-test").unwrap();
    let destination = tmp.path().join("captions");
    let stage = staged_fallback(&destination);
    let recovery = stage.path().join("project");
    let error = fallback_start(stage, &destination, |_, destination| {
        fs::create_dir(destination)?;
        fs::write(destination.join("notes"), "other writer")?;
        bail!("interrupted during publication")
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains(&recovery.display().to_string()));
    let retry = initialise(&destination, |_| {
        panic!("must not replace an ambiguous directory")
    })
    .unwrap_err();
    assert!(retry.to_string().contains(&recovery.display().to_string()));
    assert!(
        project_path(&destination)
            .unwrap_err()
            .to_string()
            .contains(&recovery.display().to_string())
    );
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(destination.join("notes")).unwrap(),
        "other writer"
    );
    let resolved = lock_for_resume(&destination).unwrap();
    assert_eq!(resolved.path, recovery.canonicalize().unwrap());
    drop(resolved);
    assert!(
        !destination.join(".lock").exists(),
        "an ambiguous directory must stay untouched"
    );
    let project = load_project(&recovery).unwrap();
    verify_raw(&recovery, &project).unwrap();
    verify_media(&project).unwrap();
    fs::write(recovery.join(RAW), "modified").unwrap();
    assert!(
        check_initial_recovery(&destination).is_ok(),
        "modified staging cannot be offered for recovery"
    );
}

#[test]
fn resume_completes_only_a_matching_reservation_and_starts_in_the_sibling_if_contents_changed() {
    for substitution in [false, true] {
        let tmp = ScopedTempPath::directory(&std::env::temp_dir(), "resume-copy-test").unwrap();
        let destination = tmp.path().join("captions");
        let stage = staged_fallback(&destination);
        let recovery = stage.path().join("project");
        let proof = stage.path().join("ready.sha256");
        let digest = directory_sha256(&recovery).unwrap();
        assert!(
            fallback_start(stage, &destination, |prepared, public| {
                create_private_directory(public)?;
                fs::write(public.join(".lock"), reservation_claim(prepared)?)?;
                fs::copy(prepared.join(CONFIG), public.join(CONFIG))?;
                if substitution {
                    fs::write(public.join(CONFIG), "unrelated replacement")?;
                }
                bail!("interrupted before raw captions and manifest")
            })
            .is_err()
        );
        let resolved = lock_for_resume(&destination).unwrap();
        if substitution {
            assert_eq!(resolved.path, recovery.canonicalize().unwrap());
            assert_eq!(
                fs::read_to_string(destination.join(CONFIG)).unwrap(),
                "unrelated replacement"
            );
            assert!(!destination.join(RAW).exists());
            resolved.finish();
            assert!(!proof.exists());
            assert!(recovery.join(MANIFEST).exists());
        } else {
            assert_eq!(resolved.path, destination.canonicalize().unwrap());
            assert_eq!(directory_sha256(&destination).unwrap(), digest);
            assert!(!recovery.exists());
            assert!(!proof.exists());
            verify_raw(&destination, &load_project(&destination).unwrap()).unwrap();
        }
    }
}

#[cfg(unix)]
#[test]
fn workflow_resume_finishes_an_interrupted_start_with_the_verified_sibling() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = ScopedTempPath::directory(&std::env::temp_dir(), "workflow-resume-start").unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let destination = root.join("captions");
    let stage = staged_fallback(&destination);
    let prepared = stage.path().join("project");
    let proof = stage.path().join("ready.sha256");
    let reviewer = root.join("mock-reviewer");
    fs::write(
        &reviewer,
        include_str!("../../../tests/common/echo_review.py"),
    )
    .unwrap();
    fs::set_permissions(&reviewer, fs::Permissions::from_mode(0o755)).unwrap();
    let config = root.join("trusted.toml");
    fs::write(&config, format!(
        "[runtime]\nhome = {:?}\n[agent]\nskill_path = {:?}\n[release]\n[transcribe.model]\nid = \"base\"\n[transcribe.cleanup]\ncommand = {reviewer:?}\nmodel = \"gpt-5.6-terra\"\n",
        root.join("runtime"), root.join("skill.md")
    )).unwrap();
    fs::copy(&config, prepared.join(CONFIG)).unwrap();
    fs::write(
        prepared.join(RAW),
        "1\n00:00:00,100 --> 00:00:00,900\nHello.\n",
    )
    .unwrap();
    let mut project = load_project(&prepared).unwrap();
    project.raw_sha256 = Some(file_sha256(&prepared.join(RAW)).unwrap());
    save_project(&prepared, &project).unwrap();
    assert!(
        fallback_start(stage, &destination, |_, public| {
            create_private_directory(public)?;
            fs::write(public.join("notes"), "other writer")?;
            bail!("interrupted before a claim")
        })
        .is_err()
    );
    let status = crate::workflow::resume(WorkflowProjectArgs {
        project: destination.clone(),
        config_path: Some(config),
        subs: None,
        subs_reviewed: false,
        transcribe: false,
        review_source: false,
        retranslate: false,
    })
    .unwrap();
    assert_eq!(status.state, "review_required");
    assert_eq!(status.project, prepared);
    assert!(status.source_subtitles.unwrap().is_file());
    assert!(!proof.exists());
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(destination.join("notes")).unwrap(),
        "other writer"
    );
}

#[test]
fn fallback_publishes_a_complete_project_and_preserves_preexisting_files() {
    let tmp = ScopedTempPath::directory(&std::env::temp_dir(), "copy-project-test").unwrap();
    let destination = tmp.path().join("captions");
    let stage = staged_fallback(&destination);
    let prepared = stage.path().join("project");
    let original = directory_sha256(&prepared).unwrap();
    let lock = fallback_start(stage, &destination, copy_initial_project).unwrap();
    assert_eq!(directory_sha256(&destination).unwrap(), original);
    assert!(!prepared.exists());
    assert!(lock_project(&destination).is_err());
    drop(lock);
    fs::write(destination.join("notes"), "user notes").unwrap();
    let before = directory_sha256(&destination).unwrap();
    let stage = staged_fallback(&destination);
    assert!(fallback_start(stage, &destination, copy_initial_project).is_err());
    assert_eq!(directory_sha256(&destination).unwrap(), before);
}

#[test]
fn initial_project_is_visible_only_when_complete_and_never_replaces_a_racing_directory() {
    let tmp = ScopedTempPath::directory(&std::env::temp_dir(), "initial-project-test").unwrap();
    let dest = tmp.path().join("project");
    let failure = initialise(&dest, |stage| {
        fs::write(stage.join(CONFIG), "partly prepared")?;
        assert!(!dest.exists());
        bail!("interrupted initialisation")
    });
    assert!(failure.is_err());
    assert!(!dest.exists());
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);

    let raced = initialise(&dest, |stage| {
        fs::write(stage.join(MANIFEST), "our manifest")?;
        fs::create_dir(&dest)?;
        fs::write(dest.join("notes"), "the user's project")?;
        Ok(())
    });
    assert!(raced.is_err());
    assert!(!dest.join(MANIFEST).exists());
    assert_eq!(
        fs::read_to_string(dest.join("notes")).unwrap(),
        "the user's project"
    );

    let fresh = tmp.path().join("fresh");
    let lock = initialise(&fresh, |stage| {
        assert!(!fresh.exists());
        fs::write(stage.join(MANIFEST), "complete")?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        fs::read_to_string(fresh.join(MANIFEST)).unwrap(),
        "complete"
    );
    assert!(lock_project(&fresh).is_err());
    drop(lock);
    assert!(lock_project(&fresh).is_ok());
}
