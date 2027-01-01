use super::{project_fixture_router, EditTasks, ManagedJourneyLlm};
use std::os::unix::fs::DirBuilderExt;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn paused_project_settlement_real_browser() {
    if std::env::var_os("PHOENIX_MANAGED_PROJECT_BROWSER_QUALIFY").is_none() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        let developer = root.join("Developer");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&developer)
            .unwrap();
        std::fs::set_permissions(&developer, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            std::fs::metadata(&developer).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    let source = root.join("settlement-source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("original"), "original content").unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "original"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "initial",
        ],
    ] {
        assert!(phoenix_core::git::test_command(&[])
            .args(args)
            .current_dir(&source)
            .status()
            .unwrap()
            .success());
    }
    let parent = root.join("composition-parent");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&parent)
        .unwrap();
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let db =
        phoenix_db::Database::open_migrated_for_test(root.join("settlement.db").to_str().unwrap())
            .await
            .unwrap();
    #[cfg(target_os = "linux")]
    let db = db.with_qualification_composition_parent(&parent).unwrap();
    #[cfg(target_os = "macos")]
    let db = db.with_disposable_mac_managed_project_home(&root).unwrap();
    let mut state = super::super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db,
        Arc::new(ManagedJourneyLlm::default()),
    );
    crate::api::federation::gate::enable_test_federation(&mut state);
    state.runtime.start_creation_worker().await.unwrap();
    state.runtime.start_direct_turn_worker().await.unwrap();
    let app = project_fixture_router(&state, workspace, EditTasks::default(), parent);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let child = tokio::process::Command::new("node")
        .arg(workspace.join("ui/scripts/paused-project-settlement-proof.mjs"))
        .current_dir(workspace.join("ui"))
        .env("PHOENIX_PROJECT_BASE_URL", format!("http://{address}"))
        .env(
            "PHOENIX_PROJECT_PASSWORD",
            crate::api::federation::gate::TEST_OWNER_PASSWORD,
        )
        .env("PHOENIX_PROJECT_GIT_ROOT", &source)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let output = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(600),
        child.wait_with_output(),
    )
    .await
    .expect("browser proof timed out")
    .unwrap();
    state.runtime.external_effect_shutdown().cancel();
    server.abort();
    assert!(
        output.status.success(),
        "browser proof failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("paused-settlement-successor"),
        "missing browser proof marker: {stdout}"
    );
    assert!(
        stdout.contains("paused-retry-winner")
            && stdout.contains("ordinary_draft_after_winner\":true"),
        "missing retry winner and ordinary draft proof: {stdout}"
    );
    assert!(
        stdout.contains("accepted_first"),
        "missing accepted-first proof: {stdout}"
    );
    let receipts: Vec<serde_json::Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    for (phase, fields) in [
        (
            "competing-ui-selection-race",
            &[
                "competing_ui_selections",
                "one_successor_post",
                "unrelated_draft",
                "publication",
                "loser_reload_ordinary_draft",
            ][..],
        ),
        (
            "delayed-original-post-race",
            &[
                "held_before_receipt",
                "settlement_before_release",
                "delayed_post_rejected",
                "no_original_creation",
            ][..],
        ),
    ] {
        let receipt = receipts
            .iter()
            .find(|value| value["phase"] == phase)
            .unwrap_or_else(|| panic!("missing {phase} receipt: {stdout}"));
        for field in fields {
            assert_eq!(
                receipt[*field], true,
                "missing {field} in {phase}: {stdout}"
            );
        }
    }
    for workspace in ["managed_worktree", "use_this_checkout"] {
        for (phase, mutation, fields) in [
            (
                "paused-retry-winner",
                None,
                &[
                    "exact_retry",
                    "publication",
                    "ordinary_draft_after_winner",
                    "saved_submission_read_only",
                    "desktop_composer_unavailable",
                    "mobile_composer_unavailable",
                ][..],
            ),
            (
                "paused-settlement-successor",
                None,
                &[
                    "settlement_replay",
                    "lost_response_winner",
                    "publication",
                    "settlement_storage_failure",
                ][..],
            ),
            (
                "restored-symlink-collision",
                None,
                &[
                    "exact_retry",
                    "no_job",
                    "explicit_reselection",
                    "objective_preserved",
                    "late_original_fenced",
                    "successor_published",
                ][..],
            ),
            (
                "repeated-pause-reload",
                None,
                &["latest_only", "ordinary_draft", "no_auto_resend"][..],
            ),
            (
                "changed-recipe",
                Some("edited"),
                &["exact_retry", "explicit_reselection", "objective_preserved"][..],
            ),
            (
                "changed-recipe",
                Some("archived"),
                &["exact_retry", "explicit_reselection", "objective_preserved"][..],
            ),
            (
                "ambiguous-project-selection",
                None,
                &["no_auto_choice", "no_auto_send", "explicit_choice"][..],
            ),
        ] {
            let receipt = receipts
                .iter()
                .find(|value| {
                    value["phase"] == phase
                        && value["workspace"] == workspace
                        && mutation.is_none_or(|expected| value["mutation"] == expected)
                })
                .unwrap_or_else(|| {
                    panic!("missing {phase}/{mutation:?}/{workspace} receipt: {stdout}")
                });
            for field in fields {
                assert_eq!(
                    receipt[*field], true,
                    "missing {field} in {phase}/{workspace}: {stdout}"
                );
            }
        }
    }
    assert!(
        stdout.contains("ordinary_draft"),
        "missing ordinary-draft proof: {stdout}"
    );
    assert!(
        stdout.contains("settlement_replay"),
        "missing settlement replay proof: {stdout}"
    );
    assert!(
        stdout.contains("settlement_storage_failure\":true"),
        "missing settlement storage failure proof: {stdout}"
    );
    assert!(
        stdout.contains("use_this_checkout"),
        "missing direct checkout proof: {stdout}"
    );
    println!("{stdout}");
}
