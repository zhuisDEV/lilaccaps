//! A variable-rate PNG stream supplies all styled captions through one FFmpeg input.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};

use super::{BurninStyle, SrtCue, render_overlay_image};
use crate::media::magick_text::render_magick_text;

pub(super) fn render(
    dir: &Path,
    width: u32,
    height: u32,
    cues: &[SrtCue],
    style: &BurninStyle,
) -> Result<PathBuf> {
    let mut events = BTreeMap::new();
    events.insert(0, Vec::new());
    let mut images = Vec::with_capacity(cues.len());
    let mut by_text = HashMap::new();
    for (index, cue) in cues.iter().enumerate() {
        ensure!(
            cue.start_ms >= 0 && cue.start_ms < cue.end_ms,
            "invalid timing for cue {}",
            cue.index
        );
        let image = match by_text.get(cue.text.as_str()) {
            Some(image) => *image,
            None => {
                let target = dir.join(format!("cue-{index}.png"));
                let status = render_overlay_image(
                    width,
                    height,
                    cue,
                    style,
                    &format!("PNG32:{}", target.display()),
                )
                .with_context(|| format!("failed to render subtitle cue {}", cue.index))?;
                ensure!(
                    status.success(),
                    "ImageMagick failed while rendering subtitle cue {}",
                    cue.index
                );
                by_text.insert(cue.text.as_str(), index);
                index
            }
        };
        images.push(image);
        events.entry(cue.start_ms).or_default().push((index, true));
        events.entry(cue.end_ms).or_default().push((index, false));
    }

    // All frames must use the same canvas and RGBA pixel format, including gaps.
    let blank = dir.join("blank.png");
    let status = Command::new("magick")
        .arg(dir.join("cue-0.png"))
        .args(["-alpha", "transparent"])
        .arg(format!("PNG32:{}", blank.display()))
        .status()?;
    ensure!(
        status.success(),
        "ImageMagick failed to render a transparent caption frame"
    );
    let manifest = dir.join("captions.ffconcat");
    let mut writer = BufWriter::new(File::create(&manifest)?);
    writeln!(writer, "ffconcat version 1.0")?;
    let mut active = BTreeSet::new();
    let mut events = events.into_iter().peekable();
    while let Some((time, changes)) = events.next() {
        for (index, starting) in changes {
            if starting {
                active.insert(index);
            } else {
                active.remove(&index);
            }
        }
        let name = match active.len() {
            0 => "blank.png".to_string(),
            1 => format!("cue-{}.png", images[*active.first().unwrap()]),
            _ => {
                // Standalone SRTs may overlap. Keep source stacking order and combine
                // pairs incrementally so ImageMagick holds at most two layers at once.
                let name = format!("overlap-{time}.png");
                let mut layers = Command::new("magick");
                for (layer, index) in active.iter().enumerate() {
                    layers.arg(dir.join(format!("cue-{}.png", images[*index])));
                    if layer > 0 {
                        layers.args(["-compose", "over", "-composite"]);
                    }
                }
                let status = render_magick_text(
                    layers.get_args(),
                    &format!("PNG32:{}", dir.join(&name).display()),
                )?;
                ensure!(
                    status.success(),
                    "failed to composite overlapping captions at {time} ms"
                );
                name
            }
        };
        // Names are internal ASCII filenames relative to the private manifest.
        writeln!(writer, "file {name}\noption framerate 1000")?;
        if let Some((next, _)) = events.peek() {
            let duration = next - time;
            writeln!(
                writer,
                "duration {}.{:03}",
                duration / 1000,
                duration % 1000
            )?;
        }
    }
    writer.flush()?;
    Ok(manifest)
}
