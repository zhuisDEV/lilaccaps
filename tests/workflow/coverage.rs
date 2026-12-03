use super::*;

fn noisy_media(fixture: &Fixture) {
    let mut writer = hound::WavWriter::create(
        fixture.0.join("noisy.wav"),
        hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    let mut rng = 9021_u32;
    for i in 0..16_000 * 8 {
        rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = f64::from((rng >> 24) as i16 - 128);
        let tone = if (i / 3200) % 2 == 0 { 125.0 } else { 0.0 };
        let sample = if i >= 16_000 * 6 {
            0.0
        } else {
            noise + tone * (std::f64::consts::TAU * i as f64 / 80.0).sin()
        };
        writer.write_sample(sample as i16).unwrap();
    }
    writer.finalize().unwrap();
    let result = Command::new("ffmpeg")
        .current_dir(&fixture.0)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=s=32x16:r=1:d=10",
            "-itsoffset",
            "2",
            "-i",
            "noisy.wav",
            "-c:v",
            "ffv1",
            "-c:a",
            "pcm_s16le",
            "noisy.mkv",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    common::mock_uv(
        &fixture.0.join("uv"),
        r#"cat "$WORKFLOW_FIXTURE/helper.json""#,
    );
}

fn run_mock(fixture: &Fixture, args: &[&str]) -> Output {
    let mut search = vec![fixture.0.clone()];
    search.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    fixture
        .command()
        .env("HOME", &fixture.0)
        .env_remove("LILACCAPS_HOME")
        .env("WORKFLOW_FIXTURE", &fixture.0)
        .env("PATH", std::env::join_paths(search).unwrap())
        .args(args)
        .output()
        .unwrap()
}

fn helper(fixture: &Fixture, vad: f64, segments: Value) {
    let response = serde_json::json!({"duration":8.0, "duration_after_vad":vad, "language":"en", "segments":segments});
    fs::write(
        fixture.0.join("helper.json"),
        serde_json::to_vec(&response).unwrap(),
    )
    .unwrap();
}

const COVERAGE_WARNING: &str = "Possible missed speech in noisy audio at 00:00:02,000–00:00:08,000. Listen there to check what was said.";

const TRANSCRIBE: &[&str] = &[
    "transcribe",
    "noisy.mkv",
    "--output",
    "existing.srt",
    "--config-path",
    "config.toml",
    "--engine",
    "faster-whisper",
    "--model",
    "large-v3-turbo",
    "--cleanup",
];
const START: &[&str] = &[
    "workflow",
    "start",
    "noisy.mkv",
    "--project",
    "job",
    "--config-path",
    "config.toml",
    "--engine",
    "faster-whisper",
    "--model",
    "large-v3-turbo",
    "--to",
    "zh-hans",
];

#[test]
fn zero_cues_with_noisy_coverage_gaps_preserve_existing_captions_and_resume_offline() {
    let fixture = fixture();
    noisy_media(&fixture);
    let existing = fixture.0.join("existing.srt");
    fs::write(&existing, "keep existing captions").unwrap();
    for vad in [0.0, 5.0] {
        helper(&fixture, vad, serde_json::json!([]));
        let output = run_mock(&fixture, TRANSCRIBE);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("status = coverage_review_required"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains(COVERAGE_WARNING));
        assert_eq!(
            fs::read_to_string(&existing).unwrap(),
            "keep existing captions"
        );
    }
    let started = success(run_mock(&fixture, START));
    assert!(String::from_utf8_lossy(&started.stdout).contains("coverage_gaps = 1"));
    let first = status(&fixture);
    assert_eq!(first["state"], "coverage_review_required");
    assert_eq!(first["coverage_gaps"]["intervals"][0]["start_ms"], 2000);
    assert_eq!(first["coverage_gaps"]["intervals"][0]["end_ms"], 8000);
    assert!(first["raw_subtitles"].is_null() && first["issues"].as_array().unwrap().is_empty());
    assert!(!fixture.0.join("job/raw.srt").exists());
    assert!(
        fs::read_to_string(fixture.0.join("job/review.md"))
            .unwrap()
            .contains(COVERAGE_WARNING)
    );
    fs::remove_file(fixture.0.join("helper.json")).unwrap();
    success(run_mock(&fixture, &["workflow", "resume", "job"]));
    let failed = run_mock(&fixture, &["workflow", "resume", "job", "--transcribe"]);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("faster-whisper helper failed"));
    assert_eq!(status(&fixture), first);
    success(run_mock(
        &fixture,
        &[
            "workflow",
            "resume",
            "job",
            "--subs",
            "source.srt",
            "--subs-reviewed",
        ],
    ));
    let receipt: Value =
        serde_json::from_slice(&fs::read(fixture.0.join("job/source-0001/review.json")).unwrap())
            .unwrap();
    assert_eq!(receipt["generation_passes"], 0);
    assert_eq!(receipt["review_mode"], "provided_reviewed");
    let imported = status(&fixture);
    assert_eq!(imported["state"], "review_required");
    assert!(imported["issues"].as_array().unwrap().iter().any(|issue| {
        issue["kind"] == "coverage_gap"
            && issue["message"]
                .as_str()
                .unwrap()
                .contains(COVERAGE_WARNING)
    }));
}

#[test]
fn partial_coverage_gap_reaches_source_and_bilingual_review_at_original_media_times() {
    let fixture = fixture();
    noisy_media(&fixture);
    helper(
        &fixture,
        1.5,
        serde_json::json!([{"start":6.5,"end":8.0,"text":"Synthetic private sample."}]),
    );
    // Both passes, including the independent bilingual verification, must see
    // the original local finding, without being asked to manufacture any text.
    let mock = fixture.0.join("mock-codex");
    let source = fs::read_to_string(&mock).unwrap().replace("cues = []",
        &format!("assert any(i['kind'] == 'coverage_gap' and i['message'] == '{COVERAGE_WARNING}' for i in payload['known_issues'])\ncues = []"));
    fs::write(mock, source).unwrap();
    let output = success(run_mock(&fixture, TRANSCRIBE));
    assert_eq!(request_count(&fixture), 2);
    let warnings = String::from_utf8_lossy(&output.stderr);
    assert!(warnings.contains(COVERAGE_WARNING), "{warnings}");
    assert!(!warnings.contains("Synthetic private sample"));
    let srt = fs::read_to_string(fixture.0.join("existing.srt")).unwrap();
    assert!(
        srt.contains("00:00:08,500 --> 00:00:10,000\nSynthetic private sample."),
        "{srt}"
    );

    success(run_mock(&fixture, START));
    assert_eq!(request_count(&fixture), 6);
    let current = status(&fixture);
    assert_eq!(
        current["coverage_gaps"]["intervals"],
        serde_json::json!([{"start_ms": 2000, "end_ms": 8000}])
    );
    let issue = current["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "coverage_gap")
        .unwrap();
    assert_eq!(issue["cue_id"], 1);
    assert_eq!(issue["message"], COVERAGE_WARNING);
    for (kind, field) in [("source", "issues"), ("target", "source_issues")] {
        let report: Value = serde_json::from_slice(
            &fs::read(fixture.0.join(format!("job/{kind}-0001/review.json"))).unwrap(),
        )
        .unwrap();
        assert!(
            report[field]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["kind"] == "coverage_gap" && i["message"] == issue["message"])
        );
        if kind == "source" {
            assert!(report["original_wording"].is_null());
        }
    }
    assert_eq!(
        fs::read_to_string(current["source_subtitles"].as_str().unwrap()).unwrap(),
        srt
    );

    let source_path = PathBuf::from(current["source_subtitles"].as_str().unwrap());
    fs::write(&source_path, srt.replacen("1\n", "7\n", 1)).unwrap();
    let updated = status(&fixture);
    assert!(
        updated["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "coverage_gap" && i["cue_id"] == 7)
    );
    success(run_mock(
        &fixture,
        &["workflow", "resume", "job", "--review-source"],
    ));
    let report: Value =
        serde_json::from_slice(&fs::read(fixture.0.join("job/target-0002/review.json")).unwrap())
            .unwrap();
    assert!(
        report["source_issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "coverage_gap"
                && i["cue_id"] == 7
                && i["message"] == issue["message"])
    );
}
