use phoenix_time::{Duration, Instant};
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};

const STARTUP_BOUND: Duration = Duration::from_secs(90);
const HTTP_BOUND: Duration = Duration::from_secs(5);
const TEST_PASSWORD: &str = "startup-subprocess-test-password";
const LISTENING: &str = "server listening";
const BOOTSTRAP_WARNING: &str = "Project composition parent bootstrap unavailable";

struct IsolatedHome {
    _temp: tempfile::TempDir,
    home: PathBuf,
    data: PathBuf,
    state: PathBuf,
    phoenix_tmp: PathBuf,
    system_tmp: PathBuf,
    db: PathBuf,
    logs: PathBuf,
    port: u16,
}

impl IsolatedHome {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let home = root.join("home");
        let data = root.join("data");
        let state = root.join("state");
        let phoenix_tmp = root.join("phoenix-tmp");
        let system_tmp = root.join("system-tmp");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&phoenix_tmp).unwrap();
        std::fs::create_dir_all(&system_tmp).unwrap();
        Self {
            db: state.join("phoenix-prod.db"),
            logs: root.join("phoenix.log"),
            // Let the OS assign the port; the listening log reports the bound port.
            port: 0,
            _temp: temp,
            home,
            data,
            state,
            phoenix_tmp,
            system_tmp,
        }
    }

    fn production_server(&self) -> Server {
        let mut command = Command::new(env!("CARGO_BIN_EXE_phoenix_ide"));
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("PHOENIX_DATA_DIR", &self.data)
            .env("PHOENIX_STATE_DIR", &self.state)
            .env("PHOENIX_TMP_DIR", &self.phoenix_tmp)
            .env("TMPDIR", &self.system_tmp)
            .env("PHOENIX_DB_PATH", &self.db)
            .env("PHOENIX_LOG_FILE", &self.logs)
            .env("PHOENIX_LOG_STDOUT", "true")
            .env("PHOENIX_TRACE_EXPORTER", "none")
            .env("PHOENIX_BIND_ADDR", "127.0.0.1")
            .env("PHOENIX_PORT", self.port.to_string())
            .env("PHOENIX_PASSWORD", TEST_PASSWORD)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Server::spawn(command)
    }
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

    fn wait_for(&mut self, marker: &str) {
        let deadline = Instant::now() + STARTUP_BOUND;
        while !self.seen.iter().any(|line| line.contains(marker)) {
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "Phoenix exited before {marker}: {}",
                self.seen.join("\n")
            );
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(left > Duration::ZERO, "timed out waiting for {marker}");
            match self
                .lines
                .recv_timeout(left.min(Duration::from_millis(100)))
            {
                Ok(line) => self.seen.push(line),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(error) => panic!("startup output ended before {marker}: {error}"),
            }
        }
    }

    fn stop(mut self) -> Vec<String> {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.seen.extend(self.lines.try_iter());
        std::mem::take(&mut self.seen)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn request_api(port: u16) -> String {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};

    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, HTTP_BOUND).unwrap();
    stream.set_read_timeout(Some(HTTP_BOUND)).unwrap();
    stream.set_write_timeout(Some(HTTP_BOUND)).unwrap();
    write!(
        stream,
        "GET /api/conversations HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_PASSWORD}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    String::from_utf8(response).unwrap()
}

fn listening_port(server: &Server) -> u16 {
    let line = server
        .seen
        .iter()
        .find(|line| line.contains(LISTENING))
        .expect("server listening log line");
    let event: serde_json::Value = serde_json::from_str(line).expect("JSON listening event");
    let address: std::net::SocketAddr = event["fields"]["addr"]
        .as_str()
        .expect("listening log contains bound address")
        .parse()
        .expect("valid listening address");
    assert!(address.ip().is_loopback());
    assert_ne!(address.port(), 0);
    address.port()
}

fn assert_below(path: &Path, parent: &Path) {
    assert!(
        path.starts_with(parent),
        "{} escaped {}",
        path.display(),
        parent.display()
    );
}

#[tokio::test]
async fn production_startup_continues_when_unreserved_composition_parent_exists() {
    let home = IsolatedHome::new();
    let refused_parent = home.home.join("owned-project-workspaces-v2");
    std::fs::create_dir(&refused_parent).unwrap();
    std::fs::write(refused_parent.join("unowned.txt"), "preserve").unwrap();

    let mut server = home.production_server();
    server.wait_for(BOOTSTRAP_WARNING);
    server.wait_for(LISTENING);
    let response = request_api(listening_port(&server));
    assert!(
        response.starts_with("HTTP/1.1 200"),
        "unexpected API response: {response}"
    );
    assert!(
        response.contains("application/json"),
        "API response was not JSON: {response}"
    );
    let lines = server.stop();
    let warning = lines
        .iter()
        .find(|line| line.contains(BOOTSTRAP_WARNING))
        .unwrap_or_else(|| {
            panic!(
                "startup did not log composition refusal: {}",
                lines.join("\n")
            )
        });
    assert!(
        warning.contains("existing paths are not adopted"),
        "{warning}"
    );
    assert_eq!(
        std::fs::read(refused_parent.join("unowned.txt")).unwrap(),
        b"preserve"
    );

    assert!(
        home.db.is_file(),
        "production database was not isolated at {}",
        home.db.display()
    );
    assert_below(&home.db, home._temp.path());
    assert_below(&home.data, home._temp.path());
    assert_below(&home.logs, home._temp.path());
    assert_below(&home.phoenix_tmp, home._temp.path());
    assert_below(&home.system_tmp, home._temp.path());
    assert!(home.logs.is_file(), "production log was not isolated");
    let marker = home.data.join("run-marker.json");
    assert_below(&marker, home._temp.path());
    assert!(
        marker.is_file(),
        "startup run marker was not isolated under data_dir"
    );

    let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}", home.db.display()))
        .await
        .unwrap();
    let reservation: (String, String, Option<String>) =
        sqlx::query_as("SELECT parent_path, state, device FROM project_composition_parent_binding")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reservation.0, refused_parent.to_string_lossy().into_owned());
    assert_eq!(reservation.1, "reserved");
    assert!(
        reservation.2.is_none(),
        "a refused parent must remain unbound"
    );
    pool.close().await;
}
