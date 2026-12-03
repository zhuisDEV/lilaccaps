mod common;

use std::fs;

use common::Fixture;

#[test]
fn silent_media_preserves_the_destination_without_requesting_a_model() {
    let fixture = Fixture::new();
    let input = fixture.0.join("silence.wav");
    let output = fixture.0.join("captions.srt");
    let mut file = hound::WavWriter::create(
        &input,
        hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for _ in 0..16_000 {
        file.write_sample(0_i16).unwrap();
    }
    file.finalize().unwrap();
    for engine in ["whisper-rs", "faster-whisper"] {
        let cfg = fixture.0.join("test.toml");
        fs::write(&cfg, format!(
            "[runtime]\nhome = {:?}\n[agent]\nskill_path = {:?}\n[release]\n[transcribe]\nengine = {:?}\n[transcribe.model]\nid = {:?}\npath = {:?}\n",
            fixture.0.join("runtime"), fixture.0.join("SKILL.md"), engine,
            if engine == "whisper-rs" { "base" } else { "large-v3-turbo" }, fixture.0.join("absent-model")
        )).unwrap();
        let run = || {
            let result = fixture
                .command()
                .arg("transcribe")
                .arg(&input)
                .arg("--config-path")
                .arg(&cfg)
                .arg("--output")
                .arg(&output)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(String::from_utf8_lossy(&result.stdout).contains("status = no_speech"));
        };
        run();
        assert!(!output.exists());
        fs::write(&output, "existing captions").unwrap();
        run();
        assert_eq!(fs::read_to_string(&output).unwrap(), "existing captions");
        fs::remove_file(&output).unwrap();
    }
}
