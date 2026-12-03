use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub struct Fixture(pub PathBuf);

impl Fixture {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "lilaccaps-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lilaccaps"));
        command
            .current_dir(&self.0)
            .env("LILACCAPS_HOME", self.0.join("runtime"))
            .env_remove("LILACCAPS_INSTALL_ROOT");
        command
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Stand in for the script runner, retaining the packaged script/lock contract.
#[cfg(unix)]
#[allow(dead_code)] // Integration test crates import this module independently.
pub fn mock_uv(path: &std::path::Path, transcribe_body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let sync_report =
        serde_json::json!({"sync":{"environment":{"python":{"path":path}}}}).to_string();
    let script = [r#"#!/bin/sh
set -eu
check_decoder() {
    echo '{"status":"decoder-ok","python":"3.13.1","faster_whisper":"1.2.1","av":"16.0.1","ctranslate2":"4.8.5","decoded_samples":1600}'
}
if [ "$1" = -I ]; then
    [ "$2" = -B ] && [ "$4" = --check ] || exit 2
    check_decoder
    exit 0
fi
if [ "$1" = --version ]; then echo 'uv fixture'; exit 0; fi
mode=$1
case " $* " in *" --locked "*) ;; *) exit 2 ;; esac
while [ "$1" != --script ]; do shift; done
shift
LILACCAPS_FIXTURE_HELPER=$1
export LILACCAPS_FIXTURE_HELPER
test -f "$1" && test -f "$1.lock" || exit 2
shift
if [ "$mode" = sync ]; then
    cat <<'EOF'
FIXTURE_SYNC_REPORT
EOF
    exit 0
fi
if [ "${1:-}" = --check ]; then
    check_decoder
    exit 0
fi
"#, transcribe_body].concat().replace("FIXTURE_SYNC_REPORT", &sync_report);
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
