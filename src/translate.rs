use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::config::TranslateConfig;
use crate::runtime::{ScopedTempPath, ensure_dir, tmp_dir};

const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(10);
const PREFLIGHT_OUTPUT_LIMIT: usize = 128 * 1024;

const EXECUTABLE_BUSY_RETRY_LIMIT: Duration = Duration::from_millis(250);
const EXECUTABLE_BUSY_RETRY_INTERVAL: Duration = Duration::from_millis(10);

pub fn validate_config(config: &TranslateConfig) -> Result<()> {
    validate_agent_config(
        &config.command,
        &config.model,
        &config.reasoning_effort,
        "translate",
    )?;
    validate_model(&config.review_model, "translate.review_model")?;
    validate_effort(
        &config.review_reasoning_effort,
        "translate.review_reasoning_effort",
    )
}

pub(crate) fn validate_agent_config(
    command: &str,
    model: &str,
    effort: &str,
    section: &str,
) -> Result<()> {
    validate_command(command, section)?;
    validate_model(model, &format!("{section}.model"))?;
    validate_effort(effort, &format!("{section}.reasoning_effort"))
}

fn validate_command(command: &str, section: &str) -> Result<()> {
    let command = Path::new(command);
    if command.as_os_str().is_empty()
        || command.to_string_lossy().trim().is_empty()
        || (command.components().count() > 1 && !command.is_absolute())
    {
        bail!("{section}.command must be an executable name or absolute path");
    }
    Ok(())
}

fn validate_model(model: &str, field: &str) -> Result<()> {
    let model = model_name(model);
    if model.is_empty()
        || model.starts_with("gemini-")
        || !model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("invalid Codex model in {field}");
    }
    Ok(())
}

fn validate_effort(effort: &str, field: &str) -> Result<()> {
    if !matches!(effort, "low" | "medium" | "high" | "xhigh" | "max") {
        bail!("{field} must be low, medium, high, xhigh, or max");
    }
    Ok(())
}

pub(crate) fn model_name(model: &str) -> &str {
    model
        .strip_prefix("openai/")
        .or_else(|| model.strip_prefix("codex/"))
        .unwrap_or(model)
}

/// Check only CLI capabilities and the selected existing login. This deliberately
/// makes no model request and never edits the caller's environment or credentials.
pub(crate) fn preflight_agent(
    command: &str,
    codex_home: Option<&Path>,
    section: &str,
) -> Result<()> {
    let path = resolve_agent_command(command, section)?;
    let home = resolve_codex_home(codex_home, section)?;
    let help = preflight_output(
        &path,
        home.as_deref(),
        &["exec", "--help"],
        section,
        "capability check",
    )?;
    for flag in [
        "--ignore-user-config",
        "--sandbox",
        "--ephemeral",
        "--skip-git-repo-check",
        "--config",
        "--output-schema",
        "--output-last-message",
        "--model",
    ] {
        if !help.split_whitespace().any(|token| token == flag) {
            bail!(
                "{section}.command does not support required flag {flag}; select a current Codex CLI"
            );
        }
    }
    let login = preflight_output(
        &path,
        home.as_deref(),
        &["login", "status"],
        section,
        "login status",
    )?;
    if !login
        .to_ascii_lowercase()
        .contains("logged in using chatgpt")
    {
        bail!(
            "{section} requires an existing ChatGPT login in its selected Codex home; check the configured command's `login status`"
        );
    }
    Ok(())
}

fn resolve_agent_command(command: &str, section: &str) -> Result<PathBuf> {
    validate_command(command, section)?;
    let path = crate::runtime::command_path(command)
        .with_context(|| format!("{section}.command was not found or is not executable; update the configured Codex executable"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(&path)
            .map(|value| value.permissions().mode() & 0o111 == 0)
            .unwrap_or(true)
        {
            bail!("{section}.command is not an executable file");
        }
    }
    // Resolve relative PATH entries before switching to the isolated request
    // directory, retaining explicit symlinks/launchers rather than substituting.
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()
            .context("failed to resolve caption executable directory")?
            .join(path))
    }
}

fn resolve_codex_home(home: Option<&Path>, section: &str) -> Result<Option<PathBuf>> {
    home.map(|home| {
        let home = crate::config::expand_home(home)?;
        if !home.is_absolute() || !home.is_dir() {
            bail!("{section}.codex_home must select an existing absolute directory");
        }
        Ok(home)
    })
    .transpose()
}

fn scope_codex_home(process: &mut Command, home: Option<&Path>) {
    if let Some(home) = home {
        process.env("CODEX_HOME", home);
    }
}

fn isolated_process_group(process: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = process;
}

fn preflight_output(
    command: &Path,
    home: Option<&Path>,
    args: &[&str],
    section: &str,
    check: &str,
) -> Result<String> {
    preflight_output_with_timeout(command, home, args, section, check, PREFLIGHT_TIMEOUT)
}

fn preflight_output_with_timeout(
    command: &Path,
    home: Option<&Path>,
    args: &[&str],
    section: &str,
    check: &str,
    timeout: Duration,
) -> Result<String> {
    let mut process = Command::new(command);
    process
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scope_codex_home(&mut process, home);
    let started = Instant::now();
    let mut child = spawn_caption_agent(&mut process, started, timeout, &AtomicBool::new(false))
        .map_err(|_| {
            anyhow::anyhow!(
                "{section}.command could not start for {check}; verify the configured executable"
            )
        })?;
    // Drain both streams concurrently and cap retained output. Neither raw stream
    // is included in diagnostics: login failures may include credential material.
    let (sender, receiver) = std::sync::mpsc::channel();
    for stream in [
        Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>,
        Box::new(child.stderr.take().unwrap()),
    ] {
        let sender = sender.clone();
        std::thread::spawn(move || {
            let mut stream = stream;
            let mut retained = Vec::new();
            let mut buffer = [0; 4096];
            let result = loop {
                match stream.read(&mut buffer) {
                    Ok(0) => break Ok(retained),
                    Ok(count) => {
                        let remaining = PREFLIGHT_OUTPUT_LIMIT.saturating_sub(retained.len());
                        retained.extend_from_slice(&buffer[..count.min(remaining)]);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break Err(()),
                }
            };
            let _ = sender.send(result);
        });
    }
    drop(sender);
    let mut status = None;
    let mut output = Vec::new();
    let mut streams = 0;
    loop {
        while let Ok(result) = receiver.try_recv() {
            match result {
                Ok(bytes) => output.extend_from_slice(&bytes),
                Err(()) => {
                    terminate_request(&mut child);
                    bail!("{section}.command {check} output could not be read");
                }
            }
            streams += 1;
        }
        if status.is_none() {
            status = match child.try_wait() {
                Ok(status) => status,
                Err(_) => {
                    terminate_request(&mut child);
                    bail!("{section}.command {check} could not be supervised");
                }
            };
        }
        if let Some(status) = status {
            if !status.success() {
                terminate_request(&mut child);
                if check == "login status" {
                    bail!(
                        "{section} ChatGPT login is unavailable or expired in the selected Codex home; check the configured command's `login status`"
                    );
                }
                bail!("{section}.command {check} failed; verify Codex CLI compatibility");
            }
            if streams == 2 {
                return Ok(String::from_utf8_lossy(&output).into_owned());
            }
        }
        if started.elapsed() >= timeout {
            terminate_request(&mut child);
            bail!(
                "{section}.command {check} timed out after {} seconds",
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Run one isolated structured request. Output and process diagnostics may contain
/// private captions, so neither is included in errors or printed to the terminal.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_codex(
    runtime_home: &Path,
    command: &str,
    codex_home: Option<&Path>,
    model: &str,
    effort: &str,
    schema: &str,
    prompt: String,
    timeout: Duration,
) -> Result<String> {
    run_codex_cancellable(
        runtime_home,
        command,
        codex_home,
        model,
        effort,
        schema,
        prompt,
        timeout,
        &AtomicBool::new(false),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_codex_cancellable(
    runtime_home: &Path,
    command: &str,
    codex_home: Option<&Path>,
    model: &str,
    effort: &str,
    schema: &str,
    prompt: String,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<String> {
    if cancel.load(Ordering::Relaxed) {
        bail!("caption agent cancelled after another caption batch failed");
    }
    let command = resolve_agent_command(command, "caption agent")?;
    let codex_home = resolve_codex_home(codex_home, "caption agent")?;
    let temp_root = tmp_dir(runtime_home);
    ensure_dir(&temp_root)?;
    let workdir = ScopedTempPath::directory(&temp_root, "caption-agent")?;
    let schema_path = workdir.path().join("schema.json");
    let output_path = workdir.path().join("output.json");
    fs::write(&schema_path, schema).context("failed to write caption review schema")?;
    // Keep the user's OAuth store, but exclude unrelated model, tool and MCP settings.
    let mut process = Command::new(&command);
    process
        .args([
            "exec",
            "--ignore-user-config",
            "--sandbox",
            "read-only",
            "--ephemeral",
            "--skip-git-repo-check",
        ])
        .args([
            "--config",
            "model_provider=\"openai\"",
            "--config",
            "forced_login_method=\"chatgpt\"",
        ])
        .arg("--config")
        .arg(format!("model_reasoning_effort=\"{effort}\""))
        .arg("--output-schema")
        .arg(&schema_path)
        .arg("--output-last-message")
        .arg(&output_path)
        .arg("--model")
        .arg(model_name(model))
        .arg("-")
        .current_dir(workdir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    scope_codex_home(&mut process, codex_home.as_deref());
    let started = Instant::now();
    let mut child = spawn_caption_agent(&mut process, started, timeout, cancel)?;
    wait_for_caption_agent(&mut child, prompt, started, timeout, cancel)?;
    fs::read_to_string(&output_path).map_err(|_| {
        terminate_request(&mut child);
        anyhow::anyhow!("Codex did not produce caption agent output")
    })
}

fn wait_for_caption_agent(
    child: &mut Child,
    prompt: String,
    started: Instant,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut stdin = child.stdin.take().expect("piped caption agent stdin");
    let (sender, receiver) = std::sync::mpsc::channel();
    // Prompt delivery can block too; supervise it under the subprocess deadline.
    std::thread::spawn(move || {
        let result = stdin.write_all(prompt.as_bytes());
        drop(stdin);
        let _ = sender.send(result);
    });
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            terminate_request(child);
            bail!("caption agent cancelled after another caption batch failed");
        }
        if let Ok(Err(_)) = receiver.try_recv() {
            terminate_request(child);
            bail!("failed to send caption agent prompt");
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(_) => {
                terminate_request(child);
                bail!("failed while waiting for caption agent");
            }
        }
        if started.elapsed() > timeout {
            terminate_request(child);
            bail!(
                "Codex caption agent timed out after {} seconds",
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    if !status.success() {
        terminate_request(child);
        bail!(
            "Codex caption agent failed with {status}; check `codex login status`, model access, usage limits and CLI version"
        );
    }
    Ok(())
}

fn spawn_caption_agent(
    process: &mut Command,
    started: Instant,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Child> {
    // Codex can be a launcher for a native child. Cancel the whole request group.
    isolated_process_group(process);
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("caption agent cancelled after another caption batch failed");
        }
        if started.elapsed() >= timeout {
            bail!("Codex caption agent timed out while waiting for its executable");
        }
        match process.spawn() {
            Ok(child) => return Ok(child),
            Err(error) => {
                let remaining = EXECUTABLE_BUSY_RETRY_LIMIT.saturating_sub(started.elapsed());
                if !executable_is_busy(&error) || remaining.is_zero() {
                    return Err(error).context("failed to start caption agent; install a current Codex CLI and sign in with ChatGPT");
                }
                // ETXTBSY means exec never started a request. Briefly tolerate a
                // concurrently finishing executable write, without retrying model,
                // authentication, missing-command or permission failures. The same
                // clock covers these waits, prompt delivery and request execution.
                let remaining = remaining.min(timeout.saturating_sub(started.elapsed()));
                std::thread::sleep(EXECUTABLE_BUSY_RETRY_INTERVAL.min(remaining));
            }
        }
    }
}

fn executable_is_busy(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ETXTBSY)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

fn terminate_request(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(group) = i32::try_from(child.id()) {
        // SAFETY: process_group(0) creates an isolated group led by this owned
        // child. A negative PID targets that group, never the caller's group.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
    // Non-Unix platforms currently cancel only the immediate executable.
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn executable_script(directory: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let command = directory.join("mock-codex");
        fs::write(&command, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).unwrap();
        command
    }

    #[cfg(unix)]
    const HELP_FLAGS: &str = "--ignore-user-config --sandbox --ephemeral --skip-git-repo-check --config --output-schema --output-last-message --model";

    #[test]
    fn preflight_names_a_missing_explicit_command_without_falling_back() {
        let directory =
            ScopedTempPath::directory(&std::env::temp_dir(), "caption-missing").unwrap();
        let command = directory.path().join("missing-codex");
        let error = preflight_agent(command.to_str().unwrap(), None, "translate").unwrap_err();
        assert!(error.to_string().contains("translate.command"));
        assert!(error.to_string().contains("not found"));
    }

    #[cfg(unix)]
    #[test]
    fn preflight_checks_capabilities_before_login_and_sanitises_failures() {
        let directory =
            ScopedTempPath::directory(&std::env::temp_dir(), "caption-capability").unwrap();
        let command = executable_script(directory.path(), "echo unsupported-secret; exit 0");
        let error =
            preflight_agent(command.to_str().unwrap(), None, "transcribe.cleanup").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("required flag --ignore-user-config")
        );
        assert!(!format!("{error:#}").contains("unsupported-secret"));
        let command = executable_script(
            directory.path(),
            &format!(
                "if [ \"$1 $2\" = 'exec --help' ]; then echo '{HELP_FLAGS}'; exit 0; fi\necho credential-secret >&2; exit 9"
            ),
        );
        let error = preflight_agent(command.to_str().unwrap(), None, "translate").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("login is unavailable or expired")
        );
        assert!(!format!("{error:#}").contains("credential-secret"));
    }

    #[cfg(unix)]
    #[test]
    fn preflight_requires_chatgpt_not_an_api_key_login() {
        let directory = ScopedTempPath::directory(&std::env::temp_dir(), "caption-login").unwrap();
        let command = executable_script(
            directory.path(),
            &format!(
                "if [ \"$1 $2\" = 'exec --help' ]; then echo '{HELP_FLAGS}'; else echo 'Logged in using an API key: private-secret'; fi"
            ),
        );
        let error = preflight_agent(command.to_str().unwrap(), None, "translate").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("requires an existing ChatGPT login")
        );
        assert!(!format!("{error:#}").contains("private-secret"));
    }

    #[cfg(unix)]
    #[test]
    fn explicit_home_is_scoped_to_preflight_and_request_children() {
        let directory = ScopedTempPath::directory(&std::env::temp_dir(), "caption-home").unwrap();
        let home = directory.path().join("intended-profile");
        fs::create_dir(&home).unwrap();
        let inherited = std::env::var_os("CODEX_HOME");
        let command = executable_script(
            directory.path(),
            &format!(
                r#"
if [ "$CODEX_HOME" != '{}' ]; then echo 'wrong profile secret' >&2; exit 8; fi
if [ "$1 $2" = 'exec --help' ]; then echo '{HELP_FLAGS}'; exit 0; fi
if [ "$1 $2" = 'login status' ]; then echo 'Logged in using ChatGPT' >&2; exit 0; fi
output=''
while [ "$#" -gt 0 ]; do
  if [ "$1" = '--output-last-message' ]; then shift; output="$1"; fi
  shift
done
cat > /dev/null
printf '%s' '{{}}' > "$output"
"#,
                home.display()
            ),
        );
        preflight_agent(command.to_str().unwrap(), Some(&home), "translate").unwrap();
        let result = run_codex(
            directory.path(),
            command.to_str().unwrap(),
            Some(&home),
            "test",
            "medium",
            "{}",
            "prompt".into(),
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(result, "{}");
        assert_eq!(std::env::var_os("CODEX_HOME"), inherited);
        let mut process = Command::new("sh");
        process.env("CODEX_HOME", directory.path().join("conflicting-profile"));
        scope_codex_home(&mut process, Some(&home));
        let output = process
            .args(["-c", "printf '%s' \"$CODEX_HOME\""])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            home.to_str().unwrap()
        );
        let error = preflight_agent(
            command.to_str().unwrap(),
            Some(&directory.path().join("missing")),
            "translate",
        )
        .unwrap_err();
        assert!(error.to_string().contains("translate.codex_home"));
    }

    #[cfg(unix)]
    #[test]
    fn non_generative_preflight_timeout_is_bounded() {
        let directory =
            ScopedTempPath::directory(&std::env::temp_dir(), "caption-preflight-timeout").unwrap();
        let command = executable_script(directory.path(), "exec sleep 10");
        let started = Instant::now();
        let error = preflight_output_with_timeout(
            &command,
            None,
            &["exec", "--help"],
            "translate",
            "capability check",
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("translate.command capability check timed out")
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn sibling_cancellation_interrupts_a_blocked_prompt() {
        let directory =
            ScopedTempPath::directory(&std::env::temp_dir(), "caption-peer-cancel").unwrap();
        let command = executable_script(directory.path(), "exec sleep 10");
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            signal.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let error = run_codex_cancellable(
            directory.path(),
            command.to_str().unwrap(),
            None,
            "test",
            "medium",
            "{}",
            "a".repeat(1_000_000),
            Duration::from_secs(10),
            &cancel,
        )
        .unwrap_err();
        worker.join().unwrap();
        assert!(
            error
                .to_string()
                .contains("cancelled after another caption batch failed")
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn validates_model_and_effort() {
        let mut config = TranslateConfig::default();
        assert!(validate_config(&config).is_ok());
        config.model = "openai/gpt-5.6-luna".into();
        assert_eq!(model_name(&config.model), "gpt-5.6-luna");
        assert!(validate_config(&config).is_ok());
        config.reasoning_effort = "ultra".into();
        assert!(validate_config(&config).is_err());
        config.reasoning_effort = "medium".into();
        config.model = "gemini-3.1-flash-lite".into();
        assert!(validate_config(&config).is_err());
    }

    #[cfg(target_os = "linux")]
    fn busy_executable() -> (ScopedTempPath, std::path::PathBuf, fs::File) {
        use std::os::unix::fs::PermissionsExt;
        let runtime =
            ScopedTempPath::directory(&std::env::temp_dir(), "caption-busy-executable").unwrap();
        let command = runtime.path().join("mock-codex");
        fs::write(&command, "#!/bin/sh\noutput=''\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = '--output-last-message' ]; then shift; output=\"$1\"; fi\n  shift\ndone\ncat > /dev/null\nprintf '%s' '{}' > \"$output\"\n").unwrap();
        fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).unwrap();
        let writer = fs::OpenOptions::new().write(true).open(&command).unwrap();
        // Holding a write-open descriptor produces real kernel ETXTBSY, instead
        // of mocking or relying on the filesystem race that exposed this bug.
        let error = Command::new(&command).spawn().unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY));
        (runtime, command, writer)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn busy_executable_recovers_after_the_writer_releases_it() {
        let (runtime, command, writer) = busy_executable();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            drop(writer);
        });
        let result = run_codex(
            runtime.path(),
            command.to_str().unwrap(),
            None,
            "test",
            "medium",
            "{}",
            "prompt".into(),
            Duration::from_secs(2),
        );
        release.join().unwrap();
        assert_eq!(result.unwrap(), "{}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn preflight_retries_a_busy_launcher_before_any_model_request() {
        let directory = ScopedTempPath::directory(&std::env::temp_dir(), "preflight-busy").unwrap();
        let command = executable_script(directory.path(), "printf 'capabilities'");
        let writer = fs::OpenOptions::new().write(true).open(&command).unwrap();
        let error = Command::new(&command).spawn().unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY));
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            drop(writer);
        });
        let output = preflight_output(
            &command,
            None,
            &["exec", "--help"],
            "translate",
            "capability check",
        );
        release.join().unwrap();
        assert_eq!(output.unwrap(), "capabilities");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn persistently_busy_executable_has_a_short_spawn_retry_limit() {
        let (runtime, command, _writer) = busy_executable();
        let started = Instant::now();
        let error = run_codex(
            runtime.path(),
            command.to_str().unwrap(),
            None,
            "test",
            "medium",
            "{}",
            "prompt".into(),
            Duration::from_secs(3),
        )
        .unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(libc::ETXTBSY)
        );
        assert!(started.elapsed() >= EXECUTABLE_BUSY_RETRY_LIMIT);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn busy_executable_wait_uses_the_request_timeout() {
        let (runtime, command, _writer) = busy_executable();
        let started = Instant::now();
        let error = run_codex(
            runtime.path(),
            command.to_str().unwrap(),
            None,
            "test",
            "medium",
            "{}",
            "prompt".into(),
            Duration::from_millis(40),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("timed out while waiting for its executable")
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[cfg(unix)]
    #[test]
    fn missing_executable_and_permission_errors_do_not_qualify_for_spawn_retry() {
        assert!(executable_is_busy(&std::io::Error::from_raw_os_error(
            libc::ETXTBSY
        )));
        assert!(!executable_is_busy(&std::io::Error::from_raw_os_error(
            libc::ENOENT
        )));
        assert!(!executable_is_busy(&std::io::Error::from_raw_os_error(
            libc::EACCES
        )));
    }

    #[cfg(unix)]
    #[test]
    fn timeout_covers_a_process_that_does_not_read_the_prompt() {
        use std::os::unix::fs::PermissionsExt;
        let runtime = ScopedTempPath::directory(&std::env::temp_dir(), "caption-timeout").unwrap();
        let command = runtime.path().join("mock-codex");
        fs::write(&command, "#!/bin/sh\nexec sleep 10\n").unwrap();
        fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();
        let error = run_codex(
            runtime.path(),
            command.to_str().unwrap(),
            None,
            "test",
            "medium",
            "{}",
            "a".repeat(1_000_000),
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn timeout_and_launcher_failure_stop_the_native_child_and_prevent_late_writes() {
        use std::io::{BufRead, BufReader};

        for fail_launcher in [false, true] {
            let runtime =
                ScopedTempPath::directory(&std::env::temp_dir(), "caption-child-timeout").unwrap();
            // The PID line is a readiness signal. Start the cancellation check only once
            // a real descendant exists, independent of scheduler or interpreter startup time.
            let mut command = Command::new("sh");
            command
                .args([
                    "-c",
                    r#"
                    (while [ ! -e release ]; do sleep 0.05; done; echo late > late-write) &
                    printf '%s\n' "$!"
                    read -r prompt || :
                    if [ "$1" = fail ]; then exit 7; fi
                    wait
                "#,
                    "mock-codex",
                    if fail_launcher { "fail" } else { "wait" },
                ])
                .current_dir(runtime.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            let mut child = spawn_caption_agent(
                &mut command,
                Instant::now(),
                Duration::from_secs(10),
                &AtomicBool::new(false),
            )
            .unwrap();
            let mut ready = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut ready)
                .unwrap();
            let pid: libc::pid_t = ready.trim().parse().expect("launcher announced its child");

            let timeout = if fail_launcher {
                Duration::from_secs(10)
            } else {
                Duration::ZERO
            };
            let error = wait_for_caption_agent(
                &mut child,
                "prompt".into(),
                Instant::now(),
                timeout,
                &AtomicBool::new(false),
            )
            .unwrap_err();
            assert!(
                error.to_string().contains(if fail_launcher {
                    "failed with"
                } else {
                    "timed out"
                }),
                "{error}"
            );
            let running = child_is_running(pid);
            fs::write(runtime.path().join("release"), "").unwrap();
            if running {
                // Clean up the fixture even if group cancellation regresses.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            assert!(
                !running,
                "launcher child is still running after request cancellation"
            );
            assert!(!runtime.path().join("late-write").exists());
        }
    }

    #[cfg(unix)]
    fn child_is_running(pid: libc::pid_t) -> bool {
        for _ in 0..20 {
            // A killed grandchild may briefly await init's reaper. A zombie cannot
            // execute or write; do not mistake that state for a live request.
            #[cfg(target_os = "linux")]
            if fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|status| {
                status
                    .rsplit_once(')')
                    .is_some_and(|(_, fields)| fields.trim_start().starts_with('Z'))
            }) {
                return false;
            }
            if unsafe { libc::kill(pid, 0) } != 0 {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }
}
