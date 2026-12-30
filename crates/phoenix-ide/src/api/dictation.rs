use std::{io, path::PathBuf, process::Stdio, sync::Arc, time::Duration};

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Query},
    http::{header, HeaderMap, StatusCode},
    routing::{get, MethodRouter},
    Extension, Json,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    sync::{Mutex, OnceCell, Semaphore},
};

use super::{auth::OwnerIngress, AppState};

mod gguf;

pub(super) const PATH: &str = "/api/dictation";
const MAX_BYTES: usize = 60 * 16_000 * 2;
const PRIVATE: [(header::HeaderName, &str); 1] = [(header::CACHE_CONTROL, "no-store")];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
enum SpeechModel {
    #[serde(rename = "whisper-large-v3-turbo")]
    Turbo,
    #[serde(rename = "whisper-large-v3")]
    Large,
    #[serde(rename = "cohere-transcribe-03-2026")]
    Cohere,
    #[serde(rename = "whisper-large-v3-turbo-gguf")]
    TurboGguf,
}

impl SpeechModel {
    fn id(self) -> &'static str {
        match self {
            Self::Turbo => "whisper-large-v3-turbo",
            Self::Large => "whisper-large-v3",
            Self::Cohere => "cohere-transcribe-03-2026",
            Self::TurboGguf => "whisper-large-v3-turbo-gguf",
        }
    }

    fn max_bytes(self) -> usize {
        match self {
            Self::Turbo | Self::Large => MAX_BYTES,
            Self::Cohere | Self::TurboGguf => 25 * 16_000 * 2,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    model: SpeechModel,
}

enum Worker {
    Turbo {
        python: PathBuf,
        snapshot: PathBuf,
    },
    Large {
        python: PathBuf,
        snapshot: PathBuf,
    },
    Bundled {
        variant: gguf::Variant,
        source: gguf::Source,
        checked: Mutex<Option<gguf::Snapshot>>,
        session: gguf::Slot,
    },
}

struct LocalModel {
    worker: Worker,
    loaded: OnceCell<()>,
    slot: Arc<Semaphore>,
}

type Models = Arc<Vec<LocalModel>>;

impl LocalModel {
    fn configured() -> Models {
        let mut models = Vec::new();
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            let slot = Arc::new(Semaphore::new(1));
            let path = |key: &str| {
                std::env::var_os(key)
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
            };
            let mut register = |worker| {
                models.push(Self {
                    worker,
                    loaded: OnceCell::new(),
                    slot: slot.clone(),
                });
            };
            if let Some(python) = path("PHOENIX_DICTATION_MLX_PYTHON") {
                if let Some(snapshot) = path("PHOENIX_DICTATION_MLX_TURBO_DIR") {
                    register(Worker::Turbo {
                        python: python.clone(),
                        snapshot,
                    });
                }
                if let Some(snapshot) = path("PHOENIX_DICTATION_MLX_LARGE_V3_DIR") {
                    register(Worker::Large { python, snapshot });
                }
            }
            let session = gguf::Slot::default();
            let enabled = std::env::var("PHOENIX_DICTATION_GGUF_MODELS").unwrap_or_default();
            for variant in [gguf::Variant::Cohere, gguf::Variant::Turbo] {
                let configured = match variant {
                    gguf::Variant::Cohere => path("PHOENIX_DICTATION_COHERE_GGUF"),
                    gguf::Variant::Turbo => path("PHOENIX_DICTATION_WHISPER_TURBO_GGUF"),
                };
                let source = if let Some(explicit) = configured {
                    gguf::Source::Explicit(explicit)
                } else if enabled
                    .split(',')
                    .any(|id| id.trim() == variant.model().id())
                {
                    let Some(home) = path("HOME") else { continue };
                    let hub = path("HF_HUB_CACHE")
                        .or_else(|| path("HF_HOME").map(|dir| dir.join("hub")))
                        .unwrap_or_else(|| home.join(".cache/huggingface/hub"));
                    gguf::Source::Cache { home, hub }
                } else {
                    continue;
                };
                register(Worker::Bundled {
                    variant,
                    source,
                    session: session.clone(),
                    checked: Mutex::new(None),
                });
            }
        }
        Arc::new(models)
    }

    fn variant(&self) -> SpeechModel {
        match &self.worker {
            Worker::Turbo { .. } => SpeechModel::Turbo,
            Worker::Large { .. } => SpeechModel::Large,
            Worker::Bundled { variant, .. } => variant.model(),
        }
    }

    fn present(&self) -> bool {
        match &self.worker {
            Worker::Turbo { python, snapshot } | Worker::Large { python, snapshot } => {
                let weights = if self.variant() == SpeechModel::Turbo {
                    "weights.safetensors"
                } else {
                    "weights.npz"
                };
                python.is_file()
                    && snapshot.join("config.json").is_file()
                    && snapshot.join(weights).is_file()
            }
            Worker::Bundled {
                source, variant, ..
            } => source.resolve(*variant).is_some(),
        }
    }

    async fn ready(&self) -> bool {
        if let Worker::Bundled {
            source,
            variant,
            checked,
            ..
        } = &self.worker
        {
            let mut loaded = checked.lock().await;
            let Some(snapshot) = source.resolve(*variant) else {
                *loaded = None;
                return false;
            };
            if loaded.as_ref() == Some(&snapshot) {
                return true;
            }
            let Ok(_slot) = self.slot.try_acquire() else {
                return false;
            };
            if matches!(
                phoenix_time::timer::timeout(
                    Duration::from_secs(45),
                    gguf::Slot::probe(*variant, &snapshot)
                )
                .await,
                Ok(Ok(()))
            ) {
                *loaded = Some(snapshot);
                return true;
            }
            *loaded = None;
            return false;
        }
        self.present()
            && self
                .loaded
                .get_or_try_init(|| async {
                    let response = self.run(&[], None).await?;
                    if response != format!("loaded:{}\n", self.variant().id()) {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                    Ok(())
                })
                .await
                .is_ok()
    }

    async fn run(&self, pcm: &[u8], take: Option<uuid::Uuid>) -> Result<String, StatusCode> {
        let _slot = self
            .slot
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        phoenix_time::timer::timeout(Duration::from_secs(45), self.invoke(pcm, take))
            .await
            .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }

    async fn invoke(&self, pcm: &[u8], take: Option<uuid::Uuid>) -> std::io::Result<String> {
        let mut command = match &self.worker {
            Worker::Bundled {
                variant,
                source,
                checked,
                session,
            } => {
                return match session.run(*variant, source, take, pcm).await {
                    Ok((text, snapshot)) => {
                        *checked.lock().await = Some(snapshot);
                        Ok(text)
                    }
                    Err(error) => {
                        if error.kind() != io::ErrorKind::Interrupted {
                            *checked.lock().await = None;
                        }
                        Err(error)
                    }
                };
            }
            Worker::Turbo { python, snapshot } | Worker::Large { python, snapshot } => {
                let mut command = Command::new(python);
                command
                    .args(["-IB", "-c", include_str!("dictation/mlx.py")])
                    .arg(snapshot);
                command
            }
        };
        let home = tempfile::tempdir()?;
        let mut child = command
            .arg(self.variant().id())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", home.path())
            .env("TMPDIR", home.path())
            .env("NUMBA_CACHE_DIR", home.path())
            .env("HF_HUB_OFFLINE", "1")
            .env("HF_HUB_DISABLE_TELEMETRY", "1")
            .env("HF_HUB_DISABLE_IMPLICIT_TOKEN", "1")
            .current_dir(home.path())
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(pcm)
            .await?;
        let output = child.wait_with_output().await?;
        if !output.status.success() || output.stdout.len() > 64 * 1024 {
            return Err(std::io::Error::other("dictation unavailable"));
        }
        String::from_utf8(output.stdout)
            .map_err(|_| std::io::Error::other("invalid dictation output"))
    }
}

#[derive(Serialize)]
struct Availability {
    models: Vec<SpeechModel>,
    reusable: Vec<SpeechModel>,
}
#[derive(Serialize)]
struct Transcript {
    text: String,
}

pub(super) fn route() -> MethodRouter<AppState> {
    get(availability)
        .post(transcribe)
        .layer::<_, std::convert::Infallible>(DefaultBodyLimit::max(MAX_BYTES))
        .layer(Extension(LocalModel::configured()))
}

async fn availability(
    Extension(owner): Extension<OwnerIngress>,
    Extension(host): Extension<Models>,
) -> impl axum::response::IntoResponse {
    let mut models = Vec::new();
    let mut reusable = Vec::new();
    if matches!(owner, OwnerIngress::CredentialVerified) {
        for candidate in host.iter() {
            if candidate.ready().await {
                models.push(candidate.variant());
                if matches!(candidate.worker, Worker::Bundled { .. }) {
                    reusable.push(candidate.variant());
                }
            }
        }
    }
    (PRIVATE, Json(Availability { models, reusable }))
}

async fn transcribe(
    Extension(owner): Extension<OwnerIngress>,
    Extension(host): Extension<Models>,
    Query(selection): Query<Selection>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl axum::response::IntoResponse, StatusCode> {
    if !matches!(owner, OwnerIngress::CredentialVerified) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let selected = host
        .iter()
        .find(|candidate| candidate.variant() == selection.model)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let take = headers
        .get("x-phoenix-dictation-take")
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|s| s.parse::<uuid::Uuid>().ok())
                .ok_or(StatusCode::BAD_REQUEST)
        })
        .transpose()?;
    if let Some(action) = headers.get("x-phoenix-dictation-action") {
        let (
            Some(id),
            Worker::Bundled {
                variant, session, ..
            },
        ) = (take, &selected.worker)
        else {
            return Err(StatusCode::BAD_REQUEST);
        };
        if !body.is_empty() {
            return Err(StatusCode::BAD_REQUEST);
        }
        if action == "end" {
            session.release(id, *variant).await;
        } else if action == "prepare" {
            selected.run(&[], take).await?;
        } else {
            return Err(StatusCode::BAD_REQUEST);
        }
        return Ok((
            PRIVATE,
            Json(Transcript {
                text: String::new(),
            }),
        ));
    }
    if headers
        .get(header::CONTENT_TYPE)
        .is_none_or(|value| value != "application/octet-stream")
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    if body.is_empty() || !body.len().is_multiple_of(2) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if body.len() > selected.variant().max_bytes() {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    if !matches!(selected.worker, Worker::Bundled { .. }) && !selected.ready().await {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let text = selected.run(&body, take).await?;
    if text.trim().is_empty() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    Ok((PRIVATE, Json(Transcript { text })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{
        create_router,
        federation::gate::TEST_OWNER_PASSWORD,
        handlers::hard_delete_cascade_tests::{make_federated_test_state, make_test_state},
    };
    use axum::{
        body::{to_bytes, Body},
        http::Request,
        response::Response,
        Router,
    };
    use tower::ServiceExt;

    async fn request(app: &Router, data: Option<Vec<u8>>, owner: bool) -> Response {
        selected(app, data, owner, "whisper-large-v3-turbo").await
    }
    async fn selected(app: &Router, data: Option<Vec<u8>>, owner: bool, model: &str) -> Response {
        let mut builder = Request::builder().uri(if data.is_some() {
            format!("{PATH}?model={model}")
        } else {
            PATH.to_owned()
        });
        if owner {
            builder = builder.header(
                header::AUTHORIZATION,
                format!("Bearer {TEST_OWNER_PASSWORD}"),
            );
        }
        if data.is_some() {
            builder = builder
                .method("POST")
                .header(header::CONTENT_TYPE, "application/octet-stream");
        }
        app.clone()
            .oneshot(builder.body(Body::from(data.unwrap_or_default())).unwrap())
            .await
            .unwrap()
    }
    async fn json(response: Response) -> serde_json::Value {
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn requires_owner_and_rejects_oversize() {
        let app = create_router(make_federated_test_state().await);
        assert_eq!(
            request(&app, None, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request(&app, Some(vec![0; 2]), false).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request(&app, Some(vec![0; MAX_BYTES + 2]), true)
                .await
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let open = create_router(make_test_state().await);
        assert_eq!(
            json(request(&open, None, false).await).await["models"],
            serde_json::json!([])
        );
        assert_eq!(
            request(&open, Some(vec![0; 2]), false).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            selected(&app, Some(vec![0; 2]), true, "chat")
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        if LocalModel::configured().is_empty() {
            assert_eq!(
                json(request(&app, None, true).await).await["models"],
                serde_json::json!([])
            );
            assert_eq!(
                request(&app, Some(vec![0; 2]), true).await.status(),
                StatusCode::SERVICE_UNAVAILABLE
            );
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[tokio::test]
    #[ignore = "operator-supplied GGUF and built server; no live requests"]
    async fn owner_session_controls_are_bodyless_and_scoped() {
        let app = create_router(make_federated_test_state().await);
        let take = uuid::Uuid::new_v4();
        let model = SpeechModel::Cohere.id();
        let list = json(request(&app, None, true).await).await;
        assert!(list["reusable"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == model));
        let control = |action: &str, owner: bool, data: Vec<u8>| {
            let mut builder = Request::builder()
                .method("POST")
                .uri(format!("{PATH}?model={model}"))
                .header("x-phoenix-dictation-take", take.to_string())
                .header("x-phoenix-dictation-action", action);
            if owner {
                builder = builder.header(
                    header::AUTHORIZATION,
                    format!("Bearer {TEST_OWNER_PASSWORD}"),
                );
            }
            app.clone().oneshot(builder.body(Body::from(data)).unwrap())
        };
        assert_eq!(
            control("prepare", false, vec![]).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            control("prepare", true, vec![1, 2]).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
        for action in ["prepare", "end", "end"] {
            assert_eq!(
                control(action, true, vec![]).await.unwrap().status(),
                StatusCode::OK
            );
        }
    }

    #[test]
    fn cohere_uses_short_ranges_only() {
        let selected: SpeechModel = serde_json::from_str(r#""cohere-transcribe-03-2026""#).unwrap();
        assert_eq!(selected.id(), "cohere-transcribe-03-2026");
        assert_eq!(selected.max_bytes(), 800_000);
        assert_eq!(SpeechModel::Turbo.max_bytes(), MAX_BYTES);
        assert_eq!(SpeechModel::Large.max_bytes(), MAX_BYTES);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[tokio::test]
    #[ignore = "requires operator-supplied offline runtime, local weights and synthetic PCM only"]
    async fn synthetic_mac_owner_roundtrip() {
        let pcm = std::fs::read(std::env::var_os("PHOENIX_TEST_SYNTHETIC_PCM").unwrap()).unwrap();
        let app = create_router(make_federated_test_state().await);
        let expected = std::env::var("PHOENIX_TEST_EXPECT_MODELS")
            .unwrap_or_else(|_| "whisper-large-v3-turbo".to_owned());
        let models: Vec<_> = expected.split(',').filter(|v| !v.is_empty()).collect();
        assert_eq!(
            json(request(&app, None, true).await).await["models"],
            serde_json::json!(models)
        );
        for name in [
            "whisper-large-v3-turbo",
            "whisper-large-v3",
            "cohere-transcribe-03-2026",
        ] {
            if !models.contains(&name) {
                assert_eq!(
                    selected(&app, Some(pcm.clone()), true, name).await.status(),
                    StatusCode::SERVICE_UNAVAILABLE
                );
                continue;
            }
            assert_eq!(
                selected(&app, Some(vec![1]), true, name).await.status(),
                StatusCode::BAD_REQUEST
            );
            assert_eq!(
                selected(&app, Some(vec![0; 32000]), true, name)
                    .await
                    .status(),
                StatusCode::UNPROCESSABLE_ENTITY
            );
            if name == SpeechModel::Cohere.id() {
                assert_eq!(
                    selected(
                        &app,
                        Some(vec![0; SpeechModel::Cohere.max_bytes() + 2]),
                        true,
                        name
                    )
                    .await
                    .status(),
                    StatusCode::PAYLOAD_TOO_LARGE
                );
            }
            let start = phoenix_time::Instant::now();
            let result = json(selected(&app, Some(pcm.clone()), true, name).await).await;
            let text = result["text"].as_str().unwrap().to_lowercase();
            assert!(text.contains("phoenix dictation test") && text.contains("blue pencils"));
            eprintln!(
                "{name} synthetic owner POST succeeded in {:?}",
                start.elapsed()
            );
        }
    }
}
