//! Real-launchd journey against a disposable socket-activated job.
//!
//! Needs `PHOENIX_IDE_BIN`, the built `phoenix_ide` executable that runs the
//! one-shot helper, and a macOS user session. Every resource is disposable:
//! the label, home directory and port are refused unless they are test-only.
#![cfg(target_os = "macos")]
#![allow(clippy::pedantic)]

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use phoenix_launchd::cli::run_with;
use phoenix_launchd::deps::System;
use phoenix_launchd::fsutil::sha256_file;
use phoenix_launchd::prepare::prepare;
use phoenix_launchd::query::query;
use phoenix_launchd::status::RestartState;
use phoenix_launchd::target::Target;
use phoenix_time::{Duration, Instant};

const SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const LIVE_LABEL: &str = "com.phoenix-ide.server";
const LIVE_PORT: u16 = 8031;

fn resolver(_: Option<&Path>, home: &Path) -> Result<PathBuf, String> {
    Ok(home.join(".config/phoenix-ide/config.toml"))
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn refuse_live(target: &Target, port: u16) {
    assert!(
        target.label.starts_with("test.phoenix-ide."),
        "refusing non-test label"
    );
    assert_ne!(target.label, LIVE_LABEL);
    assert_ne!(port, LIVE_PORT, "refusing the production port");
    let home = target.home.canonicalize().unwrap();
    let temp = std::env::temp_dir().canonicalize().unwrap();
    assert!(
        home.starts_with(&temp),
        "refusing a home outside the temporary directory"
    );
    assert_ne!(
        Some(home.as_path()),
        std::env::var_os("HOME").map(PathBuf::from).as_deref()
    );
}

fn launchctl(arguments: &[&str]) -> std::process::Output {
    Command::new("/bin/launchctl")
        .args(arguments)
        .output()
        .unwrap()
}

fn server_script(python: &str) -> String {
    format!(
        r#"#!{python}
import ctypes, json, os, socket, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
identity = {{"version": "2.0.0", "git_sha": "{SHA}"}}
if sys.argv[1:] == ["--build-identity"]:
    print(json.dumps(identity))
    raise SystemExit(0)
libc = ctypes.CDLL(None)
libc.launch_activate_socket.argtypes = [ctypes.c_char_p, ctypes.POINTER(ctypes.POINTER(ctypes.c_int)), ctypes.POINTER(ctypes.c_size_t)]
libc.launch_activate_socket.restype = ctypes.c_int
fds = ctypes.POINTER(ctypes.c_int)()
count = ctypes.c_size_t()
rc = libc.launch_activate_socket(b"Listeners", ctypes.byref(fds), ctypes.byref(count))
if rc != 0 or count.value != 1:
    raise SystemExit("launch_activate_socket failed")
listener = socket.fromfd(fds[0], socket.AF_INET, socket.SOCK_STREAM)
class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/api/version":
            self.send_response(404); self.end_headers(); return
        body = json.dumps({{**identity, "socket_activated": True}}).encode()
        self.send_response(200); self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def log_message(self, *args): pass
server = HTTPServer(("127.0.0.1", 0), Handler, bind_and_activate=False)
server.socket.close()
server.socket = listener
server.server_address = listener.getsockname()
server.serve_forever()
"#
    )
}

fn target_plist(target: &Target, port: u16, log: &Path) -> Vec<u8> {
    let mut listener = plist::Dictionary::new();
    listener.insert("SockFamily".into(), "IPv4".into());
    listener.insert("SockProtocol".into(), "TCP".into());
    listener.insert("SockServiceName".into(), port.to_string().into());
    listener.insert("SockType".into(), "stream".into());
    let mut sockets = plist::Dictionary::new();
    sockets.insert("Listeners".into(), plist::Value::Dictionary(listener));
    let mut env = plist::Dictionary::new();
    env.insert("PHOENIX_API_TOKEN".into(), "disposable-secret-value".into());
    let mut root = plist::Dictionary::new();
    root.insert("Label".into(), target.label.clone().into());
    root.insert(
        "ProgramArguments".into(),
        plist::Value::Array(vec![target
            .binary_path
            .to_string_lossy()
            .into_owned()
            .into()]),
    );
    root.insert("EnvironmentVariables".into(), plist::Value::Dictionary(env));
    root.insert("Sockets".into(), plist::Value::Dictionary(sockets));
    root.insert("RunAtLoad".into(), true.into());
    root.insert("KeepAlive".into(), true.into());
    root.insert(
        "StandardOutPath".into(),
        log.to_string_lossy().into_owned().into(),
    );
    root.insert(
        "StandardErrorPath".into(),
        log.to_string_lossy().into_owned().into(),
    );
    let mut bytes = Vec::new();
    plist::to_writer_xml(&mut bytes, &plist::Value::Dictionary(root)).unwrap();
    bytes
}

fn fetch(port: u16) -> Option<serde_json::Value> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream
        .write_all(b"GET /api/version HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    serde_json::from_str(response.split("\r\n\r\n").nth(1)?).ok()
}

fn wait_for<T>(what: &str, timeout: Duration, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        // test-timing-allow: polls a real launchd job whose state changes only as time passes
        phoenix_time::sleep_blocking(Duration::from_millis(100));
    }
}

struct Cleanup {
    domain: String,
    labels: Vec<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        for label in &self.labels {
            let _ = launchctl(&["bootout", &format!("{}/{label}", self.domain)]);
        }
    }
}

#[test]
fn restart_through_real_launchd_preserves_the_installation() {
    let Some(helper_binary) = std::env::var_os("PHOENIX_IDE_BIN").map(PathBuf::from) else {
        eprintln!("SKIP: PHOENIX_IDE_BIN is not set");
        return;
    };
    let python =
        std::env::var("PHOENIX_TEST_PYTHON").unwrap_or_else(|_| "/usr/bin/python3".to_owned());
    let home = tempfile::Builder::new()
        .prefix("phoenix-launchd-it-")
        .tempdir()
        .unwrap();
    let uid = nix::unistd::getuid().as_raw();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let mut target = Target::under_home(
        &format!("test.phoenix-ide.restart-target.{suffix}"),
        uid,
        home.path(),
    );
    target.helper_binary = helper_binary.canonicalize().unwrap();
    let port = free_port();
    refuse_live(&target, port);

    fs::create_dir_all(&target.state_dir).unwrap();
    fs::create_dir_all(target.plist_path.parent().unwrap()).unwrap();
    fs::write(&target.binary_path, server_script(&python)).unwrap();
    fs::set_permissions(&target.binary_path, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(&target.deployed_sha_path, format!("{SHA}\n")).unwrap();
    fs::write(
        &target.plist_path,
        target_plist(&target, port, &target.state_dir.join("target.log")),
    )
    .unwrap();
    fs::set_permissions(&target.plist_path, fs::Permissions::from_mode(0o644)).unwrap();

    let domain = target.domain();
    let mut cleanup = Cleanup {
        domain: domain.clone(),
        labels: vec![target.label.clone()],
    };
    let bootstrap = launchctl(&["bootstrap", &domain, target.plist_path.to_str().unwrap()]);
    assert!(
        bootstrap.status.success(),
        "{}",
        String::from_utf8_lossy(&bootstrap.stderr)
    );
    wait_for("the target to serve", Duration::from_secs(20), || {
        fetch(port)
    });

    let system = System::new();
    let deps = system.deps();
    let hashes = |target: &Target| {
        [
            &target.binary_path,
            &target.plist_path,
            &target.deployed_sha_path,
        ]
        .map(|path| sha256_file(path).unwrap())
    };
    let before = hashes(&target);

    // The listener is IPv4-only, so the probes resolve `localhost` to it.
    let call = |arguments: &[&str]| {
        let arguments: Vec<String> = arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_with(
            &target, &deps, uid, resolver, &arguments, &mut out, &mut err,
        );
        let text = String::from_utf8(out).unwrap();
        (
            code,
            serde_json::from_str::<serde_json::Value>(&text)
                .unwrap_or_else(|_| panic!("{text:?} / {}", String::from_utf8_lossy(&err))),
        )
    };

    let (code, inspected) = call(&["inspect", "--json"]);
    assert_eq!(code, 0, "{inspected}");
    assert_eq!(inspected["socket_activated"], true);
    assert_eq!(inspected["loaded"], true);
    assert_eq!(inspected["origin"], format!("http://localhost:{port}"));
    assert!(!inspected.to_string().contains("disposable-secret-value"));
    let previous_pid = inspected["pid"].as_u64().unwrap();

    let prepared = prepare(&target, &deps).unwrap_or_else(|failure| panic!("{failure:?}"));
    cleanup.labels.push(prepared.helper_label.clone());
    assert_eq!(u64::from(prepared.previous_pid), previous_pid);

    let terminal = wait_for(
        "a terminal restart status",
        Duration::from_secs(150),
        || {
            let report = query(&target, Some(prepared.transaction_id.as_str()));
            report
                .transaction
                .filter(|status| status.state.is_terminal())
        },
    );
    assert_eq!(terminal.state, RestartState::Committed, "{terminal:?}");
    assert_eq!(u64::from(terminal.previous_pid.unwrap()), previous_pid);
    assert_ne!(u64::from(terminal.running_pid.unwrap()), previous_pid);
    assert_eq!(
        before,
        hashes(&target),
        "restart replaced an installed artifact"
    );
    assert!(fetch(port).is_some());

    wait_for("the helper job to unload", Duration::from_secs(30), || {
        let output = launchctl(&["print", &format!("{domain}/{}", prepared.helper_label)]);
        (!output.status.success()).then_some(())
    });
    match fs::symlink_metadata(target.restart_dir().join("active")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => panic!("the claim is not released"),
        Err(error) => panic!("could not inspect the claim: {error}"),
    }
}
