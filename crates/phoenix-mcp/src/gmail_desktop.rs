//! Fixed-source loader for the locally installed Gmail Desktop MCP OAuth client.

use serde::de::value::MapAccessDeserializer;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Component, Path};

pub(super) const RESOURCE: &str = "https://gmailmcp.googleapis.com/mcp/v1";
pub(super) const ISSUER: &str = "https://accounts.google.com";
pub(super) const ADVERTISED_AUTHORIZATION_SERVER: &str = "https://accounts.google.com/";
pub(super) const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
pub(super) const AUTHORIZATION_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";

pub(super) fn http_client_builder() -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
    #[cfg(test)]
    let builder = builder.dns_resolver(std::sync::Arc::new(NoTestDns));
    #[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
    let builder = if fixture_enabled() {
        builder.dns_resolver(std::sync::Arc::new(NoTestDns))
    } else {
        builder
    };
    builder
}

// The pinned Google hosts cannot resolve in synthetic tests. Numeric loopback does not need DNS.
#[cfg(any(test, feature = "gmail-desktop-test-support"))]
struct NoTestDns;

#[cfg(any(test, feature = "gmail-desktop-test-support"))]
impl reqwest::dns::Resolve for NoTestDns {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async {
            Err(std::io::Error::other("Gmail Desktop fixtures do not use DNS").into())
        })
    }
}

#[cfg(feature = "gmail-desktop-test-support")]
static FIXTURE_ORIGIN: std::sync::OnceLock<reqwest::Url> = std::sync::OnceLock::new();

#[cfg(feature = "gmail-desktop-test-support")]
pub(super) fn install_fixture_origin(addr: std::net::SocketAddrV4) {
    assert!(addr.ip().is_loopback() && addr.port() != 0);
    FIXTURE_ORIGIN
        .set(reqwest::Url::parse(&format!("http://{addr}/")).unwrap())
        .expect("one Gmail Desktop transport fixture per process");
}

#[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
fn fixture_enabled() -> bool {
    FIXTURE_ORIGIN.get().is_some()
        || std::env::var("PHOENIX_MCP_BROWSER_ISOLATED").as_deref()
            == Ok("gmail-desktop-management")
}

#[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
pub(super) fn reject_non_desktop_fixture_http() -> Result<(), String> {
    if fixture_enabled() {
        return Err("Non-Desktop MCP HTTP is disabled in the isolated Gmail fixture".into());
    }
    Ok(())
}

#[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
pub(super) fn fixture_url(pinned: &str) -> Option<reqwest::Url> {
    if !fixture_enabled() {
        return None;
    }
    let mut target = FIXTURE_ORIGIN
        .get()
        .expect("install the numeric loopback origin before constructing Gmail fixture requests")
        .clone();
    target.set_path(
        reqwest::Url::parse(pinned)
            .expect("valid pinned URL")
            .path(),
    );
    Some(target)
}

#[cfg(target_os = "macos")]
mod macos_acl;

const CONFIG_NAME: &[u8] = b"config.toml";
const CLIENT_NAME: &[u8] = b"gmail-desktop-client.json";
const MAX_CONFIG: usize = 1024 * 1024;
const MAX_CLIENT: usize = 64 * 1024;

/// A client secret with no formatting or serialization implementation.
pub(super) struct Credential {
    secret: String,
    revision: [u8; 32],
}

impl Credential {
    pub(super) fn secret(&self) -> &str {
        &self.secret
    }
    pub(super) fn revision(&self) -> [u8; 32] {
        self.revision
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstalledClientFile {
    #[serde(deserialize_with = "deserialize_object")]
    installed: InstalledClient,
}

#[derive(Deserialize)]
struct InstalledClient {
    client_id: String,
    client_secret: Option<String>,
}

fn deserialize_object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    struct ObjectVisitor<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
        type Value = T;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a JSON object")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }

    deserializer.deserialize_map(ObjectVisitor(std::marker::PhantomData))
}

pub(super) fn read(
    config_path: &Path,
    admit: impl FnOnce(&str) -> Result<Option<String>, String>,
) -> Result<Option<Credential>, String> {
    let Some((file, metadata, explicit_id)) = admitted_sidecar(config_path, admit)? else {
        return Ok(None);
    };
    let bytes = read_private_file(&file, &metadata, MAX_CLIENT)?;
    let mut deserializer = serde_json::Deserializer::from_slice(&bytes);
    let client: InstalledClientFile = deserialize_object(&mut deserializer)
        .and_then(|client| deserializer.end().map(|()| client))
        .map_err(|_| "Gmail Desktop client JSON is invalid")?;
    let client_id = client.installed.client_id.as_str();
    let client_secret = client
        .installed
        .client_secret
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or("installed client is missing client_secret")?;
    if client_id != explicit_id {
        return Err("Gmail Desktop client ID does not match config".into());
    }
    Ok(Some(Credential {
        secret: client_secret.to_owned(),
        revision: revision(&metadata),
    }))
}

pub(super) fn current_revision(
    config_path: &Path,
    admit: impl FnOnce(&str) -> Result<Option<String>, String>,
) -> Result<Option<[u8; 32]>, String> {
    Ok(admitted_sidecar(config_path, admit)?.map(|(_, metadata, _)| revision(&metadata)))
}

fn admitted_sidecar(
    config_path: &Path,
    admit: impl FnOnce(&str) -> Result<Option<String>, String>,
) -> Result<Option<(File, libc::stat, String)>, String> {
    let (directory, config_leaf) = open_parent(config_path)?;
    if config_leaf != CONFIG_NAME {
        return Err("Gmail Desktop config must be named config.toml".into());
    }
    let (config, stat) = open_private_file(directory.as_raw_fd(), CONFIG_NAME)?;
    let bytes = read_private_file(&config, &stat, MAX_CONFIG)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "Gmail Desktop config is not UTF-8")?;
    let Some(explicit_id) = admit(text)? else {
        return Ok(None);
    };
    if explicit_id.is_empty() {
        return Err("Gmail Desktop client ID is empty".into());
    }
    let (file, stat) = open_private_file(directory.as_raw_fd(), CLIENT_NAME)?;
    Ok(Some((file, stat, explicit_id)))
}

fn open_private_file(dirfd: libc::c_int, name: &[u8]) -> Result<(File, libc::stat), String> {
    let name = std::ffi::CString::new(name).map_err(|_| "invalid fixed file name")?;
    let fd = unsafe {
        libc::openat(
            dirfd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(format!(
            "cannot open Gmail Desktop credential file: {}",
            std::io::Error::last_os_error()
        ));
    }
    let file = unsafe { File::from_raw_fd(fd) };
    #[cfg(target_os = "macos")]
    let stat = macos_acl::protected_stat(file.as_raw_fd(), macos_acl::Kind::File)?;
    #[cfg(not(target_os = "macos"))]
    let stat = plain_stat(file.as_raw_fd())?;
    let uid = unsafe { libc::geteuid() };
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG
        || stat.st_uid != uid
        || stat.st_nlink != 1
        || !matches!(stat.st_mode & 0o7777, 0o600 | 0o400)
    {
        return Err(
            "Gmail Desktop credential file must be an owned, private, singly-linked regular file"
                .into(),
        );
    }
    Ok((file, stat))
}

fn read_private_file(file: &File, stat: &libc::stat, limit: usize) -> Result<Vec<u8>, String> {
    let size = usize::try_from(stat.st_size).map_err(|_| "invalid credential file size")?;
    if size > limit {
        return Err("Gmail Desktop credential file exceeds size limit".into());
    }
    let mut bytes = Vec::with_capacity(size);
    file.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read Gmail Desktop credential file")?;
    if bytes.len() > limit || bytes.len() != size {
        return Err("Gmail Desktop credential file changed or exceeds size limit".into());
    }
    let mut after = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(file.as_raw_fd(), after.as_mut_ptr()) } != 0 {
        return Err("cannot re-verify Gmail Desktop credential file".into());
    }
    let after = unsafe { after.assume_init() };
    if !same_identity(stat, &after) {
        return Err("Gmail Desktop credential file changed while reading".into());
    }
    Ok(bytes)
}

fn same_identity(a: &libc::stat, b: &libc::stat) -> bool {
    a.st_dev == b.st_dev
        && a.st_ino == b.st_ino
        && a.st_size == b.st_size
        && a.st_mtime == b.st_mtime
        && a.st_mtime_nsec == b.st_mtime_nsec
        && a.st_ctime == b.st_ctime
        && a.st_ctime_nsec == b.st_ctime_nsec
        && a.st_nlink == b.st_nlink
}

fn revision(s: &libc::stat) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"phoenix-gmail-desktop-client-revision-v1\0");
    h.update(s.st_dev.to_be_bytes());
    h.update(s.st_ino.to_be_bytes());
    h.update(s.st_size.to_be_bytes());
    h.update(s.st_mtime.to_be_bytes());
    h.update(s.st_mtime_nsec.to_be_bytes());
    h.update(s.st_ctime.to_be_bytes());
    h.update(s.st_ctime_nsec.to_be_bytes());
    h.finalize().into()
}

fn open_parent(path: &Path) -> Result<(OwnedFd, Vec<u8>), String> {
    use std::os::unix::ffi::OsStrExt;
    if !path.is_absolute() {
        return Err("Gmail Desktop config path must be absolute".into());
    }
    let leaf = path
        .file_name()
        .ok_or("Gmail Desktop config path has no file name")?
        .as_bytes()
        .to_vec();
    if leaf.contains(&0) {
        return Err("invalid config file name".into());
    }
    #[cfg(target_os = "macos")]
    let directory_open = libc::O_SEARCH;
    #[cfg(not(target_os = "macos"))]
    let directory_open = libc::O_RDONLY | libc::O_DIRECTORY;
    let root = std::ffi::CString::new("/").unwrap();
    let fd = unsafe {
        libc::open(
            root.as_ptr(),
            directory_open | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err("cannot open filesystem root".into());
    }
    let mut dir = unsafe { OwnedFd::from_raw_fd(fd) };
    validate_directory(dir.as_raw_fd())?;
    for component in path
        .parent()
        .ok_or("Gmail Desktop config path has no parent")?
        .components()
    {
        let segment = match component {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(s) => s.as_bytes(),
            Component::ParentDir | Component::Prefix(_) => {
                return Err("invalid config path component".into());
            }
        };
        let c = std::ffi::CString::new(segment).map_err(|_| "invalid config path component")?;
        let next = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                c.as_ptr(),
                directory_open | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if next < 0 {
            return Err(format!(
                "cannot securely open config directory: {}",
                std::io::Error::last_os_error()
            ));
        }
        let candidate = unsafe { OwnedFd::from_raw_fd(next) };
        validate_directory(candidate.as_raw_fd())?;
        dir = candidate;
    }
    Ok((dir, leaf))
}

fn validate_directory(fd: libc::c_int) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let st = macos_acl::protected_stat(fd, macos_acl::Kind::Ancestor)?;
    #[cfg(not(target_os = "macos"))]
    let st = plain_stat(fd)?;
    let uid = unsafe { libc::geteuid() };
    if st.st_mode & libc::S_IFMT != libc::S_IFDIR
        || (st.st_uid != uid && st.st_uid != 0)
        || st.st_mode & 0o022 != 0
    {
        return Err("Gmail Desktop config has an unsafe ancestor directory".into());
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn plain_stat(fd: libc::c_int) -> Result<libc::stat, String> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err("cannot verify Gmail Desktop protected path".into());
    }
    Ok(unsafe { stat.assume_init() })
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod file_tests {
    use super::tests::protected_test_dir;
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture() -> tempfile::TempDir {
        let dir = protected_test_dir();
        std::fs::write(
            dir.path().join("config.toml"),
            "[mcp.gmail]\nclient_id='abc'\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("gmail-desktop-client.json"), r#"{"installed":{"client_id":"abc","client_secret":"secret","auth_uri":"https://wrong.invalid","token_uri":"https://wrong.invalid"}}"#).unwrap();
        std::fs::set_permissions(
            dir.path().join("config.toml"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::fs::set_permissions(
            dir.path().join("gmail-desktop-client.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        dir
    }
    #[test]
    fn callback_controls_admission_and_sidecar_is_only_opened_after_admit() {
        let d = fixture();
        let p = d.path().join("config.toml");
        std::fs::remove_file(d.path().join("gmail-desktop-client.json")).unwrap();
        assert!(read(&p, |_| Ok(None)).unwrap().is_none());
        assert!(read(&p, |_| Ok(Some("abc".into()))).is_err());
    }
    #[test]
    fn loads_installed_secret_and_ignores_endpoint_metadata() {
        let d = fixture();
        let credential = read(&d.path().join("config.toml"), |_| Ok(Some("abc".into())))
            .unwrap()
            .unwrap();
        assert_eq!(credential.secret(), "secret");
        let path = d.path().join("config.toml");
        assert_eq!(
            current_revision(&path, |_| Ok(Some("abc".into()))).unwrap(),
            Some(credential.revision())
        );
        let sidecar = d.path().join("gmail-desktop-client.json");
        let replacement = d.path().join("replacement.json");
        std::fs::copy(&sidecar, &replacement).unwrap();
        std::fs::rename(replacement, sidecar).unwrap();
        assert_ne!(
            current_revision(&path, |_| Ok(Some("abc".into()))).unwrap(),
            Some(credential.revision())
        );
    }
    #[test]
    fn rejects_web_ambiguity_and_mismatched_id() {
        let d = fixture();
        let p = d.path().join("config.toml");
        for json in [
            r#"{"web":{"client_id":"abc","client_secret":"secret"}}"#,
            r#"{"installed":{"client_id":"abc","client_secret":"s"},"web":{}}"#,
            r#"{"installed":{"client_id":"wrong","client_secret":"s"}}"#,
        ] {
            std::fs::write(d.path().join("gmail-desktop-client.json"), json).unwrap();
            std::fs::set_permissions(
                d.path().join("gmail-desktop-client.json"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            assert!(read(&p, |_| Ok(Some("abc".into()))).is_err());
        }
    }
    #[test]
    fn sidecar_requires_unambiguous_installed_object() {
        let d = fixture();
        let config = d.path().join("config.toml");
        for json in [
            r#"[{"client_id":"abc","client_secret":"s"}]"#,
            r#"{"installed":["abc","s"]}"#,
            r#"{"installed":{"client_id":"abc","client_secret":"s"}} {}"#,
            r#"{"installed":{"client_id":"abc","client_secret":"s"},"installed":{"client_id":"abc","client_secret":"other"}}"#,
            r#"{"installed":{"client_id":"abc","client_id":"abc","client_secret":"s"}}"#,
            r#"{"installed":{"client_id":"abc","client_secret":"s","client_secret":"other"}}"#,
            r#"{"installed":{"client_id":"abc","client_secret":"s"},"other":{}}"#,
        ] {
            let sidecar = d.path().join("gmail-desktop-client.json");
            std::fs::write(&sidecar, json).unwrap();
            std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(read(&config, |_| Ok(Some("abc".into()))).is_err());
        }
    }

    #[test]
    fn sidecar_accepts_unused_installed_metadata() {
        let d = fixture();
        let config = d.path().join("config.toml");
        let sidecar = d.path().join("gmail-desktop-client.json");
        std::fs::write(
            &sidecar,
            r#"{"installed":{"client_id":"abc","client_secret":"secret","auth_uri":"ignored","metadata":{"key":"value"}}}"#,
        )
        .unwrap();
        std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            read(&config, |_| Ok(Some("abc".into())))
                .unwrap()
                .unwrap()
                .secret(),
            "secret"
        );
    }

    #[test]
    fn rejects_non_private_file() {
        let d = fixture();
        let p = d.path().join("config.toml");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(&p, |_| Ok(None)).is_err());
    }

    #[test]
    fn refuses_symlink_writable_ancestor_and_special_permissions() {
        let d = fixture();
        let config = d.path().join("config.toml");
        let sidecar = d.path().join("gmail-desktop-client.json");
        std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(read(&config, |_| Ok(Some("abc".into()))).is_ok());
        std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o4600)).unwrap();
        assert!(read(&config, |_| Ok(Some("abc".into()))).is_err());
        std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(read(&config, |_| Ok(Some("abc".into()))).is_err());
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let hard_link = d.path().join("linked.json");
        std::fs::hard_link(&sidecar, &hard_link).unwrap();
        assert!(read(&config, |_| Ok(Some("abc".into()))).is_err());
        std::fs::remove_file(hard_link).unwrap();
        let saved = d.path().join("original.json");
        std::fs::rename(&sidecar, &saved).unwrap();
        std::os::unix::fs::symlink(&saved, &sidecar).unwrap();
        assert!(read(&config, |_| Ok(Some("abc".into()))).is_err());
    }

    #[cfg(target_os = "macos")]
    fn change_fixture_acl(path: &Path, args: &[&str]) {
        let result = std::process::Command::new("/bin/chmod")
            .args(args)
            .arg(path)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn admits_non_mutating_home_ancestor_and_search_only_lookup() {
        let d = fixture();
        let home = d.path().join("home");
        let settings = home.join(".config/phoenix-ide");
        std::fs::create_dir_all(&settings).unwrap();
        for name in ["config.toml", "gmail-desktop-client.json"] {
            std::fs::rename(d.path().join(name), settings.join(name)).unwrap();
        }
        let config = settings.join("config.toml");
        let load = || read(&config, |_| Ok(Some("abc".into())));
        change_fixture_acl(&home, &["+a", "everyone deny delete"]);
        change_fixture_acl(&home, &["+a", "everyone allow search"]);
        let reported_case = load();
        change_fixture_acl(&home, &["+a#", "0", "everyone deny list"]);
        let search_only = load();
        change_fixture_acl(&home, &["-N"]);
        assert!(reported_case.unwrap().is_some());
        assert!(search_only.unwrap().is_some());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn refuses_darwin_acl_on_sidecar_or_ancestor() {
        for (leaf, entry) in [
            ("config.toml", "everyone allow read"),
            ("gmail-desktop-client.json", "everyone allow read"),
            ("", "everyone allow add_file"),
            ("", "everyone allow search,directory_inherit"),
        ] {
            let d = fixture();
            let config = d.path().join("config.toml");
            assert!(read(&config, |_| Ok(Some("abc".into()))).is_ok());
            let path = d.path().join(leaf);
            change_fixture_acl(&path, &["+a", entry]);
            let result = read(&config, |_| Ok(Some("abc".into())));
            change_fixture_acl(&path, &["-N"]);
            assert!(result
                .err()
                .is_some_and(|error| error.contains("extended ACL")));
        }
    }
}
