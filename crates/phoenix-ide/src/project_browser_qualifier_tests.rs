use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "child process for disposable Project qualification"]
async fn private_project_server() {
    assert_eq!(
        std::env::var("PHOENIX_TEST_PRIVATE_PROJECTS").as_deref(),
        Ok("1")
    );
    crate::run_server()
        .await
        .expect("private qualification server");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "disposable authenticated private Project browser qualifier"]
#[allow(clippy::too_many_lines)]
async fn actual_server_private_project_browser() {
    assert_eq!(
        std::env::var("PHOENIX_RUN_PRIVATE_PROJECT_QUALIFIER").as_deref(),
        Ok("1")
    );
    let path = std::env::var_os("PATH").expect("PATH");
    let browsers = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").expect("absolute browser cache");
    assert!(std::path::Path::new(&browsers).is_absolute());
    let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let git_root = temp.path().join("checkout");
    let shared_root = temp.path().join("shared");
    for dir in [&home, &git_root, &shared_root] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(git_root.join("tracked.txt"), "fixture\n").unwrap();
    for args in [
        &["init", "-q", "--initial-branch=main"][..],
        &["add", "tracked.txt"],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        assert!(phoenix_core::git::command()
            .current_dir(&git_root)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let password = uuid::Uuid::new_v4().to_string();
    let credential = home.join("qualification-password");
    let receipt = home.join("listener");
    let browser_receipt = home.join("browser-receipt");
    let database = home.join("qualification.db");
    std::fs::write(&credential, &password).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut server = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "project_browser_qualifier::private_project_server",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env_clear()
        .env("PATH", &path)
        .env("HOME", &home)
        .env("PHOENIX_DATA_DIR", home.join("data"))
        .env("PHOENIX_DB_PATH", &database)
        .env("PHOENIX_DEV", "1")
        .env("PHOENIX_BIND_ADDR", "127.0.0.1")
        .env("PHOENIX_PORT", "0")
        .env("PHOENIX_PASSWORD", &password)
        .env("PHOENIX_ENABLE_MOCK_MODEL", "1")
        .env("DEFAULT_MODEL", "mock")
        .env("PHOENIX_TEST_PRIVATE_PROJECTS", "1")
        .env("PHOENIX_TEST_LISTENER_RECEIPT", &receipt)
        .current_dir(&app)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let addr = phoenix_time::timer::timeout(Duration::from_secs(120), async {
        loop {
            if let Ok(value) = std::fs::read_to_string(&receipt) {
                break value;
            }
            assert!(
                server.try_wait().unwrap().is_none(),
                "server exited before binding"
            );
            // test-timing-allow: poll the child process listener receipt under a liveness bound.
            phoenix_time::timer::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("server bind timed out");
    let address: std::net::SocketAddr = addr.parse().expect("listener receipt");
    assert!(address.ip().is_loopback());
    let mut browser = tokio::process::Command::new("node")
        .arg(app.join("ui/scripts/qualify-private-project-browser.mjs"))
        .env_clear()
        .env("PATH", path)
        .env("HOME", &home)
        .env("PLAYWRIGHT_BROWSERS_PATH", browsers)
        .env("PROJECT_BROWSER_URL", format!("http://{address}"))
        .env("PROJECT_BROWSER_RECEIPT", &browser_receipt)
        .env("PROJECT_GIT_ROOT", &git_root)
        .env("PROJECT_SHARED_ROOT", &shared_root)
        .env("HISTORY_AUTH_HOME", &home)
        .env("HISTORY_AUTH_CREDENTIAL_FILE", &credential)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let status = phoenix_time::timer::timeout(Duration::from_secs(300), async {
        tokio::select! {
            result = server.wait() => panic!("qualification server stopped: {result:?}"),
            result = browser.wait() => result.expect("browser process"),
        }
    })
    .await
    .expect("browser qualification timed out");
    assert!(status.success(), "browser qualification failed: {status}");
    verify_persisted_workspace(&database, &browser_receipt, &git_root, &shared_root).await;
    println!("PRIVATE_PROJECT_BROWSER_AND_PERSISTENCE_ASSERTIONS_PASSED");
    server.kill().await.expect("stop qualification server");
}

#[allow(clippy::too_many_lines)]
async fn verify_persisted_workspace(
    database: &std::path::Path,
    receipt: &std::path::Path,
    git_root: &std::path::Path,
    shared_root: &std::path::Path,
) {
    use sqlx::{Connection, Row};
    let evidence: serde_json::Value =
        serde_json::from_slice(&std::fs::read(receipt).unwrap()).unwrap();
    let field = |key: &str| evidence[key].as_str().expect("missing browser identity");
    let mut db = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new()
            .filename(database)
            .read_only(true),
    )
    .await
    .expect("open isolated database read-only");
    let mut tx = db.begin().await.unwrap();
    let rows = sqlx::query("SELECT b.work_scope_id, s.cwd, w.owned_workspace_path, w.root_count, r.ordinal, r.kind, r.configured_location, r.exact_checkout_oid, pr.exposure_path, pr.managed_checkout_path FROM project_managed_scope_bindings b JOIN product_creation_projects p ON p.request_id=b.request_id JOIN product_creation_jobs j ON j.request_id=b.request_id AND j.product_conversation_id=b.product_conversation_id AND j.published_product_id=b.product_conversation_id JOIN conversations c ON c.id=j.published_conversation_id AND c.product_conversation_id=b.product_conversation_id AND c.work_scope_id=b.work_scope_id JOIN work_scopes s ON s.id=b.work_scope_id AND s.environment_kind='project_composition' JOIN project_workspace_plans w ON w.request_id=b.request_id AND w.project_id=p.project_id JOIN product_creation_project_roots r ON r.request_id=b.request_id JOIN project_workspace_plan_roots pr ON pr.request_id=r.request_id AND pr.ordinal=r.ordinal WHERE b.product_conversation_id=?1 AND b.request_id=?2 AND p.project_id=?3 AND p.git_policy='managed_worktree' AND j.status='published' ORDER BY r.ordinal")
        .bind(field("productConversationId")).bind(field("requestId")).bind(field("projectId"))
        .fetch_all(&mut *tx).await.expect("read persisted project");
    assert!(rows.len() == 2, "expected two persisted roots");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM project_managed_scope_bindings WHERE product_conversation_id=?1",
    )
    .bind(field("productConversationId"))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert!(count == 1, "expected one managed scope");
    let cwd: String = rows[0].get("cwd");
    let scope: String = rows[0].get("work_scope_id");
    let owners: i64 = sqlx::query_scalar("SELECT count(*) FROM product_conversation_work_scopes WHERE product_conversation_id=?1 AND work_scope_id=?2")
        .bind(field("productConversationId")).bind(&scope).fetch_one(&mut *tx).await.unwrap();
    let all_owners: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM product_conversation_work_scopes WHERE product_conversation_id=?1",
    )
    .bind(field("productConversationId"))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let root_ordinals: Vec<i64> = sqlx::query_scalar("SELECT ordinal FROM project_managed_scope_roots WHERE work_scope_id=?1 AND request_id=?2 ORDER BY ordinal")
        .bind(&scope).bind(field("requestId")).fetch_all(&mut *tx).await.unwrap();
    assert!(
        owners == 1 && all_owners == 1 && root_ordinals == [0],
        "managed scope ownership and root attachment"
    );

    assert!(
        cwd == field("cwd") && std::path::Path::new(&cwd).is_dir(),
        "workspace cwd"
    );
    let mut exposures = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let expected = if i == 0 { git_root } else { shared_root };
        let ui = if i == 0 {
            &evidence["git"]
        } else {
            &evidence["shared"]
        };
        let kind: String = row.get("kind");
        let configured: String = row.get("configured_location");
        let exposure: String = row.get("exposure_path");
        assert!(
            row.get::<i64, _>("ordinal") == i64::try_from(i).unwrap()
                && row.get::<i64, _>("root_count") == 2,
            "ordered roots"
        );
        assert!(
            row.get::<String, _>("work_scope_id") == scope
                && row.get::<String, _>("cwd") == cwd
                && row.get::<String, _>("owned_workspace_path") == cwd,
            "same scope and cwd"
        );
        assert!(
            kind == if i == 0 { "git_checkout" } else { "directory" },
            "root kind"
        );
        assert!(
            std::path::Path::new(&configured) == expected
                && ui["configured"].as_str() == Some(configured.as_str())
                && ui["exposed"].as_str() == Some(exposure.as_str()),
            "root identity and exposure"
        );
        let path = std::path::Path::new(&exposure);
        assert!(
            path.parent() == Some(std::path::Path::new(&cwd))
                && std::fs::symlink_metadata(path)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
            "direct symlink exposure"
        );
        let resolved = path.canonicalize().unwrap();
        if i == 0 {
            let managed: String = row.get("managed_checkout_path");
            assert!(
                resolved == std::path::Path::new(&managed).canonicalize().unwrap()
                    && resolved != git_root.canonicalize().unwrap(),
                "managed checkout distinct from source"
            );
            assert!(
                std::fs::read(resolved.join("tracked.txt")).unwrap() == b"fixture\n",
                "managed checkout contents"
            );
            let git = |dir: &std::path::Path, args: &[&str]| {
                let output = phoenix_core::git::command()
                    .current_dir(dir)
                    .args(args)
                    .output()
                    .expect("inspect fixture git");
                assert!(output.status.success(), "git inspection failed");
                String::from_utf8(output.stdout).unwrap().trim().to_owned()
            };
            let captured: String = row.get("exact_checkout_oid");
            assert!(
                git(&resolved, &["rev-parse", "HEAD"]) == captured,
                "captured checkout commit"
            );
            let common = git(
                &resolved,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            );
            let source_common = git(
                git_root,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            );
            assert!(
                std::path::Path::new(&common).canonicalize().unwrap()
                    == std::path::Path::new(&source_common).canonicalize().unwrap(),
                "managed checkout repository identity"
            );
            let list = git(git_root, &["worktree", "list", "--porcelain"]);
            assert!(
                list.lines()
                    .filter_map(|line| line.strip_prefix("worktree "))
                    .any(
                        |path| std::path::Path::new(path).canonicalize().ok().as_ref()
                            == Some(&resolved)
                    ),
                "registered managed worktree"
            );
        } else {
            assert!(
                resolved == shared_root.canonicalize().unwrap(),
                "shared exposure target"
            );
        }
        exposures.push(exposure);
    }
    assert!(exposures[0] != exposures[1], "distinct exposures");
    tx.commit().await.unwrap();
}
