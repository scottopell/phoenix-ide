use super::*;
use crate::oauth::OAuthStore;
use crate::{
    gmail_desktop_mode,
    oauth::{GmailDesktopBinding, McpOAuthRefreshTarget, OAuthTokenRecord, OAuthTokenWrite},
    GmailDesktopMode, McpClientManager, McpServerConfig,
};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

const CONFIG_TEXT: &str = r#"version = 1

[mcp_servers.gmail]
type = "http"
url = "https://gmailmcp.googleapis.com/mcp/v1"

[mcp_servers.gmail.oauth]
clientId = "desktop-client"
callbackUrl = "http://127.0.0.1:43123/oauth/callback"
scopes = "https://www.googleapis.com/auth/gmail.readonly"
requireSignIn = true
gmailDesktop = true
"#;

fn fixture() -> (tempfile::TempDir, PathBuf, McpServerConfig) {
    let dir = super::protected_test_dir();
    let config_path = dir.path().join("config.toml");
    std::fs::write(&config_path, CONFIG_TEXT).unwrap();
    std::fs::write(
        dir.path().join("gmail-desktop-client.json"),
        r#"{"installed":{"client_id":"desktop-client","client_secret":"fixture-secret","auth_uri":"https://ignored.invalid","token_uri":"https://ignored.invalid"}}"#,
    )
    .unwrap();
    std::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(
        dir.path().join("gmail-desktop-client.json"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let config = McpClientManager::parse_native_mcp_config(CONFIG_TEXT, &config_path)
        .unwrap()
        .remove("gmail")
        .unwrap();
    (dir, config_path, config)
}

fn set_bound(config: &mut McpServerConfig, binding: GmailDesktopBinding) {
    let McpServerConfig::Http {
        auth: crate::HttpAuth::OAuth(oauth),
        ..
    } = config
    else {
        panic!("fixture is HTTP OAuth");
    };
    oauth.gmail_desktop = GmailDesktopMode::Bound(binding);
}

fn token(binding: GmailDesktopBinding) -> OAuthTokenWrite {
    OAuthTokenWrite {
        gmail_desktop_binding: Some(binding),
        server_name: "gmail".into(),
        refresh_target: Some(McpOAuthRefreshTarget {
            issuer: ISSUER.into(),
            token_endpoint: TOKEN_ENDPOINT.into(),
            client_id: "desktop-client".into(),
        }),
        loopback_registration_id: None,
        resource: RESOURCE.into(),
        scopes: vec!["https://www.googleapis.com/auth/gmail.readonly".into()],
        access_token: "old-access".into(),
        refresh_token: Some("old-refresh".into()),
        expires_at: 1,
    }
}

pub(crate) async fn bound_bearer_fixture(
) -> (tempfile::TempDir, McpServerConfig, crate::OAuthBearer) {
    let (dir, config_path, mut config) = fixture();
    let (binding, _) = crate::read_gmail_desktop(&config_path, "gmail", &config)
        .unwrap()
        .unwrap();
    set_bound(&mut config, binding);
    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path);
    manager
        .oauth
        .store()
        .replace_token(&OAuthTokenWrite {
            expires_at: i64::MAX,
            ..token(binding)
        })
        .await
        .unwrap();
    let bearer = McpClientManager::required_bearer(
        &manager.oauth,
        "gmail",
        &config,
        crate::OAuthHandshakeAction::Refresh,
        None,
    )
    .await
    .ok()
    .flatten()
    .expect("fixture restores without refreshing");
    (dir, config, bearer)
}

#[test]
fn manager_requires_exact_parsed_native_config_provenance() {
    let (_dir, config_path, config) = fixture();
    let (binding, credential) = crate::read_gmail_desktop(&config_path, "gmail", &config)
        .unwrap()
        .expect("matching parsed config admits the local credential");
    assert_eq!(credential.secret(), "fixture-secret");

    let mut changed = config.clone();
    if let McpServerConfig::Http {
        auth: crate::HttpAuth::OAuth(oauth),
        ..
    } = &mut changed
    {
        oauth
            .scopes
            .push("https://www.googleapis.com/auth/gmail.modify".into());
    }
    assert!(crate::read_gmail_desktop(&config_path, "gmail", &changed)
        .unwrap()
        .is_none());

    let mut off = config;
    if let McpServerConfig::Http {
        auth: crate::HttpAuth::OAuth(oauth),
        ..
    } = &mut off
    {
        oauth.gmail_desktop = GmailDesktopMode::Off;
    }
    assert!(crate::read_gmail_desktop(&config_path, "gmail", &off)
        .unwrap()
        .is_none());
    assert_ne!(binding.as_bytes(), &[0; 32]);
}

#[test]
fn empty_or_invalid_opt_in_never_admits_the_desktop_credential() {
    let (_dir, config_path, _) = fixture();
    let ordinary = CONFIG_TEXT.replace("gmailDesktop = true\n", "");
    let ordinary_config = McpClientManager::parse_native_mcp_config(&ordinary, &config_path)
        .unwrap()
        .remove("gmail")
        .unwrap();
    assert_eq!(gmail_desktop_mode(&ordinary_config), GmailDesktopMode::Off);
    assert!(
        crate::read_gmail_desktop(&config_path, "gmail", &ordinary_config)
            .unwrap()
            .is_none()
    );

    let port_only = CONFIG_TEXT.replace(
        "callbackUrl = \"http://127.0.0.1:43123/oauth/callback\"",
        "callbackPort = 43123",
    );
    std::fs::write(&config_path, &port_only).unwrap();
    let port_config = McpClientManager::parse_native_mcp_config(&port_only, &config_path)
        .unwrap()
        .remove("gmail")
        .unwrap();
    let (_, callback, _) = crate::configured_gmail_desktop(&port_config).unwrap();
    assert_eq!(callback.0, "http://localhost:43123/callback");
    assert!(
        crate::read_gmail_desktop(&config_path, "gmail", &port_config)
            .unwrap()
            .is_some()
    );

    for invalid in [
        CONFIG_TEXT.replace(
            "callbackUrl = \"http://127.0.0.1:43123/oauth/callback\"\n",
            "",
        ),
        port_only.replace("callbackPort = 43123", "callbackPort = 0"),
        CONFIG_TEXT.replace("http://127.0.0.1:43123", "https://not-loopback.invalid"),
        CONFIG_TEXT.replace(
            "url = \"https://gmailmcp.googleapis.com/mcp/v1\"",
            "url = \"https://other.example/mcp\"",
        ),
    ] {
        assert_ne!(invalid, CONFIG_TEXT);
        assert!(
            McpClientManager::parse_native_mcp_config(&invalid, &config_path).is_err(),
            "invalid Desktop opt-in must be rejected rather than widened"
        );
    }
}

#[tokio::test]
async fn native_loader_admits_the_binding_but_actor_reload_cannot() {
    let (dir, config_path, _) = fixture();
    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path.clone());
    manager.set_native_oauth_config_reader(Arc::new(|| None));
    assert!(manager.read_trusted_native_config().is_none());

    let import = dir.path().join("import.json");
    std::fs::write(
        &import,
        serde_json::json!({"mcpServers": {
            "gmail": {"type": "http", "url": "http://127.0.0.1:1/unused"},
            "imported": {"type": "http", "url": RESOURCE, "oauth": {
                "gmailDesktop": true,
                "requireSignIn": true,
                "clientId": "imported-client",
                "callbackPort": 43123
            }}
        }})
        .to_string(),
    )
    .unwrap();
    let fallback: std::collections::HashMap<_, _> =
        McpClientManager::read_config_sources(&config_path, std::slice::from_ref(&import))
            .unwrap()
            .into_iter()
            .collect();
    assert_eq!(
        gmail_desktop_mode(&fallback["gmail"]),
        GmailDesktopMode::Unavailable
    );
    assert!(!fallback.contains_key("imported"));

    manager.set_native_oauth_config_reader(Arc::new(move || {
        McpClientManager::read_native_mcp_config(&config_path).ok()
    }));
    let native = manager.read_trusted_native_config().unwrap();
    let mut native_slots = native.keys().cloned().collect();
    let merged: std::collections::HashMap<_, _> =
        McpClientManager::merge_config_sources(native, &[import], &mut native_slots)
            .into_iter()
            .collect();
    assert!(matches!(
        gmail_desktop_mode(&merged["gmail"]),
        GmailDesktopMode::Bound(_)
    ));
    assert!(!merged.contains_key("imported"));
    assert!(!native_slots.contains("gmail"));

    let result = manager
        .reload_with_configs(vec![("gmail".into(), merged["gmail"].clone())])
        .await;
    assert_eq!(result.added, ["gmail"]);
    let config = manager.connected_config("gmail").await.unwrap();
    assert_eq!(gmail_desktop_mode(&config), GmailDesktopMode::Unavailable);
    assert!(manager
        .oauth
        .gmail_desktop_dispatch("gmail", &config)
        .is_none());
    manager.wait_for_servers_settled().await;
    assert!(manager.pending_oauth_urls.read().await.is_empty());
    manager.shutdown().await;
}

#[test]
fn configured_grant_restore_rejects_mode_mismatch_and_file_invalidation() {
    let (_dir, config_path, mut config) = fixture();
    let (binding, _) = crate::read_gmail_desktop(&config_path, "gmail", &config)
        .unwrap()
        .unwrap();
    set_bound(&mut config, binding);
    let McpServerConfig::Http {
        url,
        auth: crate::HttpAuth::OAuth(oauth),
        ..
    } = &config
    else {
        panic!("fixture is HTTP OAuth");
    };
    let stored = token(binding);
    assert!(crate::matches_required_grant(oauth, url, &stored));

    let mut off = oauth.clone();
    off.gmail_desktop = GmailDesktopMode::Off;
    assert!(!crate::matches_required_grant(&off, url, &stored));
    let mut ordinary = stored.clone();
    ordinary.gmail_desktop_binding = None;
    assert!(crate::matches_required_grant(&off, url, &ordinary));
    assert!(!crate::matches_required_grant(oauth, url, &ordinary));
    let mut unavailable = oauth.clone();
    unavailable.gmail_desktop = GmailDesktopMode::Unavailable;
    assert!(!crate::matches_required_grant(&unavailable, url, &stored));

    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path.clone());
    assert!(manager
        .oauth
        .gmail_desktop_dispatch("gmail", &config)
        .is_some_and(|guard| guard.is_current()));
    std::fs::write(
        config_path
            .parent()
            .unwrap()
            .join("gmail-desktop-client.json"),
        r#"{"installed":{"client_id":"desktop-client","client_secret":"rotated-secret"}}"#,
    )
    .unwrap();
    std::fs::set_permissions(
        config_path
            .parent()
            .unwrap()
            .join("gmail-desktop-client.json"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert!(manager
        .oauth
        .gmail_desktop_dispatch("gmail", &config)
        .is_some_and(|guard| !guard.is_current()));
}

#[tokio::test]
async fn bound_manager_refresh_uses_only_scoped_local_token_endpoint_and_persists() {
    let (_dir, config_path, mut config) = fixture();
    let (binding, _) = crate::read_gmail_desktop(&config_path, "gmail", &config)
        .unwrap()
        .unwrap();
    set_bound(&mut config, binding);
    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path);
    let store = Arc::new(crate::oauth::MemoryOAuthStore::default());
    *manager.oauth.store.write().unwrap() = store.clone();

    let old = token(binding);
    let grant = store.replace_token(&old).await.unwrap();
    let (endpoint, request) = fake_endpoint(|| {}).await;
    let response = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
        .scope(endpoint, async {
            crate::oauth_refresh(
                &manager.oauth,
                "gmail",
                RESOURCE,
                None,
                &OAuthTokenRecord {
                    grant_id: grant,
                    token: old,
                },
                Some(&config),
            )
            .await
        })
        .await;
    let Ok(response) = response else {
        panic!("bound Desktop grant did not refresh");
    };
    assert_eq!(response.access_token, "new-access");
    let request = await_request(request).await;
    assert!(request.starts_with("POST /token HTTP/1.1\r\n"));
    assert!(request.contains("refresh_token=old-refresh"));
    assert!(request.contains("client_secret=fixture-secret"));

    let saved = store.token("gmail").await.unwrap().unwrap();
    assert_eq!(saved.grant_id, grant);
    assert_eq!(saved.token.access_token, "new-access");
    assert_eq!(saved.token.gmail_desktop_binding, Some(binding));
    assert_eq!(saved.token.refresh_token.as_deref(), Some("new-refresh"));
}

#[tokio::test]
async fn callback_exchanges_and_saves_the_bound_grant_without_sharing_registration() {
    exercise_callback(false).await;
}

#[tokio::test]
async fn callback_discards_exchange_if_sidecar_is_removed_before_reply() {
    exercise_callback(true).await;
}

async fn exercise_callback(remove_before_reply: bool) {
    use crate::{
        OAuthCallbackError, OAuthHandshakeAction, PendingAuthFlow, Registration, SupervisorHandle,
    };
    let (dir, config_path, mut config) = fixture();
    let (binding, _) = crate::read_gmail_desktop(&config_path, "gmail", &config)
        .unwrap()
        .unwrap();
    set_bound(&mut config, binding);
    let manager = Arc::new(McpClientManager::new());
    manager.set_gmail_desktop_config_path(config_path.clone());
    let store = manager.oauth.store();
    // Keep the callback owner current without transitioning into a new connection.
    let actor = SupervisorHandle::connecting(config.clone());
    manager
        .servers
        .write()
        .await
        .insert("gmail".into(), actor.clone());
    manager.oauth.pending.lock().unwrap().insert(
        "gmail".into(),
        PendingAuthFlow {
            www_authenticate: None,
            owner: Some((actor.clone(), actor.snapshot().epoch)),
            ready_reauthorization: None,
            config: config.clone(),
            state_nonce: "fixture-state".into(),
            pkce_verifier: "fixture-verifier".into(),
            redirect_uri: "http://127.0.0.1:43123/oauth/callback".into(),
            token_endpoint: TOKEN_ENDPOINT.into(),
            issuer: ISSUER.into(),
            iss_required: true,
            registration: Registration::GmailDesktop(crate::oauth::OAuthRegistrationRecord {
                auth_server: ISSUER.into(),
                client_id: "desktop-client".into(),
                client_secret: None,
                token_endpoint_auth_method: "client_secret_post".into(),
                redirect_uri: None,
            }),
            resource: RESOURCE.into(),
            scopes: vec!["https://www.googleapis.com/auth/gmail.readonly".into()],
        },
    );
    let sidecar = dir.path().join("gmail-desktop-client.json");
    let (endpoint, request) = fake_endpoint(move || {
        if remove_before_reply {
            std::fs::remove_file(sidecar).unwrap();
        }
    })
    .await;
    crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
        .scope(endpoint, async {
            for (state, issuer, expected) in [
                (
                    "wrong-state",
                    Some(ISSUER),
                    OAuthCallbackError::StateMismatch,
                ),
                ("fixture-state", None, OAuthCallbackError::MissingIssuer),
                (
                    "fixture-state",
                    Some("https://accounts.google.com/"),
                    OAuthCallbackError::IssuerMismatch,
                ),
            ] {
                assert_eq!(
                    manager
                        .complete_oauth_authorization(state, "unused", issuer)
                        .await,
                    Err(expected)
                );
            }
            assert!(store.token("gmail").await.unwrap().is_none());
            assert_eq!(
                manager
                    .complete_oauth_authorization("fixture-state", "fixture-code", Some(ISSUER))
                    .await,
                Err(if remove_before_reply {
                    OAuthCallbackError::Superseded
                } else {
                    OAuthCallbackError::Reconnect
                })
            );
        })
        .await;
    let request = await_request(request).await;
    for field in [
        "grant_type=authorization_code",
        "client_secret=fixture-secret",
        "code=fixture-code",
        "code_verifier=fixture-verifier",
    ] {
        assert!(request.contains(field));
    }
    assert!(store.registration(ISSUER).await.unwrap().is_none());
    if remove_before_reply {
        assert!(store.token("gmail").await.unwrap().is_none());
        return;
    }
    let saved = store.token("gmail").await.unwrap().unwrap();
    assert_eq!(saved.token.gmail_desktop_binding, Some(binding));
    assert_eq!(saved.token.access_token, "new-access");
    assert!(saved.token.loopback_registration_id.is_none());
    assert_eq!(saved.token.refresh_token.as_deref(), Some("new-refresh"));

    let restored = McpClientManager::new();
    restored.set_gmail_desktop_config_path(config_path);
    restored.set_oauth_store(store);
    let get_bearer = || {
        McpClientManager::required_bearer(
            &restored.oauth,
            "gmail",
            &config,
            OAuthHandshakeAction::Refresh,
            None,
        )
    };
    let bearer = get_bearer()
        .await
        .unwrap()
        .expect("restores the bound grant");
    assert!(bearer.can_dispatch());
    std::fs::remove_file(dir.path().join("gmail-desktop-client.json")).unwrap();
    assert!(
        !bearer.can_dispatch(),
        "an already installed bearer stops being usable"
    );
    assert!(get_bearer().await.unwrap().is_none());
}

#[tokio::test]
async fn sidecar_removal_during_refresh_discards_the_reply() {
    let (dir, config_path, mut config) = fixture();
    let (binding, _) = crate::read_gmail_desktop(&config_path, "gmail", &config)
        .unwrap()
        .unwrap();
    set_bound(&mut config, binding);
    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path);
    let store = manager.oauth.store();
    let old = token(binding);
    let grant_id = store.replace_token(&old).await.unwrap();
    let sidecar = dir.path().join("gmail-desktop-client.json");
    let (endpoint, request) = fake_endpoint(move || std::fs::remove_file(sidecar).unwrap()).await;
    let result = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
        .scope(endpoint, async {
            crate::oauth_refresh(
                &manager.oauth,
                "gmail",
                RESOURCE,
                None,
                &OAuthTokenRecord {
                    grant_id,
                    token: old,
                },
                Some(&config),
            )
            .await
        })
        .await;
    assert!(matches!(result, Err(crate::RefreshFailure::Rejected(_))));
    assert!(await_request(request)
        .await
        .contains("refresh_token=old-refresh"));
    assert_eq!(
        store
            .token("gmail")
            .await
            .unwrap()
            .unwrap()
            .token
            .access_token,
        "old-access"
    );
    assert!(manager
        .oauth
        .unpersisted_refresh_tokens
        .lock()
        .unwrap()
        .is_empty());
}

async fn await_request(request: tokio::task::JoinHandle<String>) -> String {
    tokio::time::timeout(std::time::Duration::from_secs(10), request)
        .await
        .expect("fixture must receive a token request")
        .expect("token fixture finished")
}

async fn fake_endpoint(
    before_reply: impl FnOnce() + Send + 'static,
) -> (String, tokio::task::JoinHandle<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0; 1024];
        let body_end = loop {
            let count = stream.read(&mut chunk).await.unwrap();
            assert_ne!(count, 0, "client closed before sending its request");
            request.extend_from_slice(&chunk[..count]);
            if let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                let body_end = header_end + 4 + content_length;
                if request.len() >= body_end {
                    break body_end;
                }
            }
        };
        let request = String::from_utf8_lossy(&request[..body_end]).into_owned();
        before_reply();
        let body = r#"{"access_token":"new-access","refresh_token":"new-refresh","expires_in":3600,"token_type":"Bearer"}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        request
    });
    (format!("http://{address}/token"), handle)
}
