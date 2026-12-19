#![cfg(unix)]
use std::cell::RefCell;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::time::Instant;

use ephyra::{Config, Gen, Source};
use ephyra_patina::{BatchPoolConfig, EphyraPatinaDriver, JointGen, PatinaEnvSpec, WireFormat};

const MSG_SIZES: [usize; 5] = [64, 512, 2048, 8192, 16384];

#[derive(Clone, Debug, PartialEq, Eq)]
struct PoolWorkload {
    writers: usize,
    readers: usize,
    reconcilers: usize,
    msg_bytes: usize,
    writes_per_worker: usize,
}

impl PoolWorkload {
    fn encode(&self) -> String {
        format!(
            "{},{},{},{},{}",
            self.writers, self.readers, self.reconcilers, self.msg_bytes, self.writes_per_worker
        )
    }
}

struct PoolWorkloadGen;

impl Gen for PoolWorkloadGen {
    type Value = PoolWorkload;

    fn generate(&self, g: &mut Source) -> PoolWorkload {
        PoolWorkload {
            writers: g.int(2usize..=14),
            readers: g.int(0usize..=10),
            reconcilers: g.int(0usize..=3),
            msg_bytes: MSG_SIZES[g.index(MSG_SIZES.len())],
            writes_per_worker: g.int(2usize..=6),
        }
    }

    fn mutate(&self, value: &PoolWorkload, g: &mut Source) -> PoolWorkload {
        let mut w = value.clone();
        match g.int(0u8..=4) {
            0 => w.writers = g.int(2usize..=14),
            1 => w.readers = g.int(0usize..=10),
            2 => w.reconcilers = g.int(0usize..=3),
            3 => w.msg_bytes = MSG_SIZES[g.index(MSG_SIZES.len())],
            _ => w.writes_per_worker = g.int(2usize..=6),
        }
        w
    }

    fn splice(&self, a: &PoolWorkload, b: &PoolWorkload, g: &mut Source) -> Option<PoolWorkload> {
        Some(PoolWorkload {
            writers: if g.int(0u8..=1) == 0 {
                a.writers
            } else {
                b.writers
            },
            readers: if g.int(0u8..=1) == 0 {
                a.readers
            } else {
                b.readers
            },
            reconcilers: if g.int(0u8..=1) == 0 {
                a.reconcilers
            } else {
                b.reconcilers
            },
            msg_bytes: if g.int(0u8..=1) == 0 {
                a.msg_bytes
            } else {
                b.msg_bytes
            },
            writes_per_worker: if g.int(0u8..=1) == 0 {
                a.writes_per_worker
            } else {
                b.writes_per_worker
            },
        })
    }

    fn shrink(
        &self,
        value: &PoolWorkload,
        visitor: &mut dyn FnMut(PoolWorkload) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        if value.writers > 2 {
            let mut next = value.clone();
            next.writers -= 1;
            visitor(next)?;
        }
        if value.readers > 0 {
            let mut next = value.clone();
            next.readers -= 1;
            visitor(next)?;
        }
        if value.reconcilers > 0 {
            let mut next = value.clone();
            next.reconcilers -= 1;
            visitor(next)?;
        }
        if value.writes_per_worker > 2 {
            let mut next = value.clone();
            next.writes_per_worker -= 1;
            visitor(next)?;
        }
        ControlFlow::Continue(())
    }
}

#[test]
fn phoenix_pool_contention_hunt() {
    let patina_bin = PathBuf::from(std::env::var("PATINA_BIN").expect("PATINA_BIN required"));
    let guest_bin = PathBuf::from(std::env::var("GUEST_BIN").expect("GUEST_BIN required"));
    let seed_dir = PathBuf::from(std::env::var("SEED_DIR").expect("SEED_DIR required"));
    let random_tests: u64 = std::env::var("HUNT_RANDOM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    let target_tests: u64 = std::env::var("HUNT_TARGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120);
    let seed: u64 = std::env::var("HUNT_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(6606);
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
        .with_fault_rate("fs-delay-permille", 20, 200)
        .with_lean_log(Some(true))
        .into_gen();
    let joint = JointGen::new(PoolWorkloadGen, env_gen);

    let mut cfg = Config::default()
        .seed(seed)
        .tests(random_tests)
        .no_regressions();
    cfg.target.tests = target_tests;

    let started = Instant::now();
    let mut evals = 0usize;
    let mut worst: (u64, String, u64, String) = (0, String::new(), 0, String::new());
    let mut failures = Vec::new();
    let last = RefCell::new((0u64, String::new(), String::new()));

    let report = driver.check_joint(
        &cfg,
        joint,
        |wl, env| {
            let spec = wl.encode();
            *last.borrow_mut() = (env.env_seed, spec.clone(), format!("{:?}", env.fault_rates));
            env.to_batch_request(vec![
                "--exact".into(),
                "pool_contention::sqlite_pool_contention_probe".into(),
                "--ignored".into(),
                "--nocapture".into(),
                format!("--skip=w:{spec}"),
            ])
        },
        |resp| {
            evals += 1;
            // Experimental perf twist: steer Ephyra's targeted search to MAXIMIZE contention cost!
            ephyra::target(resp.wall_ms as f64);
            let (seed, spec, rates) = last.borrow().clone();
            if resp.wall_ms > worst.0 {
                worst = (resp.wall_ms, spec.clone(), seed, rates.clone());
            }
            if evals % 40 == 0 {
                eprintln!(
                    "[progress] evals={evals} worst_wall_ms={} worst_spec={} elapsed={:.1}s",
                    worst.0,
                    worst.1,
                    started.elapsed().as_secs_f64()
                );
            }
            if resp.outcome == "ok" {
                Ok(())
            } else {
                let msg = format!(
                    "FAIL seed={} spec={} rates={} outcome={} wall_ms={} exit={:?}",
                    seed, spec, rates, resp.outcome, resp.wall_ms, resp.exit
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
        "[summary] evals={evals} elapsed={:.2}s passed={} WORST=(wall_ms={} spec={} seed={} rates={})",
        started.elapsed().as_secs_f64(),
        report.passed(),
        worst.0,
        worst.1,
        worst.2,
        worst.3
    );
    assert!(
        report.passed(),
        "Pool contention hunt found failure(s):\n{}\nreport={report:?}",
        failures.join("\n")
    );
}
