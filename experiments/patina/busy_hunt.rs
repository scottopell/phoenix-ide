#![cfg(unix)]
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use ephyra::{gens, Config};
use ephyra_patina::{BatchPoolConfig, EphyraPatinaDriver, JointGen, PatinaEnvSpec, WireFormat};

fn verify_seed_db_preflight(patina_bin: &Path, guest_bin: &Path, seed_dir: &Path) {
    let preflight_dir =
        std::env::temp_dir().join(format!("patina-busy-preflight-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&preflight_dir);
    let out = Command::new(patina_bin)
        .args(["run", "--out"])
        .arg(&preflight_dir)
        .args(["--seed", "1", "--disk"])
        .arg(seed_dir)
        .args(["--timeout", "30", "--"])
        .arg(guest_bin)
        .args([
            "--exact",
            "runtime::busy_liveness::disk_fault_live_actor_liveness",
            "--ignored",
            "--nocapture",
            "--skip=m:0",
        ])
        .output()
        .expect("spawn patina preflight");
    let stdout =
        std::fs::read_to_string(preflight_dir.join("boot-1").join("stdout")).unwrap_or_default();
    let stderr =
        std::fs::read_to_string(preflight_dir.join("boot-1").join("stderr")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&preflight_dir);
    assert!(
        out.status.success() && stdout.contains("LIVENESS_OK"),
        "SEED_DIR preflight failed (unmigrated or invalid seed DB at {}): status={:?}\nstdout={stdout}\nstderr={stderr}",
        seed_dir.display(),
        out.status.code()
    );
}

#[test]
fn phoenix_busy_liveness_hunt() {
    let patina_bin = PathBuf::from(std::env::var("PATINA_BIN").expect("PATINA_BIN required"));
    let guest_bin = PathBuf::from(std::env::var("GUEST_BIN").expect("GUEST_BIN required"));
    let seed_dir = PathBuf::from(std::env::var("SEED_DIR").expect("SEED_DIR required"));
    verify_seed_db_preflight(&patina_bin, &guest_bin, &seed_dir);
    let random_tests: u64 = std::env::var("HUNT_RANDOM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(50);
    let target_tests: u64 = std::env::var("HUNT_TARGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    let seed: u64 = std::env::var("HUNT_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8808);
    let jobs: usize = std::env::var("HUNT_JOBS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);

    let cfg_pool = BatchPoolConfig {
        patina_bin,
        jobs,
        format: WireFormat::Binary,
        unix_socket: None,
        shared_virgin: true,
        batch_args: vec![
            "--coverage=new".into(),
            "--lean-log".into(),
            "--disk".into(),
            seed_dir.to_string_lossy().into_owned(),
            "--timeout".into(),
            "30".into(),
        ],
        cmd: vec![guest_bin.to_string_lossy().into_owned()],
        env: vec![],
    };

    let mut driver = EphyraPatinaDriver::spawn(cfg_pool).expect("spawn patina batch pool");
    let env_gen = PatinaEnvSpec::default()
        .with_fault_rate("fs-error-permille", 0, 20)
        .with_fault_rate("fsync-error-permille", 0, 20)
        .with_fault_rate("fs-delay-permille", 0, 80)
        .with_lean_log(Some(true))
        .into_gen();
    let joint = JointGen::new(gens::int(0usize..3usize), env_gen);

    let mut cfg = Config::default()
        .seed(seed)
        .tests(random_tests)
        .no_regressions();
    cfg.target.tests = target_tests;

    let started = Instant::now();
    let mut evals = 0usize;
    let mut novel_edges: HashSet<u64> = HashSet::new();
    let mut failures = Vec::new();
    let last = RefCell::new((0u64, 0usize, String::new()));

    let report = driver.check_joint(
        &cfg,
        joint,
        |mode, env| {
            *last.borrow_mut() = (env.env_seed, *mode, format!("{:?}", env.fault_rates));
            env.to_batch_request(vec![
                "--exact".into(),
                "runtime::busy_liveness::disk_fault_live_actor_liveness".into(),
                "--ignored".into(),
                "--nocapture".into(),
                format!("--skip=m:{mode}"),
            ])
        },
        |resp| {
            evals += 1;
            if let Some(cov) = &resp.coverage {
                for &h in &cov.edge_hashes {
                    novel_edges.insert(h);
                }
            }
            if evals % 50 == 0 {
                eprintln!(
                    "[progress] evals={evals} unique_edges={} elapsed={:.1}s",
                    novel_edges.len(),
                    started.elapsed().as_secs_f64()
                );
            }
            if resp.outcome == "ok" {
                Ok(())
            } else {
                let (seed, mode, rates) = last.borrow().clone();
                let msg = format!(
                    "FAIL seed={} mode={} rates={} outcome={} stop={} exit={:?} err={:?}",
                    seed, mode, rates, resp.outcome, resp.stop, resp.exit, resp.error
                );
                if failures.len() < 10 {
                    eprintln!("!!! {msg}");
                    failures.push(msg.clone());
                }
                Err(msg)
            }
        },
    );

    driver.shutdown().expect("shutdown patina batch pool");
    eprintln!(
        "[summary] evals={evals} unique_edges={} elapsed={:.2}s passed={} report={report:?}",
        novel_edges.len(),
        started.elapsed().as_secs_f64(),
        report.passed()
    );
    assert!(
        report.passed(),
        "Busy liveness hunt found failure(s):\n{}\nreport={report:?}",
        failures.join("\n")
    );
}
