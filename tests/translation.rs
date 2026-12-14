#![cfg(unix)]
mod common;
use common::Fixture;
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn setup(fixture: &Fixture, model: &str, response: &str, exit_code: i32) {
    let command = fixture.0.join("mock-codex");
    fs::write(
        &command,
        format!(
            r#"#!/bin/sh
if [ "$1" = '--version' ]; then printf '%s\n' 'codex-cli fixture'; exit 0; fi
if [ "$1" = 'exec' ] && [ "$2" = '--help' ]; then printf '%s\n' '--ignore-user-config --sandbox --ephemeral --skip-git-repo-check --config --output-schema --output-last-message --model'; exit 0; fi
if [ "$1" = 'login' ] && [ "$2" = 'status' ]; then printf '%s\n' 'Logged in using ChatGPT'; exit 0; fi
printf '%s\n' "$@" > "$TRANSLATE_ARGS"
if [ ! -f "$TRANSLATE_ARGS.generate" ]; then printf '%s\n' "$@" > "$TRANSLATE_ARGS.generate"; fi
output=''
while [ "$#" -gt 0 ]; do
  if [ "$1" = '--output-last-message' ]; then shift; output="$1"; fi
  shift
done
cat > "$TRANSLATE_PROMPT"
printf '%s' '{response}' > "$output"
exit {exit_code}
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(fixture.0.join("config.toml"), format!(
        "[runtime]\nhome = {:?}\n[agent]\nskill_path = {:?}\n[release]\n[transcribe.model]\nid = \"base\"\n[translate]\ncommand = {:?}\nmodel = {:?}\n",
        fixture.0.join("runtime"), fixture.0.join("SKILL.md"), command, model
    )).unwrap();
    fs::write(
        fixture.0.join("input.srt"),
        "1\n00:00:00,123 --> 00:00:01,987\nHello!\n\n",
    )
    .unwrap();
}

fn run(fixture: &Fixture) -> std::process::Output {
    fixture
        .command()
        .env("TRANSLATE_ARGS", fixture.0.join("args"))
        .env("TRANSLATE_PROMPT", fixture.0.join("prompt"))
        .args([
            "translate",
            "input.srt",
            "--config-path",
            "config.toml",
            "--to",
            "zh-hans",
            "--output",
            "output.srt",
        ])
        .output()
        .unwrap()
}

#[test]
fn cached_translation_stays_with_the_effective_codex_profile() {
    let fixture = Fixture::new();
    setup(
        &fixture,
        "gpt-5.6-luna",
        r#"{"cues":[{"cue_id":1,"text":"你好！"}],"issues":[]}"#,
        0,
    );
    let config = fixture.0.join("config.toml");
    for profile in ["first", "second"] {
        fs::create_dir(fixture.0.join(profile)).unwrap();
    }
    std::os::unix::fs::symlink(fixture.0.join("first"), fixture.0.join("alias")).unwrap();
    for (attempt, (inherited, configured, expected_requests)) in [
        ("alias", None, 2),
        ("first", None, 0),
        ("second", None, 2),
        ("second", Some("first"), 0),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(profile) = configured {
            let original = fs::read_to_string(&config).unwrap();
            fs::write(
                &config,
                format!("{original}codex_home = {:?}\n", fixture.0.join(profile)),
            )
            .unwrap();
        }
        let destination = format!("profile-{attempt}.srt");
        let out = fixture
            .command()
            .env("CODEX_HOME", fixture.0.join(inherited))
            .env("TRANSLATE_ARGS", fixture.0.join("args"))
            .env("TRANSLATE_PROMPT", fixture.0.join("prompt"))
            .args([
                "translate",
                "input.srt",
                "--config-path",
                "config.toml",
                "--to",
                "zh-hans",
                "--output",
                &destination,
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(
            &fs::read(fixture.0.join(format!("{destination}.review.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(
            report["targets"][0]["review"]["metrics"]["requests"],
            expected_requests
        );
    }
}

#[test]
fn codex_translation_migrates_gemini_and_preserves_milliseconds() {
    for model in [
        "gemini-3.1-flash-lite",
        "gemini-3.1-flash-lite-preview",
        "openai/gpt-6.1-terra",
    ] {
        let fixture = Fixture::new();
        setup(
            &fixture,
            model,
            r#"{"cues":[{"cue_id":1,"text":"你好！"}],"issues":[]}"#,
            0,
        );
        let output = run(&fixture);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let args = fs::read_to_string(fixture.0.join("args")).unwrap();
        for required in [
            "--model\ngpt-6.1-terra\n",
            "model_reasoning_effort=\"medium\"",
            "--ignore-user-config",
            "forced_login_method=\"chatgpt\"",
            "--sandbox\nread-only\n",
            "--ephemeral",
        ] {
            assert!(args.contains(required), "missing {required}: {args}");
        }
        assert!(
            fs::read_to_string(fixture.0.join("args.generate"))
                .unwrap()
                .contains("--model\ngpt-6.1-terra\n")
        );
        let report: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(fixture.0.join("output.srt.review.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(report["targets"][0]["review"]["generation_passes"], 1);
        assert_eq!(report["targets"][0]["review"]["verification_passes"], 1);
        assert_eq!(report["targets"][0]["review"]["review_mode"], "text_only");
        assert_eq!(report["targets"][0]["review"]["model"], "gpt-6.1-terra");
        assert_eq!(
            report["targets"][0]["review"]["verification_model"],
            "gpt-6.1-terra"
        );
        let srt = fs::read_to_string(fixture.0.join("output.srt")).unwrap();
        let expected_hash: String = Sha256::digest(srt.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(report["output_sha256"], expected_hash);
        assert!(srt.contains("00:00:00,123 --> 00:00:01,987\nHello!\n你好！"));
        assert!(
            fs::read_to_string(fixture.0.join("prompt"))
                .unwrap()
                .contains("Hello!")
        );
        assert_eq!(
            fs::read_dir(fixture.0.join("runtime/tmp")).unwrap().count(),
            0
        );
    }
}

#[test]
fn bad_translation_never_overwrites_existing_output() {
    for (response, exit_code) in [
        (r#"{"cues":[],"issues":[]}"#, 0),
        (r#"{"cues":[{"cue_id":1,"text":" "}],"issues":[]}"#, 0),
        ("malformed", 0),
        (r#"{"cues":[{"cue_id":1,"text":"你好"}],"issues":[]}"#, 1),
    ] {
        let fixture = Fixture::new();
        setup(&fixture, "gpt-5.6-luna", response, exit_code);
        fs::write(fixture.0.join("output.srt"), "existing output").unwrap();
        fs::write(fixture.0.join("output.srt.review.json"), "existing review").unwrap();
        assert!(!run(&fixture).status.success());
        assert_eq!(
            fs::read_to_string(fixture.0.join("output.srt")).unwrap(),
            "existing output"
        );
        assert_eq!(
            fs::read_to_string(fixture.0.join("output.srt.review.json")).unwrap(),
            "existing review"
        );
    }
}

#[test]
fn explicit_effort_is_forwarded_and_invalid_effort_fails_before_launch() {
    for effort in ["high", "ultra"] {
        let fixture = Fixture::new();
        setup(
            &fixture,
            "gpt-5.6-luna",
            r#"{"cues":[{"cue_id":1,"text":"你好"}],"issues":[]}"#,
            0,
        );
        let config_path = fixture.0.join("config.toml");
        let mut config = fs::read_to_string(&config_path).unwrap();
        config.push_str(&format!("reasoning_effort = {effort:?}\n"));
        fs::write(config_path, config).unwrap();
        let output = run(&fixture);
        if effort == "high" {
            assert!(output.status.success());
            assert!(
                fs::read_to_string(fixture.0.join("args.generate"))
                    .unwrap()
                    .contains("model_reasoning_effort=\"high\"")
            );
        } else {
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("translate.reasoning_effort"));
            assert!(!fixture.0.join("args").exists());
        }
    }
}

#[test]
fn translation_verifier_model_and_effort_are_independently_configurable_and_validated() {
    for (review_model, review_effort, valid) in [
        ("gpt-6-astra", "high", true),
        ("gemini-other", "medium", false),
        ("gpt-5.6-terra", "ultra", false),
    ] {
        let fixture = Fixture::new();
        setup(
            &fixture,
            "gpt-5.6-luna",
            r#"{"cues":[{"cue_id":1,"text":"你好！"}],"issues":[]}"#,
            0,
        );
        let path = fixture.0.join("config.toml");
        let config = fs::read_to_string(&path).unwrap();
        fs::write(path, format!("{config}review_model = {review_model:?}\nreview_reasoning_effort = {review_effort:?}\n")).unwrap();
        let output = run(&fixture);
        assert_eq!(
            output.status.success(),
            valid,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if valid {
            let args = fs::read_to_string(fixture.0.join("args")).unwrap();
            assert!(args.contains("--model\ngpt-6-astra\n"));
            assert!(args.contains("model_reasoning_effort=\"high\""));
            let args = fs::read_to_string(fixture.0.join("args.generate")).unwrap();
            assert!(args.contains("--model\ngpt-5.6-luna\n"));
            assert!(args.contains("model_reasoning_effort=\"medium\""));
        } else {
            assert!(String::from_utf8_lossy(&output.stderr).contains("translate.review_"));
            assert!(!fixture.0.join("args").exists());
        }
    }
}

#[test]
fn later_batch_failure_never_publishes_a_partial_translation_or_report() {
    let fixture = Fixture::new();
    setup(&fixture, "gpt-5.6-luna", r#"{"cues":[],"issues":[]}"#, 0);
    let config = fixture.0.join("config.toml");
    let mut settings = fs::read_to_string(&config).unwrap();
    settings.push_str("\n[translate.batch]\nmax_cues = 24\nconcurrency = 1\n");
    fs::write(config, settings).unwrap();
    fs::write(
        fixture.0.join("mock-codex"),
        r#"#!/usr/bin/env python3
import json, pathlib, sys
args = sys.argv[1:]
if args == ['--version']:
    print('codex-cli fixture'); sys.exit(0)
if args == ['exec', '--help']:
    print('--ignore-user-config --sandbox --ephemeral --skip-git-repo-check --config --output-schema --output-last-message --model'); sys.exit(0)
if args == ['login', 'status']:
    print('Logged in using ChatGPT'); sys.exit(0)
data = json.loads(sys.stdin.read().split("Input JSON:\n", 1)[1])
output = pathlib.Path(args[args.index("--output-last-message") + 1])
result = {"cues": [{"cue_id": cue["cue_id"], "text": "你好"} for cue in data["cues"]], "issues": []}
if data["cues"][0]["cue_id"] == 25:
    result["cues"] = []
output.write_text(json.dumps(result))
"#,
    )
    .unwrap();
    let input = (1..=25)
        .map(|index| {
            format!(
                "{index}\n00:00:{:02},123 --> 00:00:{:02},987\nHello!\n\n",
                (index - 1) * 2,
                (index - 1) * 2 + 1
            )
        })
        .collect::<String>();
    fs::write(fixture.0.join("input.srt"), &input).unwrap();
    fs::write(fixture.0.join("output.srt"), "existing captions").unwrap();
    fs::write(fixture.0.join("output.srt.review.json"), "existing review").unwrap();
    let result = run(&fixture);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("cue 25"));
    assert_eq!(
        fs::read_to_string(fixture.0.join("output.srt")).unwrap(),
        "existing captions"
    );
    assert_eq!(
        fs::read_to_string(fixture.0.join("output.srt.review.json")).unwrap(),
        "existing review"
    );
    assert_eq!(
        fs::read_to_string(fixture.0.join("input.srt")).unwrap(),
        input
    );
}

#[test]
fn replacing_translated_files_preserves_their_individual_access_modes() {
    let fixture = Fixture::new();
    setup(
        &fixture,
        "gpt-5.6-luna",
        r#"{"cues":[{"cue_id":1,"text":"你好"}],"issues":[]}"#,
        0,
    );
    let output = fixture.0.join("output.srt");
    let report = fixture.0.join("output.srt.review.json");
    fs::write(&output, "old srt").unwrap();
    fs::write(&report, "old report").unwrap();
    fs::set_permissions(&output, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&report, fs::Permissions::from_mode(0o640)).unwrap();
    let result = run(&fixture);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::metadata(output).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(report).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[test]
fn a_symlinked_review_destination_is_rejected_before_an_agent_call() {
    let fixture = Fixture::new();
    setup(
        &fixture,
        "gpt-5.6-luna",
        r#"{"cues":[{"cue_id":1,"text":"你好"}],"issues":[]}"#,
        0,
    );
    let review = fixture.0.join("output.srt.review.json");
    std::os::unix::fs::symlink(fixture.0.join("unrelated"), &review).unwrap();
    assert!(!run(&fixture).status.success());
    assert!(review.is_symlink());
    assert!(!fixture.0.join("args").exists());
}

#[test]
fn unchanged_verification_warns_about_a_direct_bilingual_polarity_reversal() {
    let fixture = Fixture::new();
    setup(
        &fixture,
        "gpt-5.6-luna",
        r#"{"cues":[{"cue_id":1,"text":"我们批准了。"}],"issues":[]}"#,
        0,
    );
    fs::write(
        fixture.0.join("input.srt"),
        "1\n00:00:00,123 --> 00:00:01,987\nWe did not approve it.\n\n",
    )
    .unwrap();
    let output = run(&fixture);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.0.join("output.srt.review.json")).unwrap())
            .unwrap();
    let issue = &report["targets"][0]["review"]["issues"][0];
    assert_eq!(issue["kind"], "meaning_alignment");
    assert!(issue["message"].as_str().unwrap().contains("negation"));
    let prompt = fs::read_to_string(fixture.0.join("prompt")).unwrap();
    let verify: serde_json::Value =
        serde_json::from_str(prompt.split_once("Input JSON:\n").unwrap().1).unwrap();
    assert_eq!(verify["known_issues"][0], *issue);
}
