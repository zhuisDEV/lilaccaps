#![cfg(unix)]
mod common;

use common::Fixture;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};

fn success(output: Output) -> Output {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn cli(fixture: &Fixture, args: &[&str]) -> Output {
    fixture
        .command()
        .env("HOME", &fixture.0)
        .env_remove("LILACCAPS_HOME")
        .args(args)
        .output()
        .unwrap()
}

fn checksum(data: &[u8]) -> String {
    let mut result = String::new();
    for byte in Sha256::digest(data) {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

#[test]
fn workflow_renders_a_rebased_mp4_and_recovers_only_matching_published_bytes() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    let mock = root.join("mock-reviewer");
    fs::write(&mock, include_str!("common/echo_review.py")).unwrap();
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o755)).unwrap();
    let config = root.join(".lilac/lilaccaps/lilaccaps.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, format!(
        "[runtime]\nhome = {:?}\n[agent]\nskill_path = {:?}\n[release]\n[transcribe.model]\nid = \"base\"\n[transcribe.cleanup]\ncommand = {mock:?}\nmodel = \"gpt-5.6-terra\"\n",
        root.join("runtime"), root.join("skill.md")
    )).unwrap();
    fs::write(
        root.join("captions.srt"),
        "1\n00:00:00,100 --> 00:00:01,800\nHello world.\n",
    )
    .unwrap();
    for offset in ["0", "3"] {
        let input = format!("input-{offset}.mp4");
        let project = format!("project-{offset}");
        success(
            Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=gray:s=320x180:r=25:d=2",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=48000:duration=2",
                    "-c:v",
                    "libx264",
                    "-threads",
                    "1",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                    "-shortest",
                    "-output_ts_offset",
                    offset,
                ])
                .arg(root.join(&input))
                .output()
                .unwrap(),
        );
        success(cli(
            &fixture,
            &[
                "workflow",
                "start",
                &input,
                "--project",
                &project,
                "--subs",
                "captions.srt",
            ],
        ));
        success(cli(
            &fixture,
            &[
                "workflow",
                "accept",
                &project,
                "--note",
                "Reviewed the synthetic fixture",
            ],
        ));
        success(cli(
            &fixture,
            &["workflow", "render", &project, "--size", "32"],
        ));
        let evidence: Value = serde_json::from_slice(
            &fs::read(root.join(&project).join("render-0001/verification.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            evidence["verification"]["audio"][0]["packet_data_sha256_identical"],
            true
        );
        assert_eq!(
            evidence["verification"]["audio"][0]["timestamps_preserved"],
            true
        );
        assert_eq!(evidence["verification"]["audio"][0]["packet_count"], 95);
        assert!(root.join(&project).join("final.mp4").is_file());
    }

    let project = root.join("project-3");
    let manifest = project.join("project.json");
    let mut interrupted: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let record = interrupted["renders"]
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap();
    let report = project.join(record["verification"].as_str().unwrap());
    let report_bytes = fs::read(&report).unwrap();
    interrupted["pending_render"] = json!({"record": record, "verification_sha256": checksum(&report_bytes), "font": null, "size": 32});
    let interrupted = serde_json::to_vec(&interrupted).unwrap();
    fs::write(&manifest, &interrupted).unwrap();
    let output = project.join("final.mp4");
    let verified = fs::read(&output).unwrap();
    let status = || {
        let result = success(cli(
            &fixture,
            &["workflow", "status", "project-3", "--json"],
        ));
        serde_json::from_slice::<Value>(&result.stdout).unwrap()["state"].clone()
    };
    let retry = || {
        cli(
            &fixture,
            &["workflow", "render", "project-3", "--size", "32"],
        )
    };

    fs::write(&output, b"unrelated video").unwrap();
    assert_eq!(status(), "accepted");
    assert!(!retry().status.success());
    assert_eq!(fs::read(&output).unwrap(), b"unrelated video");
    fs::write(&output, &verified).unwrap();
    fs::write(&report, b"changed evidence").unwrap();
    assert!(!retry().status.success());
    fs::write(&report, report_bytes).unwrap();
    assert_eq!(status(), "rendered");
    assert_eq!(
        fs::read(&manifest).unwrap(),
        interrupted,
        "status must remain read-only"
    );
    success(retry());
    let repaired: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(repaired["renders"].as_array().unwrap().len(), 1);
    assert!(repaired.get("pending_render").is_none());
    assert!(!project.join("render-0002").exists());
    assert_eq!(fs::read(&output).unwrap(), verified);
    fs::write(&manifest, interrupted).unwrap();
    success(cli(&fixture, &["workflow", "resume", "project-3"]));
    assert_eq!(status(), "rendered");
    let repaired: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert!(repaired.get("pending_render").is_none());
}
