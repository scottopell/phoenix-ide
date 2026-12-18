#![cfg(unix)]
use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::path::PathBuf;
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
        .with_lean_log(Some(true))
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
    let last = RefCell::new((0u64, String::new(), String::new()));

    let report = driver.check_joint(
        &cfg,
        joint,
        |ops, env| {
            let spec: String = ops.iter().collect();
            *last.borrow_mut() = (env.env_seed, spec.clone(), format!("{:?}", env.fault_rates));
            env.to_batch_request(vec![
                "--exact".into(),
                "sqlite_crash::sqlite_disk_fault_workload".into(),
                "--ignored".into(),
                "--nocapture".into(),
                format!("--skip=ops:{spec}"),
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
                let (seed, spec, rates) = last.borrow().clone();
                let msg = format!(
                    "FAIL seed={} ops={} rates={} outcome={} stop={} exit={:?} err={:?}",
                    seed, spec, rates, resp.outcome, resp.stop, resp.exit, resp.error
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
        "SQLite disk-fault hunt found failure(s):\n{}\nreport={report:?}",
        failures.join("\n")
    );
}
