use super::*;
use crate::{
    gmail_desktop_mode,
    oauth::{
        GmailDesktopBinding, McpOAuthRefreshTarget, OAuthStore, OAuthTokenRecord, OAuthTokenWrite,
    },
    GmailDesktopMode, McpClientManager, McpServerConfig, OAuthBearer, OAuthCallbackError,
    OAuthHandshakeAction, OAuthRuntime, PendingAuthFlow, SupervisorHandle, SupervisorState,
};
use phoenix_core::mcp_oauth_grant::{RemovableGmailDesktopGrant, RemovableGmailDesktopGrantKind};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

pub(super) fn protected_test_dir() -> tempfile::TempDir {
    // Darwin's per-user temp directory can have protected ancestry even when Home has an ACL.
    // Linux commonly puts temp files under world-writable /tmp; use the checkout there.
    #[cfg(target_os = "macos")]
    let root = std::env::temp_dir();
    #[cfg(not(target_os = "macos"))]
    let root = std::env::current_dir().unwrap();

    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(root.canonicalize().unwrap())
        .expect("create synthetic credentials under a protected temp root")
}

const SCOPES: [&str; 2] = [
    "https://www.googleapis.com/auth/gmail.messages.readonly",
    "https://www.googleapis.com/auth/gmail.labels.readonly",
];
const BROADER_SCOPE: &str = "https://www.googleapis.com/auth/gmail.modify";

const CONFIG_TEXT: &str = r#"version = 1

[mcp_servers.gmail]
type = "http"
url = "https://gmailmcp.googleapis.com/mcp/v1"

[mcp_servers.gmail.oauth]
clientId = "desktop-client"
callbackUrl = "http://127.0.0.1:43123/oauth/callback"
scopes = "https://www.googleapis.com/auth/gmail.messages.readonly https://www.googleapis.com/auth/gmail.labels.readonly"
requireSignIn = true
gmailDesktop = true
"#;

fn fixture() -> (tempfile::TempDir, PathBuf, McpServerConfig) {
    let dir = protected_test_dir();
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
        consent_request: None,
        scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
        gmail_desktop_binding: Some(binding),
        server_name: "gmail".into(),
        refresh_target: Some(McpOAuthRefreshTarget {
            issuer: ISSUER.into(),
            token_endpoint: TOKEN_ENDPOINT.into(),
            client_id: "desktop-client".into(),
        }),
        loopback_registration_id: None,
        resource: RESOURCE.into(),
        scopes: SCOPES.map(str::to_owned).into(),
        access_token: "old-access".into(),
        refresh_token: Some("old-refresh".into()),
        expires_at: 1,
    }
}

fn bound_fixture() -> (
    tempfile::TempDir,
    PathBuf,
    McpServerConfig,
    GmailDesktopBinding,
) {
    let (dir, config_path, mut config) = fixture();
    let (binding, _) = crate::read_gmail_desktop(&config_path, "gmail", &config)
        .unwrap()
        .unwrap();
    set_bound(&mut config, binding);
    (dir, config_path, config, binding)
}

async fn restore_bearer(oauth: &OAuthRuntime, config: &McpServerConfig) -> Option<OAuthBearer> {
    McpClientManager::required_bearer(oauth, "gmail", config, OAuthHandshakeAction::Refresh, None)
        .await
        .unwrap()
}

pub(crate) async fn bound_bearer_fixture() -> (tempfile::TempDir, McpServerConfig, OAuthBearer) {
    let (dir, config_path, config, binding) = bound_fixture();
    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path);
    manager
        .oauth
        .store()
        .replace_token(&OAuthTokenWrite {
            consent_request: None,
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
            expires_at: i64::MAX,
            ..token(binding)
        })
        .await
        .unwrap();
    let bearer = restore_bearer(&manager.oauth, &config)
        .await
        .expect("fixture restores without refreshing");
    (dir, config, bearer)
}

#[tokio::test]
async fn consent_scope_ceiling_ignores_metadata_challenge_and_prior_expansion() {
    let (_dir, config_path, config, _) = bound_fixture();
    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path);
    let (flow, consent_url) = prepare_fixture(&manager.oauth, &config).await;
    assert_eq!(flow.scopes, SCOPES);
    let url = reqwest::Url::parse(&consent_url).unwrap();
    assert_eq!(
        consent_url.split_once('?').unwrap().0,
        AUTHORIZATION_ENDPOINT
    );
    let scopes: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| key == "scope")
        .map(|(_, value)| value.into_owned())
        .collect();
    assert_eq!(scopes, [SCOPES.join(" ")]);
}

#[test]
fn ordinary_oauth_consent_scope_expansion_is_preserved() {
    let configured = crate::OAuthConfig::default();
    let challenge = std::collections::HashMap::from([("scope".into(), "challenge.scope".into())]);
    let (scopes, _) = crate::ordinary_oauth_scopes(
        Some(&configured),
        &challenge,
        vec!["metadata.scope".into()],
        &["prior.scope".into()],
    );
    assert_eq!(scopes, vec!["challenge.scope", "prior.scope"]);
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
        CONFIG_TEXT.replace(&format!("scopes = \"{}\"\n", SCOPES.join(" ")), ""),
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
    let merged: std::collections::HashMap<_, _> = McpClientManager::merge_config_sources(
        native,
        &[(import, crate::McpConfigSource::User)],
        &mut native_slots,
    )
    .into_iter()
    .map(|(name, config, _)| (name, config))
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
async fn desktop_exchange_and_refresh_reject_invalid_token_fields() {
    let invalid_expiries = [
        None,
        Some(json!(null)),
        Some(json!("3600")),
        Some(json!(1.5)),
        Some(json!(0)),
        Some(json!(-1)),
        Some(json!(u64::MAX)),
        Some(json!(i64::MAX)),
    ];

    let invalid_refresh_tokens = [json!(null), json!(123), json!(""), json!(" \t")];
    let cases = invalid_expiries
        .into_iter()
        .map(|value| ("expires_in", value))
        .chain(
            invalid_refresh_tokens
                .into_iter()
                .map(|value| ("refresh_token", Some(value))),
        );

    for (field, value) in cases {
        for exchange in [true, false] {
            let mut body = token_reply();
            if let Some(value) = &value {
                body[field] = value.clone();
            } else {
                body.as_object_mut().unwrap().remove(field);
            }
            let (endpoint, request) = fake_endpoint(body, || {}).await;
            let rejected = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
                .scope(endpoint, async {
                    if exchange {
                        matches!(
                            crate::oauth::exchange_gmail_desktop_code(
                                "client-id",
                                "fixture-secret",
                                "http://127.0.0.1/callback",
                                "fixture-code",
                                "fixture-verifier",
                            )
                            .await,
                            Err(OAuthCallbackError::InvalidTokenResponse)
                        )
                    } else {
                        matches!(
                            crate::oauth::refresh_gmail_desktop_grant(
                                "client-id",
                                "fixture-secret",
                                "old-refresh",
                            )
                            .await,
                            Err(crate::oauth::OAuthRequestError::Permanent(_))
                        )
                    }
                })
                .await;
            assert!(rejected, "did not reject {field} {value:?}");
            await_request(request).await;
        }
    }
}

#[tokio::test]
async fn refresh_without_scope_preserves_prior_grant_scopes() {
    let (_dir, config_path, config, binding) = bound_fixture();
    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path);
    let store = manager.oauth.store();
    let mut old = token(binding);
    old.scopes.reverse();
    let grant_id = store.replace_token(&old).await.unwrap();
    let mut body = token_reply();
    body.as_object_mut().unwrap().remove("refresh_token");
    let (endpoint, request) = fake_endpoint(body, || {}).await;
    let response = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
        .scope(endpoint, async {
            crate::oauth_refresh(
                &manager.oauth,
                "gmail",
                RESOURCE,
                None,
                &OAuthTokenRecord {
                    grant_id,
                    token: old.clone(),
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
    assert_eq!(saved.grant_id, grant_id);
    assert_eq!(saved.token.access_token, "new-access");
    assert_eq!(saved.token.gmail_desktop_binding, Some(binding));
    assert_eq!(saved.token.refresh_token, old.refresh_token);
    assert_eq!(saved.token.scopes, old.scopes);
}

#[tokio::test]
async fn refresh_never_saves_a_broader_or_malformed_response_scope() {
    let (_dir, config_path, config, binding) = bound_fixture();
    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path);
    let store = manager.oauth.store();
    let old = OAuthTokenWrite {
        consent_request: None,
        scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
        expires_at: i64::MAX,
        ..token(binding)
    };
    let grant_id = store.replace_token(&old).await.unwrap();
    for scope in [
        json!(broader_scope()),
        json!(null),
        json!(SCOPES.join("\t")),
    ] {
        let mut body = token_reply();
        body["scope"] = scope;
        let (endpoint, request) = fake_endpoint(body, || {}).await;
        let result = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
            .scope(
                endpoint,
                crate::oauth_refresh(
                    &manager.oauth,
                    "gmail",
                    RESOURCE,
                    None,
                    &OAuthTokenRecord {
                        grant_id,
                        token: old.clone(),
                    },
                    Some(&config),
                ),
            )
            .await;
        assert!(matches!(result, Err(crate::RefreshFailure::Rejected(_))));
        assert!(await_request(request)
            .await
            .contains("refresh_token=old-refresh"));
        let saved = store.token("gmail").await.unwrap().unwrap();
        assert_eq!(saved.grant_id, grant_id);
        assert_eq!(saved.token.access_token, old.access_token);
        assert_eq!(saved.token.refresh_token, old.refresh_token);
        assert_eq!(saved.token.scopes, old.scopes);
        assert!(manager
            .oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .is_empty());
    }
    let restored = restore_bearer(&manager.oauth, &config).await.unwrap();
    assert_eq!(restored.access_token, old.access_token);
}

#[test]
fn desktop_configuration_requests_only_read_scope_with_any_management_option() {
    let (_dir, path, _) = fixture();
    for option in [
        "",
        "gmailDesktopManagement = false\n",
        "gmailDesktopManagement = true\n",
    ] {
        let source = format!("{CONFIG_TEXT}{option}");
        std::fs::write(&path, &source).unwrap();
        let mut parsed = McpClientManager::parse_native_mcp_config(&source, &path).unwrap();
        let mut config = parsed.remove("gmail").unwrap();
        let (binding, _) = crate::read_gmail_desktop(&path, "gmail", &config)
            .unwrap()
            .unwrap();
        assert!(!binding.is_management());
        assert_eq!(crate::required_sign_in(&config).unwrap().scopes, SCOPES);
        set_bound(&mut config, binding);
        let upgrade = crate::gmail_desktop_management_upgrade(&config);
        if option.contains("true") {
            let upgrade = upgrade.unwrap();
            assert_eq!(upgrade.predecessor(), binding);
            assert!(upgrade.target().is_management());
            assert_ne!(upgrade.target().as_bytes(), binding.as_bytes());
        } else {
            assert!(upgrade.is_none());
        }

        let broad = source.replace(&SCOPES.join(" "), &broader_scope());
        assert!(McpClientManager::parse_native_mcp_config(&broad, &path).is_err());
    }
}

#[tokio::test]
async fn restore_preserves_a_saved_broader_configured_grant_without_using_it() {
    let (_dir, config_path, config, binding) = bound_fixture();
    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path);
    let store = manager.oauth.store();
    let readonly = OAuthTokenWrite {
        expires_at: i64::MAX,
        ..token(binding)
    };
    store.replace_token(&readonly).await.unwrap();
    assert!(restore_bearer(&manager.oauth, &config).await.is_some());
    let mut broad = readonly.clone();
    broad.scopes.push(BROADER_SCOPE.into());
    let broad_id = store.replace_token(&broad).await.unwrap();
    let mut broad_config = config.clone();
    let McpServerConfig::Http {
        auth: crate::HttpAuth::OAuth(oauth),
        ..
    } = &mut broad_config
    else {
        unreachable!("fixture is HTTP OAuth");
    };
    oauth.scopes.clone_from(&broad.scopes);
    for config in [&config, &broad_config] {
        let result = McpClientManager::required_bearer(
            &manager.oauth,
            "gmail",
            config,
            OAuthHandshakeAction::Refresh,
            None,
        )
        .await;
        assert!(result.is_err());
    }
    assert!(store.replace_token(&readonly).await.is_err());
    store.delete_grant("gmail", broad_id).await.unwrap();
    store.record_removal("gmail").await.unwrap();
    store.complete_removal("gmail").await.unwrap();
    let retained = store.token("gmail").await.unwrap().unwrap();
    assert_eq!(retained.grant_id, broad_id);
    assert_eq!(retained.token.scopes, broad.scopes);
    let grant = RemovableGmailDesktopGrant {
        grant_id: broad_id,
        kind: RemovableGmailDesktopGrantKind::BlockedLegacy,
    };
    assert_eq!(
        store.removable_gmail_desktop_grants().await.unwrap(),
        [("gmail".into(), grant)]
    );
    assert!(store
        .remove_protected_gmail_desktop_grant("gmail", grant)
        .await
        .unwrap());
    assert!(store.replace_token(&readonly).await.is_ok());
}

#[tokio::test]
async fn callback_exchanges_and_saves_the_bound_grant_without_sharing_registration() {
    exercise_callback(CallbackReply::Refreshable).await;
}

#[tokio::test]
async fn callback_discards_exchange_if_sidecar_is_removed_before_reply() {
    exercise_callback(CallbackReply::RemovedSidecar).await;
}

#[tokio::test]
async fn callback_rejects_broader_scope_and_retires_the_flow() {
    exercise_callback(CallbackReply::BroaderScope).await;
}

#[tokio::test]
async fn callback_accepts_access_only_then_requires_sign_in_at_expiry() {
    exercise_callback(CallbackReply::AccessOnly).await;
}

#[derive(Clone, Copy)]
enum CallbackReply {
    Refreshable,
    RemovedSidecar,
    BroaderScope,
    AccessOnly,
}

#[allow(clippy::too_many_lines)]
async fn exercise_callback(reply: CallbackReply) {
    let (_dir, config_path, config, binding) = bound_fixture();
    let manager = Arc::new(McpClientManager::new());
    manager.set_gmail_desktop_config_path(config_path.clone());
    let store = manager.oauth.store();
    let actor = SupervisorHandle::connecting(config.clone());
    let epoch = actor.snapshot().epoch;
    manager
        .servers
        .write()
        .await
        .insert("gmail".into(), actor.clone());
    let (mut flow, consent_url) = prepare_fixture(&manager.oauth, &config).await;
    let state = flow.state_nonce.clone();
    let verifier = flow.pkce_verifier.clone();
    flow.owner = Some((actor.clone(), epoch));
    manager
        .oauth
        .pending
        .lock()
        .unwrap()
        .insert("gmail".into(), flow);
    manager
        .pending_oauth_urls
        .write()
        .await
        .insert("gmail".into(), consent_url.clone());
    let listener = tokio::spawn(std::future::pending::<()>());
    manager
        .oauth
        .loopback_listeners
        .lock()
        .unwrap()
        .insert("gmail".into(), listener);

    let mut body = token_reply();
    let expected = match reply {
        // Keep successful exchanges in Connecting to exercise persistence without reconnect I/O.
        CallbackReply::Refreshable => OAuthCallbackError::Reconnect,
        CallbackReply::AccessOnly => {
            body.as_object_mut().unwrap().remove("refresh_token");
            OAuthCallbackError::Reconnect
        }
        CallbackReply::BroaderScope => {
            body["scope"] = json!(broader_scope());
            OAuthCallbackError::GrantValidation
        }
        CallbackReply::RemovedSidecar => OAuthCallbackError::Superseded,
    };
    if expected != OAuthCallbackError::Reconnect {
        assert!(
            actor
                .await_oauth(epoch, consent_url, "awaiting consent".into())
                .await
        );
    }
    let sidecar = config_path.with_file_name("gmail-desktop-client.json");
    let (endpoint, request) = fake_endpoint(body, move || {
        if matches!(reply, CallbackReply::RemovedSidecar) {
            std::fs::remove_file(sidecar).unwrap();
        }
    })
    .await;
    crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
        .scope(endpoint, async {
            for (nonce, issuer, error) in [
                (
                    "wrong-state",
                    Some(ISSUER),
                    OAuthCallbackError::StateMismatch,
                ),
                (state.as_str(), None, OAuthCallbackError::MissingIssuer),
                (
                    &state,
                    Some("https://accounts.google.com/"),
                    OAuthCallbackError::IssuerMismatch,
                ),
            ] {
                assert_eq!(
                    manager
                        .complete_oauth_authorization(nonce, "unused", issuer)
                        .await,
                    Err(error)
                );
            }
            assert!(store.token("gmail").await.unwrap().is_none());
            assert_eq!(
                manager
                    .complete_oauth_authorization(&state, "fixture-code", Some(ISSUER))
                    .await,
                Err(expected)
            );
        })
        .await;
    let request = await_request(request).await;
    for field in [
        "grant_type=authorization_code",
        "client_secret=fixture-secret",
        "code=fixture-code",
    ] {
        assert!(request.contains(field));
    }
    assert!(request.contains(&format!("code_verifier={verifier}")));
    assert!(store.registration(ISSUER).await.unwrap().is_none());
    assert!(manager.oauth.pending.lock().unwrap().is_empty());
    assert!(manager.pending_oauth_urls.read().await.is_empty());
    assert!(manager.oauth.loopback_listeners.lock().unwrap().is_empty());
    if expected != OAuthCallbackError::Reconnect {
        assert!(store.token("gmail").await.unwrap().is_none());
        assert!(matches!(actor.snapshot().state, SupervisorState::Failed));
        assert!(actor.snapshot().pending_oauth_url.is_none());
        return;
    }
    let saved = store.token("gmail").await.unwrap().unwrap();
    assert_eq!(saved.token.gmail_desktop_binding, Some(binding));
    assert_eq!(saved.token.access_token, "new-access");
    assert!(saved.token.loopback_registration_id.is_none());
    assert_eq!(saved.token.scopes, SCOPES);

    let restored = McpClientManager::new();
    restored.set_gmail_desktop_config_path(config_path.clone());
    restored.set_oauth_store(store.clone());
    let bearer = restore_bearer(&restored.oauth, &config).await.unwrap();
    assert!(bearer.can_dispatch());
    assert_eq!(bearer.access_token, "new-access");
    if matches!(reply, CallbackReply::AccessOnly) {
        assert!(saved.token.refresh_token.is_none());
        let expired = OAuthTokenWrite {
            consent_request: None,
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
            expires_at: 1,
            ..saved.token
        };
        assert!(store.refresh_token(saved.grant_id, &expired).await.unwrap());
        // Connect must reach sign-in discovery rather than refresh or dispatch the expired bearer.
        let (origin, discovery) = fake_discovery().await;
        let result = crate::oauth::GMAIL_DESKTOP_TEST_DISCOVERY_ORIGIN
            .scope(
                origin,
                McpClientManager::connect_one(
                    "gmail",
                    &config,
                    Arc::clone(&restored.pending_oauth_urls),
                    Arc::clone(&restored.oauth),
                    OAuthHandshakeAction::Refresh,
                    None,
                ),
            )
            .await;
        await_discovery(discovery).await;
        let Err(failure) = result else {
            panic!("expired access-only grant connected");
        };
        assert!(failure
            .message
            .contains("loopback OAuth callback needs Phoenix's own address"));
        assert!(store.token("gmail").await.unwrap().is_none());
    } else {
        assert_eq!(saved.token.refresh_token.as_deref(), Some("new-refresh"));
        std::fs::remove_file(config_path.with_file_name("gmail-desktop-client.json")).unwrap();
        assert!(
            !bearer.can_dispatch(),
            "an already installed bearer stops being usable"
        );
        assert!(restore_bearer(&restored.oauth, &config).await.is_none());
    }
}

#[tokio::test]
async fn required_desktop_reconnect_persists_expired_retained_rotation_before_refreshing() {
    use crate::oauth::OAuthStore;
    use std::sync::atomic::Ordering;

    let (_dir, config_path, config, binding) = bound_fixture();
    let manager = McpClientManager::new();
    manager.set_gmail_desktop_config_path(config_path);
    let store = Arc::new(crate::oauth::MemoryOAuthStore::default());
    manager.set_oauth_store(store.clone());
    let grant_id = store.replace_token(&token(binding)).await.unwrap();
    let reconnect = || {
        McpClientManager::required_bearer(
            &manager.oauth,
            "gmail",
            &config,
            OAuthHandshakeAction::Refresh,
            None,
        )
    };

    let (endpoint, request) = fake_endpoint(token_reply(), || {}).await;
    store.fail_next_refresh_write.store(true, Ordering::SeqCst);
    let result = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
        .scope(endpoint.clone(), reconnect())
        .await;
    assert!(matches!(result, Err(failure) if failure.retry.is_some()));
    assert!(await_request(request)
        .await
        .contains("refresh_token=old-refresh"));
    manager
        .oauth
        .unpersisted_refresh_tokens
        .lock()
        .unwrap()
        .get_mut("gmail")
        .unwrap()
        .token
        .expires_at = 0;

    let result = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
        .scope(endpoint, reconnect())
        .await;
    assert!(matches!(result, Err(failure) if failure.retry.is_some()));
    let saved = store.token("gmail").await.unwrap().unwrap();
    assert_eq!(saved.grant_id, grant_id);
    assert_eq!(saved.token.refresh_token.as_deref(), Some("new-refresh"));
    assert!(saved.is_expired());

    let (endpoint, request) = fake_endpoint(token_reply(), || {}).await;
    let bearer = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
        .scope(endpoint, restore_bearer(&manager.oauth, &config))
        .await
        .expect("reconnect uses the saved rotation");
    assert!(bearer.is_unexpired());
    assert!(await_request(request)
        .await
        .contains("refresh_token=new-refresh"));
    assert_eq!(
        store.token("gmail").await.unwrap().unwrap().grant_id,
        grant_id
    );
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
    let (endpoint, request) = fake_endpoint(token_reply(), move || {
        std::fs::remove_file(sidecar).unwrap();
    })
    .await;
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

fn token_reply() -> Value {
    json!({"access_token": "new-access", "refresh_token": "new-refresh", "expires_in": 3600, "token_type": "Bearer"})
}

fn broader_scope() -> String {
    format!("{} {BROADER_SCOPE}", SCOPES.join(" "))
}

async fn prepare_fixture(
    oauth: &OAuthRuntime,
    config: &McpServerConfig,
) -> (PendingAuthFlow, String) {
    let (origin, discovery) = fake_discovery().await;
    let challenge = format!(r#"Bearer error="insufficient_scope", scope="{BROADER_SCOPE}""#);
    let prepared = crate::oauth::GMAIL_DESKTOP_TEST_DISCOVERY_ORIGIN
        .scope(
            origin,
            crate::prepare_oauth_flow(
                oauth,
                "gmail",
                config,
                Some(&challenge),
                vec!["https://www.googleapis.com/auth/gmail.send".into()],
                None,
            ),
        )
        .await
        .expect("prepare Gmail Desktop flow using synthetic discovery");
    await_discovery(discovery).await;
    prepared
}

async fn fake_discovery() -> (String, tokio::task::JoinHandle<Vec<String>>) {
    fake_http(
        [
            (
                "GET /.well-known/oauth-protected-resource/mcp/v1 HTTP/1.1\r\n",
                json!({
                    "resource": RESOURCE,
                    "authorization_servers": [ISSUER],
                    "scopes_supported": ["https://www.googleapis.com/auth/drive.readonly"],
                }),
            ),
            (
                "GET /.well-known/openid-configuration HTTP/1.1\r\n",
                json!({
                    "issuer": ISSUER,
                    "authorization_endpoint": AUTHORIZATION_ENDPOINT,
                    "token_endpoint": TOKEN_ENDPOINT,
                    "code_challenge_methods_supported": ["S256"],
                    "authorization_response_iss_parameter_supported": true,
                }),
            ),
        ],
        || {},
    )
    .await
}

async fn await_discovery(handle: tokio::task::JoinHandle<Vec<String>>) {
    assert_eq!(await_http(handle).await.len(), 2);
}

async fn await_request(request: tokio::task::JoinHandle<Vec<String>>) -> String {
    let [request]: [String; 1] = await_http(request).await.try_into().unwrap();
    request
}

async fn await_http(handle: tokio::task::JoinHandle<Vec<String>>) -> Vec<String> {
    phoenix_time::timer::timeout(phoenix_time::Duration::from_secs(10), handle)
        .await
        .expect("fixture must receive the expected HTTP requests")
        .expect("HTTP fixture finished")
}

async fn fake_endpoint(
    body: Value,
    before_reply: impl FnOnce() + Send + 'static,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let (origin, handle) = fake_http([("POST /token HTTP/1.1\r\n", body)], before_reply).await;
    (format!("{origin}/token"), handle)
}

async fn fake_http<const N: usize>(
    replies: [(&'static str, Value); N],
    before_last_reply: impl FnOnce() + Send + 'static,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let mut before_last_reply = Some(before_last_reply);
        let mut requests = Vec::with_capacity(N);
        for (index, (request_line, body)) in replies.into_iter().enumerate() {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            let body_end = loop {
                let count = stream.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0, "client closed before sending its request");
                request.extend_from_slice(&chunk[..count]);
                if let Some(header_end) =
                    request.windows(4).position(|window| window == b"\r\n\r\n")
                {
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
            assert!(request.starts_with(request_line));
            requests.push(request);
            if index + 1 == N {
                before_last_reply.take().unwrap()();
            }
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
        requests
    });
    (format!("http://{address}"), handle)
}

#[derive(Default)]
struct DesktopProviderFaults {
    reject_tool_calls: std::sync::atomic::AtomicBool,
    drop_tool_calls: std::sync::atomic::AtomicBool,
}

async fn fake_desktop_mcp_provider() -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<Vec<String>>,
) {
    fake_desktop_mcp_provider_with_faults(Arc::new(DesktopProviderFaults::default())).await
}

async fn fake_desktop_mcp_provider_with_faults(
    faults: Arc<DesktopProviderFaults>,
) -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<Vec<String>>,
) {
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        loop {
            let (mut stream, _) = tokio::select! {
                biased;
                incoming = listener.accept() => incoming.unwrap(),
                _ = &mut stopped => break,
            };
            let mut request = Vec::new();
            let mut chunk = [0; 2048];
            let body_end = loop {
                let count = stream.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0, "provider client closed before sending request");
                request.extend_from_slice(&chunk[..count]);
                if let Some(header_end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    let end = header_end + 4 + content_length;
                    if request.len() >= end {
                        break end;
                    }
                }
            };
            let wire = String::from_utf8_lossy(&request[..body_end]).into_owned();
            if !wire.starts_with("POST ") {
                requests.push(wire);
                stream.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                continue;
            }
            let (_, body) = wire.split_once("\r\n\r\n").unwrap();
            let message: Value = serde_json::from_str(body).unwrap();
            let method = message.get("method").and_then(Value::as_str).unwrap_or("");
            requests.push(wire);
            if method == "tools/call" && faults.drop_tool_calls.load(Ordering::SeqCst) {
                drop(stream);
                continue;
            }
            if method == "tools/call" && faults.reject_tool_calls.load(Ordering::SeqCst) {
                stream
                    .write_all(
                        b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer error=\"invalid_token\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                continue;
            }
            let Some(id) = message.get("id") else {
                stream
                    .write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                continue;
            };
            let result = match method {
                "initialize" => json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "synthetic-gmail", "version": "1"}
                }),
                "tools/list" => json!({"tools": [
                    {"name": "messages.list", "description": "List messages", "inputSchema": {"type": "object"}},
                    {"name": "messages.modify", "description": "Modify messages", "inputSchema": {"type": "object"}}
                ]}),
                "tools/call" => json!({"content": [{"type": "text", "text": "synthetic result"}]}),
                other => panic!("unexpected synthetic provider method: {other}"),
            };
            let response = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
            let http = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nMCP-Protocol-Version: 2025-03-26\r\n\r\n{}",
                response.len(), response
            );
            stream.write_all(http.as_bytes()).await.unwrap();
        }
        requests
    });
    (format!("http://{address}"), stop, task)
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one pin exercised across successive invalidations"
)]
async fn ember_gmail_desktop_pin_lists_and_calls_only_current_synthetic_grant() {
    use crate::McpOneShotError;

    let (_dir, config_path, _) = fixture();
    let manager = Arc::new(McpClientManager::new());
    manager.set_gmail_desktop_config_path(config_path.clone());
    manager.set_native_oauth_config_reader(Arc::new({
        let path = config_path.clone();
        move || {
            McpClientManager::parse_native_mcp_config(&std::fs::read_to_string(&path).ok()?, &path)
                .ok()
        }
    }));
    let config = manager
        .read_trusted_native_config()
        .unwrap()
        .remove("gmail")
        .unwrap();
    let GmailDesktopMode::Bound(binding_id) = crate::gmail_desktop_mode(&config) else {
        panic!("trusted-source loading binds the synthetic credential");
    };
    let stored = OAuthTokenWrite {
        consent_request: None,
        scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
        expires_at: i64::MAX,
        ..token(binding_id)
    };
    let grant_id = manager.oauth.store().replace_token(&stored).await.unwrap();

    let (provider, stop, requests) = fake_desktop_mcp_provider().await;
    crate::http::DESKTOP_TEST_RESOURCE
        .scope(provider, async {
            let server = McpClientManager::connect_one(
                "gmail",
                &config,
                Arc::clone(&manager.pending_oauth_urls),
                Arc::clone(&manager.oauth),
                OAuthHandshakeAction::Refresh,
                None,
            )
            .await
            .expect("synthetic provider connects");
            manager.servers.write().await.insert(
                "gmail".into(),
                SupervisorHandle::connected_from_source(server, true),
            );

            let pinned = manager
                .bind_ember_native_oauth("gmail", RESOURCE, grant_id)
                .await
                .expect("exact Ember candidate binds");
            let tools = manager
                .bound_tool_definitions(&pinned)
                .await
                .expect("bound list uses the pin");
            let list_schema = tools
                .iter()
                .find(|tool| tool.name == "messages.list")
                .expect("synthetic list tool")
                .input_schema
                .clone();
            let result = manager
                .call_tool_once_bound(&pinned, "messages.list", json!({}), list_schema)
                .await
                .expect("bound list tool call succeeds");
            assert!(result.contains("synthetic result"));

            assert!(
                manager
                    .bind_native_oauth("gmail", RESOURCE, grant_id)
                    .await
                    .is_none(),
                "a Desktop-bound grant is not admitted to named-server dispatch"
            );

            let broader =
                CONFIG_TEXT.replace(SCOPES[0], &format!("{} {}", SCOPES[0], BROADER_SCOPE));
            std::fs::write(&config_path, broader).unwrap();
            assert!(
                matches!(
                    manager.bound_tool_definitions(&pinned).await,
                    Err(McpOneShotError::NotDispatched(_))
                ),
                "changed scope set invalidates the existing pin before provider I/O"
            );
            std::fs::write(&config_path, CONFIG_TEXT).unwrap();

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
            assert!(
                matches!(
                    manager.bound_tool_definitions(&pinned).await,
                    Err(McpOneShotError::NotDispatched(_))
                ),
                "credential replacement invalidates the pin before provider I/O"
            );

            manager.disable_server("gmail").await;
            assert!(matches!(
                manager.bound_tool_definitions(&pinned).await,
                Err(McpOneShotError::NotDispatched(_))
            ));
        })
        .await;

    stop.send(()).unwrap();
    let requests = phoenix_time::timer::timeout(std::time::Duration::from_secs(30), requests)
        .await
        .expect("synthetic provider observed the expected script")
        .unwrap();
    assert!(
        requests.iter().all(|request| {
            request.contains("Host: 127.0.0.1:") || request.contains("host: 127.0.0.1:")
        }),
        "all traffic stays on the synthetic loopback provider"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.contains("\"method\":\"tools/call\""))
            .count(),
        1,
        "denied named/disabled dispatches do not reach the provider"
    );
}

#[tokio::test]
async fn ready_desktop_replacement_keeps_the_guard_and_retires_the_old_ember_pin() {
    exercise_ready_desktop_replacement(ReplacementEvent::AfterInstall, token_reply()).await;
}

#[tokio::test]
async fn ready_desktop_replacement_rejects_missing_refresh_credential() {
    let mut reply = token_reply();
    reply.as_object_mut().unwrap().remove("refresh_token");
    exercise_ready_desktop_replacement(ReplacementEvent::AfterInstall, reply).await;
}

#[tokio::test]
async fn ready_desktop_replacement_rejects_blank_refresh_credential() {
    let mut reply = token_reply();
    reply["refresh_token"] = json!("  \t");
    exercise_ready_desktop_replacement(ReplacementEvent::AfterInstall, reply).await;
}

#[tokio::test]
async fn ready_desktop_replacement_refuses_a_changed_sidecar_before_dispatch() {
    exercise_ready_desktop_replacement(ReplacementEvent::DuringExchange, token_reply()).await;
}

#[tokio::test]
async fn ready_desktop_replacement_status_invalidates_a_link_after_source_change() {
    exercise_ready_desktop_replacement(ReplacementEvent::BeforeCallback, token_reply()).await;
}

#[tokio::test]
async fn ready_desktop_replacement_rechecks_predecessor_at_save() {
    for event in [
        ReplacementEvent::PredecessorRejectedAtSave,
        ReplacementEvent::PredecessorExpiredAtSave,
    ] {
        exercise_ready_desktop_replacement(event, token_reply()).await;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplacementEvent {
    PredecessorRejectedAtSave,
    PredecessorExpiredAtSave,
    BeforeCallback,
    DuringExchange,
    AfterInstall,
}

#[allow(clippy::too_many_lines)]
async fn exercise_ready_desktop_replacement(change: ReplacementEvent, reply: Value) {
    let (_dir, config_path, _) = fixture();
    let callback = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = callback.local_addr().unwrap().port();
    std::fs::write(
        &config_path,
        CONFIG_TEXT.replace(":43123/", &format!(":{port}/")),
    )
    .unwrap();
    let manager = Arc::new(McpClientManager::new());
    manager.set_oauth_redirect_base("http://127.0.0.1:8031".into());
    manager.set_gmail_desktop_config_path(config_path.clone());
    manager.set_native_oauth_config_reader(Arc::new({
        let path = config_path.clone();
        move || {
            McpClientManager::parse_native_mcp_config(&std::fs::read_to_string(&path).ok()?, &path)
                .ok()
        }
    }));
    let config = manager
        .read_trusted_native_config()
        .unwrap()
        .remove("gmail")
        .unwrap();
    let GmailDesktopMode::Bound(binding) = crate::gmail_desktop_mode(&config) else {
        panic!("synthetic Desktop credential was not bound");
    };
    let store = Arc::new(crate::oauth::MemoryOAuthStore::default());
    manager.set_oauth_store(store.clone());
    let predecessor = store
        .replace_token(&OAuthTokenWrite {
            consent_request: None,
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
            expires_at: i64::MAX,
            ..token(binding)
        })
        .await
        .unwrap();
    let expects_replacement = change == ReplacementEvent::AfterInstall
        && reply["refresh_token"]
            .as_str()
            .is_some_and(|refresh_token| !refresh_token.trim().is_empty());
    let (provider, stop, requests) = fake_desktop_mcp_provider().await;
    let sidecar = config_path.with_file_name("gmail-desktop-client.json");
    crate::http::DESKTOP_TEST_RESOURCE
        .scope(provider, async {
            let server = McpClientManager::connect_one(
                "gmail",
                &config,
                Arc::clone(&manager.pending_oauth_urls),
                Arc::clone(&manager.oauth),
                OAuthHandshakeAction::Refresh,
                None,
            )
            .await
            .expect("synthetic predecessor connects");
            if matches!(
                change,
                ReplacementEvent::PredecessorRejectedAtSave | ReplacementEvent::PredecessorExpiredAtSave
            ) {
                let installed = Arc::clone(&server.oauth_bearer);
                *store.before_ready_write_guard.lock().unwrap() = Some(Box::new(move || {
                    let mut installed = installed.write().unwrap();
                    let bearer = installed.as_mut().unwrap();
                    match change {
                        ReplacementEvent::PredecessorRejectedAtSave => bearer.rejected = true,
                        ReplacementEvent::PredecessorExpiredAtSave => bearer.expires_at = Some(1),
                        ReplacementEvent::BeforeCallback | ReplacementEvent::DuringExchange | ReplacementEvent::AfterInstall => unreachable!(),
                    }
                }));
            }
            manager.servers.write().await.insert(
                "gmail".into(),
                SupervisorHandle::connected_from_source(server, true),
            );
            let pin = manager
                .bind_ember_native_oauth("gmail", RESOURCE, predecessor)
                .await
                .unwrap();
            assert!(
                manager
                    .begin_ready_reauthorization("gmail", None)
                    .await
                    .is_err()
            );
            let (origin, discovery) = fake_discovery().await;
            drop(callback);
            let start = crate::oauth::GMAIL_DESKTOP_TEST_DISCOVERY_ORIGIN
                .scope(
                    origin,
                    manager.begin_ready_reauthorization("gmail", Some(predecessor)),
                )
                .await
                .expect("exact predecessor permits consent");
            await_discovery(discovery).await;
            assert!(manager.bound_tool_definitions(&pin).await.is_ok());
            let authorization_url = reqwest::Url::parse(&start.authorization_url).unwrap();
            let query: std::collections::HashMap<_, _> = authorization_url
                .query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect();
            assert_eq!(query.get("prompt").map(String::as_str), Some("consent select_account"));
            assert_eq!(
                query.get("access_type").map(String::as_str),
                Some("offline")
            );
            let state = query.get("state").unwrap().clone();
            if change == ReplacementEvent::BeforeCallback {
                use crate::ReadyReauthorizationStatus::{NoPendingAttempt, Pending, Unavailable};

                let pending = Pending {
                    ready_reauthorization_attempt_id: start.attempt_id,
                };
                let status = manager.status_with_owner_replacement(true).await;
                assert_eq!(status[0].ready_reauthorization, pending);
                store
                    .fail_next_token_read
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let unavailable = manager.status_with_owner_replacement(true).await;
                assert_eq!(unavailable[0].ready_reauthorization, Unavailable);
                assert!(!unavailable[0].can_reauthorize);
                let restored = manager.status_with_owner_replacement(true).await;
                assert_eq!(restored[0].ready_reauthorization, pending);
                std::fs::remove_file(&sidecar).unwrap();
                let status = manager.status_with_owner_replacement(true).await;
                assert_eq!(status[0].state, crate::McpConnState::Ready);
                assert_eq!(status[0].ready_reauthorization, NoPendingAttempt);
                assert!(!manager.oauth.pending.lock().unwrap().contains_key("gmail"));
                assert_eq!(
                    store.token("gmail").await.unwrap().unwrap().grant_id,
                    predecessor
                );
                return;
            }
            let (endpoint, request) = fake_endpoint(reply, {
                let sidecar = sidecar.clone();
                move || {
                    if change == ReplacementEvent::DuringExchange {
                        std::fs::remove_file(sidecar).unwrap();
                    }
                }
            })
            .await;
            let completed = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
                .scope(
                    endpoint,
                    manager.complete_oauth_authorization_with_grant(
                        &state,
                        "fixture-code",
                        Some(ISSUER),
                    ),
                )
                .await;
            assert!(
                await_request(request)
                    .await
                    .contains("grant_type=authorization_code")
            );
            let saved = store.token("gmail").await.unwrap().unwrap();
            if !expects_replacement {
                assert!(store.before_ready_write_guard.lock().unwrap().is_none());
                assert!(
                    completed.is_err(),
                    "refused replacement must not produce an exact-save result"
                );
                assert_eq!(saved.grant_id, predecessor);
                assert_eq!(saved.token.refresh_token.as_deref(), Some("old-refresh"));
                assert_eq!(saved.token.access_token, "old-access");
                let original = manager.servers.read().await["gmail"].snapshot();
                let SupervisorState::Ready(original) = original.state else {
                    panic!("refused replacement must not retire the predecessor");
                };
                assert_eq!(original.oauth_bearer.read().unwrap().as_ref().unwrap().grant_id, predecessor);
                return;
            }
            let completed = completed.unwrap();
            assert_eq!(completed.native_grant_id, Some(saved.grant_id));
            assert_ne!(saved.grant_id, predecessor);
            assert_eq!(saved.token.gmail_desktop_binding, Some(binding));
            assert_eq!(saved.token.scopes, SCOPES.map(str::to_owned));
            assert_eq!(saved.token.refresh_token.as_deref(), Some("new-refresh"));
            assert!(manager.bound_tool_definitions(&pin).await.is_err());
            let installed = manager
                .bind_ember_native_oauth("gmail", RESOURCE, saved.grant_id)
                .await
                .unwrap();
            assert!(manager.bound_tool_definitions(&installed).await.is_ok());
            let servers = manager.servers.read().await;
            let SupervisorState::Ready(server) = servers["gmail"].snapshot().state else {
                panic!("validated replacement was not installed");
            };
            drop(servers);
            let bearer = server.oauth_bearer.read().unwrap().clone().unwrap();
            assert!(bearer.can_dispatch());

            let expired = OAuthTokenWrite {
                consent_request: None,
                scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
                expires_at: 1,
                ..saved.token.clone()
            };
            assert!(store.refresh_token(saved.grant_id, &expired).await.unwrap());
            let refresh_reply = json!({"access_token": "refreshed-access", "expires_in": 3600, "token_type": "Bearer"});
            let (refresh_endpoint, refresh_request) = fake_endpoint(refresh_reply, || {}).await;
            let refreshed = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
                .scope(refresh_endpoint, restore_bearer(&manager.oauth, &config))
                .await
                .expect("replacement grant refreshes with its new credential");
            assert_eq!(refreshed.access_token, "refreshed-access");
            let refresh_wire = await_request(refresh_request).await;
            assert!(refresh_wire.contains("grant_type=refresh_token"));
            assert!(refresh_wire.contains("refresh_token=new-refresh"));
            let after_refresh = store.token("gmail").await.unwrap().unwrap();
            assert_eq!(after_refresh.grant_id, saved.grant_id);
            assert_eq!(after_refresh.token.gmail_desktop_binding, Some(binding));
            assert_eq!(after_refresh.token.scopes, SCOPES.map(str::to_owned));
            assert_eq!(
                after_refresh.token.refresh_token.as_deref(),
                Some("new-refresh")
            );
            std::fs::remove_file(&sidecar).unwrap();
            assert!(!bearer.can_dispatch());
        })
        .await;
    stop.send(()).unwrap();
    let requests = await_http(requests).await;
    assert_eq!(
        requests
            .iter()
            .any(|wire| has_authorization_header(wire, "Bearer new-access")),
        expects_replacement
            || matches!(
                change,
                ReplacementEvent::PredecessorRejectedAtSave
                    | ReplacementEvent::PredecessorExpiredAtSave
            )
    );
}

fn has_authorization_header(wire: &str, expected: &str) -> bool {
    let (headers, _) = wire.split_once("\r\n\r\n").unwrap_or((wire, ""));
    headers.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("authorization") && value.trim() == expected
        })
    })
}

async fn fail_bound_call_and_claim_pinned_recovery(
    manager: &Arc<McpClientManager>,
    handle: &SupervisorHandle,
    binding: &crate::McpConnectionBinding,
    arguments: Value,
    schema: Value,
) -> (crate::NativeGrantPin, crate::supervisor::RecoveryPermit) {
    let gate = manager.oauth.mutation_gate("gmail");
    let serial = gate.lock().await;
    let attempt = manager
        .call_tool_once_bound(binding, "messages.list", arguments, schema)
        .await;
    assert!(
        matches!(attempt, Err(crate::McpOneShotError::Uncertain(_))),
        "dispatched bound failure must surface as uncertain without replaying"
    );
    let pin = binding
        .native_grant
        .expect("Ember pin carries native grant");
    let crate::supervisor::RecoveryClaim::Leader(permit) =
        handle.claim_pinned_recovery(binding.epoch).await
    else {
        panic!("claim in-task pinned recovery");
    };
    drop(serial);
    phoenix_time::timer::timeout(
        phoenix_time::Duration::from_secs(5),
        manager.await_background_tasks(),
    )
    .await
    .expect("parked background recovery follower settles cleanly");
    (pin, permit)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn ember_gmail_desktop_pin_refresh_and_reconnect_preserve_grant_and_reject_broader_scopes() {
    use crate::{oauth::MemoryOAuthStore, ConnectionFence, McpOneShotError, PinnedRecoveryStep};
    use std::sync::atomic::{AtomicBool, Ordering};

    let (_dir, config_path, _) = fixture();
    let manager = Arc::new(McpClientManager::new());
    manager.set_gmail_desktop_config_path(config_path.clone());
    let source_hidden = Arc::new(AtomicBool::new(false));
    manager.set_native_oauth_config_reader(Arc::new({
        let hidden = Arc::clone(&source_hidden);
        let path = config_path.clone();
        move || {
            if hidden.load(Ordering::SeqCst) {
                return None;
            }
            McpClientManager::parse_native_mcp_config(&std::fs::read_to_string(&path).ok()?, &path)
                .ok()
        }
    }));
    let config = manager
        .read_trusted_native_config()
        .unwrap()
        .remove("gmail")
        .unwrap();
    let GmailDesktopMode::Bound(binding_id) = crate::gmail_desktop_mode(&config) else {
        panic!("trusted-source loading binds the synthetic credential");
    };
    let stored = OAuthTokenWrite {
        consent_request: None,
        scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
        expires_at: i64::MAX,
        ..token(binding_id)
    };
    let store = Arc::new(MemoryOAuthStore::default());
    manager.set_oauth_store(store.clone());
    let grant_id = manager.oauth.store().replace_token(&stored).await.unwrap();

    let faults = Arc::new(DesktopProviderFaults::default());
    let (provider, stop, requests) =
        fake_desktop_mcp_provider_with_faults(Arc::clone(&faults)).await;
    crate::http::DESKTOP_TEST_RESOURCE
        .scope(provider, async {
            let server = McpClientManager::connect_one(
                "gmail",
                &config,
                Arc::clone(&manager.pending_oauth_urls),
                Arc::clone(&manager.oauth),
                OAuthHandshakeAction::Refresh,
                None,
            )
            .await
            .expect("synthetic provider connects");
            let handle = SupervisorHandle::connected_from_source(server, true);
            manager
                .servers
                .write()
                .await
                .insert("gmail".into(), handle.clone());

            let initial_pin = manager
                .bind_ember_native_oauth("gmail", RESOURCE, grant_id)
                .await
                .expect("exact Ember candidate binds");
            let list_schema = manager
                .bound_tool_definitions(&initial_pin)
                .await
                .expect("bound list uses the pin")
                .into_iter()
                .find(|tool| tool.name == "messages.list")
                .expect("synthetic list tool")
                .input_schema;

            // 1. Bound call rejection triggers pinned Desktop refresh + reconnect,
            //    preserving grant_id and rotating the refresh token without replay.
            faults.reject_tool_calls.store(true, Ordering::SeqCst);
            let (pin, permit) = fail_bound_call_and_claim_pinned_recovery(
                &manager,
                &handle,
                &initial_pin,
                json!({"phase": "stale-bearer"}),
                list_schema.clone(),
            )
            .await;
            faults.reject_tool_calls.store(false, Ordering::SeqCst);

            let rotated_reply = json!({
                "access_token": "retained-expired-access",
                "refresh_token": "retained-refresh",
                "expires_in": 3600,
                "token_type": "Bearer",
            });
            // Lose provenance only after the one-shot endpoint consumes the predecessor.
            let hidden = Arc::clone(&source_hidden);
            let (refresh_endpoint, refresh_request) = fake_endpoint(rotated_reply, move || {
                hidden.store(true, Ordering::SeqCst);
            })
            .await;
            store.fail_next_refresh_write.store(true, Ordering::SeqCst);
            for hide_during_exchange in [true, false] {
                let mut fence = ConnectionFence::new(
                    manager.oauth.mutation_gate("gmail"),
                    Some((handle.clone(), permit.epoch)),
                )
                .await;
                let failed = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
                    .scope(
                        refresh_endpoint.clone(),
                        manager.connect_pinned(
                            "gmail",
                            &permit.config,
                            pin,
                            PinnedRecoveryStep::Refresh,
                            &mut fence,
                        ),
                    )
                    .await;
                let Err(failure) = failed else {
                    panic!("failed persistence must not publish the refresh");
                };
                if hide_during_exchange {
                    assert!(failure.retry.is_none());
                    assert!(store.fail_next_refresh_write.load(Ordering::SeqCst));
                    assert!(source_hidden.swap(false, Ordering::SeqCst));
                    let retained = manager.oauth.unpersisted_refresh_tokens.lock().unwrap();
                    let pending = retained.get("gmail").expect("retain before rechecking");
                    assert_eq!(pending.predecessor, grant_id);
                    assert_eq!(
                        pending.token.refresh_token.as_deref(),
                        Some("retained-refresh")
                    );
                    continue;
                }
                assert!(!store.fail_next_refresh_write.load(Ordering::SeqCst));
                assert!(matches!(
                    failure.retry.unwrap().action,
                    OAuthHandshakeAction::Pinned(_, PinnedRecoveryStep::Refresh)
                ));
            }
            let saved_before_retry = manager.oauth.store().token("gmail").await.unwrap().unwrap();
            assert_eq!(saved_before_retry.grant_id, grant_id);
            assert_eq!(
                saved_before_retry.token.refresh_token.as_deref(),
                Some("old-refresh")
            );
            let refresh_wire = await_request(refresh_request).await;
            // Model a store outage that outlasts the retained access token.
            manager
                .oauth
                .unpersisted_refresh_tokens
                .lock()
                .unwrap()
                .get_mut("gmail")
                .expect("successful rotation is retained after a store error")
                .token
                .expires_at = 0;
            {
                let mut fence = ConnectionFence::new(
                    manager.oauth.mutation_gate("gmail"),
                    Some((handle.clone(), permit.epoch)),
                )
                .await;
                // The one-shot endpoint has closed. Do not exchange the spent token.
                let result = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
                    .scope(
                        refresh_endpoint,
                        manager.connect_pinned(
                            "gmail",
                            &permit.config,
                            pin,
                            PinnedRecoveryStep::Refresh,
                            &mut fence,
                        ),
                    )
                    .await;
                let Err(failure) = result else {
                    panic!("an expired access token must not connect");
                };
                assert!(matches!(
                    failure.retry.unwrap().action,
                    OAuthHandshakeAction::Pinned(_, PinnedRecoveryStep::Refresh)
                ));
            }
            let saved_rotation = manager.oauth.store().token("gmail").await.unwrap().unwrap();
            assert_eq!(saved_rotation.grant_id, grant_id);
            assert!(saved_rotation.is_expired());
            assert_eq!(
                saved_rotation.token.refresh_token.as_deref(),
                Some("retained-refresh")
            );
            let (next_endpoint, next_request) = fake_endpoint(
                json!({
                    "access_token": "rotated-access",
                    "refresh_token": "rotated-refresh",
                    "expires_in": 3600,
                    "token_type": "Bearer",
                }),
                || {},
            )
            .await;
            crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
                .scope(next_endpoint, async {
                    manager
                        .connect_actor_owned(
                            "gmail",
                            &permit.config,
                            &handle,
                            permit.epoch,
                            OAuthHandshakeAction::Pinned(pin, PinnedRecoveryStep::Refresh),
                            None,
                        )
                        .await
                        .expect("pinned Desktop refreshes the saved rotation and reconnects");
                })
                .await;
            assert!(await_request(next_request)
                .await
                .contains("refresh_token=retained-refresh"));
            for expected in [
                "grant_type=refresh_token",
                "refresh_token=old-refresh",
                "client_id=desktop-client",
                "client_secret=fixture-secret",
            ] {
                assert!(refresh_wire.contains(expected), "missing {expected}");
            }

            let saved = manager
                .oauth
                .store()
                .token("gmail")
                .await
                .unwrap()
                .expect("refreshed grant remains persisted");
            assert_eq!(saved.grant_id, grant_id);
            assert_eq!(saved.token.gmail_desktop_binding, Some(binding_id));
            assert_eq!(saved.token.access_token, "rotated-access");
            assert_eq!(
                saved.token.refresh_token.as_deref(),
                Some("rotated-refresh")
            );
            assert_eq!(saved.token.scopes, SCOPES);
            assert!(manager
                .oauth
                .unpersisted_refresh_tokens
                .lock()
                .unwrap()
                .is_empty());

            assert!(
                matches!(
                    manager
                        .call_tool_once_bound(
                            &initial_pin,
                            "messages.list",
                            json!({"phase": "stale-pin"}),
                            list_schema.clone(),
                        )
                        .await,
                    Err(McpOneShotError::NotDispatched(_))
                ),
                "pre-refresh epoch binding must not dispatch after reconnect"
            );

            let refreshed_pin = manager
                .bind_ember_native_oauth("gmail", RESOURCE, grant_id)
                .await
                .expect("preserved grant ID re-binds after refresh");
            assert!(refreshed_pin.epoch > initial_pin.epoch);
            let after_refresh = manager
                .call_tool_once_bound(
                    &refreshed_pin,
                    "messages.list",
                    json!({"phase": "after-refresh"}),
                    list_schema.clone(),
                )
                .await
                .expect("bound call succeeds with rotated access token");
            assert!(after_refresh.contains("synthetic result"));

            // 2. Transport disconnect on a bound call reconnects the pinned Desktop
            //    session without exchanging tokens or replaying, preserving grant_id
            //    and the rotated refresh token.
            faults.drop_tool_calls.store(true, Ordering::SeqCst);
            let (pin, permit) = fail_bound_call_and_claim_pinned_recovery(
                &manager,
                &handle,
                &refreshed_pin,
                json!({"phase": "dropped-transport"}),
                list_schema.clone(),
            )
            .await;
            faults.drop_tool_calls.store(false, Ordering::SeqCst);

            manager
                .connect_actor_owned(
                    "gmail",
                    &permit.config,
                    &handle,
                    permit.epoch,
                    OAuthHandshakeAction::Pinned(pin, PinnedRecoveryStep::Reconnect),
                    None,
                )
                .await
                .expect("pinned Desktop session reconnects with existing rotated bearer");

            let saved_after_reconnect = manager
                .oauth
                .store()
                .token("gmail")
                .await
                .unwrap()
                .expect("grant preserved across reconnect");
            assert_eq!(saved_after_reconnect.grant_id, grant_id);
            assert_eq!(saved_after_reconnect.token.access_token, "rotated-access");
            assert_eq!(
                saved_after_reconnect.token.refresh_token.as_deref(),
                Some("rotated-refresh")
            );

            let reconnected_pin = manager
                .bind_ember_native_oauth("gmail", RESOURCE, grant_id)
                .await
                .expect("preserved grant ID re-binds after reconnect");
            assert!(reconnected_pin.epoch > refreshed_pin.epoch);
            let after_reconnect = manager
                .call_tool_once_bound(
                    &reconnected_pin,
                    "messages.list",
                    json!({"phase": "after-reconnect"}),
                    list_schema.clone(),
                )
                .await
                .expect("bound call succeeds after pinned reconnect");
            assert!(after_reconnect.contains("synthetic result"));

            // 3. Refresh reply with increased scopes is rejected without persistence,
            //    installation, handshake, or tool call replay.
            faults.reject_tool_calls.store(true, Ordering::SeqCst);
            let (pin, permit) = fail_bound_call_and_claim_pinned_recovery(
                &manager,
                &handle,
                &reconnected_pin,
                json!({"phase": "before-broader-refresh"}),
                list_schema.clone(),
            )
            .await;
            faults.reject_tool_calls.store(false, Ordering::SeqCst);

            let broader_reply = json!({
                "access_token": "broader-access",
                "refresh_token": "broader-refresh",
                "expires_in": 3600,
                "token_type": "Bearer",
                "scope": broader_scope(),
            });
            let (broader_endpoint, broader_request) = fake_endpoint(broader_reply, || {}).await;
            let broader_outcome = crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
                .scope(broader_endpoint, async {
                    manager
                        .connect_actor_owned(
                            "gmail",
                            &permit.config,
                            &handle,
                            permit.epoch,
                            OAuthHandshakeAction::Pinned(pin, PinnedRecoveryStep::Refresh),
                            None,
                        )
                        .await
                })
                .await;
            assert!(
                broader_outcome.is_err(),
                "increased refresh scopes must fail pinned Desktop recovery"
            );
            let broader_wire = await_request(broader_request).await;
            assert!(
                broader_wire.contains("refresh_token=rotated-refresh"),
                "second refresh must present the rotated refresh token"
            );

            assert!(
                manager
                    .oauth
                    .store()
                    .token("gmail")
                    .await
                    .unwrap()
                    .is_none(),
                "rejected broader refresh retires the grant without persisting increased scopes"
            );
            assert!(manager
                .oauth
                .unpersisted_refresh_tokens
                .lock()
                .unwrap()
                .is_empty());
            assert!(matches!(handle.snapshot().state, SupervisorState::Failed));
            assert!(manager
                .bind_ember_native_oauth("gmail", RESOURCE, grant_id)
                .await
                .is_none());
            assert!(matches!(
                manager
                    .call_tool_once_bound(
                        &reconnected_pin,
                        "messages.list",
                        json!({"phase": "after-broader-rejection"}),
                        list_schema,
                    )
                    .await,
                Err(McpOneShotError::NotDispatched(_))
            ));

            manager.shutdown().await;
        })
        .await;

    stop.send(()).unwrap();
    let requests = await_http(requests).await;
    assert!(
        requests.iter().all(|request| {
            request.contains("Host: 127.0.0.1:") || request.contains("host: 127.0.0.1:")
        }),
        "all traffic stays on the synthetic loopback provider"
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("retained-expired-access")),
        "expired access token is never sent to the MCP provider"
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("broader-access")),
        "rejected broader token is never installed or sent to the provider"
    );
    for unsent in ["stale-pin", "after-broader-rejection"] {
        assert!(
            requests.iter().all(|request| !request.contains(unsent)),
            "denied bound call '{unsent}' must not reach the provider"
        );
    }
    let tool_calls: Vec<_> = requests
        .iter()
        .filter(|request| request.contains("\"method\":\"tools/call\""))
        .collect();
    assert_eq!(
        tool_calls.len(),
        5,
        "failed bound calls must never be replayed during refresh or reconnect"
    );
    assert!(tool_calls[0].contains("stale-bearer"));
    assert!(has_authorization_header(tool_calls[0], "Bearer old-access"));
    for (call, phase) in [
        (tool_calls[1], "after-refresh"),
        (tool_calls[2], "dropped-transport"),
        (tool_calls[3], "after-reconnect"),
        (tool_calls[4], "before-broader-refresh"),
    ] {
        assert!(call.contains(phase), "expected phase {phase}");
        assert!(has_authorization_header(call, "Bearer rotated-access"));
    }
}
