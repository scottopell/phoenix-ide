//! How a real server process ends, and what the next one reports.

use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use phoenix_time::{Duration, Instant};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};

const BOUND: Duration = Duration::from_secs(90);
const LISTENING: &str = "server listening";
const UNCLEAN: &str = "the previous run ended uncleanly";

struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn data(&self) -> PathBuf {
        self.0.path().join("data")
    }

    fn marker(&self) -> PathBuf {
        self.data().join("run-marker.json")
    }

    fn marker_text(&self) -> String {
        std::fs::read_to_string(self.marker()).unwrap_or_default()
    }

    fn command(&self, port: u16) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_phoenix_ide"));
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.0.path())
            .env("PHOENIX_DATA_DIR", self.data())
            .env("PHOENIX_STATE_DIR", self.0.path().join("state"))
            .env("PHOENIX_DB_PATH", self.0.path().join("phoenix.db"))
            .env("PHOENIX_TMP_DIR", self.0.path().join("tmp"))
            .env("PHOENIX_PORT", port.to_string())
            .env("PHOENIX_TRACE_EXPORTER", "none")
            .env("PHOENIX_BIND_ADDR", "127.0.0.1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    fn start(&self) -> Server {
        Server::spawn(self.command(free_port()))
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Server {
    child: Child,
    lines: Receiver<String>,
    seen: Vec<String>,
}

impl Server {
    fn spawn(mut command: Command) -> Self {
        let mut child = command.spawn().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (send, lines) = channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines,
            seen: Vec::new(),
        }
    }

    fn listening(mut self) -> Self {
        let deadline = Instant::now() + BOUND;
        while !self.said(LISTENING) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => self.seen.push(line),
                Err(error) => panic!("never listened: {error}\n{}", self.seen.join("\n")),
            }
        }
        self
    }

    fn said(&self, text: &str) -> bool {
        self.seen.iter().any(|line| line.contains(text))
    }

    fn signal(&self, signal: Signal) {
        let pid = Pid::from_raw(i32::try_from(self.child.id()).unwrap());
        kill(pid, signal).unwrap();
    }

    /// Waits for the end and returns everything the process said.
    fn ended(mut self) -> (std::process::ExitStatus, Vec<String>) {
        let status = self.child.wait().unwrap();
        let mut seen = std::mem::take(&mut self.seen);
        seen.extend(self.lines.iter());
        (status, seen)
    }

    fn end_with(self, signal: Signal) -> Vec<String> {
        self.signal(signal);
        self.ended().1
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn await_marker(path: &Path) {
    let deadline = Instant::now() + BOUND;
    while std::fs::metadata(path).map_or(0, |metadata| metadata.len()) == 0 {
        assert!(Instant::now() < deadline, "no marker");
        std::thread::yield_now();
    }
}

#[test]
fn every_requested_stop_is_a_clean_end() {
    let home = Home::new();
    for signal in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        let server = home.start().listening();
        assert!(!server.said(UNCLEAN), "before {signal}");
        assert!(home.marker_text().contains(&server.child.id().to_string()));
        let said = server.end_with(signal);
        assert!(
            said.iter()
                .any(|line| line.contains("Graceful shutdown complete")),
            "{signal}"
        );
        assert_eq!(home.marker_text(), "", "{signal}");
    }
    assert!(!home.start().listening().said(UNCLEAN));
}

#[test]
fn a_stop_sent_as_soon_as_the_server_listens_is_a_graceful_shutdown() {
    let home = Home::new();
    for round in 0..8 {
        for signal in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
            let said = home.start().listening().end_with(signal);
            assert!(
                said.iter()
                    .any(|line| line.contains("Graceful shutdown complete")),
                "{signal}, round {round}"
            );
            assert_eq!(home.marker_text(), "", "{signal}, round {round}");
        }
    }
}

#[test]
fn a_stop_requested_while_starting_is_a_clean_end() {
    for signal in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        let home = Home::new();
        let server = home.start();
        await_marker(&home.marker());
        server.signal(signal);
        let (status, said) = server.ended();
        assert!(
            !said.iter().any(|line| line.contains(LISTENING)),
            "the signal came too late to test anything"
        );
        assert_eq!(status.signal(), Some(signal as i32), "{signal}");
        assert_eq!(home.marker_text(), "", "{signal}");
    }
}

#[test]
fn a_killed_or_aborted_server_is_reported_by_the_next_one_only() {
    for signal in [Signal::SIGKILL, Signal::SIGABRT] {
        let home = Home::new();
        let first = home.start().listening();
        let pid = first.child.id();
        first.end_with(signal);
        assert_ne!(home.marker_text(), "", "{signal}");

        let port = free_port();
        let second = Server::spawn(home.command(port)).listening();
        let warning = second
            .seen
            .iter()
            .find(|line| line.contains(UNCLEAN))
            .unwrap_or_else(|| panic!("{signal} was not reported"));
        assert!(warning.contains("WARN"), "{warning}");
        assert!(warning.contains(&pid.to_string()), "{warning}");
        let shown = observations(port);
        let shown = &shown["unfinished_previous_run"];
        assert_eq!(shown["run"]["pid"], pid);
        assert_eq!(shown["end"], "unclean");
        assert_eq!(shown["run"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(shown["host_restart"], "not_restarted");
        second.end_with(Signal::SIGTERM);

        let port = free_port();
        let third = Server::spawn(home.command(port)).listening();
        assert!(!third.said(UNCLEAN));
        assert!(observations(port)["unfinished_previous_run"].is_null());
    }
}

fn observations(port: u16) -> serde_json::Value {
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        reqwest::get(format!(
            "http://127.0.0.1:{port}/api/deployment/observations"
        ))
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
    })
}

#[test]
fn a_requested_stop_that_overruns_is_told_apart_from_an_unclean_end() {
    // As under `nohup`: a signal ignored at start keeps no handler of its own.
    let ignored = |mut command: Command| {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                Ok(())
            });
        }
        command
    };
    for (signal, ignored_at_start) in [
        (Signal::SIGTERM, false),
        (Signal::SIGINT, false),
        (Signal::SIGHUP, false),
        (Signal::SIGHUP, true),
    ] {
        let home = Home::new();
        let port = free_port();
        let command = if ignored_at_start {
            ignored(home.command(port))
        } else {
            home.command(port)
        };
        let first = Server::spawn(command).listening();
        // A request that never finishes keeps the shutdown waiting. The server asks
        // for the rest of it once it is in flight.
        let mut held = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        held.set_read_timeout(Some(BOUND)).unwrap();
        held.write_all(
            b"POST /api/conversations/new HTTP/1.1\r\nHost: 127.0.0.1\r\n\
              Content-Type: application/json\r\nContent-Length: 100\r\n\
              Expect: 100-continue\r\n\r\n",
        )
        .unwrap();
        let mut reply = [0_u8; 12];
        held.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"HTTP/1.1 100");
        let pid = first.child.id();
        let deadline = Instant::now() + BOUND;
        first.signal(signal);
        while !home.marker_text().starts_with('S') {
            assert!(Instant::now() < deadline, "{signal} was not recorded");
            std::thread::yield_now();
        }
        let said = first.end_with(Signal::SIGKILL);
        assert!(
            !said
                .iter()
                .any(|line| line.contains("Graceful shutdown complete")),
            "the stop finished: nothing was tested"
        );

        let port = free_port();
        let second = Server::spawn(home.command(port)).listening();
        assert!(!second.said(UNCLEAN), "{signal}");
        let line = second
            .seen
            .iter()
            .find(|line| line.contains("did not finish in time"))
            .unwrap_or_else(|| panic!("{signal} was not reported"));
        assert!(line.contains("INFO"), "{line}");
        let shown = observations(port);
        let shown = &shown["unfinished_previous_run"];
        assert_eq!(shown["end"], "requested_stop_unfinished");
        assert_eq!(shown["run"]["pid"], pid);
    }
}

#[test]
fn a_server_that_aborts_while_it_stops_is_an_unclean_end() {
    let home = Home::new();
    let port = free_port();
    let first = Server::spawn(home.command(port)).listening();
    let mut held = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    held.set_read_timeout(Some(BOUND)).unwrap();
    held.write_all(
        b"POST /api/conversations/new HTTP/1.1\r\nHost: 127.0.0.1\r\n\
          Content-Type: application/json\r\nContent-Length: 100\r\n\
          Expect: 100-continue\r\n\r\n",
    )
    .unwrap();
    let mut reply = [0_u8; 12];
    held.read_exact(&mut reply).unwrap();
    first.signal(Signal::SIGTERM);
    let deadline = Instant::now() + BOUND;
    while !home.marker_text().starts_with('S') {
        assert!(Instant::now() < deadline, "the stop was not recorded");
        std::thread::yield_now();
    }
    let (status, _) = {
        first.signal(Signal::SIGABRT);
        first.ended()
    };
    assert_eq!(status.signal(), Some(Signal::SIGABRT as i32));
    assert!(
        home.marker_text().starts_with('F'),
        "{}",
        home.marker_text()
    );
    let second = home.start().listening();
    assert!(second.said(UNCLEAN));
    assert!(!second.said("did not finish in time"));
}

#[test]
fn a_server_that_fails_to_start_is_an_unclean_end() {
    let home = Home::new();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let (status, said) = Server::spawn(home.command(port)).ended();
    assert!(!status.success(), "{}", said.join("\n"));
    assert_ne!(home.marker_text(), "");
    assert!(home.start().listening().said(UNCLEAN));
}

#[test]
fn other_invocations_neither_read_nor_clear_the_marker() {
    let home = Home::new();
    home.start().listening().end_with(Signal::SIGKILL);
    let left = home.marker_text();
    for argument in ["--migrate-only", "--build-identity"] {
        let (status, said) = {
            let mut command = home.command(free_port());
            command.arg(argument);
            Server::spawn(command).ended()
        };
        assert!(status.success(), "{argument}");
        assert!(!said.iter().any(|line| line.contains(UNCLEAN)));
        assert_eq!(home.marker_text(), left, "{argument}");
    }
    assert!(home.start().listening().said(UNCLEAN));
}

#[test]
fn a_marker_that_cannot_be_used_does_not_stop_a_start_or_a_shutdown() {
    let home = Home::new();
    std::fs::create_dir_all(home.marker()).unwrap();
    let server = home.start().listening();
    assert!(server.said("run marker unavailable"));
    let said = server.end_with(Signal::SIGTERM);
    assert!(said
        .iter()
        .any(|line| line.contains("Graceful shutdown complete")));
}

#[test]
fn a_stop_while_starting_without_a_marker_still_stops() {
    let home = Home::new();
    std::fs::create_dir_all(home.marker()).unwrap();
    let mut server = home.start();
    while !server.said("run marker unavailable") {
        let line = server.lines.recv_timeout(BOUND).unwrap();
        server.seen.push(line);
    }
    server.signal(Signal::SIGTERM);
    assert_eq!(server.ended().0.signal(), Some(Signal::SIGTERM as i32));
}

#[test]
fn a_second_server_leaves_the_first_ones_marker_alone() {
    let home = Home::new();
    let first = home.start().listening();
    let marker = home.marker_text();
    let mut command = home.command(free_port());
    command.env("PHOENIX_DB_PATH", home.0.path().join("other.db"));
    let second = Server::spawn(command).listening();
    assert!(!second.said(UNCLEAN));
    second.end_with(Signal::SIGTERM);
    assert_eq!(home.marker_text(), marker);
    first.end_with(Signal::SIGTERM);
    assert_eq!(home.marker_text(), "");
}
