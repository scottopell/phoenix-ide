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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "child process for disabled Project ingress qualification"]
async fn ordinary_project_disabled_server() {
    assert!(std::env::var_os("PHOENIX_TEST_PRIVATE_PROJECTS").is_none());
    crate::run_server()
        .await
        .expect("ordinary qualification server");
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
    let future_shared_root = temp.path().join("future-shared");
    for dir in [&home, &git_root, &shared_root, &future_shared_root] {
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
    let source_snapshot: Vec<_> = disabled_fixture_snapshot(&git_root)
        .into_iter()
        .filter(|(p, _, _)| {
            !p.starts_with(".git")
                && p != std::path::Path::new(".phoenix")
                && !p.starts_with(".phoenix/worktrees")
        })
        .collect();
    let shared_snapshot = disabled_fixture_snapshot(&shared_root);
    let future_snapshot = disabled_fixture_snapshot(&future_shared_root);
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
        .env("PHOENIX_TEST_CREATION_CLAIM_LIMIT_ONE", "1")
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
        .env("PATH", &path)
        .env("HOME", &home)
        .env("PLAYWRIGHT_BROWSERS_PATH", &browsers)
        .env("PROJECT_BROWSER_URL", format!("http://{address}"))
        .env("PROJECT_BROWSER_RECEIPT", &browser_receipt)
        .env(
            "PROJECT_BROWSER_RESTART_REQUEST",
            home.join("restart-request"),
        )
        .env("PROJECT_BROWSER_RESTART_READY", home.join("restart-ready"))
        .env("PROJECT_GIT_ROOT", &git_root)
        .env("PROJECT_SHARED_ROOT", &shared_root)
        .env("PROJECT_FUTURE_SHARED_ROOT", &future_shared_root)
        .env("HISTORY_AUTH_HOME", &home)
        .env("HISTORY_AUTH_CREDENTIAL_FILE", &credential)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let restart_request = home.join("restart-request");
    phoenix_time::timer::timeout(Duration::from_secs(180), async {
        loop {
            if restart_request.exists() {
                break;
            }
            assert!(server.try_wait().unwrap().is_none(), "first server exited");
            assert!(
                browser.try_wait().unwrap().is_none(),
                "browser exited before restart"
            );
            // test-timing-allow: wait for the browser's atomic restart request.
            phoenix_time::timer::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("restart request timed out");
    let pending: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&restart_request).unwrap()).unwrap();
    let request = pending["requestId"].as_str().unwrap();
    let product = pending["productConversationId"].as_str().unwrap();
    {
        use sqlx::{Connection, Row};
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&database)
            .read_only(true);
        let mut conn = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let row = sqlx::query("SELECT status, claim_worker_id, claim_token, published_product_id, published_conversation_id FROM product_creation_jobs WHERE request_id=?1 AND product_conversation_id=?2")
            .bind(request).bind(product).fetch_one(&mut conn).await.unwrap();
        assert_eq!(row.get::<String, _>("status"), "accepted");
        for column in [
            "claim_worker_id",
            "claim_token",
            "published_product_id",
            "published_conversation_id",
        ] {
            assert!(row.get::<Option<String>, _>(column).is_none());
        }
        let bindings: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_managed_scope_bindings WHERE request_id=?1",
        )
        .bind(request)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        let products: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM product_conversations WHERE id=?1")
                .bind(product)
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!((bindings, products), (0, 0));
        let captured: String = sqlx::query_scalar("SELECT configured_location FROM product_creation_project_roots WHERE request_id=?1 AND kind='directory'")
            .bind(request).fetch_one(&mut conn).await.unwrap();
        let saved: String = sqlx::query_scalar("SELECT r.location FROM named_project_roots r JOIN product_creation_projects p ON p.project_id=r.project_id WHERE p.request_id=?1 AND r.kind='directory'")
            .bind(request).fetch_one(&mut conn).await.unwrap();
        assert_eq!(std::path::Path::new(&captured), shared_root);
        assert_eq!(std::path::Path::new(&saved), future_shared_root);
    }
    server.kill().await.expect("stop first server");
    server.wait().await.expect("reap first server");
    std::fs::remove_file(&receipt).unwrap();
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
        .env("PHOENIX_PORT", address.port().to_string())
        .env("PHOENIX_PASSWORD", &password)
        .env("PHOENIX_ENABLE_MOCK_MODEL", "1")
        .env("DEFAULT_MODEL", "mock")
        .env("PHOENIX_TEST_PRIVATE_PROJECTS", "1")
        .env("PHOENIX_TEST_LISTENER_RECEIPT", &receipt)
        .current_dir(&app)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    phoenix_time::timer::timeout(Duration::from_secs(120), async {
        loop {
            if let Ok(value) = std::fs::read_to_string(&receipt) {
                assert_eq!(value.parse::<std::net::SocketAddr>().unwrap(), address);
                break;
            }
            assert!(
                server.try_wait().unwrap().is_none(),
                "replacement server exited"
            );
            // test-timing-allow: wait for the replacement listener receipt.
            phoenix_time::timer::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("replacement bind timed out");
    std::fs::write(home.join("restart-ready"), b"ready").unwrap();
    let status = phoenix_time::timer::timeout(Duration::from_secs(300), async {
        tokio::select! {
            result = server.wait() => panic!("replacement server stopped: {result:?}"),
            result = browser.wait() => result.expect("browser process"),
        }
    })
    .await
    .expect("browser qualification timed out");
    println!("PRIVATE_PROJECT_PENDING_SERVER_REPLACEMENT_PASSED");
    assert!(status.success(), "browser qualification failed: {status}");
    assert_eq!(
        disabled_fixture_snapshot(&git_root)
            .into_iter()
            .filter(|(p, _, _)| !p.starts_with(".git")
                && p != std::path::Path::new(".phoenix")
                && !p.starts_with(".phoenix/worktrees"))
            .collect::<Vec<_>>(),
        source_snapshot
    );
    assert_eq!(disabled_fixture_snapshot(&shared_root), shared_snapshot);
    assert_eq!(
        disabled_fixture_snapshot(&future_shared_root),
        future_snapshot
    );
    verify_persisted_workspace(
        &database,
        &browser_receipt,
        &git_root,
        &shared_root,
        &future_shared_root,
    )
    .await;
    println!("PRIVATE_PROJECT_BROWSER_AND_PERSISTENCE_ASSERTIONS_PASSED");
    server.kill().await.expect("stop qualification server");
    verify_disabled_ingress(&app, &temp, &git_root, &shared_root, &password).await;
    println!("PRIVATE_PROJECT_DISABLED_INGRESS_NO_EFFECTS_PASSED");
}

#[allow(clippy::too_many_lines)]
async fn verify_disabled_ingress(
    app: &std::path::Path,
    temp: &tempfile::TempDir,
    git_root: &std::path::Path,
    shared_root: &std::path::Path,
    password: &str,
) {
    use sqlx::{Connection, Row};
    let home = temp.path().join("ordinary-home");
    std::fs::create_dir(&home).unwrap();
    let database = home.join("ordinary.db");
    let receipt = home.join("listener");
    let mut server = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "project_browser_qualifier::ordinary_project_disabled_server",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &home)
        .env("PHOENIX_DATA_DIR", home.join("data"))
        .env("PHOENIX_DB_PATH", &database)
        .env("PHOENIX_DEV", "1")
        .env("PHOENIX_BIND_ADDR", "127.0.0.1")
        .env("PHOENIX_PORT", "0")
        .env("PHOENIX_PASSWORD", password)
        .env("PHOENIX_ENABLE_MOCK_MODEL", "1")
        .env("DEFAULT_MODEL", "mock")
        .env("PHOENIX_TEST_LISTENER_RECEIPT", &receipt)
        .current_dir(app)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let address = phoenix_time::timer::timeout(Duration::from_secs(120), async {
        loop {
            if let Ok(value) = std::fs::read_to_string(&receipt) {
                break value;
            }
            assert!(
                server.try_wait().unwrap().is_none(),
                "ordinary server exited"
            );
            // test-timing-allow: poll the child listener receipt under a liveness bound.
            phoenix_time::timer::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("ordinary server bind timed out");
    let address: std::net::SocketAddr = address.parse().unwrap();
    assert!(address.ip().is_loopback());
    let base = format!("http://{address}");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let auth: serde_json::Value = client
        .get(format!("{base}/api/auth/status"))
        .bearer_auth(password)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auth["auth_required"], true);
    assert_eq!(auth["authenticated"], true);
    let protected = client
        .get(format!("{base}/api/product-conversations"))
        .bearer_auth(password)
        .send()
        .await
        .unwrap();
    assert_eq!(protected.status(), reqwest::StatusCode::OK);
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&database)
        .read_only(true);
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let tables: Vec<String> = sqlx::query("SELECT name FROM sqlite_master WHERE type='table' AND (name LIKE 'project_%' OR name LIKE 'product_creation_%' OR name IN ('named_projects','product_conversations','conversations','work_scopes','product_conversation_work_scopes')) ORDER BY name")
        .fetch_all(&mut conn).await.unwrap().into_iter().map(|row| row.get(0)).collect();
    assert!(tables.iter().any(|table| table == "named_projects"));
    assert!(tables.iter().any(|table| table == "product_creation_jobs"));
    let before_counts = disabled_project_table_counts(&mut conn, &tables).await;
    let before_git = disabled_fixture_snapshot(git_root);
    let before_shared = disabled_fixture_snapshot(shared_root);
    let workspace = home.join("owned-project-workspaces-v2");
    let legacy_workspace = home.join("owned-project-workspaces");
    let before_workspace = disabled_fixture_snapshot(&workspace);
    let before_legacy = disabled_fixture_snapshot(&legacy_workspace);
    let request_id = uuid::Uuid::new_v4().to_string();
    let project_id = uuid::Uuid::new_v4().to_string();
    let blueprint = serde_json::json!({"name":"Disabled Project", "roots":[{"kind":"git_checkout","location":git_root},{"kind":"directory","location":shared_root}]});
    let member = serde_json::json!({"request_id":request_id,"objective":"Inspect the project","model":null,"effort":null,"llm_language":null});
    for (url, body) in [
        (format!("{base}/api/private-projects"), blueprint),
        (
            format!("{base}/api/private-projects/{project_id}/conversations"),
            member,
        ),
    ] {
        let response = client
            .post(url)
            .bearer_auth(password)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    }
    let response = client
        .post(format!("{base}/api/private-projects/{project_id}/archive"))
        .bearer_auth(password)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    let edit = serde_json::json!({"roots":[{"kind":"git_checkout","location":git_root},{"kind":"directory","location":shared_root}]});
    let response = client
        .put(format!(
            "{base}/api/private-projects/{project_id}/blueprint"
        ))
        .bearer_auth(password)
        .json(&edit)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    let ordinary = serde_json::json!({"request_id":request_id,"cwd":git_root,"objective":"Inspect the project","project_id":project_id});
    let response = client
        .post(format!("{base}/api/product-conversations/new"))
        .bearer_auth(password)
        .json(&ordinary)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        disabled_project_table_counts(&mut conn, &tables).await,
        before_counts
    );
    let matching: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM product_creation_jobs WHERE request_id = ?")
            .bind(&request_id)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(matching, 0);
    assert_eq!(disabled_fixture_snapshot(git_root), before_git);
    assert_eq!(disabled_fixture_snapshot(shared_root), before_shared);
    assert_eq!(disabled_fixture_snapshot(&workspace), before_workspace);
    assert_eq!(disabled_fixture_snapshot(&legacy_workspace), before_legacy);
    assert!(
        server.try_wait().unwrap().is_none(),
        "ordinary server exited during assertions"
    );
    server.kill().await.unwrap();
}

async fn disabled_project_table_counts(
    conn: &mut sqlx::SqliteConnection,
    tables: &[String],
) -> Vec<i64> {
    let mut counts = Vec::with_capacity(tables.len());
    for table in tables {
        assert!(table
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'));
        counts.push(
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table}"
            )))
            .fetch_one(&mut *conn)
            .await
            .unwrap(),
        );
    }
    counts
}

fn disabled_fixture_snapshot(root: &std::path::Path) -> Vec<(std::path::PathBuf, String, Vec<u8>)> {
    fn visit(
        root: &std::path::Path,
        relative: &std::path::Path,
        result: &mut Vec<(std::path::PathBuf, String, Vec<u8>)>,
    ) {
        let path = root.join(relative);
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        let content = if metadata.file_type().is_symlink() {
            std::fs::read_link(&path)
                .unwrap()
                .as_os_str()
                .as_encoded_bytes()
                .to_vec()
        } else if metadata.is_file() {
            std::fs::read(&path).unwrap()
        } else {
            Vec::new()
        };
        let kind = if metadata.file_type().is_symlink() {
            "symlink"
        } else if metadata.is_dir() {
            "directory"
        } else if metadata.is_file() {
            "file"
        } else {
            "other"
        };
        result.push((relative.to_path_buf(), kind.to_owned(), content));
        if metadata.is_dir() {
            let mut children: Vec<_> = std::fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            children.sort();
            for child in children {
                visit(root, &relative.join(child), result);
            }
        }
    }
    let mut result = Vec::new();
    if std::fs::symlink_metadata(root).is_ok() {
        visit(root, std::path::Path::new(""), &mut result);
    }
    result
}

#[allow(clippy::too_many_lines)]
async fn verify_persisted_workspace(
    database: &std::path::Path,
    receipt: &std::path::Path,
    git_root: &std::path::Path,
    shared_root: &std::path::Path,
    future_shared_root: &std::path::Path,
) {
    use sqlx::{Connection, Row};
    let evidence: serde_json::Value =
        serde_json::from_slice(&std::fs::read(receipt).unwrap()).unwrap();
    let project_id = evidence["projectId"].as_str().expect("project identity");
    let rejected_request = evidence["rejectedRequestId"]
        .as_str()
        .expect("rejected request id");
    let members = evidence["members"].as_array().expect("browser members");
    let tool_id = evidence["toolId"]
        .as_str()
        .expect("follow-up tool identity");
    assert_eq!(members.len(), 3);
    assert_ne!(members[0]["requestId"], members[1]["requestId"]);
    assert_ne!(
        members[0]["productConversationId"],
        members[1]["productConversationId"]
    );
    let mut db = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new()
            .filename(database)
            .read_only(true),
    )
    .await
    .expect("open isolated database read-only");
    let mut tx = db.begin().await.unwrap();
    let blueprint_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM named_projects WHERE id=?1")
            .bind(project_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let project_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM named_projects")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let member_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM project_managed_scope_bindings b JOIN product_creation_projects p ON p.request_id=b.request_id JOIN product_creation_jobs j ON j.request_id=b.request_id WHERE p.project_id=?1 AND j.status='published'")
        .bind(project_id).fetch_one(&mut *tx).await.unwrap();
    assert_eq!((blueprint_count, project_count, member_count), (1, 1, 3));
    let archived: i64 = sqlx::query_scalar("SELECT archived FROM named_projects WHERE id=?1")
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        archived, 1,
        "blueprint archived without removing membership"
    );
    let rejected_jobs: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM product_creation_jobs WHERE request_id=?1")
            .bind(rejected_request)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(rejected_jobs, 0, "archive-first request cannot be accepted");
    let job_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM product_creation_projects WHERE project_id=?1")
            .bind(project_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(job_count, 3, "exact project creation job count");
    let mut identities = Vec::new();
    for (member_index, evidence) in members.iter().enumerate() {
        let field = |key: &str| evidence[key].as_str().expect("missing browser identity");
        assert_eq!(
            evidence["membership"]["project_id"].as_str(),
            Some(project_id)
        );
        let lifecycle: String = sqlx::query_scalar(
            "SELECT ordinary_lifecycle FROM product_conversations WHERE id=?1 AND kind='ordinary'",
        )
        .bind(field("productConversationId"))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(
            lifecycle, "open",
            "archive must not change member lifecycle"
        );
        let rows = sqlx::query("SELECT b.work_scope_id, s.cwd, w.owned_workspace_path, w.root_count, r.ordinal, r.kind, r.configured_location, r.exact_checkout_oid, pr.exposure_path, pr.managed_checkout_path FROM project_managed_scope_bindings b JOIN product_creation_projects p ON p.request_id=b.request_id JOIN product_creation_jobs j ON j.request_id=b.request_id AND j.product_conversation_id=b.product_conversation_id AND j.published_product_id=b.product_conversation_id JOIN conversations c ON c.id=j.published_conversation_id AND c.product_conversation_id=b.product_conversation_id AND c.work_scope_id=b.work_scope_id JOIN work_scopes s ON s.id=b.work_scope_id AND s.environment_kind='project_composition' JOIN project_workspace_plans w ON w.request_id=b.request_id AND w.project_id=p.project_id JOIN product_creation_project_roots r ON r.request_id=b.request_id JOIN project_workspace_plan_roots pr ON pr.request_id=r.request_id AND pr.ordinal=r.ordinal WHERE b.product_conversation_id=?1 AND b.request_id=?2 AND p.project_id=?3 AND p.git_policy='managed_worktree' AND j.status='published' ORDER BY r.ordinal")
        .bind(field("productConversationId")).bind(field("requestId")).bind(project_id)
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
            Some(cwd.as_str()) == evidence["membership"]["cwd"].as_str()
                && std::path::Path::new(&cwd).is_dir(),
            "workspace cwd"
        );
        let authority = sqlx::query("SELECT plan_fingerprint, ownership_token FROM project_workspace_composition_authorities WHERE request_id=?1 AND product_conversation_id=?2 AND workspace_path=?3")
            .bind(field("requestId"))
            .bind(field("productConversationId"))
            .bind(&cwd)
            .fetch_one(&mut *tx)
            .await
            .expect("persisted composition authority");
        let marker = std::path::Path::new(&cwd).join(".phoenix-owner");
        assert!(std::fs::symlink_metadata(&marker)
            .unwrap()
            .file_type()
            .is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&marker).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            std::fs::read_to_string(marker).unwrap(),
            format!(
                "{}\n{}\n{}\n{}\n",
                field("requestId"),
                field("productConversationId"),
                authority.get::<String, _>("plan_fingerprint"),
                authority.get::<String, _>("ownership_token")
            ),
            "composition owner marker matches persisted authority"
        );
        let mut exposures = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let expected = if i == 0 {
                git_root
            } else if member_index < 2 {
                shared_root
            } else {
                future_shared_root
            };
            let ui = &evidence["membership"]["roots"][i];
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
                    && ui["location"].as_str() == Some(configured.as_str())
                    && ui["exposure_path"].as_str() == Some(exposure.as_str()),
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
            } else {
                assert!(
                    resolved == expected.canonicalize().unwrap(),
                    "shared exposure target"
                );
            }
            exposures.push(exposure);
        }
        assert!(exposures[0] != exposures[1], "distinct exposures");
        identities.push((
            scope,
            cwd,
            std::path::Path::new(&exposures[0]).canonicalize().unwrap(),
        ));
    }
    for identity in &identities {
        let entries: std::collections::BTreeSet<_> = std::fs::read_dir(&identity.1)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            entries,
            std::collections::BTreeSet::from([
                ".phoenix-owner".into(),
                "root-0".into(),
                "root-1".into(),
            ]),
            "composition contains only its owner marker and two exposures"
        );
    }
    let infrastructure: std::collections::BTreeSet<_> =
        std::fs::read_dir(git_root.join(".phoenix/worktrees"))
            .unwrap()
            .map(|entry| entry.unwrap().path().canonicalize().unwrap())
            .collect();
    let managed: std::collections::BTreeSet<_> = identities
        .iter()
        .map(|identity| identity.2.clone())
        .collect();
    assert_eq!(
        infrastructure, managed,
        "only registered managed checkouts occupy source infrastructure"
    );
    for i in 0..identities.len() {
        for j in i + 1..identities.len() {
            assert_ne!(members[i]["requestId"], members[j]["requestId"]);
            assert_ne!(
                members[i]["productConversationId"],
                members[j]["productConversationId"]
            );
            assert_ne!(identities[i].0, identities[j].0);
            assert_ne!(identities[i].1, identities[j].1);
            assert_ne!(identities[i].2, identities[j].2);
        }
    }
    assert_eq!(
        std::fs::read(identities[0].2.join("project-archive-follow-up.txt")).unwrap(),
        b"archived project follow-up\n"
    );
    for (index, identity) in identities.iter().enumerate() {
        let output = phoenix_core::git::command()
            .current_dir(&identity.2)
            .args(["status", "--porcelain", "--untracked-files=all"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let expected = if index == 0 {
            "?? project-archive-follow-up.txt\n"
        } else {
            ""
        };
        assert_eq!(
            std::str::from_utf8(&output.stdout).unwrap(),
            expected,
            "only A checkout changes"
        );
    }
    let conversation: String = sqlx::query_scalar(
        "SELECT published_conversation_id FROM product_creation_jobs WHERE published_product_id=?1",
    )
    .bind(members[0]["productConversationId"].as_str().unwrap())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let stored: Vec<(String, String)> = sqlx::query_as(
        "SELECT message_type, content FROM messages WHERE conversation_id=?1 ORDER BY sequence_id",
    )
    .bind(&conversation)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    let mut calls = 0;
    let mut results = 0;
    for (kind, content) in stored {
        let value: serde_json::Value = serde_json::from_str(&content).unwrap();
        if kind == "agent" {
            if let Some(blocks) = value.as_array() {
                for block in blocks {
                    if block["type"] == "tool_use" && block["id"] == tool_id {
                        assert_eq!(block["name"], "patch");
                        assert_eq!(
                            block["input"]["path"],
                            "root-0/project-archive-follow-up.txt"
                        );
                        assert_eq!(
                            block["input"]["patches"][0]["newText"],
                            "archived project follow-up\n"
                        );
                        calls += 1;
                    }
                }
            }
        } else if kind == "tool" && value["tool_use_id"] == tool_id {
            assert_eq!(value["is_error"], false);
            results += 1;
        }
    }
    assert_eq!(
        (calls, results),
        (1, 1),
        "persisted tool invocation and successful result"
    );
    let output = phoenix_core::git::command()
        .current_dir(git_root)
        .args(["worktree", "list", "--porcelain", "-z"])
        .output()
        .expect("inspect fixture worktree inventory");
    assert!(output.status.success(), "git inventory failed");
    let listing = std::str::from_utf8(&output.stdout).unwrap();
    let actual: std::collections::BTreeSet<_> = listing
        .split('\0')
        .filter_map(|field| field.strip_prefix("worktree "))
        .map(|path| std::path::Path::new(path).canonicalize().unwrap())
        .collect();
    let expected = std::collections::BTreeSet::from([
        git_root.canonicalize().unwrap(),
        identities[0].2.clone(),
        identities[1].2.clone(),
        identities[2].2.clone(),
    ]);
    assert!(
        actual == expected && actual.len() == 4,
        "exact worktree inventory"
    );
    tx.commit().await.unwrap();
}
