#![cfg(unix)]
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::time::Instant;

use ephyra::{Config, Gen, Source};
use ephyra_patina::{BatchPoolConfig, EphyraPatinaDriver, JointGen, PatinaEnvSpec, WireFormat};

const TOOL_CHARS: [char; 5] = ['O', 'F', 'S', 'U', 'W'];
const HOLD_CHOICES: [u16; 5] = [0, 50, 1100, 3200, 4500];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Scenario {
    tools: Vec<char>,
    tool_yields: u8,
    stop_yields: u8,
    gate_mode: u8,
    gate_hold_ms: u16,
    stop_mode: u8,
    stop_timing: u8,
    release_slow: bool,
    queued_steer: bool,
    early_followup: bool,
}

impl Scenario {
    fn encode(&self) -> String {
        let tools: String = self.tools.iter().collect();
        format!(
            "{},{},{},{},{},{},{},{},{},{}",
            tools,
            self.tool_yields,
            self.stop_yields,
            self.gate_mode,
            self.gate_hold_ms,
            self.stop_mode,
            self.stop_timing,
            u8::from(self.release_slow),
            u8::from(self.queued_steer),
            u8::from(self.early_followup),
        )
    }
}

struct ScenarioGen;

impl ScenarioGen {
    fn pick_tool(g: &mut Source) -> char {
        TOOL_CHARS[g.index(TOOL_CHARS.len())]
    }
    fn pick_hold(g: &mut Source) -> u16 {
        HOLD_CHOICES[g.index(HOLD_CHOICES.len())]
    }
}

impl Gen for ScenarioGen {
    type Value = Scenario;

    fn generate(&self, g: &mut Source) -> Scenario {
        let len = g.int(2usize..=12);
        let tools = (0..len).map(|_| Self::pick_tool(g)).collect();
        Scenario {
            tools,
            tool_yields: g.int(0u8..=4),
            stop_yields: g.int(0u8..=4),
            gate_mode: g.int(0u8..=3),
            gate_hold_ms: Self::pick_hold(g),
            stop_mode: g.int(0u8..=3),
            stop_timing: g.int(0u8..=2),
            release_slow: g.int(0u8..=1) == 1,
            queued_steer: g.int(0u8..=1) == 1,
            early_followup: g.int(0u8..=1) == 1,
        }
    }

    fn mutate(&self, value: &Scenario, g: &mut Source) -> Scenario {
        let mut s = value.clone();
        match g.int(0u8..=11) {
            0 => {
                let idx = g.index(s.tools.len());
                s.tools[idx] = Self::pick_tool(g);
            }
            1 if s.tools.len() < 12 => {
                let idx = g.int(0usize..=s.tools.len());
                s.tools.insert(idx, Self::pick_tool(g));
            }
            2 if s.tools.len() > 2 => {
                let idx = g.index(s.tools.len());
                s.tools.remove(idx);
            }
            3 => s.tool_yields = g.int(0u8..=4),
            4 => s.stop_yields = g.int(0u8..=4),
            5 => s.gate_mode = g.int(0u8..=3),
            6 => s.gate_hold_ms = Self::pick_hold(g),
            7 => s.stop_mode = g.int(0u8..=3),
            8 => s.stop_timing = g.int(0u8..=2),
            9 => s.release_slow = !s.release_slow,
            10 => s.queued_steer = !s.queued_steer,
            _ => s.early_followup = !s.early_followup,
        }
        s
    }

    fn splice(&self, a: &Scenario, b: &Scenario, g: &mut Source) -> Option<Scenario> {
        let mut s = a.clone();
        if g.int(0u8..=1) == 1 {
            let cut = g.int(1usize..=a.tools.len().min(6));
            let mut tools: Vec<char> = a.tools.iter().take(cut).copied().collect();
            for &c in &b.tools {
                if tools.len() >= 12 {
                    break;
                }
                tools.push(c);
            }
            if tools.len() >= 2 {
                s.tools = tools;
            }
        }
        if g.int(0u8..=1) == 1 {
            s.gate_mode = b.gate_mode;
            s.gate_hold_ms = b.gate_hold_ms;
        }
        if g.int(0u8..=1) == 1 {
            s.stop_mode = b.stop_mode;
            s.stop_timing = b.stop_timing;
        }
        if g.int(0u8..=1) == 1 {
            s.queued_steer = b.queued_steer;
        }
        if g.int(0u8..=1) == 1 {
            s.early_followup = b.early_followup;
        }
        if g.int(0u8..=1) == 1 {
            s.release_slow = b.release_slow;
        }
        Some(s)
    }

    fn shrink(
        &self,
        value: &Scenario,
        visitor: &mut dyn FnMut(Scenario) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        if value.tools.len() > 2 {
            for i in (0..value.tools.len()).rev() {
                let mut next = value.clone();
                next.tools.remove(i);
                visitor(next)?;
            }
        }
        if value.gate_mode != 0 {
            let mut next = value.clone();
            next.gate_mode = 0;
            visitor(next)?;
        }
        if value.gate_hold_ms != 0 {
            let mut next = value.clone();
            next.gate_hold_ms = 0;
            visitor(next)?;
        }
        if value.queued_steer {
            let mut next = value.clone();
            next.queued_steer = false;
            visitor(next)?;
        }
        if value.early_followup {
            let mut next = value.clone();
            next.early_followup = false;
            visitor(next)?;
        }
        if value.stop_mode != 0 {
            let mut next = value.clone();
            next.stop_mode = 0;
            visitor(next)?;
        }
        if value.tool_yields > 0 {
            let mut next = value.clone();
            next.tool_yields = 0;
            visitor(next)?;
        }
        if value.stop_yields > 0 {
            let mut next = value.clone();
            next.stop_yields = 0;
            visitor(next)?;
        }
        ControlFlow::Continue(())
    }
}

#[test]
fn phoenix_concurrent_stop_hunt() {
    let patina_bin = PathBuf::from(std::env::var("PATINA_BIN").expect("PATINA_BIN required"));
    let guest_bin = PathBuf::from(std::env::var("GUEST_BIN").expect("GUEST_BIN required"));
    let random_tests: u64 = std::env::var("HUNT_RANDOM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let target_tests: u64 = std::env::var("HUNT_TARGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let seed: u64 = std::env::var("HUNT_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1337);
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
            "--timeout".into(),
            "20".into(),
        ],
        cmd: vec![guest_bin.to_string_lossy().into_owned()],
        env: vec![],
    };

    let mut driver = EphyraPatinaDriver::spawn(cfg_pool).expect("spawn patina batch pool");
    let env_gen = PatinaEnvSpec::default()
        .with_lean_log(Some(true))
        .into_gen();
    let joint = JointGen::new(ScenarioGen, env_gen);

    let mut cfg = Config::default()
        .seed(seed)
        .tests(random_tests)
        .no_regressions();
    cfg.target.tests = target_tests;

    let started = Instant::now();
    let mut evals = 0usize;
    let mut novel_edges: HashSet<u64> = HashSet::new();
    let mut failures = Vec::new();
    let last = std::cell::RefCell::new((0u64, String::new()));

    let report = driver.check_joint(
        &cfg,
        joint,
        |sc, env| {
            let spec = sc.encode();
            *last.borrow_mut() = (env.env_seed, spec.clone());
            env.to_batch_request(vec![
                "--exact".into(),
                "runtime::executor::concurrent_tools_tests::stop::joint_stop".into(),
                "--ignored".into(),
                "--nocapture".into(),
                format!("--skip=s:{spec}"),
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
                let (seed, spec) = last.borrow().clone();
                let msg = format!(
                    "FAIL seed={} spec={} outcome={} stop={} exit={:?} err={:?}",
                    seed, spec, resp.outcome, resp.stop, resp.exit, resp.error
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
        "Hunt found failure(s):\n{}\nreport={report:?}",
        failures.join("\n")
    );
}
