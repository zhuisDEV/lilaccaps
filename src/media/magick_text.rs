//! Feed literal captions to ImageMagick without indirect file reads or text in argv.
use std::ffi::OsStr;
use std::io::Write;
use std::process::{Command, ExitStatus, Stdio};

use anyhow::{Context, Result, ensure};

pub(crate) fn literal_text_args(coder: &str, text: &str) -> [String; 4] {
    // The option value passes through ImageMagick's property interpreter once.
    // The short coder name also avoids the ImageMagick filename length limit.
    let mut literal = String::new();
    if text.starts_with('@') || text.starts_with(char::is_whitespace) {
        literal.push('\\');
    }
    for ch in text.chars() {
        if matches!(ch, '%' | '\\') {
            literal.push(ch);
        }
        literal.push(ch);
    }
    [
        "-set".into(),
        "option:lilaccaps-text".into(),
        literal,
        format!("{coder}:%[option:lilaccaps-text]"),
    ]
}

pub(crate) fn render_magick_text(
    arguments: impl IntoIterator<Item = impl AsRef<OsStr>>,
    target: &str,
) -> Result<ExitStatus> {
    let mut script = Vec::new();
    let mut quote = |arg: &OsStr| -> Result<()> {
        let bytes = arg.as_encoded_bytes();
        ensure!(
            !bytes.contains(&0),
            "ImageMagick text and options cannot contain NUL"
        );
        script.extend_from_slice(b" \"");
        for &byte in bytes {
            if matches!(byte, b'\\' | b'"') {
                script.push(b'\\');
            }
            script.push(byte);
        }
        script.push(b'"');
        Ok(())
    };
    for argument in arguments {
        quote(argument.as_ref())?;
    }
    quote(OsStr::new("-write"))?;
    quote(OsStr::new(target))?;
    script.push(b'\n');

    let mut child = Command::new("magick")
        .args(["-script", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .context("failed to start ImageMagick text renderer")?;
    let sent = child.stdin.take().expect("piped stdin").write_all(&script);
    let status = child.wait()?;
    if status.success() {
        sent.context("failed to send ImageMagick text layout")?;
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::ScopedTempPath;

    #[test]
    fn caption_and_label_renderers_receive_exact_literal_text() {
        let fixture = ScopedTempPath::directory(&std::env::temp_dir(), "magick-literal").unwrap();
        let font = crate::fonts::resolve_font_path(None, "lilac").unwrap();
        let text = "@captions\n50%[filename] 雪 'hello' \"quoted\" \\n".to_owned()
            + &"word ".repeat(830)
            + "end";
        for coder in ["caption", "label"] {
            let metadata = fixture.path().join(format!("{coder}.txt"));
            let mut args = vec![
                "-font".into(),
                font.to_string_lossy().into_owned(),
                "-pointsize".into(),
                "10".into(),
                "-size".into(),
                "320x180".into(),
            ];
            args.extend(literal_text_args(coder, &text));
            args.extend(["-format".into(), format!("%[{coder}]")]);
            let status = render_magick_text(args, &format!("info:{}", metadata.display())).unwrap();
            assert!(status.success());
            // The coder records the text used for layout in the image's metadata.
            assert_eq!(std::fs::read_to_string(metadata).unwrap(), text);
        }
    }
}
