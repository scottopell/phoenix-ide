#![cfg(unix)]
use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use ephyra::{Config, Gen, Source};
use ephyra_patina::{BatchPoolConfig, EphyraPatinaDriver, JointGen, PatinaEnvSpec, WireFormat};

const OPS: [char; 10] = ['C', 'M', 'S', 'D', 'X', 'R', 'P', 'W', 'T', 'K'];

struct OpsGen;

impl OpsGen {
    fn pick(g: &mut Source) -> char {
        OPS[g.index(OPS.len())]
    }
}

impl Gen for OpsGen {
    type Value = Vec<char>;

    fn generate(&self, g: &mut Source) -> Vec<char> {
        // Start with 'C' so conversation creation is reachable early, then 4..20 ops
        let len = g.int(4usize..=20);
        let mut v = Vec::with_capacity(len + 2);
        v.push('C');
        if g.int(0u8..=1) == 1 {
            v.push('C');
        }
        for _ in 0..len {
            v.push(Self::pick(g));
        }
        v
    }

    fn mutate(&self, value: &Vec<char>, g: &mut Source) -> Vec<char> {
        let mut out = value.clone();
        if out.is_empty() {
            out.push('C');
            return out;
        }
        match g.int(0u8..=3) {
            0 | 1 => {
                let idx = g.index(out.len());
                out[idx] = Self::pick(g);
            }
            2 if out.len() < 24 => {
                let idx = g.int(0usize..=out.len());
                out.insert(idx, Self::pick(g));
            }
            3 if out.len() > 2 => {
                let idx = g.index(out.len());
                out.remove(idx);
            }
            _ => {
                let idx = g.index(out.len());
                out[idx] = Self::pick(g);
            }
        }
        out
    }

    fn splice(&self, a: &Vec<char>, b: &Vec<char>, g: &mut Source) -> Option<Vec<char>> {
        if a.is_empty() || b.is_empty() {
            return None;
        }
        let split_a = g.int(1usize..=a.len().min(12));
        let mut out: Vec<char> = a.iter().take(split_a).copied().collect();
        let start_b = g.index(b.len());
        for &c in &b[start_b..] {
            if out.len() >= 24 {
                break;
            }
            out.push(c);
        }
        Some(out)
    }

    fn shrink(
        &self,
        value: &Vec<char>,
        visitor: &mut dyn FnMut(Vec<char>) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        for i in (0..value.len()).rev() {
            if value.len() <= 2 {
                break;
            }
            let mut next = value.clone();
            next.remove(i);
            visitor(next)?;
        }
        ControlFlow::Continue(())
    }
}

fn verify_persisted_sqlite_out_of_band(
    patina_bin: &Path,
    guest_bin: &Path,
    run_dir: &Path,
) -> Result<(), String> {
    let boot_dir = run_dir.join("boot-1");
    if !boot_dir.is_dir() {
        return Err(format!("missing boot-1 directory in {}", run_dir.display()));
    }
    let tree_dir = run_dir.join("verified-tree");
    let _ = std::fs::remove_dir_all(&tree_dir);
    std::fs::create_dir_all(&tree_dir)
        .map_err(|e| format!("create tree dir {}: {e}", tree_dir.display()))?;

    let inspect = Command::new(patina_bin)
        .args(["inspect", "tree"])
        .arg(&boot_dir)
        .arg(&tree_dir)
        .output()
        .map_err(|e| format!("spawn patina inspect tree: {e}"))?;
    if !inspect.status.success() {
        let _ = std::fs::remove_dir_all(&tree_dir);
        return Err(format!(
            "patina inspect tree failed ({:?}): {}",
            inspect.status.code(),
            String::from_utf8_lossy(&inspect.stderr)
        ));
    }

    let db_file = tree_dir.join("phoenix.db");
    let result = if !db_file.is_file() {
        Err(format!(
            "missing phoenix.db in materialized disk tree {}",
            tree_dir.display()
        ))
    } else {
        let verify = Command::new(guest_bin)
            .env("PHOENIX_PATINA_DB", &db_file)
            .args([
                "--exact",
                "sqlite_crash::sqlite_verify_db_only",
                "--ignored",
                "--nocapture",
            ])
            .output()
            .map_err(|e| format!("spawn sqlite_verify_db_only: {e}"))?;
        if verify.status.success() {
            Ok(())
        } else {
            Err(format!(
                "clean SQLite integrity verification failed ({:?}): {}",
                verify.status.code(),
                String::from_utf8_lossy(&verify.stderr)
            ))
        }
    };

    let _ = std::fs::remove_dir_all(&tree_dir);
    result
}

#[test]
fn phoenix_sqlite_disk_fault_hunt() {
    let patina_bin = PathBuf::from(std::env::var("PATINA_BIN").expect("PATINA_BIN required"));
    let guest_bin = PathBuf::from(std::env::var("GUEST_BIN").expect("GUEST_BIN required"));
    let seed_dir = PathBuf::from(std::env::var("SEED_DIR").expect("SEED_DIR required"));
    let random_tests: u64 = std::env::var("HUNT_RANDOM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let target_tests: u64 = std::env::var("HUNT_TARGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let seed: u64 = std::env::var("HUNT_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4242);
    let jobs: usize = std::env::var("HUNT_JOBS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);

    let eval_root = std::env::temp_dir().join(format!(
        "patina-sqlite-hunt-{}-{}",
        std::process::id(),
        seed
    ));
    let _ = std::fs::remove_dir_all(&eval_root);
    std::fs::create_dir_all(&eval_root).expect("create sqlite hunt eval root");

    let cfg_pool = BatchPoolConfig {
        patina_bin: patina_bin.clone(),
        jobs,
        format: WireFormat::Binary,
        unix_socket: None,
        shared_virgin: true,
        batch_args: vec![
            "--coverage=new".into(),
            "--disk".into(),
            seed_dir.to_string_lossy().into_owned(),
            "--timeout".into(),
            "20".into(),
        ],
        cmd: vec![guest_bin.to_string_lossy().into_owned()],
        env: vec![],
    };

    let mut driver = EphyraPatinaDriver::spawn(cfg_pool).expect("spawn patina batch pool");
    let env_gen = PatinaEnvSpec::default()
        .with_fault_class("disk")
        .with_fault_rate("fs-error-permille", 0, 35)
        .with_fault_rate("fs-short-permille", 0, 50)
        .with_fault_rate("fsync-error-permille", 0, 30)
        .with_fault_rate("fs-delay-permille", 0, 30)
        .with_lean_log(Some(false))
        .into_gen();
    let joint = JointGen::new(OpsGen, env_gen);

    let mut cfg = Config::default()
        .seed(seed)
        .tests(random_tests)
        .no_regressions();
    cfg.target.tests = target_tests;

    let started = Instant::now();
    let mut evals = 0usize;
    let mut novel_edges: HashSet<u64> = HashSet::new();
    let mut failures = Vec::new();
    let req_seq = RefCell::new(0u64);
    let last = RefCell::new((0u64, String::new(), String::new(), PathBuf::new()));

    let report = driver.check_joint(
        &cfg,
        joint,
        |ops, env| {
            let spec: String = ops.iter().collect();
            let mut seq = req_seq.borrow_mut();
            *seq += 1;
            let eval_dir = eval_root.join(format!("eval-{}", *seq));
            *last.borrow_mut() = (
                env.env_seed,
                spec.clone(),
                format!("{:?}", env.fault_rates),
                eval_dir.clone(),
            );
            let mut req = env.to_batch_request(vec![
                "--exact".into(),
                "sqlite_crash::sqlite_disk_fault_workload".into(),
                "--ignored".into(),
                "--nocapture".into(),
                format!("--skip=ops:{spec}"),
            ]);
            req.out = Some(eval_dir.to_string_lossy().into_owned());
            req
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
            let (seed, spec, rates, eval_dir) = last.borrow().clone();
            if resp.outcome != "ok" {
                let msg = format!(
                    "FAIL seed={} ops={} rates={} outcome={} stop={} exit={:?} err={:?} dir={}",
                    seed,
                    spec,
                    rates,
                    resp.outcome,
                    resp.stop,
                    resp.exit,
                    resp.error,
                    eval_dir.display()
                );
                if failures.len() < 10 {
                    eprintln!("!!! {msg}");
                    failures.push(msg.clone());
                }
                return Err(msg);
            }
            match verify_persisted_sqlite_out_of_band(&patina_bin, &guest_bin, &eval_dir) {
                Ok(()) => {
                    let _ = std::fs::remove_dir_all(&eval_dir);
                    Ok(())
                }
                Err(verify_err) => {
                    let msg = format!(
                        "VERIFY_FAIL seed={} ops={} rates={} dir={} err={}",
                        seed,
                        spec,
                        rates,
                        eval_dir.display(),
                        verify_err
                    );
                    if failures.len() < 10 {
                        eprintln!("!!! {msg}");
                        failures.push(msg.clone());
                    }
                    Err(msg)
                }
            }
        },
    );

    driver.shutdown().expect("shutdown patina batch pool");
    if report.passed() {
        let _ = std::fs::remove_dir_all(&eval_root);
    }
    eprintln!(
        "[summary] evals={evals} unique_edges={} elapsed={:.2}s passed={} report={report:?}",
        novel_edges.len(),
        started.elapsed().as_secs_f64(),
        report.passed()
    );
    assert!(
        report.passed(),
        "SQLite disk-fault hunt found failure(s):\n{}\nreport={report:?}",
        failures.join("\n")
    );
}
