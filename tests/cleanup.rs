#![cfg(unix)]
mod common;

use common::Fixture;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn executable(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn standalone_cleanup_keeps_timing_local_and_short_answers_intact() {
    let fixture = Fixture::new();
    let tools = fixture.0.join("tools");
    fs::create_dir(&tools).unwrap();
    let mut paths = vec![tools.clone()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    common::mock_uv(
        &tools.join("uv"),
        r#"cp "$LILACCAPS_FIXTURE_HELPER" "$FIXTURE_ROOT/received-helper.py"
cp "$LILACCAPS_FIXTURE_HELPER.lock" "$FIXTURE_ROOT/received-helper.py.lock"
printf '%s\n' '{"language":"en","duration":2,"duration_after_vad":1,"segments":[{"text":"yes","start":0.12,"end":1.5}],"words":[]}'
"#,
    );
    let agent = tools.join("review");
    executable(
        &agent,
        r#"#!/usr/bin/env python3
import json, pathlib, sys
if sys.argv[1:] == ["exec", "--help"]:
    print("--ignore-user-config --sandbox --ephemeral --skip-git-repo-check --config --output-schema --output-last-message --model")
    sys.exit(0)
if sys.argv[1:] == ["login", "status"]:
    print("Logged in using ChatGPT")
    sys.exit(0)
assert sys.argv[sys.argv.index("--model") + 1] == "gpt-6.1-terra"
assert 'model_reasoning_effort="medium"' in sys.argv
prompt = json.loads(sys.stdin.read().split("Input JSON:\n", 1)[1])
assert all(key not in json.dumps(prompt) for key in ['"start_ms"', '"end_ms"'])
cue_id = prompt["cues"][0]["cue_id"]
assert prompt["cues"][0]["source_text"] == "yes"
response = {"cues": [{"cue_id": cue_id, "text": "no"}],
            "issues": [{"cue_id": cue_id, "kind": "uncertain_transcript",
                        "message": "Private phrase from the recording"}]}
pathlib.Path(sys.argv[sys.argv.index("--output-last-message") + 1]).write_text(json.dumps(response))
"#,
    );
    let config = fixture.0.join("config.toml");
    fs::write(&config, format!(
        "[runtime]\nhome = {:?}\n[agent]\nskill_path = {:?}\n[release]\n[transcribe]\nengine = \"faster-whisper\"\n[transcribe.model]\nid = \"large-v3-turbo\"\n[transcribe.cleanup]\ncommand = {:?}\n",
        fixture.0.join("runtime"), fixture.0.join("SKILL.md"), agent
    )).unwrap();
    let audio = fixture.0.join("input.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut wav = hound::WavWriter::create(&audio, spec).unwrap();
    for i in 0..32000 {
        let sample = (i as f32 * std::f32::consts::TAU * 440.0 / 16000.0).sin() * 4000.0;
        wav.write_sample(sample as i16).unwrap();
    }
    wav.finalize().unwrap();
    let delayed = fixture.0.join("input.mkv");
    let render = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "color=s=32x16:r=1:d=1",
            "-itsoffset",
            "60",
            "-i",
        ])
        .arg(&audio)
        .args(["-c:v", "ffv1", "-c:a", "pcm_s16le"])
        .arg(&delayed)
        .output()
        .unwrap();
    assert!(
        render.status.success(),
        "{}",
        String::from_utf8_lossy(&render.stderr)
    );

    let tool_path = std::env::join_paths(paths).unwrap();
    let transcribe = |input: &Path| {
        let mut command = fixture.command();
        command
            .env("PATH", &tool_path)
            .env("FIXTURE_ROOT", &fixture.0)
            .arg("transcribe")
            .arg(input)
            .arg("--config-path")
            .arg(&config);
        command
    };
    let baseline = fixture.0.join("raw.srt");
    let raw = transcribe(&audio)
        .arg("--output")
        .arg(&baseline)
        .output()
        .unwrap();
    assert!(
        raw.status.success(),
        "{}",
        String::from_utf8_lossy(&raw.stderr)
    );
    let output = fixture.0.join("input.srt");
    fs::write(&output, "old captions").unwrap();
    fs::set_permissions(&output, fs::Permissions::from_mode(0o640)).unwrap();
    let result = transcribe(&delayed).arg("--cleanup").output().unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(
        fs::read(fixture.0.join("received-helper.py")).unwrap(),
        include_bytes!("../python/faster_whisper_helper.py")
    );
    assert_eq!(
        fs::read(fixture.0.join("received-helper.py.lock")).unwrap(),
        include_bytes!("../python/faster_whisper_helper.py.lock")
    );
    assert!(result.status.success(), "{stderr}");
    assert!(stderr.contains("cleanup_review_issues = 2"), "{stderr}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("qa_warning_count = 2"));
    assert!(!stderr.contains("Private phrase"));
    assert!(!String::from_utf8_lossy(&result.stdout).contains("Private phrase"));
    assert_eq!(
        fs::metadata(&output).unwrap().permissions().mode() & 0o777,
        0o640
    );
    let captions = fs::read_to_string(output).unwrap();
    let raw = fs::read_to_string(baseline).unwrap();
    assert!(raw.lines().nth(1).unwrap().starts_with("00:00:00,"));
    assert_eq!(captions, raw.replace("00:00:", "00:01:"));
    assert_eq!(captions.lines().nth(2), Some("yes"));
}
