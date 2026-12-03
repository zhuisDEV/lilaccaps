use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use anyhow::Result;

/// Match an AppleDouble v2 metadata file only when its primary object exists
/// and every declared entry fits inside the file.
pub fn is_appledouble(path: &Path) -> Result<bool> {
    let Some(base) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("._"))
    else {
        return Ok(false);
    };
    if matches!(base, "" | "." | "..")
        || !fs::symlink_metadata(path.with_file_name(base)).is_ok_and(|m| m.is_file() || m.is_dir())
    {
        return Ok(false);
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() < 26 {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let mut header = [0; 26];
    file.read_exact(&mut header)?;
    let entries = u16::from_be_bytes([header[24], header[25]]);
    let table_end = 26 + 12 * u64::from(entries);
    if header[..8] != [0, 5, 0x16, 7, 0, 2, 0, 0] || entries == 0 || table_end > meta.len() {
        return Ok(false);
    }
    for _ in 0..entries {
        let mut item = [0; 12];
        file.read_exact(&mut item)?;
        let offset = u64::from(u32::from_be_bytes(item[4..8].try_into()?));
        let length = u64::from(u32::from_be_bytes(item[8..12].try_into()?));
        if offset < table_end || offset + length > meta.len() {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::ScopedTempPath;

    #[test]
    fn only_paired_well_formed_metadata_is_recognised() {
        let temp = ScopedTempPath::directory(&std::env::temp_dir(), "metadata-test").unwrap();
        let primary = temp.path().join("preset.json");
        let sidecar = temp.path().join("._preset.json");
        let mut bytes = vec![0; 42];
        bytes[..8].copy_from_slice(&[0, 5, 0x16, 7, 0, 2, 0, 0]);
        bytes[25] = 1;
        bytes[29] = 9;
        bytes[33] = 38;
        bytes[37] = 4;
        fs::write(&sidecar, &bytes).unwrap();
        assert!(!is_appledouble(&sidecar).unwrap());
        fs::write(&primary, b"{}").unwrap();
        assert!(is_appledouble(&sidecar).unwrap());
        bytes[37] = 5;
        fs::write(&sidecar, &bytes).unwrap();
        assert!(!is_appledouble(&sidecar).unwrap());
        let unrelated = temp.path().join("._..");
        fs::write(&unrelated, &bytes).unwrap();
        assert!(!is_appledouble(&unrelated).unwrap());
    }
}
