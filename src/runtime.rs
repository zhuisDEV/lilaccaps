use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::config::{Config, ConfigPaths, TranscribeEngine};

mod appledouble;
mod hash;
mod publication;
pub use appledouble::is_appledouble;
pub use hash::{file_sha256, finish_sha256, sha256_bytes};
pub(crate) use publication::rename_new;
pub use publication::{
    copy_verified_video, publish_new_directory, publish_new_file, sync_directory,
};

#[derive(Debug, Clone, Copy)]
pub struct CommandDependency {
    pub name: &'static str,
    pub purpose: &'static str,
    pub install_hint: &'static str,
    pub brew_package: Option<&'static str>,
    pub version_args: &'static [&'static str],
}

pub const CARGO_DEPENDENCY: CommandDependency = CommandDependency {
    name: "cargo",
    purpose: "build and update the lilaccaps binary from source",
    install_hint: "Install the Rust toolchain from https://rustup.rs",
    brew_package: None,
    version_args: &["--version"],
};

pub const FFMPEG_DEPENDENCY: CommandDependency = CommandDependency {
    name: "ffmpeg",
    purpose: "extract audio and render video output",
    install_hint: "On macOS with Homebrew: brew install ffmpeg-full",
    brew_package: Some("ffmpeg-full"),
    version_args: &["-version"],
};

pub const FFPROBE_DEPENDENCY: CommandDependency = CommandDependency {
    name: "ffprobe",
    purpose: "inspect media streams and dimensions",
    install_hint: "On macOS with Homebrew: brew install ffmpeg-full",
    brew_package: Some("ffmpeg-full"),
    version_args: &["-version"],
};

pub const CMAKE_DEPENDENCY: CommandDependency = CommandDependency {
    name: "cmake",
    purpose: "build whisper-rs and whisper.cpp during cargo install/update",
    install_hint: "On macOS with Homebrew: brew install cmake",
    brew_package: Some("cmake"),
    version_args: &["--version"],
};

pub const MAGICK_DEPENDENCY: CommandDependency = CommandDependency {
    name: "magick",
    purpose: "render fallback subtitle overlays, text watermarks, and converted image watermarks",
    install_hint: "On macOS with Homebrew: brew install imagemagick",
    brew_package: Some("imagemagick"),
    version_args: &["--version"],
};

pub const UV_DEPENDENCY: CommandDependency = CommandDependency {
    name: "uv",
    purpose: "run the optional faster-whisper transcription engine",
    install_hint: "Install uv from https://docs.astral.sh/uv or on macOS: brew install uv",
    brew_package: Some("uv"),
    version_args: &["--version"],
};

const BREW_DEPENDENCY: CommandDependency = CommandDependency {
    name: "brew",
    purpose: "install missing lilaccaps prerequisites automatically",
    install_hint: "Install Homebrew from https://brew.sh and rerun lilaccaps doctor --fix",
    brew_package: None,
    version_args: &["--version"],
};

const MANAGED_BREW_PACKAGES: [&str; 3] = ["ffmpeg-full", "cmake", "imagemagick"];
const RUNTIME_MARKER_FILE: &str = ".lilaccaps-runtime";
static TEMP_PATH_COUNTER: AtomicU64 = AtomicU64::new(0);

const ALL_DEPENDENCIES: [CommandDependency; 5] = [
    CARGO_DEPENDENCY,
    FFMPEG_DEPENDENCY,
    FFPROBE_DEPENDENCY,
    CMAKE_DEPENDENCY,
    MAGICK_DEPENDENCY,
];

#[derive(Debug, Clone)]
pub struct RuntimeHealth {
    pub installed: bool,
    pub config_valid: bool,
    pub healthy: bool,
    pub cargo_available: bool,
    pub ffmpeg_available: bool,
    pub ffprobe_available: bool,
    pub cmake_available: bool,
    pub magick_available: bool,
    pub uv_available: bool,
    pub codex_available: bool,
    pub transcription_engine_ready: bool,
    pub cleanup_enabled: bool,
    pub cleanup_ready: bool,
    pub source_review_ready: bool,
    pub translation_ready: bool,
    pub render_ready: bool,
    pub translated_workflow_ready: bool,
    pub build_ready: bool,
    pub fallback_renderer_ready: bool,
    pub model_ready: bool,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DependencyStatus {
    pub dependency: CommandDependency,
    pub available: bool,
    pub healthy: bool,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DoctorReport {
    pub statuses: Vec<DependencyStatus>,
    decoder_ready: bool,
    pub missing_commands: Vec<String>,
    pub advisories: Vec<String>,
    pub brew_packages: Vec<String>,
    pub can_fix_with_brew: bool,
}

#[derive(Debug, Clone)]
pub struct DependencyUpdateReport {
    pub updated_packages: Vec<String>,
    pub skipped_reason: Option<String>,
}

#[derive(Debug)]
pub struct ScopedTempPath {
    path: PathBuf,
    is_dir: bool,
    active: bool,
}

impl ScopedTempPath {
    pub fn file(parent: &Path, prefix: &str, extension: Option<&str>) -> Self {
        Self {
            path: unique_temp_path(parent, prefix, extension),
            is_dir: false,
            active: true,
        }
    }

    pub fn directory(parent: &Path, prefix: &str) -> Result<Self> {
        ensure_dir(parent)?;
        let path = unique_temp_path(parent, prefix, None);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&path)
            .with_context(|| format!("failed to create temporary directory {}", path.display()))?;
        Ok(Self {
            path,
            is_dir: true,
            active: true,
        })
    }

    /// Reserve a private sibling before writing captions or handing the path to FFmpeg.
    pub fn private_file(
        parent: &Path,
        prefix: &str,
        extension: Option<&str>,
    ) -> Result<(Self, fs::File)> {
        let path = unique_temp_path(parent, prefix, extension);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let handle = options
            .open(&path)
            .with_context(|| format!("failed to create temporary file {}", path.display()))?;
        Ok((
            Self {
                path,
                is_dir: false,
                active: true,
            },
            handle,
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn keep(mut self) {
        self.active = false;
    }

    pub fn persist(mut self, destination: &Path) -> Result<()> {
        fs::rename(&self.path, destination).with_context(|| {
            format!(
                "failed to move temporary output {} to {}",
                self.path.display(),
                destination.display()
            )
        })?;
        self.active = false;
        Ok(())
    }
}

impl Drop for ScopedTempPath {
    fn drop(&mut self) {
        if !self.active {
            return;
        }

        if self.is_dir {
            let _ = fs::remove_dir_all(&self.path);
        } else {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn ensure_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)
        .with_context(|| format!("failed to create directory {}", path.display()))
}

pub fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub fn ensure_parent_dir(path: &Path) -> Result<()> {
    ensure_dir(parent_dir(path))
}

pub fn atomic_write(path: &Path, contents: impl AsRef<[u8]>) -> Result<()> {
    ensure_parent_dir(path)?;
    let prefix = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("lilaccaps-output");
    let (temporary, mut file) =
        ScopedTempPath::private_file(parent_dir(path), prefix, Some("tmp"))?;
    file.write_all(contents.as_ref()).with_context(|| {
        format!(
            "failed to write temporary file {}",
            temporary.path().display()
        )
    })?;
    drop(file);
    preserve_destination_permissions(temporary.path(), path)?;
    temporary.persist(path)
}

/// Apply the existing file's access bits only after all private data has been written.
pub fn preserve_destination_permissions(staged: &Path, destination: &Path) -> Result<()> {
    let metadata = match fs::metadata(destination) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to inspect {}", destination.display()));
        }
    };
    if !metadata.is_file() {
        bail!(
            "destination is not a regular file: {}",
            destination.display()
        );
    }
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() & 0o777);
    }
    fs::set_permissions(staged, permissions).with_context(|| {
        format!(
            "failed to preserve permissions for {}",
            destination.display()
        )
    })
}

pub fn cargo_bin_dir() -> Result<PathBuf> {
    Ok(cargo_install_root()?.join("bin"))
}

pub fn cargo_install_root() -> Result<PathBuf> {
    let override_root = env::var_os("LILACCAPS_INSTALL_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let cargo_home = env::var_os("CARGO_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let executable = current_executable()?
        .canonicalize()
        .context("failed to resolve the installed executable")?;
    resolve_install_root(
        override_root.as_deref(),
        &executable,
        cargo_home.as_deref(),
        dirs::home_dir().as_deref(),
    )
}

fn resolve_install_root(
    override_root: Option<&Path>,
    executable: &Path,
    cargo_home: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf> {
    // An installed executable remembers its Cargo root even when the installer's
    // environment is no longer present. Development binaries use the Cargo default.
    let executable_root = executable
        .parent()
        .filter(|parent| parent.file_name().is_some_and(|name| name == "bin"))
        .and_then(Path::parent);
    let root = override_root
        .or(executable_root)
        .or(cargo_home)
        .map(Path::to_path_buf)
        .or_else(|| home.map(|home| home.join(".cargo")))
        .context("failed to resolve Cargo install root")?;
    let mut depth = 0usize;
    for component in root.components() {
        match component {
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::ParentDir => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let resolves_to_root = root.exists()
        && root
            .canonicalize()
            .with_context(|| format!("failed to resolve Cargo install root {}", root.display()))?
            .parent()
            .is_none();
    if !root.is_absolute() || depth == 0 || resolves_to_root {
        bail!(
            "Cargo install root must be an absolute directory below the filesystem root: {}",
            root.display()
        );
    }
    Ok(root)
}

pub fn install_binary_path() -> Result<PathBuf> {
    Ok(cargo_bin_dir()?.join("lilaccaps"))
}

pub fn current_executable() -> Result<PathBuf> {
    env::current_exe().context("failed to locate current lilaccaps executable")
}

pub fn models_dir(runtime_home: &Path) -> PathBuf {
    runtime_home.join("models")
}

pub fn tmp_dir(runtime_home: &Path) -> PathBuf {
    runtime_home.join("tmp")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeOwnership {
    Dedicated,
    Legacy,
}

const DEDICATED_RUNTIME: &[u8] = b"dedicated lilaccaps runtime v2\n";
const LEGACY_RUNTIME: &[u8] = b"managed by lilaccaps\n";

fn runtime_ownership(runtime_home: &Path) -> Result<Option<RuntimeOwnership>> {
    let marker = runtime_home.join(RUNTIME_MARKER_FILE);
    let metadata = match fs::symlink_metadata(&marker) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    if metadata.is_file() && metadata.len() <= 64 {
        match fs::read(&marker)?.as_slice() {
            DEDICATED_RUNTIME => return Ok(Some(RuntimeOwnership::Dedicated)),
            LEGACY_RUNTIME => return Ok(Some(RuntimeOwnership::Legacy)),
            _ => {}
        }
    }
    bail!("invalid lilaccaps runtime marker: {}", marker.display())
}

pub fn ensure_runtime_marker(runtime_home: &Path, config_path: &Path) -> Result<()> {
    let directory = checked_runtime_directory(runtime_home)?;
    for name in ["models", "tmp", "watermarks"] {
        let path = directory.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_dir() => bail!(
                "managed runtime path is not a real directory: {}",
                path.display()
            ),
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    if runtime_ownership(&directory)?.is_some() {
        return Ok(());
    }
    // Config initialisation may already have created the runtime directory and
    // placed the explicitly selected config in it. It confers ownership of no
    // other entries, including a sibling hard link.
    let config_in_home = parent_dir(config_path).canonicalize().ok().as_ref() == Some(&directory);
    let default_runtime = is_default_runtime_directory(&directory)?;
    let mut legacy_default = false;
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        if config_in_home && Some(entry.file_name().as_os_str()) == config_path.file_name() {
            continue;
        }
        // Pre-marker releases and standalone commands can populate the default
        // runtime before install. Keep their directory ownership conservative.
        if default_runtime
            && matches!(
                entry.file_name().to_str(),
                Some(
                    "tmp"
                        | "models"
                        | "watermarks"
                        | "bootstrap.md"
                        | "helpers"
                        | "caption-checkpoints"
                )
            )
        {
            legacy_default = true;
            continue;
        }
        bail!(
            "refusing to adopt nonempty unowned runtime home: {}",
            directory.display()
        );
    }
    let marker = directory.join(RUNTIME_MARKER_FILE);
    // The exact, complete marker is required to authorise removal. Exclusive
    // create also works on removable volumes without hard links or exclusive rename.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&marker)
        .with_context(|| format!("failed to create runtime marker {}", marker.display()))?;
    file.write_all(if legacy_default {
        LEGACY_RUNTIME
    } else {
        DEDICATED_RUNTIME
    })?;
    file.sync_all()
        .with_context(|| format!("failed to save runtime marker {}", marker.display()))
}

pub fn unique_temp_path(parent: &Path, prefix: &str, extension: Option<&str>) -> PathBuf {
    let sequence = TEMP_PATH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let mut name = format!(".{prefix}-{}-{timestamp}-{sequence}", std::process::id());
    if let Some(extension) = extension.filter(|value| !value.is_empty()) {
        name.push('.');
        name.push_str(extension.trim_start_matches('.'));
    }
    parent.join(name)
}

pub fn paths_refer_to_same_file(left: &Path, right: &Path) -> Result<bool> {
    if left == right {
        return Ok(true);
    }
    if !left.exists() || !right.exists() {
        return Ok(false);
    }

    let left = fs::canonicalize(left)
        .with_context(|| format!("failed to canonicalize {}", left.display()))?;
    let right = fs::canonicalize(right)
        .with_context(|| format!("failed to canonicalize {}", right.display()))?;
    if left == right {
        return Ok(true);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let left_metadata =
            fs::metadata(&left).with_context(|| format!("failed to inspect {}", left.display()))?;
        let right_metadata = fs::metadata(&right)
            .with_context(|| format!("failed to inspect {}", right.display()))?;
        Ok(left_metadata.dev() == right_metadata.dev()
            && left_metadata.ino() == right_metadata.ino())
    }

    #[cfg(not(unix))]
    {
        Ok(false)
    }
}

fn checked_runtime_directory(runtime_home: &Path) -> Result<PathBuf> {
    if !runtime_home.is_absolute() {
        bail!(
            "refusing to remove non-absolute runtime home: {}",
            runtime_home.display()
        );
    }

    let metadata = fs::symlink_metadata(runtime_home)
        .with_context(|| format!("failed to inspect runtime home {}", runtime_home.display()))?;
    if metadata.file_type().is_symlink() {
        bail!(
            "refusing to recursively remove symlinked runtime home: {}",
            runtime_home.display()
        );
    }
    if !metadata.is_dir() {
        bail!(
            "runtime home is not a directory: {}",
            runtime_home.display()
        );
    }

    let canonical = fs::canonicalize(runtime_home).with_context(|| {
        format!(
            "failed to canonicalize runtime home {}",
            runtime_home.display()
        )
    })?;
    let home = dirs::home_dir()
        .context("failed to detect home directory")?
        .canonicalize()
        .context("failed to canonicalize home directory")?;
    let current = env::current_dir()
        .context("failed to detect current directory")?
        .canonicalize()
        .context("failed to canonicalize current directory")?;

    if canonical.parent().is_none()
        || home == canonical
        || home.starts_with(&canonical)
        || current == canonical
        || current.starts_with(&canonical)
    {
        bail!(
            "refusing to remove protected runtime home: {}",
            canonical.display()
        );
    }
    let normal_component_count = canonical
        .components()
        .filter(|component| matches!(component, std::path::Component::Normal(_)))
        .count();
    let has_conventional_name = canonical
        .file_name()
        .is_some_and(|name| name == "lilaccaps");
    if normal_component_count < 2 || (normal_component_count < 4 && !has_conventional_name) {
        bail!(
            "refusing to remove shallow runtime home: {}",
            canonical.display()
        );
    }

    Ok(canonical)
}

fn is_default_runtime_directory(directory: &Path) -> Result<bool> {
    let home = dirs::home_dir()
        .context("failed to detect home directory")?
        .canonicalize()?;
    Ok(directory == home.join(".lilac/lilaccaps"))
}

pub fn validate_runtime_home_for_removal(
    runtime_home: &Path,
) -> Result<(PathBuf, RuntimeOwnership)> {
    let canonical = checked_runtime_directory(runtime_home)?;
    let ownership = match runtime_ownership(&canonical)? {
        Some(ownership) => ownership,
        None if is_default_runtime_directory(&canonical)? => RuntimeOwnership::Legacy,
        None => bail!(
            "refusing to remove unowned runtime home without {}: {}",
            RUNTIME_MARKER_FILE,
            canonical.display()
        ),
    };
    Ok((canonical, ownership))
}

pub fn remove_runtime_files(
    directory: &Path,
    ownership: RuntimeOwnership,
    skill_path: &Path,
) -> Result<()> {
    let manual_path = skill_path.with_file_name("README.md");
    for name in [
        "models",
        "tmp",
        "watermarks",
        "helpers",
        "caption-checkpoints",
    ] {
        let path = directory.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            result => result?,
        };
        if !metadata.is_dir() {
            continue;
        }
        // A custom agent.skill_path may live under a runtime subdirectory.
        // The document checks have already removed any unmodified copies.
        let contains_kept_skill = [skill_path, manual_path.as_path()].iter().any(|document| {
            fs::symlink_metadata(document).is_ok()
                && parent_dir(document)
                    .canonicalize()
                    .is_ok_and(|parent| parent.starts_with(&path))
        });
        if ownership == RuntimeOwnership::Dedicated && !contains_kept_skill {
            if name == "watermarks" {
                for entry in fs::read_dir(&path)? {
                    let entry = entry?;
                    if let Some(name) = entry.file_name().to_str()
                        && crate::watermark_presets::load(directory, name).is_ok()
                    {
                        crate::watermark_presets::remove(directory, name)?;
                    }
                }
                remove_empty_directory(&path)?;
            } else {
                fs::remove_dir_all(&path)?;
            }
        } else {
            // A legacy marker could have been placed in an arbitrary user's
            // directory. Existing cache names don't establish ownership.
            remove_empty_directory(&path)?;
        }
    }
    let marker = directory.join(RUNTIME_MARKER_FILE);
    if runtime_ownership(directory)?.is_some() {
        fs::remove_file(marker)?;
    }
    remove_empty_directory(directory)
}

fn remove_empty_directory(path: &Path) -> Result<()> {
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(e) => Err(e).with_context(|| format!("failed to remove directory {}", path.display())),
    }
}

pub fn command_exists(name: &str) -> bool {
    command_path(name).is_some()
}

pub fn command_path(name: &str) -> Option<PathBuf> {
    let explicit = Path::new(name);
    if explicit.components().count() > 1 {
        return explicit.is_file().then(|| explicit.to_path_buf());
    }
    env::var_os("PATH").and_then(|path| {
        env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

fn caption_agent_status(config: &Config, translation: bool) -> DependencyStatus {
    let (section, command, home, validation) = if translation {
        (
            "translate",
            config.translate.command.as_str(),
            config.translate.codex_home.as_deref(),
            crate::translate::validate_config(&config.translate),
        )
    } else {
        (
            "transcribe.cleanup",
            config.transcribe.cleanup.command.as_str(),
            config.transcribe.cleanup.codex_home.as_deref(),
            crate::translate::validate_agent_config(
                &config.transcribe.cleanup.command,
                &config.transcribe.cleanup.model,
                &config.transcribe.cleanup.reasoning_effort,
                "transcribe.cleanup",
            ),
        )
    };
    let result =
        validation.and_then(|()| crate::translate::preflight_agent(command, home, section));
    let path = command_path(command);
    DependencyStatus {
        dependency: CommandDependency {
            name: if translation {
                "translation"
            } else {
                "source_review"
            },
            purpose: if translation {
                "translate and independently verify captions"
            } else {
                "review source captions before translation"
            },
            install_hint: "Check the configured Codex command, its required flags and selected ChatGPT login",
            brew_package: None,
            version_args: &[],
        },
        available: path.is_some(),
        healthy: result.is_ok(),
        path,
        version: None,
        error: result.err().map(|error| error.to_string()),
    }
}

pub fn ensure_dependency(dep: CommandDependency) -> Result<()> {
    let status = probe_dependency(dep);
    if status.healthy {
        return Ok(());
    }

    if let Some(error) = status.error.as_deref() {
        let path = status
            .path
            .as_deref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| dep.name.to_string());
        bail!(
            "{} at {} is required to {} but failed its health check: {}. {}",
            dep.name,
            path,
            dep.purpose,
            error,
            dep.install_hint
        );
    }

    bail!(
        "{} is required to {} but was not found on PATH. {}",
        dep.name,
        dep.purpose,
        dep.install_hint
    );
}

pub fn collect_dependency_statuses() -> Vec<DependencyStatus> {
    ALL_DEPENDENCIES
        .iter()
        .copied()
        .map(probe_dependency)
        .collect()
}

pub fn probe_dependency(dependency: CommandDependency) -> DependencyStatus {
    let Some(path) = command_path(dependency.name) else {
        return DependencyStatus {
            dependency,
            available: false,
            healthy: false,
            path: None,
            version: None,
            error: None,
        };
    };

    match Command::new(&path).args(dependency.version_args).output() {
        Ok(output) => {
            let version =
                first_output_line(&output.stdout).or_else(|| first_output_line(&output.stderr));
            if output.status.success() {
                DependencyStatus {
                    dependency,
                    available: true,
                    healthy: true,
                    path: Some(path),
                    version,
                    error: None,
                }
            } else {
                DependencyStatus {
                    dependency,
                    available: true,
                    healthy: false,
                    path: Some(path),
                    version: None,
                    error: Some(
                        version.unwrap_or_else(|| format!("exited with status {}", output.status)),
                    ),
                }
            }
        }
        Err(error) => DependencyStatus {
            dependency,
            available: true,
            healthy: false,
            path: Some(path),
            version: None,
            error: Some(error.to_string()),
        },
    }
}

fn first_output_line(output: &[u8]) -> Option<String> {
    String::from_utf8_lossy(output)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

pub fn collect_doctor_report() -> DoctorReport {
    let statuses = collect_dependency_statuses();
    let mut missing_commands = Vec::new();
    let mut advisories = Vec::new();
    let mut brew_packages = Vec::new();

    for status in &statuses {
        if status.healthy {
            continue;
        }

        missing_commands.push(status.dependency.name.to_string());
        advisories.push(if let Some(error) = &status.error {
            let path = status
                .path
                .as_deref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| status.dependency.name.to_string());
            format!(
                "{} at {} was found but failed its health check: {}. {}",
                status.dependency.name, path, error, status.dependency.install_hint
            )
        } else {
            format!(
                "{} is required to {} but was not found on PATH. {}",
                status.dependency.name, status.dependency.purpose, status.dependency.install_hint
            )
        });

        if let Some(package) = status.dependency.brew_package
            && !brew_packages.iter().any(|item| item == package)
        {
            brew_packages.push(package.to_string());
        }
    }

    let can_fix_with_brew = cfg!(target_os = "macos")
        && command_exists(BREW_DEPENDENCY.name)
        && !brew_packages.is_empty();

    DoctorReport {
        statuses,
        decoder_ready: false,
        missing_commands,
        advisories,
        brew_packages,
        can_fix_with_brew,
    }
}

pub fn collect_doctor_report_for_config(config: &Config) -> DoctorReport {
    let mut report = collect_doctor_report();
    let uv = probe_dependency(UV_DEPENDENCY);
    if config.transcribe.engine == TranscribeEngine::FasterWhisper {
        if !uv.healthy {
            report.missing_commands.push("uv".to_string());
            report
                .advisories
                .push("faster-whisper requires a working uv executable on PATH".to_string());
            if !report.brew_packages.iter().any(|package| package == "uv") {
                report.brew_packages.push("uv".to_string());
            }
        }
        let decoder = crate::faster_whisper::dependency_ready(&config.runtime.home);
        report.decoder_ready = decoder.is_ok();
        if let Err(error) = decoder {
            report
                .advisories
                .push(format!("local ASR dependencies are not ready: {error}"));
        }
    }
    report.statuses.push(uv);
    for translation in [false, true] {
        let status = caption_agent_status(config, translation);
        if let Some(error) = &status.error {
            report.advisories.push(error.clone());
            // Optional agent capabilities must not prevent a local-only install.
            if !translation && config.transcribe.cleanup.enabled {
                report
                    .missing_commands
                    .push(status.dependency.name.to_string());
            }
        }
        report.statuses.push(status);
    }
    report.advisories.push("Caption readiness checks CLI capabilities and selected ChatGPT login only; model access and token freshness are not verified without an explicit model smoke request".to_string());
    report.can_fix_with_brew = cfg!(target_os = "macos")
        && command_exists(BREW_DEPENDENCY.name)
        && !report.brew_packages.is_empty();
    report
}

pub fn fix_dependencies_with_brew(report: &DoctorReport) -> Result<Vec<String>> {
    if report.brew_packages.is_empty() {
        return Ok(Vec::new());
    }

    if !cfg!(target_os = "macos") {
        bail!("automatic prerequisite installation is only supported on macOS with Homebrew");
    }

    ensure_dependency(BREW_DEPENDENCY)?;

    for package in &report.brew_packages {
        let action = if brew_package_installed(package)? {
            "reinstall"
        } else {
            "install"
        };
        run_brew(&[action, package], "repairing lilaccaps prerequisites")?;
    }

    relink_ffmpeg_full_if_installed()?;

    Ok(report.brew_packages.clone())
}

pub fn update_dependencies_with_brew() -> Result<DependencyUpdateReport> {
    if !cfg!(target_os = "macos") {
        return Ok(DependencyUpdateReport {
            updated_packages: Vec::new(),
            skipped_reason: Some(
                "automatic dependency updates are only supported on macOS with Homebrew"
                    .to_string(),
            ),
        });
    }

    if !command_exists(BREW_DEPENDENCY.name) {
        return Ok(DependencyUpdateReport {
            updated_packages: Vec::new(),
            skipped_reason: Some("Homebrew is not available".to_string()),
        });
    }

    run_brew(&["update"], "refreshing Homebrew package metadata")?;

    let mut updated_packages = Vec::new();
    for package in MANAGED_BREW_PACKAGES {
        let action = if brew_package_installed(package)? {
            "upgrade"
        } else {
            "install"
        };
        run_brew(&[action, package], "updating lilaccaps dependencies")?;
        updated_packages.push(package.to_string());
    }

    relink_ffmpeg_full_if_installed()?;

    let unhealthy = collect_dependency_statuses()
        .into_iter()
        .filter(|status| !status.healthy)
        .map(|status| status.dependency.name)
        .collect::<Vec<_>>();
    if !unhealthy.is_empty() {
        bail!(
            "dependency update completed but these commands are still unhealthy: {}",
            unhealthy.join(", ")
        );
    }

    Ok(DependencyUpdateReport {
        updated_packages,
        skipped_reason: None,
    })
}

fn brew_package_installed(package: &str) -> Result<bool> {
    let output = Command::new("brew")
        .args(["list", "--versions", package])
        .output()
        .with_context(|| format!("failed to inspect Homebrew package {package}"))?;
    Ok(output.status.success())
}

fn run_brew(args: &[&str], context: &str) -> Result<()> {
    let status = Command::new("brew")
        .args(args)
        .status()
        .with_context(|| format!("failed to start Homebrew while {context}"))?;
    if !status.success() {
        bail!("Homebrew failed while {context}: brew {}", args.join(" "));
    }
    Ok(())
}

fn relink_ffmpeg_full_if_installed() -> Result<()> {
    if !brew_package_installed("ffmpeg-full")? {
        return Ok(());
    }

    if brew_package_installed("ffmpeg")? {
        run_brew(
            &["unlink", "ffmpeg"],
            "unlinking the fallback ffmpeg package",
        )?;
    }
    run_brew(
        &["link", "--overwrite", "--force", "ffmpeg-full"],
        "linking ffmpeg-full",
    )
}

pub fn detect_runtime_health(
    paths: &ConfigPaths,
    config: &Config,
    report: &DoctorReport,
) -> RuntimeHealth {
    let install_path = install_binary_path().ok();
    let installed = install_path.as_ref().is_some_and(|path| path.exists());
    let status = |name: &str| report.statuses.iter().find(|s| s.dependency.name == name);
    let healthy = |name: &str| status(name).is_some_and(|s| s.healthy);
    let cargo_available = healthy("cargo");
    let ffmpeg_available = healthy("ffmpeg");
    let ffprobe_available = healthy("ffprobe");
    let cmake_available = healthy("cmake");
    let magick_available = healthy("magick");
    let uv_available = healthy("uv");
    let source_review_ready = healthy("source_review");
    let translation_ready = healthy("translation");
    let codex_available = ["source_review", "translation"]
        .iter()
        .all(|name| status(name).is_some_and(|s| s.available));
    let model_path = crate::model::resolved_model_path(paths, config).ok();
    let model_ready = model_path
        .as_ref()
        .is_some_and(|path| match config.transcribe.engine {
            TranscribeEngine::WhisperRs => fs::metadata(path)
                .map(|metadata| metadata.is_file() && metadata.len() > 0)
                .unwrap_or(false),
            TranscribeEngine::FasterWhisper => directory_has_entries(path),
        });
    let transcription_engine_ready = match config.transcribe.engine {
        TranscribeEngine::WhisperRs => model_ready,
        TranscribeEngine::FasterWhisper => uv_available && report.decoder_ready,
    };
    let cleanup_ready = source_review_ready;
    let fallback_renderer_ready = ffmpeg_available && ffprobe_available && magick_available;
    let configured_overlay =
        crate::pipelines::burnin::configured_style(config, None, None).uses_overlay_renderer();
    let native_renderer_ready = !configured_overlay
        && ffmpeg_available
        && crate::media::ffmpeg_supports_filter("subtitles").unwrap_or(false);
    let render_ready =
        ffmpeg_available && ffprobe_available && (fallback_renderer_ready || native_renderer_ready);
    let translated_workflow_ready = transcription_engine_ready
        && model_ready
        && source_review_ready
        && translation_ready
        && render_ready;

    let mut missing = Vec::new();
    if !paths.config_path.exists() {
        missing.push("config".to_string());
    }
    if !paths.runtime_home.exists() {
        missing.push("runtime_home".to_string());
    }
    if !config.agent.skill_path.exists() {
        missing.push("skill_path".to_string());
    }
    if !ffmpeg_available {
        missing.push("ffmpeg".to_string());
    }
    if !ffprobe_available {
        missing.push("ffprobe".to_string());
    }
    if !model_ready {
        missing.push("model".to_string());
    }
    if !transcription_engine_ready {
        missing.push("transcription_engine".to_string());
    }
    if config.transcribe.cleanup.enabled && !cleanup_ready {
        missing.push("cleanup".to_string());
    }

    RuntimeHealth {
        installed,
        config_valid: missing.iter().all(|item| item != "config"),
        healthy: installed && missing.is_empty(),
        cargo_available,
        ffmpeg_available,
        ffprobe_available,
        cmake_available,
        magick_available,
        uv_available,
        codex_available,
        transcription_engine_ready,
        cleanup_enabled: config.transcribe.cleanup.enabled,
        cleanup_ready,
        source_review_ready,
        translation_ready,
        render_ready,
        translated_workflow_ready,
        build_ready: cargo_available && cmake_available,
        fallback_renderer_ready,
        model_ready,
        missing,
    }
}

fn directory_has_entries(path: &Path) -> bool {
    fs::read_dir(path)
        .ok()
        .and_then(|mut entries| entries.next())
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::{
        CommandDependency, DoctorReport, ScopedTempPath, ensure_dependency, ensure_runtime_marker,
        first_output_line, fix_dependencies_with_brew, paths_refer_to_same_file,
        resolve_install_root, unique_temp_path, validate_runtime_home_for_removal,
    };
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_dir(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("test clock should be after unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "lilaccaps-runtime-{name}-{}-{unique}",
            std::process::id()
        ))
    }

    #[cfg(unix)]
    #[test]
    fn caption_readiness_is_independent_of_cleanup_enabled_and_checks_each_command() {
        use std::os::unix::fs::PermissionsExt;
        let directory =
            ScopedTempPath::directory(&std::env::temp_dir(), "caption-capabilities").unwrap();
        let command = directory.path().join("working-codex");
        fs::write(&command, "#!/bin/sh\nif [ \"$1 $2\" = 'exec --help' ]; then\n echo '--ignore-user-config --sandbox --ephemeral --skip-git-repo-check --config --output-schema --output-last-message --model'\nelse\n echo 'Logged in using ChatGPT'\nfi\n").unwrap();
        fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).unwrap();
        let mut config = crate::config::default_config().unwrap();
        assert!(!config.transcribe.cleanup.enabled);
        config.transcribe.cleanup.command = directory
            .path()
            .join("missing-codex")
            .to_string_lossy()
            .into_owned();
        config.translate.command = command.to_string_lossy().into_owned();
        let source = super::caption_agent_status(&config, false);
        let translation = super::caption_agent_status(&config, true);
        assert!(
            !source.healthy,
            "disabled cleanup must not imply source review is ready"
        );
        assert!(source.error.unwrap().contains("transcribe.cleanup.command"));
        assert!(
            translation.healthy,
            "translation must check its own configured command"
        );
        assert_eq!(translation.path, Some(command));
        config.translate.codex_home = Some(directory.path().join("missing-profile"));
        let translation = super::caption_agent_status(&config, true);
        assert!(!translation.healthy);
        assert!(translation.error.unwrap().contains("translate.codex_home"));
    }

    #[test]
    fn lifecycle_keeps_the_active_custom_installation_root() {
        let root = resolve_install_root(
            None,
            Path::new("/custom/cargo/bin/lilaccaps"),
            Some(Path::new("/ordinary/cargo")),
            Some(Path::new("/user")),
        )
        .unwrap();
        assert_eq!(root, Path::new("/custom/cargo"));
        assert_eq!(
            resolve_install_root(
                Some(Path::new("/explicit/root")),
                Path::new("/custom/cargo/bin/lilaccaps"),
                None,
                None,
            )
            .unwrap(),
            Path::new("/explicit/root")
        );
    }

    #[test]
    fn development_binaries_use_cargo_home_or_the_default() {
        let executable = Path::new("/repo/target/debug/lilaccaps");
        assert_eq!(
            resolve_install_root(None, executable, Some(Path::new("/cargo")), None).unwrap(),
            Path::new("/cargo")
        );
        assert_eq!(
            resolve_install_root(None, executable, None, Some(Path::new("/user"))).unwrap(),
            Path::new("/user/.cargo")
        );
        for invalid in ["relative", "/", "/tmp/.."] {
            assert!(
                resolve_install_root(Some(Path::new(invalid)), executable, None, None).is_err()
            );
        }
    }

    #[test]
    fn missing_dependency_error_includes_install_hint() {
        let missing = CommandDependency {
            name: "definitely-not-a-real-command-for-lilaccaps-tests",
            purpose: "exercise dependency error messaging",
            install_hint: "Install it with the package manager used for this environment",
            brew_package: None,
            version_args: &["--version"],
        };
        let err = ensure_dependency(missing).unwrap_err();
        let message = err.to_string();
        assert!(message.contains(missing.name));
        assert!(message.contains(missing.install_hint));
    }

    #[test]
    fn unhealthy_dependency_error_includes_probe_failure() {
        let unhealthy = CommandDependency {
            name: "sh",
            purpose: "exercise dependency health checks",
            install_hint: "Repair the command",
            brew_package: None,
            version_args: &["-c", "printf 'synthetic probe failure\\n' >&2; exit 7"],
        };
        let err = ensure_dependency(unhealthy).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("failed its health check"));
        assert!(message.contains("synthetic probe failure"));
    }

    #[test]
    fn brew_fix_rejects_non_macos_without_running_brew() {
        if cfg!(target_os = "macos") {
            return;
        }

        let report = DoctorReport {
            statuses: Vec::new(),
            decoder_ready: false,
            missing_commands: vec!["ffmpeg".to_string()],
            advisories: vec!["ffmpeg missing".to_string()],
            brew_packages: vec!["ffmpeg".to_string()],
            can_fix_with_brew: false,
        };

        let err = fix_dependencies_with_brew(&report).unwrap_err();
        assert!(
            err.to_string()
                .contains("only supported on macOS with Homebrew")
        );
    }

    #[test]
    fn extracts_first_non_empty_version_line() {
        let line = first_output_line(b"\nffmpeg version 8.1.2\nconfiguration: test\n");
        assert_eq!(line.as_deref(), Some("ffmpeg version 8.1.2"));
    }

    #[test]
    fn unique_temp_paths_do_not_collide() {
        let first = unique_temp_path(Path::new("/tmp"), "audio", Some("wav"));
        let second = unique_temp_path(Path::new("/tmp"), "audio", Some("wav"));
        assert_ne!(first, second);
        assert_eq!(
            first.extension().and_then(|value| value.to_str()),
            Some("wav")
        );
    }

    #[test]
    fn same_path_is_detected_without_touching_the_file_system() {
        assert!(
            paths_refer_to_same_file(Path::new("input.mp4"), Path::new("input.mp4"))
                .expect("matching paths should compare")
        );
    }

    #[test]
    fn hard_link_is_detected_as_same_file() {
        let dir = test_dir("hard-link");
        fs::create_dir_all(&dir).expect("test directory should be created");
        let input = dir.join("input.mp4");
        let output = dir.join("output.mp4");
        fs::write(&input, b"video").expect("test input should be written");
        fs::hard_link(&input, &output).expect("hard link should be created");

        assert!(paths_refer_to_same_file(&input, &output).expect("paths should compare"));
        fs::remove_dir_all(dir).expect("test directory should be removed");
    }

    #[test]
    fn scoped_temp_path_cleans_file_and_directory() {
        let dir = test_dir("scoped-temp");
        fs::create_dir_all(&dir).expect("test directory should be created");

        let temp_file_path = {
            let temp = ScopedTempPath::file(&dir, "output", Some("srt"));
            fs::write(temp.path(), b"temporary").expect("temporary file should be written");
            temp.path().to_path_buf()
        };
        assert!(!temp_file_path.exists());

        let temp_dir_path = {
            let temp = ScopedTempPath::directory(&dir, "overlays")
                .expect("temporary directory should be created");
            fs::write(temp.path().join("cue.png"), b"temporary")
                .expect("temporary directory content should be written");
            temp.path().to_path_buf()
        };
        assert!(!temp_dir_path.exists());

        fs::remove_dir_all(dir).expect("test directory should be removed");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_writes_start_private_and_preserve_existing_access_bits() {
        use std::os::unix::fs::PermissionsExt;
        let directory = ScopedTempPath::directory(&std::env::temp_dir(), "file-modes").unwrap();
        let path = directory.path().join("captions.srt");
        super::atomic_write(&path, b"private").unwrap();
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(), 0o600);
        for preserved in [0o600, 0o640, 0o400] {
            fs::set_permissions(&path, fs::Permissions::from_mode(preserved)).unwrap();
            super::atomic_write(&path, b"updated").unwrap();
            assert_eq!(mode(), preserved);
        }
    }

    #[test]
    fn runtime_removal_requires_owned_safe_directory() {
        let root = test_dir("remove");
        let runtime_home = root.join("nested").join("runtime");
        fs::create_dir_all(&runtime_home).expect("runtime home should be created");
        let error = validate_runtime_home_for_removal(&runtime_home)
            .expect_err("unmarked custom runtime should be rejected");
        assert!(error.to_string().contains("unowned runtime home"));

        ensure_runtime_marker(&runtime_home, &runtime_home.join("config.toml"))
            .expect("runtime marker should be written");
        let validated = validate_runtime_home_for_removal(&runtime_home)
            .expect("marked custom runtime should be accepted");
        assert_eq!(
            validated.0,
            runtime_home.canonicalize().expect("path should resolve")
        );

        fs::remove_dir_all(root).expect("test directory should be removed");
    }

    #[test]
    fn runtime_removal_rejects_shallow_directory_even_with_marker() {
        if !cfg!(unix) {
            return;
        }
        let unique = test_dir("shallow-remove");
        let runtime_home = Path::new("/tmp").join(
            unique
                .file_name()
                .expect("temporary test path should have a name"),
        );
        fs::create_dir_all(&runtime_home).expect("runtime home should be created");
        fs::write(
            runtime_home.join(super::RUNTIME_MARKER_FILE),
            super::DEDICATED_RUNTIME,
        )
        .unwrap();

        let error = validate_runtime_home_for_removal(&runtime_home)
            .expect_err("shallow runtime should be rejected");
        assert!(error.to_string().contains("shallow runtime home"));

        fs::remove_dir_all(runtime_home).expect("test directory should be removed");
    }
}
