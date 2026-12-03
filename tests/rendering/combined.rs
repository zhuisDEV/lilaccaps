use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use super::{BurninStyle, OutlineStyle, burn_in_subtitles, burn_in_subtitles_with_watermark};
use crate::media::{extract_audio_to_wav, subtitles_filter};
use crate::runtime::ScopedTempPath;
use crate::verification::{probe_video, verify_rendered_video};
use crate::watermark::{WatermarkPosition, WatermarkSource, WatermarkStyle, text_filter};

fn success(command: &mut Command) -> Output {
    let output = command.output().expect("media dependency should start");
    assert!(
        output.status.success(),
        "{command:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn fixture(audio_tracks: usize) -> ScopedTempPath {
    let fixture =
        ScopedTempPath::directory(&std::env::temp_dir(), "lilaccaps-combined-test").unwrap();
    let mut command = Command::new("ffmpeg");
    command.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=gray:s=640x360:r=25:d=1.2",
    ]);
    for frequency in [440, 880].iter().take(audio_tracks) {
        command.args([
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency={frequency}:sample_rate=48000:duration=1.2"),
        ]);
    }
    command.args(["-map", "0:v:0"]);
    for index in 0..audio_tracks {
        command.args(["-map", &format!("{}:a:0", index + 1)]);
    }
    success(
        command
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(fixture.path().join("input.mp4")),
    );
    fs::write(
        fixture.path().join("captions.srt"),
        "1\n00:00:00,000 --> 00:00:01,200\nHello 世界\n",
    )
    .unwrap();
    fixture
}

fn caption_style() -> BurninStyle {
    BurninStyle {
        font: None,
        colour: None,
        size: Some(20),
        line_spacing: None,
        outline: OutlineStyle {
            enabled: true,
            colour: Some("black".to_string()),
            width: 2,
        },
        line_order: Vec::new(),
        line_styles: HashMap::new(),
    }
}

fn watermark_style() -> WatermarkStyle {
    WatermarkStyle {
        position: WatermarkPosition::TopRight,
        opacity: 0.7,
        size: 24,
        margin: 12,
        colour: "white".to_string(),
        font: None,
        outline_colour: "black".to_string(),
        outline_width: 0,
    }
}

fn first_frame_hash(video: &Path, crop: Option<&str>) -> Vec<u8> {
    let mut command = Command::new("ffmpeg");
    command
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(video)
        .args(["-map", "0:v:0", "-frames:v", "1"]);
    if let Some(crop) = crop {
        command.args(["-vf", crop]);
    }
    success(command.args(["-f", "hash", "-hash", "sha256", "-"])).stdout
}

#[test]
fn asr_wav_tracks_media_time_across_start_offsets_and_packet_gaps() {
    let fixture =
        ScopedTempPath::directory(&std::env::temp_dir(), "lilaccaps-audio-timing").unwrap();
    for (filename, with_video, start_cs) in [("video.mkv", true, 200), ("audio.mka", false, 0)] {
        let input = fixture.path().join(filename);
        let wav = input.with_extension("wav");
        let mut command = Command::new("ffmpeg");
        command.args(["-hide_banner", "-loglevel", "error"]);
        if with_video {
            command.args([
                "-f",
                "lavfi",
                "-i",
                "color=s=32x16:r=25:d=4",
                "-itsoffset",
                "2",
            ]);
        }
        // Start the container at 5s and omit audio packets from 0.256s to 0.576s.
        success(
            command
                .args([
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=sample_rate=16000:samples_per_frame=1024:duration=1",
                    "-af",
                    "aselect='not(between(n,4,8))'",
                    "-c:a",
                    "pcm_s16le",
                    "-output_ts_offset",
                    "5",
                ])
                .arg(&input),
        );
        assert_eq!(extract_audio_to_wav(&input, &wav).unwrap(), start_cs);
        let samples: Vec<i16> = hound::WavReader::open(wav)
            .unwrap()
            .into_samples()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(samples.len(), 16_000);
        assert!(samples[..4_000].iter().any(|&sample| sample > 1_000));
        assert!(samples[4_200..9_000].iter().all(|&sample| sample == 0));
        assert!(samples[10_000..].iter().any(|&sample| sample > 1_000));
    }
}

#[test]
fn rotated_video_verifies_and_places_overlay_captions_at_the_display_bottom() {
    let fixture = fixture(1);
    let input = fixture.path().join("input.mp4");
    let rotated = fixture.path().join("portrait.mp4");
    let output = fixture.path().join("captioned.mp4");
    success(
        Command::new("ffmpeg")
            .args(["-loglevel", "error", "-display_rotation", "-90", "-i"])
            .arg(&input)
            .args(["-c", "copy"])
            .arg(&rotated),
    );
    let mut style = caption_style();
    style.colour = Some("white".into());
    let renderer = burn_in_subtitles(
        fixture.path(),
        &rotated,
        &fixture.path().join("captions.srt"),
        &output,
        &style,
    )
    .unwrap();
    assert_eq!(renderer.renderer, "overlay-fallback");
    let verified = verify_rendered_video(&rotated, &output, fixture.path()).unwrap();
    assert_eq!((verified.source.width, verified.source.height), (360, 640));
    assert!(verified.dimensions_preserved);
    let pixels = success(
        Command::new("ffmpeg")
            .args(["-loglevel", "error", "-i"])
            .arg(&output)
            .args([
                "-vf",
                "crop=360:160:0:480",
                "-frames:v",
                "1",
                "-pix_fmt",
                "gray",
                "-f",
                "rawvideo",
                "-",
            ]),
    );
    assert!(
        pixels.stdout.iter().any(|&value| value > 200),
        "expected caption pixels in the bottom quarter of the grey portrait frame"
    );
}

#[test]
fn native_caption_and_text_watermark_match_one_encode_and_preserve_all_audio() {
    let fixture = fixture(2);
    let input = fixture.path().join("input.mp4");
    let captions = fixture.path().join("captions.srt");
    let output = fixture.path().join("combined.mp4");
    let reference = fixture.path().join("reference.mp4");
    let caption_style = caption_style();
    let watermark_style = watermark_style();
    let source = WatermarkSource::Text("LILAC".to_string());
    let report = burn_in_subtitles_with_watermark(
        fixture.path(),
        &input,
        &captions,
        &output,
        &caption_style,
        Some((&source, &watermark_style)),
    )
    .unwrap();
    assert_eq!(report.renderer, "ffmpeg-subtitles+watermark");
    let filter = format!(
        "{},{}",
        subtitles_filter(&captions, None, Some(20), Some("black"), Some(2)),
        text_filter("LILAC", &watermark_style)
    );
    success(
        Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-i"])
            .arg(&input)
            .args([
                "-vf", &filter, "-map", "0:v:0", "-map", "0:a?", "-c:v", "libx264", "-pix_fmt",
                "yuv420p", "-c:a", "copy",
            ])
            .arg(reference.clone()),
    );
    assert_eq!(
        first_frame_hash(&output, None),
        first_frame_hash(&reference, None)
    );
    let verified = verify_rendered_video(&input, &output, fixture.path()).unwrap();
    assert!(verified.full_decode_passed);
    assert_eq!(verified.audio.len(), 2);
    assert!(
        verified
            .audio
            .iter()
            .all(|audio| audio.packet_count > 1 && audio.packet_data_sha256_identical)
    );
    assert_eq!(verified.frame_count_preserved, Some(true));
    assert!((probe_video(&input).unwrap().duration_seconds - 1.2).abs() < 0.05);
    assert!(
        fs::read_dir(fixture.path().join("tmp"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn advanced_captions_and_image_watermark_render_together_without_audio() {
    let fixture = fixture(0);
    let input = fixture.path().join("input.mp4");
    let captions = fixture.path().join("captions.srt");
    let plain = fixture.path().join("plain.mp4");
    let output = fixture.path().join("combined.mp4");
    let image = fixture.path().join("watermark.png");
    success(
        Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=80x40",
                "-frames:v",
                "1",
                "-threads",
                "1",
            ])
            .arg(&image),
    );
    let mut captions_style = caption_style();
    captions_style.colour = Some("yellow".to_string());
    captions_style.font = Some("sans-serif".to_string());
    let mut style = watermark_style();
    style.size = 80;
    style.opacity = 1.0;
    burn_in_subtitles(fixture.path(), &input, &captions, &plain, &captions_style).unwrap();
    let report = burn_in_subtitles_with_watermark(
        fixture.path(),
        &input,
        &captions,
        &output,
        &captions_style,
        Some((&WatermarkSource::Image(image), &style)),
    )
    .unwrap();
    assert_eq!(report.renderer, "overlay-fallback+watermark");
    assert!(report.reasons.contains(&"colour"));
    assert_ne!(
        first_frame_hash(&output, Some("crop=120:80:520:0")),
        first_frame_hash(&plain, Some("crop=120:80:520:0"))
    );
    assert_ne!(
        first_frame_hash(&output, Some("crop=640:120:0:240")),
        first_frame_hash(&input, Some("crop=640:120:0:240"))
    );
    let verified = verify_rendered_video(&input, &output, fixture.path()).unwrap();
    assert!(verified.audio.is_empty());
    assert!(verified.full_decode_passed);
}

#[test]
fn native_captions_support_svg_watermarks_and_text_image_fallback() {
    let fixture = fixture(0);
    let input = fixture.path().join("input.mp4");
    let captions = fixture.path().join("captions.srt");
    let svg = fixture.path().join("watermark.svg");
    fs::write(&svg, "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"40\"><rect width=\"80\" height=\"40\" fill=\"red\"/></svg>").unwrap();
    let style = watermark_style();
    let output = fixture.path().join("svg.mp4");
    burn_in_subtitles_with_watermark(
        fixture.path(),
        &input,
        &captions,
        &output,
        &caption_style(),
        Some((&WatermarkSource::Image(svg), &style)),
    )
    .unwrap();
    assert!(
        verify_rendered_video(&input, &output, fixture.path())
            .unwrap()
            .full_decode_passed
    );
    let source = WatermarkSource::Text("中文字 LILAC".to_string());
    let prepared = super::prepare_watermark(&source, &style, fixture.path(), true).unwrap();
    let fallback = fixture.path().join("text-fallback.mp4");
    let subtitles = subtitles_filter(&captions, None, Some(20), Some("black"), Some(2));
    super::render_composite(
        &input,
        &fallback,
        &crate::verification::render_video_format(&input)
            .unwrap()
            .time_base,
        Some(&subtitles),
        None,
        Some(&prepared),
    )
    .unwrap();
    assert!(
        verify_rendered_video(&input, &fallback, fixture.path())
            .unwrap()
            .full_decode_passed
    );
    assert_ne!(
        first_frame_hash(&fallback, Some("crop=300:80:340:0")),
        first_frame_hash(&input, Some("crop=300:80:340:0"))
    );
}

#[test]
fn verification_rejects_missing_and_reencoded_audio() {
    let fixture = fixture(1);
    let input = fixture.path().join("input.mp4");
    let no_audio = fixture.path().join("silent.mp4");
    success(
        Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-i"])
            .arg(&input)
            .args(["-an", "-c:v", "copy"])
            .arg(&no_audio),
    );
    let error = verify_rendered_video(&input, &no_audio, fixture.path()).unwrap_err();
    assert!(error.to_string().contains("audio stream count changed"));
    let reencoded = fixture.path().join("reencoded.mp4");
    success(
        Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-i"])
            .arg(&input)
            .args(["-c:v", "copy", "-c:a", "aac", "-b:a", "32k"])
            .arg(&reencoded),
    );
    let error = verify_rendered_video(&input, &reencoded, fixture.path()).unwrap_err();
    assert!(format!("{error:#}").contains("audio packet 1 data changed"));
}

#[test]
fn verification_rejects_relative_drift_with_identical_audio_packets_and_duration() {
    let fixture = ScopedTempPath::directory(&std::env::temp_dir(), "lilaccaps-av-drift").unwrap();
    for (shift_audio, video_len, audio_len) in [(true, "2", "1"), (false, "1", "2")] {
        let input = fixture.path().join(format!("source-{shift_audio}.mkv"));
        let shifted = fixture.path().join(format!("shifted-{shift_audio}.mkv"));
        success(
            Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("color=s=64x64:r=25:d={video_len}"),
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("sine=sample_rate=48000:duration={audio_len}"),
                    "-c:v",
                    "libx264",
                    "-c:a",
                    "pcm_s16le",
                ])
                .arg(&input),
        );
        let mappings = if shift_audio {
            ["0:v", "1:a"]
        } else {
            ["1:v", "0:a"]
        };
        success(
            Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(&input)
                .args(["-itsoffset", "0.120", "-i"])
                .arg(&input)
                .args(["-map", mappings[0], "-map", mappings[1], "-c", "copy"])
                .arg(&shifted),
        );
        let error = verify_rendered_video(&input, &shifted, fixture.path()).unwrap_err();
        let expected = if shift_audio {
            "audio packet 1 PTS changed"
        } else {
            "video start changed"
        };
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }
}

fn presented_times(path: &Path) -> Vec<f64> {
    let probe = success(
        Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_frames",
                "-show_entries",
                "format=start_time:frame=best_effort_timestamp_time",
                "-of",
                "json",
            ])
            .arg(path),
    );
    let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    // Matroska may omit a zero container start even with timestamped frames.
    let origin = info["format"]["start_time"]
        .as_str()
        .map_or(0.0, |value| value.parse::<f64>().unwrap());
    info["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| {
            frame["best_effort_timestamp_time"]
                .as_str()
                .unwrap()
                .parse::<f64>()
                .unwrap()
                - origin
        })
        .collect()
}

#[test]
fn high_resolution_sparse_input_remains_decodable_with_b_frames() {
    let fixture = fixture(0);
    let original = fixture.path().join("sparse.mp4");
    success(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=64x64:r=1/100:d=2600",
                "-c:v",
                "libx264",
                "-bf",
                "0",
                "-video_track_timescale",
                "1000000",
            ])
            .arg(&original),
    );
    assert_eq!(probe_video(&original).unwrap().video_time_base, "1/1000000");
    let expected: Vec<f64> = (0..26).map(|index| f64::from(index * 100)).collect();
    assert_eq!(presented_times(&original), expected);
    for extension in ["mp4", "mkv"] {
        let output = fixture.path().join(format!("rendered.{extension}"));
        burn_in_subtitles(
            fixture.path(),
            &original,
            &fixture.path().join("captions.srt"),
            &output,
            &caption_style(),
        )
        .unwrap();
        assert_eq!(presented_times(&output), expected, "{extension}");
        let verified = verify_rendered_video(&original, &output, fixture.path()).unwrap();
        assert_eq!(verified.output.decoded_frame_count, Some(26));
    }
}

#[test]
fn rebased_irregular_frames_keep_their_presented_timestamps() {
    let fixture = fixture(0);
    let source = fixture.path().join("irregular.mp4");
    success(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=160x90:r=100:d=1.2",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=1.15",
                "-vf",
                "select='eq(n,0)+eq(n,3)+eq(n,9)+eq(n,21)+eq(n,22)+eq(n,46)+eq(n,85)+eq(n,113)'",
                "-fps_mode:v",
                "passthrough",
                "-c:v",
                "libx264",
                "-c:a",
                "aac",
                "-output_ts_offset",
                "3",
            ])
            .arg(&source),
    );
    let original = presented_times(&source);
    assert_eq!(original.len(), 8);
    assert!((original[1] - original[0] - 0.03).abs() < 0.001);
    assert!((original[7] - original[6] - 0.28).abs() < 0.001);
    for advanced in [false, true] {
        let mut style = caption_style();
        if advanced {
            style.colour = Some("white".into());
        }
        let output = fixture.path().join(format!("rendered-{advanced}.mp4"));
        burn_in_subtitles(
            fixture.path(),
            &source,
            &fixture.path().join("captions.srt"),
            &output,
            &style,
        )
        .unwrap();
        let rendered = presented_times(&output);
        assert_eq!(rendered.len(), original.len());
        for (expected, actual) in original.iter().zip(rendered) {
            assert!(
                (expected - actual).abs() <= 0.001,
                "expected {expected}, got {actual}"
            );
        }
        let verified = verify_rendered_video(&source, &output, fixture.path()).unwrap();
        assert_eq!(verified.source.decoded_frame_count, Some(8));
        assert_eq!(verified.output.decoded_frame_count, Some(8));
        assert!(verified.audio[0].packet_data_sha256_identical);
    }
}

#[test]
fn verifier_compares_presented_frames_even_when_container_counts_match() {
    let fixture = fixture(0);
    let original = fixture.path().join("input.mp4");
    let trimmed = fixture.path().join("edited.mp4");
    success(
        Command::new("ffmpeg")
            .args(["-v", "error", "-ss", "0.040", "-i"])
            .arg(&original)
            .args(["-c", "copy"])
            .arg(&trimmed),
    );
    assert_eq!(probe_video(&original).unwrap().frame_count, Some(30));
    assert_eq!(probe_video(&trimmed).unwrap().frame_count, Some(30));
    let error = verify_rendered_video(&original, &trimmed, fixture.path()).unwrap_err();
    assert!(
        format!("{error:#}").contains("source decoded 30 video frames, output decoded 29"),
        "{error:#}"
    );

    // A source edit list can legitimately suppress one container sample. A new
    // render should preserve its 29 displayed frames and pass verification.
    let rendered = fixture.path().join("rendered.mp4");
    burn_in_subtitles(
        fixture.path(),
        &trimmed,
        &fixture.path().join("captions.srt"),
        &rendered,
        &caption_style(),
    )
    .unwrap();
    let verified = verify_rendered_video(&trimmed, &rendered, fixture.path()).unwrap();
    assert_eq!(verified.source.decoded_frame_count, Some(29));
    assert_eq!(verified.output.decoded_frame_count, Some(29));
}
