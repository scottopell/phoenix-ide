use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};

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
    sync::{OnceCell, Semaphore},
};

use super::{auth::OwnerIngress, AppState};

pub(super) const PATH: &str = "/api/dictation";
const MAX_BYTES: usize = 60 * 16_000 * 2;
const PRIVATE: [(header::HeaderName, &str); 1] = [(header::CACHE_CONTROL, "no-store")];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
enum SpeechModel {
    #[serde(rename = "whisper-large-v3-turbo")]
    Turbo,
    #[serde(rename = "whisper-large-v3")]
    Large,
}

impl SpeechModel {
    fn id(self) -> &'static str {
        match self {
            Self::Turbo => "whisper-large-v3-turbo",
            Self::Large => "whisper-large-v3",
        }
    }
    fn directory(self) -> &'static str {
        match self {
            Self::Turbo => "PHOENIX_DICTATION_MLX_TURBO_DIR",
            Self::Large => "PHOENIX_DICTATION_MLX_LARGE_V3_DIR",
        }
    }
    fn weights(self) -> &'static str {
        match self {
            Self::Turbo => "weights.safetensors",
            Self::Large => "weights.npz",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    model: SpeechModel,
}

struct Mlx {
    python: PathBuf,
    model: PathBuf,
    variant: SpeechModel,
    loaded: OnceCell<()>,
    slot: Arc<Semaphore>,
}

type Models = Arc<Vec<Mlx>>;

impl Mlx {
    fn configured() -> Models {
        let mut models = Vec::new();
        let slot = Arc::new(Semaphore::new(1));
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            if let Some(python) = std::env::var_os("PHOENIX_DICTATION_MLX_PYTHON")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            {
                for id in [SpeechModel::Turbo, SpeechModel::Large] {
                    if let Some(model) = std::env::var_os(id.directory())
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                    {
                        models.push(Self {
                            python: python.clone(),
                            model,
                            variant: id,
                            loaded: OnceCell::new(),
                            slot: slot.clone(),
                        });
                    }
                }
            }
        }
        Arc::new(models)
    }

    fn present(&self) -> bool {
        self.python.is_file()
            && self.model.join("config.json").is_file()
            && self.model.join(self.variant.weights()).is_file()
    }

    async fn ready(&self) -> bool {
        self.present()
            && self
                .loaded
                .get_or_try_init(|| async { self.run(&[]).await.map(|_| ()) })
                .await
                .is_ok()
    }

    async fn run(&self, pcm: &[u8]) -> Result<String, StatusCode> {
        let _slot = self
            .slot
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        phoenix_time::timer::timeout(Duration::from_secs(45), self.invoke(pcm))
            .await
            .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }

    async fn invoke(&self, pcm: &[u8]) -> std::io::Result<String> {
        let home = tempfile::tempdir()?;
        let mut child = Command::new(&self.python)
            .args(["-IB", "-c", include_str!("dictation/mlx.py")])
            .arg(&self.model)
            .arg(self.variant.id())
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
}
#[derive(Serialize)]
struct Transcript {
    text: String,
}

pub(super) fn route() -> MethodRouter<AppState> {
    get(availability)
        .post(transcribe)
        .layer::<_, std::convert::Infallible>(DefaultBodyLimit::max(MAX_BYTES))
        .layer(Extension(Mlx::configured()))
}

async fn availability(
    Extension(owner): Extension<OwnerIngress>,
    Extension(host): Extension<Models>,
) -> impl axum::response::IntoResponse {
    let mut models = Vec::new();
    if matches!(owner, OwnerIngress::CredentialVerified) {
        for candidate in host.iter() {
            if candidate.ready().await {
                models.push(candidate.variant);
            }
        }
    }
    (PRIVATE, Json(Availability { models }))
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
    let mlx = host
        .iter()
        .find(|candidate| candidate.variant == selection.model)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if headers
        .get(header::CONTENT_TYPE)
        .is_none_or(|value| value != "application/octet-stream")
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    if body.is_empty() || !body.len().is_multiple_of(2) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !mlx.present() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let text = mlx.run(&body).await?;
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
        if Mlx::configured().is_empty() {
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
    #[ignore = "requires operator-supplied offline MLX runtime, snapshot and synthetic PCM only"]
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
        for name in ["whisper-large-v3-turbo", "whisper-large-v3"] {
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
