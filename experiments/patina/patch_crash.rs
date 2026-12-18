use super::executor::execute_effects;
use super::types::PatchEffect;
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

fn work_file() -> PathBuf {
    PathBuf::from(
        std::env::var("PHOENIX_PATCH_FILE").unwrap_or_else(|_| "/work/target.txt".to_string()),
    )
}

fn version_payload(version: u32) -> String {
    // 12 KiB payload spanning 3x 4 KiB filesystem blocks with header + footer markers
    // so torn writes, partial writes, or zero-filled blocks are always detected.
    let mut s = format!("BEGIN-V{version}\n");
    for i in 0..256 {
        s.push_str(&format!(
            "v{version:02}-line-{i:03}-abcdefghijklmnopqrstuvwxyz0123456789\n"
        ));
    }
    s.push_str(&format!("END-V{version}\n"));
    s
}

fn parse_valid_version(content: &str) -> Option<u32> {
    (0..=5).find(|&v| content == version_payload(v))
}

#[test]
#[ignore = "run via experiments/patina"]
fn patch_seed() {
    let path = work_file();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut f = fs::File::create(&path).unwrap();
    f.write_all(version_payload(0).as_bytes()).unwrap();
    f.sync_all().unwrap();
    emit("PATCH_SEED_OK");
}

#[test]
#[ignore = "run via experiments/patina"]
fn patch_crash_durability() {
    let path = work_file();
    let boot = boot_num();
    if boot >= 2 {
        let content = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("boot {boot}: failed reading {}: {e}", path.display()));
        let version = parse_valid_version(&content).unwrap_or_else(|| {
            panic!(
                "DATA LOSS / CORRUPTION after crash: target.txt len={} prefix={:?}",
                content.len(),
                &content[..content.len().min(80)]
            )
        });
        emit(&format!("RECOVERED {version}"));
        return;
    }

    for v in 1..=3u32 {
        execute_effects(&[PatchEffect::WriteFile {
            path: path.clone(),
            content: version_payload(v),
        }])
        .unwrap_or_else(|e| panic!("boot 1: execute_effects v{v} failed: {e}"));
        emit(&format!("ACK {v}"));
    }
}

#[test]
#[ignore = "run via experiments/patina"]
fn patch_disk_fault_atomicity() {
    let path = work_file();
    let mut last_valid = 0u32;
    for v in 1..=5u32 {
        let payload = version_payload(v);
        match execute_effects(&[PatchEffect::WriteFile {
            path: path.clone(),
            content: payload,
        }]) {
            Ok(()) => {
                last_valid = v;
            }
            Err(_) => {
                // On any I/O error (EIO, ENOSPC, EDQUOT, short write), the existing file
                // MUST NOT be truncated or partially overwritten!
                if let Ok(content) = fs::read_to_string(&path) {
                    let found = parse_valid_version(&content).unwrap_or_else(|| {
                        panic!(
                            "DATA LOSS on failed patch v{v}: file corrupted/truncated! len={} prefix={:?}",
                            content.len(),
                            &content[..content.len().min(80)]
                        )
                    });
                    assert!(
                        found >= last_valid && found <= v,
                        "unexpected version {found} (last_valid={last_valid}, attempted={v})"
                    );
                }
            }
        }
    }
    emit("PATCH_DISK_FAULT_OK");
}
