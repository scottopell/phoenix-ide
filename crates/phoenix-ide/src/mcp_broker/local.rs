//! Private Unix-socket listener; request and reply contents are opaque here.

use crate::coordinator_extensions::PathTrust;
use fs2::FileExt;
use futures::{stream::FuturesUnordered, StreamExt as _};
use phoenix_time::timer::{sleep_until, Instant};
use socket2::{Domain, SockAddr, Socket, Type};
use std::{
    ffi::OsString,
    fs::{self, File, Metadata, OpenOptions, Permissions},
    future::Future,
    io::{self, Read as _, Seek as _, Write as _},
    os::unix::{
        ffi::OsStrExt as _,
        fs::{FileTypeExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    },
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    net::{UnixListener, UnixStream},
};
use tokio_util::sync::CancellationToken;

pub(crate) const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub(crate) const MAX_REPLY_BYTES: usize = 256 * 1024;
const MAX_ACTIVE: usize = 8;
const REQUEST_TIME: Duration = Duration::from_secs(10);

pub(crate) struct Listener {
    listener: UnixListener,
    ownership: Arc<SocketOwnership>,
}

impl Listener {
    pub(crate) fn bind(path: &Path) -> io::Result<Self> {
        Self::bind_trusted(path, &PathTrust::production())
    }

    #[cfg(test)]
    pub(crate) fn bind_for_tests(path: &Path, anchor: &Path) -> io::Result<Self> {
        Self::bind_trusted(path, &PathTrust::anchored(anchor, vec![effective_uid()]))
    }

    fn bind_trusted(path: &Path, trust: &PathTrust) -> io::Result<Self> {
        let address = socket_address(path)?;
        let parent = path.parent().ok_or_else(unsafe_path)?;
        let name = path.file_name().ok_or_else(unsafe_path)?;
        if trust.resolve_dir(parent).map_err(|_| unsafe_path())? != parent {
            return Err(unsafe_path());
        }
        let directory = fs::symlink_metadata(parent)?;
        if !directory.is_dir() || directory.uid() != effective_uid() || !mode_is(&directory, 0o700)
        {
            return Err(unsafe_path());
        }
        let mut lock_name = OsString::from(".");
        lock_name.push(name);
        lock_name.push(".lock");
        let mut lock = lock_file(&parent.join(lock_name))?;
        remove_previous_socket(path, &address, &mut lock)?;

        let listener = UnixListener::bind(path)?;
        let mut ownership = SocketOwnership {
            path: path.into(),
            socket: socket_identity(&fs::symlink_metadata(path)?).ok_or_else(unsafe_path)?,
            lock,
        };
        fs::set_permissions(path, Permissions::from_mode(0o600))?;
        let meta = fs::symlink_metadata(path)?;
        let identity = socket_identity(&meta).ok_or_else(unsafe_path)?;
        if !mode_is(&meta, 0o600) || !identity.same_inode(ownership.socket) {
            return Err(unsafe_path());
        }
        ownership.socket = identity;
        ownership.lock.set_len(0)?;
        ownership.lock.rewind()?;
        ownership.lock.write_all(&identity.0)?;
        Ok(Self {
            listener,
            ownership: Arc::new(ownership),
        })
    }

    pub(super) fn unlink_on_stop(&self) -> impl FnOnce() + Send + use<> {
        let ownership = self.ownership.clone();
        move || ownership.unlink()
    }

    pub(crate) async fn serve<H, Fut>(self, cancel: CancellationToken, handler: H) -> io::Result<()>
    where
        H: Fn(Vec<u8>, Instant) -> Fut,
        Fut: Future<Output = Vec<u8>>,
    {
        let mut active = FuturesUnordered::new();
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(()),
                Some(()) = active.next(), if !active.is_empty() => {},
                accepted = self.listener.accept() => {
                    let (stream, _) = accepted?;
                    let deadline = Instant::now() + REQUEST_TIME;
                    if active.len() < MAX_ACTIVE && peer_allowed(&stream, effective_uid()) {
                        active.push(exchange_until(stream, deadline, &handler));
                    }
                }
            }
        }
    }
}

pub(super) fn socket_address(path: &Path) -> io::Result<SockAddr> {
    let bytes = path.as_os_str().as_bytes();
    if !path.is_absolute()
        || path.file_name().is_none()
        || path.components().any(|part| part == Component::ParentDir)
        || bytes.contains(&0)
        || bytes.last() == Some(&b'/')
    {
        return Err(unsafe_path());
    }
    SockAddr::unix(path)
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn peer_allowed(stream: &UnixStream, uid: u32) -> bool {
    stream.peer_cred().is_ok_and(|peer| peer.uid() == uid)
}

async fn exchange_until<H, Fut>(stream: UnixStream, deadline: Instant, handler: &H)
where
    H: Fn(Vec<u8>, Instant) -> Fut,
    Fut: Future<Output = Vec<u8>>,
{
    tokio::select! {
        biased;
        () = sleep_until(deadline) => {},
        _ = exchange(stream, deadline, handler) => {},
    }
}

async fn exchange<H, Fut>(mut stream: UnixStream, deadline: Instant, handler: &H) -> io::Result<()>
where
    H: Fn(Vec<u8>, Instant) -> Fut,
    Fut: Future<Output = Vec<u8>>,
{
    let mut frame = Vec::new();
    BufReader::new(&mut stream)
        .take(MAX_REQUEST_BYTES as u64)
        .read_until(b'\n', &mut frame)
        .await?;
    if frame.pop() != Some(b'\n') || Instant::now() >= deadline {
        return Ok(());
    }
    let mut reply = handler(frame, deadline).await;
    if reply.len() < MAX_REPLY_BYTES && !reply.contains(&b'\n') && Instant::now() < deadline {
        reply.push(b'\n');
        stream.write_all(&reply).await?;
    }
    Ok(())
}

fn unsafe_path() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "unsafe broker socket path")
}

fn mode_is(meta: &Metadata, mode: u32) -> bool {
    meta.mode() & 0o7777 == mode
}

fn metadata_if_present(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn lock_file(path: &Path) -> io::Result<File> {
    fn valid(meta: &Metadata) -> bool {
        meta.is_file() && meta.uid() == effective_uid() && meta.nlink() == 1 && mode_is(meta, 0o600)
    }

    if metadata_if_present(path)?.is_some_and(|meta| !valid(&meta)) {
        return Err(unsafe_path());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !valid(&meta) {
        return Err(unsafe_path());
    }
    FileExt::try_lock_exclusive(&file)?;
    let named = fs::symlink_metadata(path)?;
    if !valid(&named) || meta.dev() != named.dev() || meta.ino() != named.ino() {
        return Err(unsafe_path());
    }
    Ok(file)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SocketIdentity([u8; 32]);

impl SocketIdentity {
    fn same_inode(self, other: Self) -> bool {
        self.0[..16] == other.0[..16]
    }
}

fn socket_identity(meta: &Metadata) -> Option<SocketIdentity> {
    if !meta.file_type().is_socket() || meta.uid() != effective_uid() || meta.nlink() != 1 {
        return None;
    }
    let mut record = [0; 32];
    record[0..8].copy_from_slice(&meta.dev().to_le_bytes());
    record[8..16].copy_from_slice(&meta.ino().to_le_bytes());
    record[16..24].copy_from_slice(&meta.ctime().to_le_bytes());
    record[24..32].copy_from_slice(&meta.ctime_nsec().to_le_bytes());
    Some(SocketIdentity(record))
}

fn matches_socket(path: &Path, expected: SocketIdentity) -> bool {
    fs::symlink_metadata(path)
        .ok()
        .and_then(|meta| socket_identity(&meta))
        == Some(expected)
}

fn remove_previous_socket(path: &Path, address: &SockAddr, lock: &mut File) -> io::Result<()> {
    let Some(meta) = metadata_if_present(path)? else {
        return Ok(());
    };
    let socket = socket_identity(&meta).filter(|_| mode_is(&meta, 0o600));
    let mut record = [0; 32];
    if lock.metadata()?.len() != 32
        || lock.read_exact(&mut record).is_err()
        || socket != Some(SocketIdentity(record))
    {
        return Err(unsafe_path());
    }
    let probe = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    probe.set_nonblocking(true)?;
    if !matches!(probe.connect(address), Err(error) if error.raw_os_error() == Some(libc::ECONNREFUSED))
        || !matches_socket(path, SocketIdentity(record))
    {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "broker socket not proven stale",
        ));
    }
    fs::remove_file(path)
}

struct SocketOwnership {
    path: PathBuf,
    socket: SocketIdentity,
    lock: File,
}

impl SocketOwnership {
    fn unlink(&self) {
        if matches_socket(&self.path, self.socket) {
            if let Err(error) = fs::remove_file(&self.path) {
                if error.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(kind = ?error.kind(), "local MCP broker socket cleanup failed");
                }
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.ownership.unlink();
    }
}

impl Drop for SocketOwnership {
    fn drop(&mut self) {
        self.unlink();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::pending, os::unix::fs::symlink, sync::Arc};
    use tokio::sync::{mpsc, Barrier};

    struct Fixture {
        _temp: tempfile::TempDir,
        anchor: PathBuf,
        path: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let anchor = temp.path().canonicalize().unwrap();
            fs::set_permissions(&anchor, Permissions::from_mode(0o700)).unwrap();
            let dir = anchor.join("private");
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
            let path = dir.join("broker.sock");
            Self {
                _temp: temp,
                anchor,
                path,
            }
        }

        fn bind(&self) -> io::Result<Listener> {
            Listener::bind_for_tests(&self.path, &self.anchor)
        }

        fn lock(&self) -> PathBuf {
            self.path.with_file_name(".broker.sock.lock")
        }

        fn previous(&self) -> std::os::unix::net::UnixListener {
            let alive = std::os::unix::net::UnixListener::bind(&self.path).unwrap();
            fs::set_permissions(&self.path, Permissions::from_mode(0o600)).unwrap();
            let mut lock = lock_file(&self.lock()).unwrap();
            let meta = fs::symlink_metadata(&self.path).unwrap();
            lock.write_all(&socket_identity(&meta).unwrap().0).unwrap();
            alive
        }
    }

    #[tokio::test]
    async fn rejects_unsafe_parent_leaf_and_lock() {
        let f = Fixture::new();
        let parent = f.path.parent().unwrap();
        fs::set_permissions(parent, Permissions::from_mode(0o755)).unwrap();
        assert!(f.bind().is_err());
        fs::set_permissions(parent, Permissions::from_mode(0o700)).unwrap();
        let alias = f.anchor.join("alias");
        symlink(parent, &alias).unwrap();
        assert!(Listener::bind_for_tests(&alias.join("broker.sock"), &f.anchor).is_err());
        fs::set_permissions(&f.anchor, Permissions::from_mode(0o722)).unwrap();
        assert!(f.bind().is_err());
        fs::set_permissions(&f.anchor, Permissions::from_mode(0o700)).unwrap();
        assert!(Listener::bind_for_tests(Path::new("relative.sock"), &f.anchor).is_err());
        assert!(socket_address(Path::new("/private/socket.sock/")).is_err());
        assert!(socket_address(Path::new("/private/socket.sock\0suffix")).is_err());
        assert!(socket_address(&parent.join("a".repeat(120))).is_err());
        assert!(
            Listener::bind_for_tests(&parent.join("../private/broker.sock"), &f.anchor).is_err()
        );

        let other = f.anchor.join("other");
        fs::write(&other, "untouched").unwrap();
        symlink(&other, f.lock()).unwrap();
        assert!(f.bind().is_err());
        fs::remove_file(f.lock()).unwrap();
        fs::hard_link(&other, f.lock()).unwrap();
        fs::set_permissions(&other, Permissions::from_mode(0o600)).unwrap();
        assert!(f.bind().is_err());
        fs::remove_file(f.lock()).unwrap();
        symlink(&other, &f.path).unwrap();
        assert!(f.bind().is_err());
        assert!(fs::symlink_metadata(&f.path).unwrap().is_symlink());
        fs::remove_file(&f.path).unwrap();
        fs::write(&f.path, "regular").unwrap();
        assert!(f.bind().is_err());
        assert_eq!(fs::read_to_string(&f.path).unwrap(), "regular");
        assert_eq!(fs::read_to_string(other).unwrap(), "untouched");
    }

    #[tokio::test]
    async fn owns_only_its_socket_lifetime() {
        let f = Fixture::new();
        let server = f.bind().unwrap();
        assert!(mode_is(&fs::symlink_metadata(&f.path).unwrap(), 0o600));
        assert!(mode_is(&fs::symlink_metadata(f.lock()).unwrap(), 0o600));
        assert!(f.bind().is_err());
        let moved = f.path.with_extension("moved");
        fs::rename(&f.path, &moved).unwrap();
        fs::write(&f.path, "replacement").unwrap();
        drop(server);
        assert_eq!(fs::read_to_string(&f.path).unwrap(), "replacement");
        fs::remove_file(&f.path).unwrap();
        let server = f.bind().unwrap();
        drop(server);
        assert!(!f.path.exists());
        assert!(f.lock().exists());
    }

    #[tokio::test]
    async fn only_recorded_refused_socket_is_reclaimed() {
        let f = Fixture::new();
        drop(std::os::unix::net::UnixListener::bind(&f.path).unwrap());
        fs::set_permissions(&f.path, Permissions::from_mode(0o600)).unwrap();
        assert!(f.bind().is_err());
        fs::remove_file(&f.path).unwrap();

        let previous = f.previous();
        assert_eq!(f.bind().err().unwrap().kind(), io::ErrorKind::AddrInUse);
        drop(previous);
        let server = f.bind().unwrap();
        drop(server);
        assert!(!f.path.exists());

        let previous = f.previous();
        fs::rename(&f.path, f.path.with_extension("old")).unwrap();
        drop(previous);
        drop(std::os::unix::net::UnixListener::bind(&f.path).unwrap());
        fs::set_permissions(&f.path, Permissions::from_mode(0o600)).unwrap();
        assert!(f.bind().is_err());
        assert!(f.path.exists());
    }

    #[tokio::test]
    async fn peer_uid_is_from_the_accepted_socket() {
        let f = Fixture::new();
        let listener = f.bind().unwrap();
        let _client = UnixStream::connect(&f.path).await.unwrap();
        let (accepted, _) = listener.listener.accept().await.unwrap();
        let uid = effective_uid();
        assert!(peer_allowed(&accepted, uid));
        assert!(!peer_allowed(&accepted, uid.wrapping_add(1)));
    }

    #[tokio::test]
    async fn exact_request_limit_accepts_lf_and_reply_limit_counts_lf() {
        for reply_bytes in [MAX_REPLY_BYTES - 1, MAX_REPLY_BYTES] {
            let (mut client, server) = UnixStream::pair().unwrap();
            let mut packet = vec![b'a'; MAX_REQUEST_BYTES - 1];
            packet.push(b'\n');
            let calls = std::cell::Cell::new(0);
            let handler = |frame: Vec<u8>, _| {
                calls.set(calls.get() + 1);
                assert_eq!(frame, packet[..MAX_REQUEST_BYTES - 1]);
                async move { vec![b'b'; reply_bytes] }
            };
            let ((), received) = tokio::join!(
                exchange_until(server, Instant::now() + REQUEST_TIME, &handler),
                async {
                    client.write_all(&packet).await.unwrap();
                    let mut reply = Vec::new();
                    client.read_to_end(&mut reply).await.unwrap();
                    reply
                }
            );
            assert_eq!(calls.get(), 1);
            if reply_bytes < MAX_REPLY_BYTES {
                let mut expected = vec![b'b'; MAX_REPLY_BYTES - 1];
                expected.push(b'\n');
                assert_eq!(received, expected);
            } else {
                assert!(received.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn request_with_no_room_for_lf_closes_without_dispatch() {
        async fn refused(bytes: usize, send_eof: bool) {
            let (mut client, server) = UnixStream::pair().unwrap();
            let handler = |_, _| async { panic!("invalid frame reached the handler") };
            // Call exchange directly so its outer deadline cannot mask waiting for byte MAX+1.
            let (result, read) = phoenix_time::timer::timeout(REQUEST_TIME, async {
                tokio::join!(
                    exchange(server, Instant::now() + REQUEST_TIME, &handler),
                    async {
                        client.write_all(&vec![b'a'; bytes]).await.unwrap();
                        if send_eof {
                            client.shutdown().await.unwrap();
                        }
                        client.read(&mut [0]).await.unwrap()
                    }
                )
            })
            .await
            .expect("invalid frame must close without waiting for another byte or EOF");
            result.unwrap();
            assert_eq!(read, 0);
        }

        // After MAX bytes without LF, even a next byte of LF would exceed the cap.
        // Keep the write side open and assert closure without racing to write that next byte.
        refused(MAX_REQUEST_BYTES, false).await;
        refused(10, true).await;
    }

    #[tokio::test]
    async fn exchange_dispatches_only_the_first_frame() {
        let (mut client, server) = UnixStream::pair().unwrap();
        client.write_all(b"first\nignored\n").await.unwrap();
        let calls = std::cell::Cell::new(0);
        exchange_until(server, Instant::now() + REQUEST_TIME, &|frame, _| {
            assert_eq!(frame, b"first");
            calls.set(calls.get() + 1);
            async { Vec::new() }
        })
        .await;
        assert_eq!(calls.get(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn incomplete_frame_expires_without_dispatch() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let deadline = Instant::now() + REQUEST_TIME;
        client.write_all(b"without a terminator").await.unwrap();
        let task = tokio::spawn(exchange_until(server, deadline, &|_, _| async {
            panic!("partial frame reached the handler")
        }));
        phoenix_time::timer::advance(REQUEST_TIME).await;
        task.await.unwrap();
        match client.read(&mut [0]).await {
            Ok(read) => assert_eq!(read, 0),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::ConnectionReset),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn hard_deadline_includes_work_after_the_frame() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let began = Arc::new(Barrier::new(2));
        let task_began = Arc::clone(&began);
        let deadline = Instant::now() + REQUEST_TIME;
        let task = tokio::spawn(async move {
            exchange_until(server, deadline, &|_, handler_deadline| {
                assert_eq!(handler_deadline, deadline);
                async {
                    task_began.wait().await;
                    pending::<Vec<u8>>().await
                }
            })
            .await;
        });
        phoenix_time::timer::advance(Duration::from_secs(9)).await;
        client.write_all(b"request\n").await.unwrap();
        began.wait().await;
        assert!(!task.is_finished());
        phoenix_time::timer::advance(Duration::from_secs(1)).await;
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).await.unwrap();
        assert!(reply.is_empty());
        assert!(Instant::now() >= deadline);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn saturation_closes_excess_and_shutdown_drops_connections_and_socket() {
        let f = Fixture::new();
        let server = f.bind().unwrap();
        let cancel = CancellationToken::new();
        let (entered, mut entered_rx) = mpsc::channel(MAX_ACTIVE);
        let listening = tokio::spawn(server.serve(cancel.clone(), move |_, _| {
            let entered = entered.clone();
            async move {
                entered.send(()).await.unwrap();
                pending::<Vec<u8>>().await
            }
        }));
        let mut clients = Vec::new();
        for _ in 0..MAX_ACTIVE {
            let mut client = UnixStream::connect(&f.path).await.unwrap();
            client.write_all(b"request\n").await.unwrap();
            clients.push(client);
        }
        for _ in 0..MAX_ACTIVE {
            assert_eq!(entered_rx.recv().await, Some(()));
        }
        let mut extra = UnixStream::connect(&f.path).await.unwrap();
        assert_eq!(extra.read(&mut [0]).await.unwrap(), 0);
        cancel.cancel();
        listening.await.unwrap().unwrap();
        assert!(!f.path.exists());
        for mut client in clients {
            assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
        }
        assert_eq!(entered_rx.recv().await, None);
    }
}
