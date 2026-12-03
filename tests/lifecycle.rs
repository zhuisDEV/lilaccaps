mod common;

use common::Fixture;
use std::fs;
use std::process::Command;

#[test]
fn missing_explicit_uninstall_config_is_rejected_before_preview() {
    let fixture = Fixture::new();
    let result = fixture
        .command()
        .args(["uninstall", "--config-path", "missing.toml"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(error.contains("failed to read config file missing.toml"));
    assert!(!error.contains("runtime_home ="));
}

#[cfg(unix)]
#[test]
fn new_config_ignores_the_current_checkout_remote() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let tools = fixture.0.join("tools");
    fs::create_dir(&tools).unwrap();
    let git = tools.join("git");
    fs::write(
        &git,
        "#!/bin/sh\nprintf '%s\\n' 'https://github.com/example/unrelated-project.git'\n",
    )
    .unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    // Only git is available: installation must stop after config creation, before
    // binary, model or skill writes. The old inference would persist the fake origin.
    let result = fixture
        .command()
        .env("PATH", &tools)
        .args(["install", "--config-path", "new.toml"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("prerequisite check failed"));
    let config = fs::read_to_string(fixture.0.join("new.toml")).unwrap();
    assert!(config.contains("github_repo = \"zhuisDEV/lilaccaps\""));
}

#[cfg(unix)]
#[test]
fn lifecycle_follows_the_custom_binary_through_a_launcher_symlink() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let bin = fixture.0.join("custom/bin");
    let launcher_dir = fixture.0.join("launcher/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&launcher_dir).unwrap();
    let installed = bin.join("lilaccaps");
    fs::copy(env!("CARGO_BIN_EXE_lilaccaps"), &installed).unwrap();
    let launcher = launcher_dir.join("lilaccaps");
    symlink(&installed, &launcher).unwrap();
    let config = fixture.0.join("config.toml");
    fs::write(&config, format!(
        "[runtime]\nhome = {:?}\n[agent]\nskill_path = {:?}\n[release]\n[transcribe.model]\nid = \"base\"\n",
        fixture.0.join("runtime"), fixture.0.join("SKILL.md"),
    )).unwrap();
    for override_root in [None, Some(fixture.0.join("override"))] {
        let mut command = Command::new(&launcher);
        command
            .env("CARGO_HOME", fixture.0.join("ordinary"))
            .env_remove("LILACCAPS_INSTALL_ROOT")
            .env_remove("LILACCAPS_HOME")
            .arg("uninstall")
            .arg("--config-path")
            .arg(&config);
        if let Some(root) = &override_root {
            command.env("LILACCAPS_INSTALL_ROOT", root);
        }
        let result = command.output().unwrap();
        assert!(!result.status.success());
        let expected = override_root.unwrap_or_else(|| fixture.0.join("custom"));
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(&format!(
                "binary_path = {}",
                expected.join("bin/lilaccaps").display()
            )),
            "{}",
            String::from_utf8_lossy(&result.stderr),
        );
        assert!(installed.metadata().unwrap().len() > 0);
    }
}

#[cfg(unix)]
#[test]
fn lifecycle_preserves_unowned_directories_and_preexisting_legacy_contents() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let fixture = Fixture::new();
    let root = &fixture.0;
    let tools = root.join("tools");
    let runtime = root.join("storage/runtime");
    let model = root.join("stub-model.bin");
    let skill = root.join("agent/SKILL.md");
    let config = root.join("config.toml");
    fs::create_dir(&tools).unwrap();
    fs::create_dir_all(&runtime).unwrap();
    fs::write(&model, b"offline fixture").unwrap();
    for name in ["cargo", "ffmpeg", "ffprobe", "cmake", "magick"] {
        let tool = tools.join(name);
        fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let config_text = format!(
        "[runtime]\nhome = {runtime:?}\n[agent]\nskill_path = {skill:?}\n[release]\ngithub_repo = \"example/lilaccaps\"\n[transcribe.model]\nid = \"base\"\npath = {model:?}\n"
    );
    fs::write(&config, &config_text).unwrap();
    let run = |args: &[&str]| {
        fixture
            .command()
            .env("HOME", root)
            .env("PATH", &tools)
            .env("LILACCAPS_HOME", &runtime)
            .env("LILACCAPS_INSTALL_ROOT", root.join("installed"))
            .args(args)
            .arg("--config-path")
            .arg(&config)
            .output()
            .unwrap()
    };
    let foreign = runtime.join("personal.mp4");
    let marker = runtime.join(".lilaccaps-runtime");
    fs::write(&foreign, b"original").unwrap();
    assert!(!run(&["install"]).status.success());
    assert!(!marker.exists());
    assert!(!run(&["uninstall", "--yes"]).status.success());
    assert!(config.exists());
    fs::write(&marker, b"unrelated marker").unwrap();
    assert!(!run(&["install"]).status.success());
    fs::remove_file(&marker).unwrap();
    symlink(&foreign, &marker).unwrap();
    assert!(!run(&["uninstall", "--yes"]).status.success());
    fs::remove_file(&marker).unwrap();

    fs::write(&marker, b"managed by lilaccaps\n").unwrap();
    let legacy_cache = runtime.join("models/personal.bin");
    fs::create_dir(runtime.join("models")).unwrap();
    fs::write(&legacy_cache, b"prior content").unwrap();
    let upgraded = run(&["install"]);
    assert!(
        upgraded.status.success(),
        "{}",
        String::from_utf8_lossy(&upgraded.stderr)
    );
    let removed = run(&["uninstall", "--yes"]);
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert_eq!(fs::read(&foreign).unwrap(), b"original");
    assert_eq!(fs::read(&legacy_cache).unwrap(), b"prior content");
    assert!(!marker.exists());
    assert!(!skill.exists());

    fs::remove_file(&foreign).unwrap();
    fs::remove_file(&legacy_cache).unwrap();
    fs::remove_dir(runtime.join("models")).unwrap();
    fs::write(&config, &config_text).unwrap();
    let installed = run(&["install"]);
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    assert!(marker.exists());
    let owned_cache = runtime.join("models/cache.bin");
    fs::write(&owned_cache, b"downloaded cache").unwrap();
    fs::write(&foreign, b"later media").unwrap();
    assert!(run(&["uninstall", "--yes"]).status.success());
    assert!(!owned_cache.exists());
    assert_eq!(fs::read(&foreign).unwrap(), b"later media");
}

#[cfg(unix)]
#[test]
fn shell_installer_rejects_physical_root_before_installing() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fixture = Fixture::new();
    let cargo = fixture.0.join("cargo");
    fs::write(
        &cargo,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then exit 0; fi\n: > cargo-ran\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    let alias = fixture.0.join("root");
    symlink("/", &alias).unwrap();
    for root in [
        std::path::Path::new("/."),
        alias.as_path(),
        &alias.join("missing/.."),
    ] {
        let run = Command::new("/bin/sh")
            .current_dir(&fixture.0)
            .env("LILACCAPS_INSTALL_ROOT", root)
            .env("PATH", &fixture.0)
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/install.sh"))
            .output()
            .unwrap();
        assert!(!run.status.success());
        assert!(String::from_utf8_lossy(&run.stderr).contains("LILACCAPS_INSTALL_ROOT"));
        assert!(!fixture.0.join("cargo-ran").exists());
    }
}

#[cfg(unix)]
#[test]
fn default_runtime_distinguishes_new_config_from_unmarked_legacy_data() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let tools = fixture.0.join("tools");
    fs::create_dir(&tools).unwrap();
    for name in ["cargo", "ffmpeg", "ffprobe", "cmake", "magick"] {
        let tool = tools.join(name);
        fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let home = fixture.0.join("home");
    let runtime = home.join(".lilac/lilaccaps");
    let config = runtime.join("lilaccaps.toml");
    let cache = runtime.join("models");
    let model = fixture.0.join("offline.bin");
    fs::create_dir_all(&runtime).unwrap();
    fs::write(&model, b"present").unwrap();
    let config_text = format!(
        "[runtime]\nhome = {runtime:?}\n[agent]\nskill_path = {:?}\n[release]\ngithub_repo = \"example/lilaccaps\"\n[transcribe.model]\nid = \"base\"\npath = {model:?}\n",
        fixture.0.join("skill/SKILL.md"),
    );
    let run = |args: &[&str]| {
        fixture
            .command()
            .env("HOME", &home)
            .env("PATH", &tools)
            .env_remove("LILACCAPS_HOME")
            .env("LILACCAPS_INSTALL_ROOT", fixture.0.join("installed"))
            .args(args)
            .output()
            .unwrap()
    };
    fs::write(&config, &config_text).unwrap();
    assert!(run(&["install"]).status.success());
    assert!(run(&["uninstall", "--yes"]).status.success());
    assert!(!runtime.exists());
    fs::create_dir_all(&cache).unwrap();
    fs::write(&config, &config_text).unwrap();
    fs::write(cache.join("prior"), b"prior").unwrap();
    assert!(run(&["install"]).status.success());
    assert!(run(&["uninstall", "--yes"]).status.success());
    assert_eq!(fs::read(cache.join("prior")).unwrap(), b"prior");
}
