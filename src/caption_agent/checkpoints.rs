//! Cache entries bind validated model output to the exact request identity in their filename.
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::runtime::{ScopedTempPath, parent_dir, sha256_bytes};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    checksum: String,
    output: String,
}

fn checksum(path: &Path, output: &str) -> String {
    // Both fields have an unambiguous encoding even for arbitrary caption text.
    let request = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    sha256_bytes(&[request.as_bytes(), &[0], output.as_bytes()].concat())
}

pub(super) fn write(path: &Path, output: &str) -> Result<()> {
    let checkpoint = Checkpoint {
        checksum: checksum(path, output),
        output: output.to_owned(),
    };
    // A replaced checkpoint always has the private staging file's permissions.
    // General output publication preserves the replaced file's access mode.
    let (staged, mut file) =
        ScopedTempPath::private_file(parent_dir(path), "caption-checkpoint", None)?;
    file.write_all(&serde_json::to_vec(&checkpoint)?)?;
    drop(file);
    staged.persist(path)
}

pub(super) fn read(path: &Path) -> Option<String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    // The raw agent response is bounded at four bytes per allowed character.
    // A JSON string can escape each byte and needs a small envelope as well.
    let limit = (super::MAX_PROMPT_CHARACTERS * 4 * 6 + 256) as u64;
    let metadata = file.metadata().ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return None;
        }
    }
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    let entry: Checkpoint = serde_json::from_slice(&bytes).ok()?;
    (entry.checksum == checksum(path, &entry.output)).then_some(entry.output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::ScopedTempPath;

    #[test]
    fn rejects_swapped_edited_and_symlinked_checkpoints() {
        let tmp = ScopedTempPath::directory(&std::env::temp_dir(), "caption-checkpoint").unwrap();
        let first = tmp.path().join("first.json");
        let other = tmp.path().join("other.json");
        write(&first, "One").unwrap();
        assert_eq!(read(&first).as_deref(), Some("One"));
        std::fs::copy(&first, &other).unwrap();
        assert!(read(&other).is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(read(&first).is_none());
            write(&first, "One").unwrap();
            assert_eq!(read(&first).as_deref(), Some("One"));
            let link = tmp.path().join("alias/first.json");
            std::fs::create_dir(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&first, &link).unwrap();
            assert!(read(&link).is_none());
        }
        let edited = std::fs::read_to_string(&first)
            .unwrap()
            .replace("One", "Two");
        std::fs::write(&first, edited).unwrap();
        assert!(read(&first).is_none());
    }
}
