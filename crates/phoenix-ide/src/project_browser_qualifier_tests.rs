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
        &["init", "-q"][..],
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
        assert!(std::process::Command::new("git")
            .current_dir(&git_root)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let password = uuid::Uuid::new_v4().to_string();
    let credential = home.join("qualification-password");
    let receipt = home.join("listener");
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
    let addr = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if let Ok(value) = std::fs::read_to_string(&receipt) {
                break value;
            }
            assert!(
                server.try_wait().unwrap().is_none(),
                "server exited before binding"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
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
        .env("PROJECT_GIT_ROOT", &git_root)
        .env("PROJECT_SHARED_ROOT", &shared_root)
        .env("HISTORY_AUTH_HOME", &home)
        .env("HISTORY_AUTH_CREDENTIAL_FILE", &credential)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let status = tokio::time::timeout(Duration::from_secs(300), async {
        tokio::select! {
            result = server.wait() => panic!("qualification server stopped: {result:?}"),
            result = browser.wait() => result.expect("browser process"),
        }
    })
    .await
    .expect("browser qualification timed out");
    assert!(status.success(), "browser qualification failed: {status}");
    server.kill().await.expect("stop qualification server");
}
