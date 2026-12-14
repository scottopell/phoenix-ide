//! A fake host for the state-machine tests: one `World` plays launchd, the
//! signal layer, the clock, the runtime's `/api/version` and the installed
//! executable's self-reports, over real files in a temporary directory.

#![allow(clippy::pedantic)]

use std::cell::{Cell, RefCell};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;

use crate::clock::Clock;
use crate::deps::Deps;
use crate::error::Result;
use crate::fsutil::sha256_file;
use crate::host::Host;
use crate::identity::{HealthEndpoint, IdentityProbe, RuntimeReport};
use crate::ids::{GitSha, RuntimeIdentity, TransactionId};
use crate::launchctl::{CommandOutput, Launchctl, Signaller};
use crate::manifest::Manifest;
use crate::status::{status_path, write_status, RestartState, RestartStatus};
use crate::target::Target;
use crate::HANDOFF_PROTOCOL_VERSION;

pub const SECRET: &str = "hunter2-super-secret-token";

#[derive(Clone)]
pub struct JobSpec {
    pub state: String,
    pub pid: u32,
    pub properties: String,
    pub plist_path: PathBuf,
    pub program_path: PathBuf,
    pub socket_services: Vec<String>,
}

pub type SignalHook = Box<dyn Fn(&World)>;

pub struct World {
    _dir: TempDir,
    pub target: Target,
    pub job: RefCell<Option<JobSpec>>,
    pub print_failure: RefCell<Option<(i32, String)>>,
    pub report: RefCell<std::result::Result<RuntimeReport, String>>,
    pub build_identity: RefCell<Result<RuntimeIdentity>>,
    pub protocol: Cell<u32>,
    pub bootstrap_result: RefCell<io::Result<CommandOutput>>,
    pub signals: RefCell<Vec<u32>>,
    pub on_signal: RefCell<Option<SignalHook>>,
    pub on_fetch: RefCell<Option<SignalHook>>,
    pub bootstraps: RefCell<Vec<PathBuf>>,
    pub bootouts: RefCell<Vec<String>>,
    pub fetched: RefCell<Vec<String>>,
    now: Cell<Duration>,
    ticks: Cell<u32>,
}

pub fn sha(character: char) -> GitSha {
    GitSha::parse(&character.to_string().repeat(40)).unwrap()
}

pub fn identity() -> RuntimeIdentity {
    RuntimeIdentity {
        version: "1.2.3".to_owned(),
        git_sha: sha('a'),
    }
}

pub fn report_for(identity: &RuntimeIdentity, socket_activated: bool) -> RuntimeReport {
    RuntimeReport {
        version: Some(identity.version.clone()),
        git_sha: Some(identity.git_sha.to_string()),
        socket_activated: Some(socket_activated),
    }
}

impl World {
    /// A complete socket-activated installation running as PID 100.
    pub fn installed() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let uid = nix::unistd::getuid().as_raw();
        let target = Target::under_home("test.phoenix.server", uid, dir.path());
        fs::create_dir_all(&target.state_dir).unwrap();
        fs::create_dir_all(target.plist_path.parent().unwrap()).unwrap();
        fs::write(&target.binary_path, b"#!installed binary\n").unwrap();
        fs::write(&target.deployed_sha_path, format!("{}\n", sha('a'))).unwrap();
        let mut env = plist::Dictionary::new();
        env.insert(
            "PHOENIX_API_TOKEN".to_owned(),
            plist::Value::String(SECRET.to_owned()),
        );
        env.insert(
            "PHOENIX_PORT".to_owned(),
            plist::Value::String("8031".to_owned()),
        );
        let mut listener = plist::Dictionary::new();
        listener.insert(
            "SockServiceName".to_owned(),
            plist::Value::String("8031".to_owned()),
        );
        listener.insert(
            "SockType".to_owned(),
            plist::Value::String("stream".to_owned()),
        );
        let mut sockets = plist::Dictionary::new();
        sockets.insert("Listeners".to_owned(), plist::Value::Dictionary(listener));
        let mut root = plist::Dictionary::new();
        root.insert(
            "Label".to_owned(),
            plist::Value::String(target.label.clone()),
        );
        root.insert(
            "ProgramArguments".to_owned(),
            plist::Value::Array(vec![plist::Value::String(
                target.binary_path.to_string_lossy().into_owned(),
            )]),
        );
        root.insert("KeepAlive".to_owned(), plist::Value::Boolean(true));
        root.insert(
            "EnvironmentVariables".to_owned(),
            plist::Value::Dictionary(env),
        );
        root.insert("Sockets".to_owned(), plist::Value::Dictionary(sockets));
        plist::to_file_xml(&target.plist_path, &plist::Value::Dictionary(root)).unwrap();
        let job = JobSpec {
            state: "running".to_owned(),
            pid: 100,
            properties: "keepalive | runatload".to_owned(),
            plist_path: target.plist_path.clone(),
            program_path: target.binary_path.clone(),
            socket_services: vec!["8031".to_owned()],
        };
        Self {
            _dir: dir,
            target,
            job: RefCell::new(Some(job)),
            print_failure: RefCell::new(None),
            report: RefCell::new(Ok(report_for(&identity(), true))),
            build_identity: RefCell::new(Ok(identity())),
            protocol: Cell::new(HANDOFF_PROTOCOL_VERSION),
            bootstrap_result: RefCell::new(Ok(CommandOutput {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })),
            signals: RefCell::default(),
            on_signal: RefCell::default(),
            on_fetch: RefCell::default(),
            bootstraps: RefCell::default(),
            bootouts: RefCell::default(),
            fetched: RefCell::default(),
            now: Cell::new(Duration::ZERO),
            ticks: Cell::new(0),
        }
    }

    pub fn deps(&self) -> Deps<'_> {
        Deps {
            launchctl: self,
            signaller: self,
            clock: self,
            identity: self,
            host: self,
        }
    }

    /// launchd replaces the process with `new_pid` as soon as it is signalled.
    pub fn replace_on_signal(&self, new_pid: u32) {
        *self.on_signal.borrow_mut() = Some(Box::new(move |world: &World| {
            if let Some(job) = world.job.borrow_mut().as_mut() {
                job.pid = new_pid;
            }
        }));
    }

    pub fn set_pid(&self, pid: u32) {
        self.job.borrow_mut().as_mut().unwrap().pid = pid;
    }

    pub fn edit_job(&self, edit: impl FnOnce(&mut JobSpec)) {
        edit(self.job.borrow_mut().as_mut().unwrap());
    }

    pub fn restart_active(&self) -> PathBuf {
        self.target.restart_dir().join("active")
    }

    /// Rewrite the installed plist's `EnvironmentVariables` entries.
    pub fn set_plist_env(&self, pairs: &[(&str, &str)]) {
        let mut value = plist::Value::from_file(&self.target.plist_path).unwrap();
        let env = value
            .as_dictionary_mut()
            .unwrap()
            .get_mut("EnvironmentVariables")
            .and_then(plist::Value::as_dictionary_mut)
            .unwrap();
        for (key, entry) in pairs {
            env.insert((*key).to_owned(), plist::Value::String((*entry).to_owned()));
        }
        plist::to_file_xml(&self.target.plist_path, &value).unwrap();
    }

    pub fn deploy_active(&self) -> PathBuf {
        self.target.deploy_dir().join("active")
    }

    /// A manifest for an installation with a live restart claim and a
    /// `prepared` status, as the initiator would leave it.
    pub fn manifest(&self) -> Manifest {
        let transaction = TransactionId::parse("restart-tx").unwrap();
        let hash = |path: &Path| sha256_file(path).unwrap();
        let manifest = Manifest {
            manifest_version: HANDOFF_PROTOCOL_VERSION,
            transaction_id: transaction.clone(),
            expected: identity(),
            previous_pid: 100,
            binary_path: self.target.binary_path.clone(),
            binary_sha256: hash(&self.target.binary_path),
            plist_path: self.target.plist_path.clone(),
            plist_sha256: hash(&self.target.plist_path),
            socket_service: 8031,
            deployed_sha_path: self.target.deployed_sha_path.clone(),
            deployed_sha256: hash(&self.target.deployed_sha_path),
            label: self.target.label.clone(),
            helper_label: "test.phoenix.restart.restart-tx".to_owned(),
            uid: self.target.uid,
            health_url: "http://localhost:8031/api/version".to_owned(),
            health_insecure_tls: false,
            active_path: self.restart_active(),
            status_path: status_path(&self.target, &transaction),
            lock_path: self.target.deploy_dir().join("activate.lock"),
            claim_lock_path: self.target.deploy_dir().join("claim.lock"),
            created_at: "2026-01-01T00:00:00.000000+00:00".to_owned(),
            shutdown_timeout_secs: 60,
            transition_timeout_secs: 60,
            health_timeout_secs: 120,
        };
        fs::create_dir_all(self.target.restart_dir()).unwrap();
        fs::write(&manifest.active_path, "restart-tx\n").unwrap();
        let mut status =
            RestartStatus::new(&transaction, &manifest.created_at, RestartState::Prepared);
        status.previous_pid = Some(100);
        write_status(&manifest.status_path, &status).unwrap();
        manifest
    }

    pub fn write_manifest(&self, manifest: &Manifest) -> PathBuf {
        let path = manifest.status_path.parent().unwrap().join("manifest.json");
        fs::write(&path, serde_json::to_string(manifest).unwrap()).unwrap();
        path
    }

    pub fn status(&self, manifest: &Manifest) -> RestartStatus {
        serde_json::from_str(&fs::read_to_string(&manifest.status_path).unwrap()).unwrap()
    }
}

impl Launchctl for World {
    fn print(&self, _service_target: &str) -> io::Result<CommandOutput> {
        self.ticks.set(self.ticks.get() + 1);
        if let Some((status, stderr)) = self.print_failure.borrow().clone() {
            return Ok(CommandOutput {
                status: Some(status),
                stdout: String::new(),
                stderr,
            });
        }
        let Some(job) = self.job.borrow().clone() else {
            return Ok(CommandOutput {
                status: Some(113),
                stdout: String::new(),
                stderr: "Could not find service \"test\" in domain for user gui: 501\n".to_owned(),
            });
        };
        let mut text = format!(
            "test = {{\n\tpath = {}\n\tstate = {}\n\tprogram = {}\n",
            job.plist_path.display(),
            job.state,
            job.program_path.display()
        );
        if job.state == "running" {
            text.push_str(&format!("\tpid = {}\n", job.pid));
        }
        text.push_str(&format!("\tproperties = {}\n", job.properties));
        for service in &job.socket_services {
            text.push_str(&format!("\t\tservice name = {service}\n"));
        }
        text.push_str("}\n");
        Ok(CommandOutput {
            status: Some(0),
            stdout: text,
            stderr: String::new(),
        })
    }

    fn bootstrap(&self, _domain: &str, plist: &Path) -> io::Result<CommandOutput> {
        self.bootstraps.borrow_mut().push(plist.to_path_buf());
        match &*self.bootstrap_result.borrow() {
            Ok(output) => Ok(output.clone()),
            Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
        }
    }

    fn bootout_detached(&self, service_target: &str) -> io::Result<()> {
        self.bootouts.borrow_mut().push(service_target.to_owned());
        Ok(())
    }
}

impl Signaller for World {
    fn hangup(&self, pid: u32) -> io::Result<()> {
        self.signals.borrow_mut().push(pid);
        if let Some(hook) = self.on_signal.borrow().as_ref() {
            hook(self);
        }
        Ok(())
    }
}

impl Clock for World {
    fn monotonic(&self) -> Duration {
        self.now.get()
    }

    fn sleep(&self, duration: Duration) {
        self.now.set(self.now.get() + duration);
    }

    fn timestamp(&self) -> String {
        let ticks = self.ticks.get();
        self.ticks.set(ticks + 1);
        format!("2026-01-01T00:00:{:02}.000000+00:00", ticks.min(59))
    }
}

impl IdentityProbe for World {
    fn fetch(
        &self,
        endpoint: &HealthEndpoint,
        _timeout: Duration,
    ) -> std::result::Result<RuntimeReport, String> {
        self.fetched.borrow_mut().push(endpoint.url().to_owned());
        if let Some(hook) = self.on_fetch.borrow().as_ref() {
            hook(self);
        }
        self.report.borrow().clone()
    }
}

impl Host for World {
    fn build_identity(&self, _binary: &Path) -> Result<RuntimeIdentity> {
        self.build_identity.borrow().clone()
    }

    fn helper_protocol(&self, _binary: &Path) -> Result<u32> {
        Ok(self.protocol.get())
    }
}
