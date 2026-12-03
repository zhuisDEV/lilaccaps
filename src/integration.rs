use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::config::{AgentConfig, Config, ConfigPaths, expand_home};
use crate::runtime::{atomic_write, sha256_bytes};

const HASH_MARKER: &str = "\n<!-- generated-by-lilaccaps sha256=";
// Exact bytes emitted by the tagged releases before generated files carried
// their own baseline hash. Unrecognised legacy documents are user-owned.
const LEGACY_SKILLS: &[&str] = &[
    "adbecd6e0293a00ab157d873a241737039a251ce98cdd96769c4ca41b7abb9db",
    "e4b0ca24ba17a3e42149e5d71062c84aa4f16ce9801ac98b980d451dd86a4415",
    "0d1fe37cc0891e8e215dd2ca4737e8479040e7ee780f7b41b7e63a2bfa553dc1",
    "b4b397d6dfb2bdb3cadd2b0590e4d51a0c0eedc64e73f93dae03aba3d61aff42",
    "06c2340d3d819d9f57e2b42ded04f12bd395178e33ac5a5ddc93ed7f776b3be4",
    "f79de5c6e3899386d4088a124f58a4e3b0b8509fce8b504df0420b94ed41f45d",
    "c949809b22faf493644866df7984e2a658da94eb785ba062d99164068bb34071",
    "85cb5a772e32192971300e355a2607d6014f84a9ca6f9222ce9e597ae42fad2a",
    "85b5ecb6dbdf10f8bac28fb04fc106e9c5bdf0a0fcf70dc094230ce746380042",
    "eeefdb0ebaa6e8e5513a90b527fde91a055557e6e5ca87b5eade33a4734b8604",
    "ca227bfaacadfec427810147f2b05dc3a728a6b81f9e36d497bc854df809f6da",
    "a127b2e9149898b13f9172e9f3d355c1dbec5747e537dd3e0d094145e9804b3f",
];
const LEGACY_MANUALS: &[&str] = &[
    "1e99c5b84850179b6038ed700475c1e1ac4a2b5adb8fc59ad1dc883ef7969375",
    "2827d7c9e609b05a7fb61a24c524f20fbc958863932aa322b7bc7fd3ab5f83bc",
];

pub fn default_skill_path() -> Result<PathBuf> {
    if let Ok(openclaw_home) = env::var("OPENCLAW_HOME") {
        return expand_home(
            &PathBuf::from(openclaw_home)
                .join("skills")
                .join("lilaccaps")
                .join("SKILL.md"),
        );
    }

    if let Ok(codex_home) = env::var("CODEX_HOME") {
        return expand_home(&PathBuf::from(codex_home).join("skills/lilaccaps/SKILL.md"));
    }
    expand_home(std::path::Path::new("~/.codex/skills/lilaccaps/SKILL.md"))
}

pub fn detect_skill_path(agent: &AgentConfig) -> Option<PathBuf> {
    let configured = &agent.skill_path;
    if configured.exists() {
        return Some(configured.clone());
    }

    let default = default_skill_path().ok()?;
    if default.exists() {
        return Some(default);
    }

    None
}

pub fn write_bootstrap_markdown(paths: &ConfigPaths, config: &Config) -> Result<PathBuf> {
    let bootstrap_path = paths.runtime_home.join("bootstrap.md");
    let content = bootstrap_contents(paths, config);
    refresh_document(
        &bootstrap_path,
        &content,
        &[&sha256_bytes(content.as_bytes())],
        true,
    )?;
    Ok(bootstrap_path)
}

fn bootstrap_contents(paths: &ConfigPaths, config: &Config) -> String {
    format!(
        "# LilacCaps bootstrap\n\nConfig: `{}`\n\nRuntime: `{}`\n\nSkill: `{}`\n\n\
Use `lilaccaps status` and `lilaccaps doctor` to inspect readiness. On macOS, \
`doctor --fix` repairs mapped Homebrew dependencies. On externally managed systems, \
use `update --skip-dependencies` when updating.\n\n\
Caption projects use `workflow start`, `resume`, `status`, `accept` and `render`. \
Generation and verification send text to authenticated Codex through the existing ChatGPT login. \
Check authentication with `codex login status`. Review the generated SRT and reports before \
acceptance, then inspect the rendered video. Text-only review is not an audio audit.\n\n\
Use `watermark-preset save/list/show/remove` for reusable text/image marks. Saved images and explicit \
font files are copied into the runtime's `watermarks/` folder; project snapshots survive removal \
of the library preset.\n\n\
See the configured skill for the complete workflow and the repository README for settings.\n",
        paths.config_path.display(),
        paths.runtime_home.display(),
        config.agent.skill_path.display()
    )
}

pub fn remove_generated_bootstrap(paths: &ConfigPaths, config: &Config) -> Result<()> {
    let legacy = sha256_bytes(bootstrap_contents(paths, config).as_bytes());
    remove_document(&paths.runtime_home.join("bootstrap.md"), &[&legacy])?;
    Ok(())
}

#[derive(PartialEq, Eq)]
enum DocumentState {
    Absent,
    Generated,
    Custom,
}

fn document_state(path: &Path, legacy: &[&str]) -> Result<DocumentState> {
    let metadata = match fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(DocumentState::Absent),
        result => result.with_context(|| format!("failed to inspect {}", path.display()))?,
    };
    if !metadata.is_file() || metadata.len() > 1024 * 1024 {
        return Ok(DocumentState::Custom);
    }
    let bytes = fs::read(path)?;
    let valid_footer = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| text.strip_suffix(" -->\n"))
        .and_then(|text| text.rsplit_once(HASH_MARKER))
        .is_some_and(|(body, baseline)| sha256_bytes(body.as_bytes()) == baseline);
    if valid_footer || legacy.contains(&sha256_bytes(&bytes).as_str()) {
        Ok(DocumentState::Generated)
    } else {
        Ok(DocumentState::Custom)
    }
}

fn refresh_document(path: &Path, body: &str, legacy: &[&str], create: bool) -> Result<bool> {
    match document_state(path, legacy)? {
        DocumentState::Custom => return Ok(false),
        DocumentState::Absent if !create => return Ok(false),
        _ => {}
    }
    atomic_write(
        path,
        format!("{body}{HASH_MARKER}{} -->\n", sha256_bytes(body.as_bytes())),
    )?;
    Ok(true)
}

fn remove_document(path: &Path, legacy: &[&str]) -> Result<bool> {
    if document_state(path, legacy)? == DocumentState::Generated {
        fs::remove_file(path)?;
        return Ok(true);
    }
    Ok(false)
}

pub fn ensure_skill_file(config: &Config) -> Result<PathBuf> {
    let path = &config.agent.skill_path;
    let generated = refresh_document(path, include_str!("../SKILL.md"), LEGACY_SKILLS, true)?;
    let manual = path.with_file_name("README.md");
    if manual != *path {
        refresh_document(
            &manual,
            include_str!("../README.md"),
            LEGACY_MANUALS,
            generated,
        )?;
    }
    Ok(path.clone())
}

pub fn remove_generated_skill_file(path: &Path) -> Result<bool> {
    let removed = remove_document(path, LEGACY_SKILLS)?;
    let manual = path.with_file_name("README.md");
    if manual != path {
        remove_document(&manual, LEGACY_MANUALS)?;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::ScopedTempPath;

    // Capture the actual v0.1.0 output rather than seeding a current digest.
    const V010_SKILL: &str = "<!-- generated-by-lilaccaps -->\n# lilaccaps\n\nUse the `lilaccaps` CLI for transcription and subtitle rendering.\n\n## Commands\n- `lilaccaps doctor`\n- `lilaccaps status`\n- `lilaccaps transcribe <input>`\n- `lilaccaps burnin <video> --subs <subtitle-file>`\n\n## Notes\n- `burnin` is render-only.\n- transcription is a separate workflow.\n- runtime home is configured via `lilaccaps.toml` and `LILACCAPS_HOME`.\n";

    #[test]
    fn legacy_and_current_skill_edits_survive_refresh_and_removal() {
        let temp = ScopedTempPath::directory(&std::env::temp_dir(), "skill-edits").unwrap();
        let mut config = crate::config::default_config().unwrap();
        let path = temp.path().join("SKILL.md");
        let manual = path.with_file_name("README.md");
        config.agent.skill_path = path.clone();
        let old_custom = V010_SKILL.replace("subtitle rendering", "custom work");
        fs::write(&path, &old_custom).unwrap();
        ensure_skill_file(&config).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), old_custom);
        assert!(!remove_generated_skill_file(&path).unwrap());

        fs::write(&path, V010_SKILL).unwrap();
        ensure_skill_file(&config).unwrap();
        let generated = fs::read_to_string(&path).unwrap();
        assert!(generated.contains(HASH_MARKER));
        let custom_manual = format!("Personal notes\n{}", fs::read_to_string(&manual).unwrap());
        fs::write(&manual, &custom_manual).unwrap();
        ensure_skill_file(&config).unwrap();
        assert_eq!(fs::read_to_string(&manual).unwrap(), custom_manual);
        assert!(remove_generated_skill_file(&path).unwrap());
        assert!(manual.exists());

        fs::remove_file(&manual).unwrap();
        ensure_skill_file(&config).unwrap();
        let custom = generated.replace("---", "---\n# local edit");
        assert_ne!(custom, generated);
        fs::write(&path, &custom).unwrap();
        ensure_skill_file(&config).unwrap();
        assert!(!remove_generated_skill_file(&path).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), custom);
        assert!(!manual.exists());
    }
}
