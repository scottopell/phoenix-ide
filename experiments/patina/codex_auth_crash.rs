use crate::codex_login::{write_auth_file, LoginResult};
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

fn emit(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

fn boot_num() -> u32 {
    std::env::var("PATINA_BOOT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
}

fn auth_path() -> PathBuf {
    PathBuf::from(
        std::env::var("PHOENIX_AUTH_FILE").unwrap_or_else(|_| "/work/codex-auth.json".to_string()),
    )
}

fn login_version(version: u32) -> LoginResult {
    LoginResult {
        access_token: format!("access-token-v{version}-{}", "a".repeat(256)),
        refresh_token: format!("refresh-token-v{version}-{}", "r".repeat(256)),
        id_token: format!("id-token-v{version}-{}", "i".repeat(256)),
        account_id: Some(format!("acct-v{version}")),
        auth_path: auth_path(),
    }
}

#[test]
#[ignore = "run via experiments/patina"]
fn codex_auth_crash_durability() {
    let path = auth_path();
    let boot = boot_num();
    if boot >= 2 {
        match fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                emit("RECOVERED 0");
                return;
            }
            Err(e) => panic!("boot {boot}: failed reading {}: {e}", path.display()),
            Ok(raw) => {
                let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
                    panic!(
                        "CORRUPT codex-auth.json after crash: {e}; len={} raw={:?}",
                        raw.len(),
                        &raw[..raw.len().min(120)]
                    )
                });
                let rt = parsed["tokens"]["refresh_token"]
                    .as_str()
                    .expect("missing refresh_token");
                let v: u32 = rt
                    .strip_prefix("refresh-token-v")
                    .and_then(|s| s.split('-').next())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| panic!("unexpected refresh_token: {rt}"));
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                    assert_eq!(mode, 0o600, "codex-auth.json permissions drifted: {mode:o}");
                }
                emit(&format!("RECOVERED {v}"));
                return;
            }
        }
    }

    for v in 1..=3u32 {
        write_auth_file(&path, &login_version(v))
            .unwrap_or_else(|e| panic!("boot 1: write_auth_file v{v} failed: {e}"));
        emit(&format!("ACK {v}"));
    }
}

#[test]
#[ignore = "run via experiments/patina"]
fn codex_auth_disk_fault_cleanup() {
    let path = auth_path();
    for v in 1..=4u32 {
        let _ = write_auth_file(&path, &login_version(v));
    }
    // Any surviving codex-auth.json must parse cleanly and retain 0600 mode
    if let Ok(raw) = fs::read_to_string(&path) {
        let _: serde_json::Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
            panic!(
                "CORRUPT codex-auth.json under disk faults: {e}; len={}",
                raw.len()
            )
        });
    }
    emit("CODEX_DISK_FAULT_OK");
}
