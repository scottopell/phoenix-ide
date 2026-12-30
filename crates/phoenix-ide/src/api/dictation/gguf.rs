use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::SpeechModel;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Variant {
    Cohere,
    Turbo,
}

impl Variant {
    pub(super) fn model(self) -> SpeechModel {
        match self {
            Self::Cohere => SpeechModel::Cohere,
            Self::Turbo => SpeechModel::TurboGguf,
        }
    }

    pub(super) fn discover(self, home: &Path, cache: &Path) -> Option<PathBuf> {
        let (repo, file, size) = match self {
            Self::Cohere => (
                "cohere-transcribe-03-2026-gguf",
                "cohere-transcribe-03-2026-Q5_K_M.gguf",
                1_770_270_208,
            ),
            Self::Turbo => (
                "whisper-large-v3-turbo-gguf",
                "whisper-large-v3-turbo-Q5_K_M.gguf",
                619_628_096,
            ),
        };
        let valid = |path: &Path| {
            path.metadata()
                .is_ok_and(|m| m.is_file() && m.len() == size)
        };
        let local = home
            .join("Library/Application Support/Phoenix/Dictation")
            .join(file);
        if valid(&local) {
            return Some(local);
        }
        let repo = cache.join(format!("models--handy-computer--{repo}"));
        let snapshot = |rev: &str| {
            if rev.len() != 40 || !rev.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            let path = repo.join("snapshots").join(rev).join(file);
            valid(&path).then_some(path)
        };
        if let Some(path) = std::fs::read_to_string(repo.join("refs/main"))
            .ok()
            .and_then(|rev| snapshot(rev.trim()))
        {
            return Some(path);
        }
        std::fs::read_dir(repo.join("snapshots"))
            .ok()?
            .flatten()
            .filter_map(|entry| snapshot(entry.file_name().to_str()?))
            .min()
    }
}

#[derive(Debug)]
pub(super) enum Source {
    Explicit(PathBuf),
    Cache { home: PathBuf, hub: PathBuf },
}

#[derive(Clone, Eq, PartialEq)]
pub(super) struct Snapshot {
    path: PathBuf,
    modified: phoenix_time::SystemTime,
    length: u64,
    #[cfg(unix)]
    inode: u64,
}

impl Source {
    pub(super) fn resolve(&self, variant: Variant) -> Option<Snapshot> {
        let path = match self {
            Self::Explicit(path) => path.clone(),
            Self::Cache { home, hub } => variant.discover(home, hub)?,
        };
        Snapshot::read(&path)
    }
}

impl Snapshot {
    pub(super) fn read(path: &Path) -> Option<Self> {
        let path = path.canonicalize().ok()?;
        let meta = path.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        Some(Self {
            path,
            modified: meta.modified().ok()?,
            length: meta.len(),
            #[cfg(unix)]
            inode: std::os::unix::fs::MetadataExt::ino(&meta),
        })
    }
}

pub(super) struct Process {
    child: Child,
    take: Uuid,
    variant: Variant,
    expiration: Uuid,
    snapshot: Snapshot,
    _home: tempfile::TempDir,
}

struct Job {
    take: Uuid,
    variant: Variant,
    cancellation: CancellationToken,
}

#[derive(Clone, Default)]
pub(super) struct Slot {
    idle: Arc<Mutex<Option<Process>>>,
    active: Arc<std::sync::Mutex<Option<Job>>>,
}

struct Running<'a>(&'a Slot);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.active.lock().expect("job lock").take();
    }
}

impl Slot {
    pub(super) async fn release(&self, take: Uuid, variant: Variant) {
        {
            let job = self.active.lock().expect("job lock");
            if let Some(job) = job.as_ref() {
                if job.take != take || job.variant != variant {
                    return;
                }
                job.cancellation.cancel();
            }
        }
        let mut slot = self.idle.lock().await;
        if slot
            .as_ref()
            .is_some_and(|p| p.take == take && p.variant == variant)
        {
            slot.take();
        }
    }

    pub(super) async fn probe(variant: Variant, snapshot: &Snapshot) -> io::Result<()> {
        Process::start(variant, snapshot, Uuid::new_v4())
            .await
            .map(drop)
    }

    pub(super) async fn run(
        &self,
        variant: Variant,
        source: &Source,
        take: Option<Uuid>,
        pcm: &[u8],
    ) -> io::Result<(String, Snapshot)> {
        let id = take.unwrap_or_else(Uuid::new_v4);
        let cancel = CancellationToken::new();
        *self.active.lock().expect("job lock") = Some(Job {
            take: id,
            variant,
            cancellation: cancel.clone(),
        });
        let _running = Running(self);
        let mut slot = self.idle.lock().await;
        let snapshot = source
            .resolve(variant)
            .ok_or_else(|| io::Error::other("missing weights"))?;
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "take retired"));
        }
        let previous = slot.take();
        let exchange = async {
            let mut worker = if let Some(worker) =
                previous.filter(|p| p.take == id && p.variant == variant && p.snapshot == snapshot)
            {
                worker
            } else {
                Process::start(variant, &snapshot, id).await?
            };
            let text = if pcm.is_empty() {
                format!("loaded:{}\n", variant.model().id())
            } else {
                worker.transcribe(pcm).await?
            };
            Ok::<_, io::Error>((worker, text))
        };
        let (mut worker, text) = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(io::Error::new(io::ErrorKind::Interrupted, "take retired")),
            result = exchange => result?,
        };
        if take.is_some() {
            let expiration = Uuid::new_v4();
            worker.expiration = expiration;
            *slot = Some(worker);
            let weak = Arc::downgrade(&self.idle);
            tokio::spawn(async move {
                phoenix_time::timer::sleep(Duration::from_secs(90)).await;
                if let Some(slot) = weak.upgrade() {
                    let mut guard = slot.lock().await;
                    if guard.as_ref().is_some_and(|p| p.expiration == expiration) {
                        guard.take();
                    }
                }
            });
        }
        Ok((text, snapshot))
    }
}

impl Process {
    async fn start(variant: Variant, snapshot: &Snapshot, take: Uuid) -> io::Result<Self> {
        #[cfg(not(test))]
        let executable = std::env::current_exe()?;
        #[cfg(test)]
        let executable = std::env::var_os("PHOENIX_TEST_DICTATION_BINARY")
            .ok_or_else(|| io::Error::other("missing test worker"))?;
        let home = tempfile::tempdir()?;
        let child = Command::new(executable)
            .arg("--dictation-worker-v1")
            .arg(variant.model().id())
            .arg(&snapshot.path)
            .env_clear()
            .env("HOME", home.path())
            .env("TMPDIR", home.path())
            .env("PATH", "/usr/bin:/bin")
            .current_dir(home.path())
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut result = Self {
            child,
            take,
            variant,
            expiration: Uuid::nil(),
            snapshot: snapshot.clone(),
            _home: home,
        };
        if result.receive().await? != format!("loaded:{}", variant.model().id()) {
            return Err(io::Error::other("worker not ready"));
        }
        Ok(result)
    }
    async fn receive(&mut self) -> io::Result<String> {
        let stream = self.child.stdout.as_mut().expect("piped stdout");
        let len = stream.read_u32_le().await?;
        if len > 65536 {
            return Err(io::Error::other("invalid worker response"));
        }
        let mut data = vec![0; len as usize];
        stream.read_exact(&mut data).await?;
        String::from_utf8(data).map_err(|_| io::Error::other("bad response"))
    }
    async fn transcribe(&mut self, pcm: &[u8]) -> io::Result<String> {
        let stream = self.child.stdin.as_mut().expect("piped stdin");
        stream
            .write_u32_le(
                u32::try_from(pcm.len()).map_err(|_| io::Error::other("invalid segment"))?,
            )
            .await?;
        stream.write_all(pcm).await?;
        self.receive().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_snapshot_without_main_but_rejects_incomplete_and_malformed_refs() {
        let root = tempfile::tempdir().unwrap();
        let dir = root
            .path()
            .join("models--handy-computer--cohere-transcribe-03-2026-gguf");
        let variant = Variant::Cohere;
        let folder = dir.join("snapshots").join("a".repeat(40));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(dir.join("refs")).unwrap();
        std::fs::write(dir.join("refs/main"), "../../elsewhere").unwrap();
        let expected = folder.join("cohere-transcribe-03-2026-Q5_K_M.gguf");
        let file = std::fs::File::create(&expected).unwrap();
        assert!(variant.discover(root.path(), root.path()).is_none());
        file.set_len(1_770_270_208).unwrap();
        assert_eq!(
            variant.discover(root.path(), root.path()).unwrap(),
            expected
        );
        assert!(Variant::Turbo.discover(root.path(), root.path()).is_none());
    }
    #[tokio::test]
    async fn end_cancels_the_inflight_take_before_waiting_for_io() {
        let slot = Slot::default();
        let token = CancellationToken::new();
        let take = Uuid::new_v4();
        *slot.active.lock().unwrap() = Some(Job {
            take,
            variant: Variant::Cohere,
            cancellation: token.clone(),
        });
        let processing = slot.idle.lock().await;
        slot.release(Uuid::new_v4(), Variant::Cohere).await;
        assert!(!token.is_cancelled());
        let end = slot.release(take, Variant::Cohere);
        tokio::pin!(end);
        tokio::select! {
            () = &mut end => panic!("end must wait until the worker drops"),
            () = token.cancelled() => {}
        }
        drop(processing);
        end.await;
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[tokio::test]
    #[ignore = "requires built helper and operator-supplied GGUF and synthetic PCM only"]
    async fn synthetic_reuse() {
        let path = PathBuf::from(std::env::var_os("PHOENIX_TEST_COHERE_GGUF").unwrap());
        let pcm = std::fs::read(std::env::var_os("PHOENIX_TEST_SYNTHETIC_PCM").unwrap()).unwrap();
        let path = Source::Explicit(path);
        let slot = Slot::default();
        let variant = Variant::Cohere;
        let take = Uuid::new_v4();
        slot.run(variant, &path, Some(take), &[]).await.unwrap();
        let pid = slot.idle.lock().await.as_ref().unwrap().child.id().unwrap();
        for _ in 0..3 {
            let (text, _) = slot.run(variant, &path, Some(take), &pcm).await.unwrap();
            assert!(text.to_lowercase().contains("blue pencils"));
            assert_eq!(
                slot.idle.lock().await.as_ref().unwrap().child.id(),
                Some(pid)
            );
        }
        slot.release(Uuid::new_v4(), variant).await;
        assert!(slot.idle.lock().await.is_some());
        slot.release(take, variant).await;
        assert!(slot.idle.lock().await.is_none());
        slot.run(variant, &path, Some(Uuid::new_v4()), &[])
            .await
            .unwrap();
        assert_ne!(
            slot.idle.lock().await.as_ref().unwrap().child.id(),
            Some(pid)
        );
    }
}
