use phoenix_time::timer::{sleep, timeout};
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
    temp: tempfile::TempDir,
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
            temp,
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

    fn assert_running_for_job(&mut self, request_id: &str) {
        if let Some(status) = self.child.try_wait().unwrap() {
            self.seen.extend(self.lines.try_iter());
            panic!(
                "Phoenix exited while waiting for job {request_id} (status {status}): {}",
                self.seen.join("\n")
            );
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

fn run_fixture_git(home: &IsolatedHome, cwd: &Path, args: &[&str]) {
    let mut command = phoenix_core::git::command();
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.templateDir=/dev/null",
        ])
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home.home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn isolated Git fixture command");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait().expect("poll isolated Git fixture command") {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let output = child
                    .wait_with_output()
                    .expect("collect timed-out Git output");
                panic!(
                    "Git fixture command timed out: {args:?}; stderr: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            // test-timing-allow: bound polling of an external Git child without a completion channel
            None => phoenix_time::sleep_blocking(Duration::from_millis(20)),
        }
    }
    let output = child
        .wait_with_output()
        .expect("collect isolated Git output");
    assert!(
        output.status.success(),
        "Git fixture command {args:?} failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn seed_project_jobs(home: &IsolatedHome) {
    use phoenix_db::{
        Database, ProductCreationIntent, ProductCreationOrigin, ProductCreationWorkspace,
        ProjectBlueprintRoot, ProjectCreationCapture, ProjectRootKind,
    };

    let db = Database::open_migrated_for_test(home.db.to_str().unwrap())
        .await
        .unwrap();
    let single_root = home.temp.path().join("single-root");
    let mixed_managed = home.temp.path().join("mixed-managed");
    let mixed_shared = home.temp.path().join("mixed-shared");
    std::fs::create_dir_all(&single_root).unwrap();
    std::fs::create_dir_all(&mixed_managed).unwrap();
    std::fs::create_dir_all(&mixed_shared).unwrap();
    std::fs::write(
        mixed_shared.join("shared-sentinel.txt"),
        "preserve shared root\n",
    )
    .unwrap();
    run_fixture_git(
        home,
        &mixed_managed,
        &["init", "--quiet", "--initial-branch=main"],
    );
    run_fixture_git(
        home,
        &mixed_managed,
        &["config", "user.name", "Phoenix test"],
    );
    run_fixture_git(
        home,
        &mixed_managed,
        &["config", "user.email", "test@example.invalid"],
    );
    std::fs::write(mixed_managed.join("README"), "fixture\n").unwrap();
    run_fixture_git(home, &mixed_managed, &["add", "README"]);
    run_fixture_git(
        home,
        &mixed_managed,
        &["commit", "--quiet", "-m", "fixture"],
    );

    let roots = [
        vec![ProjectBlueprintRoot {
            kind: ProjectRootKind::Directory,
            location: single_root.to_str().unwrap().to_owned(),
        }],
        vec![
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: mixed_managed.to_str().unwrap().to_owned(),
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: mixed_shared.to_str().unwrap().to_owned(),
            },
        ],
    ];
    let projects = [
        ("startup-single", "startup-single-request"),
        ("startup-mixed", "startup-mixed-request"),
    ];
    for ((project_id, request_id), project_roots) in projects.into_iter().zip(roots) {
        db.put_project_blueprint(project_id, "Startup fixture", &project_roots)
            .await
            .unwrap();
        let capture = phoenix_db::project_root_capture::RootCapture::new(
            &project_roots
                .iter()
                .map(|root| std::path::PathBuf::from(&root.location))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let accepted =
            ProjectCreationCapture::from_validated_roots(project_id.into(), &capture).unwrap();
        db.accept_project_product_creation(request_id, &accepted, |_| {
            Ok(ProductCreationIntent {
                access_plan: None,
                origin: ProductCreationOrigin::UserApi,
                cwd: home.temp.path().to_string_lossy().into_owned(),
                objective: "Inspect the accepted project roots".into(),
                model: Some("gpt-5".into()),
                effort: None,
                workspace: ProductCreationWorkspace::default(),
                llm_language: phoenix_core::llm_language::LlmLanguage::PhoenixNative,
                images: vec![],
            })
        })
        .await
        .unwrap();
    }
}

async fn seed_legacy_shared_project(home: &IsolatedHome) {
    use phoenix_db::{
        Database, ProductCreationIntent, ProductCreationOrigin, ProductCreationWorkspace,
        ProjectBlueprintRoot, ProjectCreationCapture, ProjectRootKind,
    };

    let db = Database::open_migrated_for_test(home.db.to_str().unwrap())
        .await
        .unwrap();
    let roots = ["legacy-left", "legacy-right"].map(|name| {
        let path = home.temp.path().join(name);
        std::fs::create_dir(&path).unwrap();
        ProjectBlueprintRoot {
            kind: ProjectRootKind::Directory,
            location: path.to_string_lossy().into_owned(),
        }
    });
    db.put_project_blueprint("startup-legacy", "Legacy shared fixture", &roots)
        .await
        .unwrap();
    let capture = phoenix_db::project_root_capture::RootCapture::new(
        &roots
            .iter()
            .map(|root| std::path::PathBuf::from(&root.location))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let accepted =
        ProjectCreationCapture::from_validated_roots("startup-legacy".into(), &capture).unwrap();
    db.accept_project_product_creation("startup-legacy-request", &accepted, |_| {
        Ok(ProductCreationIntent {
            access_plan: None,
            origin: ProductCreationOrigin::UserApi,
            cwd: home.temp.path().to_string_lossy().into_owned(),
            objective: "Inspect the accepted shared project roots".into(),
            model: Some("gpt-5".into()),
            effort: None,
            workspace: ProductCreationWorkspace::default(),
            llm_language: phoenix_core::llm_language::LlmLanguage::PhoenixNative,
            images: vec![],
        })
    })
    .await
    .unwrap();
    db.pool().close().await;
}

async fn seed_legacy_composition_authority(home: &IsolatedHome) {
    use phoenix_db::Database;

    let db = Database::open_migrated_for_test(home.db.to_str().unwrap())
        .await
        .unwrap();
    let seeded = db
        .claim_product_creation(
            "startup-legacy-request",
            "legacy-plan-seeder",
            "legacy-plan-seeder-token",
            phoenix_time::utc_now(),
            chrono::Duration::seconds(60),
        )
        .await
        .unwrap()
        .expect("accepted shared-root request can be claimed for validated fixture setup");
    let workspace = db
        .claimed_project_workspace(&seeded.job.request_id, &seeded.claim)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(workspace.roots.len(), 2);
    assert!(workspace
        .roots
        .iter()
        .all(|root| matches!(root, phoenix_db::ProjectRootIntent::SharedDirectory { .. })));
    let legacy_parent = home.home.join("owned-project-workspaces");
    std::fs::create_dir(&legacy_parent).unwrap();
    let composed_path =
        legacy_parent.join(format!("{}-workspace", seeded.job.product_conversation_id));
    let plan = db
        .load_or_create_project_workspace_plan(
            &seeded.job.request_id,
            &seeded.claim,
            |capture, reserved| {
                assert_eq!(capture, &workspace);
                assert!(reserved.iter().all(Option::is_none));
                assert!(capture.roots.iter().all(|root| matches!(
                    root,
                    phoenix_db::ProjectRootIntent::SharedDirectory { .. }
                )));
                Ok(phoenix_db::ProposedProjectWorkspacePaths {
                    composed_workspace_path: Some(composed_path.to_string_lossy().into_owned()),
                    roots: capture
                        .roots
                        .iter()
                        .enumerate()
                        .map(|(ordinal, _root)| {
                            Ok(phoenix_db::ProposedProjectRootPaths {
                                ordinal: i64::try_from(ordinal).expect("root ordinal fits in i64"),
                                exposure_path: Some(
                                    composed_path
                                        .join(format!("root-{ordinal}"))
                                        .to_string_lossy()
                                        .into_owned(),
                                ),
                                managed_checkout_path: None,
                            })
                        })
                        .collect::<Result<Vec<_>, phoenix_db::DbError>>()?,
                })
            },
        )
        .await
        .unwrap();
    let parent_identity =
        phoenix_db::project_root_capture::DirectoryIdentity::observe(&legacy_parent).unwrap();
    db.establish_project_composition_authority(
        &seeded.job.request_id,
        &seeded.job.product_conversation_id,
        &seeded.claim,
        &plan,
        "startup-legacy-composition-authority",
        &parent_identity,
    )
    .await
    .unwrap();
    db.pool().close().await;
    timeout(Duration::from_secs(75), async {
        while phoenix_time::utc_now() <= seeded.claim.lease_until {
            // test-timing-allow: observe the persisted claim expiry before startup takeover
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("seeder claim lease did not expire within its bounded wait");
}

async fn wait_for_job(
    home: &IsolatedHome,
    server: &mut Server,
    request_id: &str,
    expected_error: &str,
) -> (String, String) {
    let overall_bound = Duration::from_secs(90);
    timeout(overall_bound, async {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .acquire_timeout(Duration::from_secs(3))
            .connect(&format!("sqlite://{}", home.db.display()))
            .await
            .unwrap_or_else(|error| panic!("connect to observe job {request_id}: {error}"));
        let deadline = Instant::now() + overall_bound;
        loop {
            server.assert_running_for_job(request_id);
            let row: Option<(String, Option<String>)> = timeout(
                Duration::from_secs(3),
                sqlx::query_as(
                    "SELECT status, last_error FROM product_creation_jobs WHERE request_id = ?1",
                )
                .bind(request_id)
                .fetch_optional(&pool),
            )
            .await
            .unwrap_or_else(|_| panic!("timed out querying durable outcome for {request_id}"))
            .unwrap_or_else(|error| panic!("query durable outcome for {request_id}: {error}"));
            if let Some((status, error)) = row {
                if matches!(
                    status.as_str(),
                    "failed"
                        | "cleanup_ambiguous"
                        | "cancelled"
                        | "deletion_pending"
                        | "delivery_pending"
                        | "delivery_failed"
                        | "published"
                ) {
                    let error = error.unwrap_or_else(|| "<no durable error>".into());
                    assert!(
                        status == "cleanup_ambiguous" && error.contains(expected_error),
                        "job {request_id} reached unexpected terminal outcome: status={status}, error={error:?}; expected failure containing {expected_error:?}"
                    );
                    pool.close().await;
                    return (status, error);
                }
            }
            assert!(
                Instant::now() < deadline,
                "job {request_id} did not reach terminal failure containing {expected_error}"
            );
            // test-timing-allow: poll durable state written by the external server process
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("overall timeout waiting for durable job outcome: {request_id}"))
}

#[allow(
    clippy::too_many_lines,
    reason = "exercise the complete persisted startup journey"
)]
#[tokio::test]
async fn production_startup_drains_persisted_project_jobs_without_v2_parent() {
    let home = IsolatedHome::new();
    let refused_parent = home.home.join("owned-project-workspaces-v2");
    std::fs::create_dir(&refused_parent).unwrap();
    std::fs::write(refused_parent.join("unowned.txt"), "preserve").unwrap();
    seed_project_jobs(&home).await;

    let mut server = home.production_server();
    server.wait_for(BOOTSTRAP_WARNING);
    server.wait_for(LISTENING);
    let (single_status, single_error) = wait_for_job(
        &home,
        &mut server,
        "startup-single-request",
        "publication is blocked",
    )
    .await;
    assert_eq!(single_status, "cleanup_ambiguous");
    assert!(
        single_error.contains("publication is blocked"),
        "{single_error}"
    );
    let (mixed_status, mixed_error) = wait_for_job(
        &home,
        &mut server,
        "startup-mixed-request",
        "composition parent reservation is incomplete; refusing adoption",
    )
    .await;
    assert_eq!(mixed_status, "cleanup_ambiguous");
    assert!(
        mixed_error.contains("composition parent reservation is incomplete; refusing adoption"),
        "{mixed_error}"
    );
    assert!(refused_parent.join("unowned.txt").is_file());
    let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}", home.db.display()))
        .await
        .unwrap();
    let managed_roots: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM product_creation_resource_reservations WHERE request_id = 'startup-mixed-request'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        managed_roots, 0,
        "mixed-root refusal must precede managed-root reservation"
    );
    let single_plan_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM project_workspace_plans WHERE request_id = 'startup-single-request'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        single_plan_count, 1,
        "single-root job must persist workspace realization"
    );
    let mixed_roots: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT ordinal, kind, resolved_path FROM product_creation_project_roots WHERE request_id = 'startup-mixed-request' ORDER BY ordinal",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        mixed_roots,
        vec![
            (
                0,
                String::from("git_checkout"),
                std::fs::canonicalize(home.temp.path().join("mixed-managed"))
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            ),
            (
                1,
                String::from("directory"),
                std::fs::canonicalize(home.temp.path().join("mixed-shared"))
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            ),
        ],
        "restart must retain the accepted mixed-root order and resolved paths"
    );
    assert_eq!(
        std::fs::read(home.temp.path().join("mixed-managed/README")).unwrap(),
        b"fixture\n",
        "a refused mixed-root recovery must preserve the managed fixture file"
    );
    assert_eq!(
        std::fs::read(home.temp.path().join("mixed-shared/shared-sentinel.txt")).unwrap(),
        b"preserve shared root\n",
        "a refused mixed-root recovery must preserve the shared sentinel"
    );
    let published: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM product_creation_jobs WHERE request_id IN ('startup-single-request', 'startup-mixed-request') AND (published_product_id IS NOT NULL OR published_conversation_id IS NOT NULL)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        published, 0,
        "startup exercise must not publish either project"
    );
    let planned_checkout: Option<String> = sqlx::query_scalar(
        "SELECT managed_checkout_path FROM project_workspace_plan_roots WHERE request_id = 'startup-mixed-request' AND managed_checkout_path IS NOT NULL",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    let planned_checkout =
        planned_checkout.expect("mixed-root plan records managed checkout target");
    assert!(
        !Path::new(&planned_checkout).exists(),
        "managed checkout was materialized: {planned_checkout}"
    );
    pool.close().await;
    let _ = server.stop();
}

async fn assert_legacy_link_receipts(
    pool: &sqlx::SqlitePool,
    home: &IsolatedHome,
    legacy_workspace: &str,
) {
    let receipts: Vec<(i64, String, String, String, String, String)> = sqlx::query_as(
        "SELECT ordinal, entry_path, target_path, link_device, link_file, link_birth FROM project_workspace_composition_link_receipts WHERE request_id = 'startup-legacy-request' ORDER BY ordinal",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(receipts.len(), 2);
    for (ordinal, (stored_ordinal, entry, target, link_device, link_file, link_birth)) in
        receipts.iter().enumerate()
    {
        use std::os::unix::fs::MetadataExt;

        let expected_entry = format!("root-{ordinal}");
        let expected_target = std::fs::canonicalize(
            home.temp
                .path()
                .join(["legacy-left", "legacy-right"][ordinal]),
        )
        .unwrap();
        let root_link = Path::new(legacy_workspace).join(&expected_entry);
        let metadata = std::fs::symlink_metadata(&root_link).unwrap();
        assert!(metadata.file_type().is_symlink());
        assert_eq!(*stored_ordinal, i64::try_from(ordinal).unwrap());
        assert_eq!(*entry, expected_entry);
        assert_eq!(Path::new(target), expected_target);
        assert_eq!(std::fs::read_link(&root_link).unwrap(), expected_target);
        #[cfg(target_os = "linux")]
        let device = format!(
            "{}:{}",
            libc::major(metadata.dev()),
            libc::minor(metadata.dev())
        );
        #[cfg(not(target_os = "linux"))]
        let device = metadata.dev().to_string();
        assert_eq!(*link_device, device);
        assert_eq!(*link_file, metadata.ino().to_string());
        let birth = metadata
            .created()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        assert_eq!(
            *link_birth,
            format!("{}:{:09}", birth.as_secs(), birth.subsec_nanos())
        );
    }
}

#[tokio::test]
async fn production_startup_replays_persisted_legacy_composition_authority() {
    let home = IsolatedHome::new();
    let refused_parent = home.home.join("owned-project-workspaces-v2");
    std::fs::create_dir(&refused_parent).unwrap();
    std::fs::write(refused_parent.join("unowned.txt"), "preserve").unwrap();
    seed_project_jobs(&home).await;
    seed_legacy_shared_project(&home).await;
    seed_legacy_composition_authority(&home).await;

    let mut server = home.production_server();
    server.wait_for(BOOTSTRAP_WARNING);
    server.wait_for(LISTENING);
    let (_, single_error) = wait_for_job(
        &home,
        &mut server,
        "startup-single-request",
        "publication is blocked",
    )
    .await;
    assert!(
        single_error.contains("publication is blocked"),
        "{single_error}"
    );
    let (mixed_status, mixed_error) = wait_for_job(
        &home,
        &mut server,
        "startup-legacy-request",
        "publication is blocked",
    )
    .await;
    assert_eq!(mixed_status, "cleanup_ambiguous");
    assert!(
        mixed_error.contains("publication is blocked"),
        "{mixed_error}"
    );

    let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}", home.db.display()))
        .await
        .unwrap();
    let legacy_workspace: String = sqlx::query_scalar(
        "SELECT workspace_path FROM project_workspace_composition_authorities WHERE request_id = 'startup-legacy-request'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        Path::new(&legacy_workspace).parent(),
        Some(home.home.join("owned-project-workspaces").as_path()),
        "startup must route the accepted project through its persisted legacy parent"
    );
    assert!(
        Path::new(&legacy_workspace).is_dir(),
        "startup worker must install/replay the legacy composed workspace"
    );
    assert_legacy_link_receipts(&pool, &home, &legacy_workspace).await;
    assert_eq!(
        std::fs::read(refused_parent.join("unowned.txt")).unwrap(),
        b"preserve",
        "refused v2 bootstrap must leave its unowned sentinel untouched"
    );
    let legacy_reservations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM product_creation_resource_reservations WHERE request_id = 'startup-legacy-request'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        legacy_reservations, 0,
        "shared legacy roots must be ready without managed-resource reservations"
    );
    let published: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM product_creation_jobs WHERE request_id IN ('startup-single-request', 'startup-legacy-request') AND (published_product_id IS NOT NULL OR published_conversation_id IS NOT NULL)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        published, 0,
        "startup exercise must not publish either project"
    );
    pool.close().await;
    let _ = server.stop();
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
    assert_below(&home.db, home.temp.path());
    assert_below(&home.data, home.temp.path());
    assert_below(&home.logs, home.temp.path());
    assert_below(&home.phoenix_tmp, home.temp.path());
    assert_below(&home.system_tmp, home.temp.path());
    assert!(home.logs.is_file(), "production log was not isolated");
    let marker = home.data.join("run-marker.json");
    assert_below(&marker, home.temp.path());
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
