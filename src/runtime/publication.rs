//! Publish a completed file on the same filesystem without replacing any destination.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek};
use std::path::Path;

use super::hash::reader_sha256;

pub(crate) fn rename_new(staged: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let from = CString::new(staged.as_os_str().as_bytes())?;
        let to = CString::new(destination.as_os_str().as_bytes())?;
        // Both pointers are valid C strings for this call. The kernel performs
        // the destination check and rename together on supported filesystems.
        #[cfg(target_os = "macos")]
        let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
        #[cfg(target_os = "linux")]
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if !unsupported(&error) && error.raw_os_error() != Some(libc::EINVAL) {
            return Err(error);
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileW(from: *const u16, to: *const u16) -> i32;
        }
        let wide = |path: &Path| -> io::Result<Vec<u16>> {
            let mut chars: Vec<_> = path.as_os_str().encode_wide().collect();
            if chars.contains(&0) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
            }
            chars.push(0);
            Ok(chars)
        };
        let from = wide(staged)?;
        let to = wide(destination)?;
        // MoveFileW refuses an existing destination. Both paths are on the same volume.
        if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if !unsupported(&error) {
            return Err(error);
        }
    }
    Err(io::ErrorKind::Unsupported.into())
}

pub fn publish_new_file(staged: &Path, destination: &Path) -> io::Result<()> {
    match rename_new(staged, destination) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {}
        result => return result,
    }
    // Older filesystems/kernels may support exclusive hard links only. The
    // caller always owns the staged path and removes it after publication.
    fs::hard_link(staged, destination).map_err(|error| {
        #[cfg(unix)]
        let unavailable = unsupported(&error) || error.raw_os_error() == Some(libc::EPERM);
        #[cfg(not(unix))]
        let unavailable = unsupported(&error);
        // Some Unix filesystems report EPERM when they implement no hard links.
        // The video fallback still needs an exclusive create with normal permissions.
        if unavailable {
            io::Error::new(io::ErrorKind::Unsupported, error)
        } else {
            error
        }
    })
}

/// A directory can be published atomically even on Unix volumes without exclusive
/// rename. Reserve the public name via mkdir; POSIX rename can replace only an
/// empty directory, so a file or a directory with new contents always survives.
pub fn publish_new_directory(staged: &Path, destination: &Path) -> io::Result<()> {
    match rename_new(staged, destination) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {}
        result => return result,
    }
    let mut reservation = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        reservation.mode(0o700);
    }
    reservation.create(destination)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let reservation = File::open(destination)?;
        let reserved = reservation.metadata()?;
        let visible = fs::symlink_metadata(destination)?;
        if !visible.is_dir() || (reserved.dev(), reserved.ino()) != (visible.dev(), visible.ino()) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
    }
    fs::rename(staged, destination)
}

fn unsupported(error: &io::Error) -> bool {
    #[cfg(unix)]
    if let Some(errno) = error.raw_os_error() {
        // Darwin distinguishes ENOTSUP from EOPNOTSUPP.
        if [libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS].contains(&errno) {
            return true;
        }
    }
    error.kind() == io::ErrorKind::Unsupported
}

/// Persist directory entry changes where the platform exposes directory fsync.
pub fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let directory = match File::open(path) {
            Ok(file) => file,
            // A write/search-only destination permits publication but cannot be opened for syncing.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Ok(()),
            Err(error) => return Err(error),
        };
        match directory.sync_all() {
            Err(error) if unsupported(&error) || error.raw_os_error() == Some(libc::EINVAL) => {
                Ok(())
            }
            result => result,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Some removable volumes offer neither exclusive rename nor hard links. A new
/// destination may be visible while copying. Never truncate or remove a pathname
/// on failure: another program could have replaced our file after opening it.
pub fn copy_verified_video(staged: &Path, destination: &Path, expected: &str) -> io::Result<()> {
    let mut input = File::open(staged)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.open(destination)?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    output.rewind()?;
    if reader_sha256(&mut output)? != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "copied video differs from the verified candidate",
        ));
    }
    let published = fs::symlink_metadata(destination)?;
    #[cfg(unix)]
    let same_file = {
        use std::os::unix::fs::MetadataExt;
        let opened = output.metadata()?;
        (opened.dev(), opened.ino()) == (published.dev(), published.ino())
    };
    #[cfg(not(unix))]
    let same_file = reader_sha256(File::open(destination)?)? == expected;
    if !published.is_file() || !same_file {
        return Err(io::Error::other(
            "destination changed while publishing the verified video",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::ScopedTempPath;

    #[test]
    fn exclusive_video_copy_checks_the_destination_and_preserves_existing_files() {
        let temp = ScopedTempPath::directory(&std::env::temp_dir(), "copy-publication").unwrap();
        let candidate = temp.path().join("candidate");
        let output = temp.path().join("published");
        fs::write(&candidate, b"verified").unwrap();
        let expected = reader_sha256(File::open(&candidate).unwrap()).unwrap();
        copy_verified_video(&candidate, &output, &expected).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"verified");
        fs::write(&output, b"other writer").unwrap();
        assert_eq!(
            copy_verified_video(&candidate, &output, &expected)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&output).unwrap(), b"other writer");
        let failed = temp.path().join("failed");
        assert_eq!(
            copy_verified_video(&candidate, &failed, "different")
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(&candidate).unwrap(), b"verified");
    }

    #[test]
    fn concurrent_publication_exposes_one_complete_file_and_preserves_it_on_failure() {
        check_competing_writers(publish_new_file);
    }

    #[test]
    fn concurrent_video_copies_preserve_the_winning_output() {
        check_competing_writers(|source, output| {
            let expected = reader_sha256(File::open(source)?)?;
            copy_verified_video(source, output, &expected)
        });
    }

    fn check_competing_writers(publish: impl Fn(&Path, &Path) -> io::Result<()> + Sync) {
        let temp =
            ScopedTempPath::directory(&std::env::temp_dir(), "exclusive-publication").unwrap();
        let output = temp.path().join("published");
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        fs::write(&left, b"first complete candidate").unwrap();
        fs::write(&right, b"second complete candidate").unwrap();
        let barrier = std::sync::Barrier::new(2);
        let worker = |source: &Path| {
            barrier.wait();
            publish(source, &output)
        };
        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| worker(&left));
            (worker(&right), first.join().unwrap())
        });
        let (expected, failure) = match results {
            (Ok(()), Err(error)) => ("second complete candidate", error),
            (Err(error), Ok(())) => ("first complete candidate", error),
            _ => panic!("exactly one candidate must be published"),
        };
        assert_eq!(failure.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&output).unwrap(), expected);
        let uncreated = temp.path().join("uncreated");
        assert!(publish(&temp.path().join("missing"), &uncreated).is_err());
        assert!(!uncreated.exists());
    }
}
