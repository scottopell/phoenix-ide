use std::net::IpAddr;
use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;

use crate::error::{Error, ErrorCode, Result};
use crate::ids::{GitSha, RuntimeIdentity};

/// A credential-free `/api/version` URL on the local listener. The host is
/// always loopback, so skipping certificate verification (the server's local
/// CA is not in the system trust store) can never reach a remote peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthEndpoint {
    url: Url,
    insecure_tls: bool,
}

impl HealthEndpoint {
    /// Validate a manifest URL against the target's listener port.
    pub fn parse(url: &str, insecure_tls: bool, port: u16) -> Result<Self> {
        let invalid = |reason: &str| {
            Error::new(
                ErrorCode::Internal,
                format!(
                    "health endpoint is not a credential-free local /api/version URL: {reason}"
                ),
            )
        };
        let url = Url::parse(url).map_err(|_| invalid("unparseable"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(invalid("scheme"));
        }
        let loopback = match url.host_str() {
            Some("localhost") => true,
            Some(host) => host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback()),
            None => false,
        };
        if !loopback {
            return Err(invalid("host is not loopback"));
        }
        if url.port_or_known_default() != Some(port) {
            return Err(invalid("port does not match the listener"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(invalid("userinfo"));
        }
        if url.path() != "/api/version" || url.query().is_some() || url.fragment().is_some() {
            return Err(invalid("path"));
        }
        Ok(Self { url, insecure_tls })
    }

    /// The endpoint for a listener on `port`, with TLS when the plist enables it.
    #[must_use]
    pub fn local(tls: bool, port: u16) -> Self {
        let scheme = if tls { "https" } else { "http" };
        Self {
            url: Url::parse(&format!("{scheme}://localhost:{port}/api/version"))
                .expect("a formatted loopback URL parses"),
            insecure_tls: tls,
        }
    }

    #[must_use]
    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    #[must_use]
    pub fn insecure_tls(&self) -> bool {
        self.insecure_tls
    }

    /// `scheme://localhost:port`, without the path.
    #[must_use]
    pub fn origin(&self) -> String {
        format!(
            "{}://{}:{}",
            self.url.scheme(),
            self.url.host_str().unwrap_or("localhost"),
            self.url.port_or_known_default().unwrap_or_default()
        )
    }
}

/// What the runtime reported, unvalidated.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct RuntimeReport {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub git_sha: Option<String>,
    #[serde(default)]
    pub socket_activated: Option<bool>,
}

pub trait IdentityProbe {
    fn fetch(
        &self,
        endpoint: &HealthEndpoint,
        timeout: Duration,
    ) -> std::result::Result<RuntimeReport, String>;
}

/// The exact identity of a runtime that adopted the launchd-owned socket.
pub fn exact_socket_activated_identity(report: &RuntimeReport) -> Result<RuntimeIdentity> {
    if report.socket_activated != Some(true) {
        return Err(Error::new(
            ErrorCode::NotSocketActivated,
            "runtime does not report launchd socket activation",
        ));
    }
    exact_identity(report)
}

pub fn exact_identity(report: &RuntimeReport) -> Result<RuntimeIdentity> {
    let no_identity = |detail: String| Error::new(ErrorCode::NoExactIdentity, detail);
    let version = report
        .version
        .clone()
        .filter(|version| !version.is_empty())
        .ok_or_else(|| no_identity("health response has no exact runtime identity".to_owned()))?;
    let git_sha = report
        .git_sha
        .as_deref()
        .ok_or_else(|| no_identity("health response has no exact runtime identity".to_owned()))
        .and_then(|sha| GitSha::parse(sha).map_err(no_identity))?;
    Ok(RuntimeIdentity { version, git_sha })
}

pub struct HttpProbe;

impl IdentityProbe for HttpProbe {
    fn fetch(
        &self,
        endpoint: &HealthEndpoint,
        timeout: Duration,
    ) -> std::result::Result<RuntimeReport, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(timeout)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .danger_accept_invalid_certs(endpoint.insecure_tls())
            .build()
            .map_err(|error| error.to_string())?;
        client
            .get(endpoint.url())
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .and_then(reqwest::blocking::Response::json::<RuntimeReport>)
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
#[allow(clippy::pedantic)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_must_be_loopback_on_the_listener_port() {
        assert!(HealthEndpoint::parse("http://localhost:8031/api/version", false, 8031).is_ok());
        assert!(HealthEndpoint::parse("https://127.0.0.1:8031/api/version", true, 8031).is_ok());
        assert!(HealthEndpoint::parse("https://[::1]:8031/api/version", true, 8031).is_ok());
        for (tls, port) in [(false, 80), (true, 443)] {
            let local = HealthEndpoint::local(tls, port);
            assert!(
                HealthEndpoint::parse(local.url(), tls, port).is_ok(),
                "{}",
                local.url()
            );
            assert_eq!(
                local.origin().rsplit(':').next(),
                Some(port.to_string().as_str())
            );
        }
        for bad in [
            "http://example.com:8031/api/version",
            "http://localhost:8032/api/version",
            "http://user:pw@localhost:8031/api/version",
            "http://localhost:8031/api/version?token=x",
            "http://localhost:8031/version",
            "ftp://localhost:8031/api/version",
            "http://192.168.1.2:8031/api/version",
        ] {
            assert!(HealthEndpoint::parse(bad, false, 8031).is_err(), "{bad}");
        }
    }

    #[test]
    fn identity_requires_full_lowercase_sha_and_socket_activation() {
        let report = |sha: &str, socket: Option<bool>| RuntimeReport {
            version: Some("1.0.0".to_owned()),
            git_sha: Some(sha.to_owned()),
            socket_activated: socket,
        };
        assert!(exact_socket_activated_identity(&report(&"a".repeat(40), Some(true))).is_ok());
        assert_eq!(
            exact_socket_activated_identity(&report(&"a".repeat(40), Some(false)))
                .unwrap_err()
                .code,
            ErrorCode::NotSocketActivated
        );
        assert_eq!(
            exact_socket_activated_identity(&report(&"a".repeat(40), None))
                .unwrap_err()
                .code,
            ErrorCode::NotSocketActivated
        );
        for sha in ["abc1234", &"A".repeat(40), &"a".repeat(41), "unknown", ""] {
            assert_eq!(
                exact_identity(&report(sha, Some(true))).unwrap_err().code,
                ErrorCode::NoExactIdentity,
                "{sha}"
            );
        }
    }

    #[test]
    fn origin_omits_the_path() {
        assert_eq!(
            HealthEndpoint::local(true, 8031).origin(),
            "https://localhost:8031"
        );
        assert_eq!(
            HealthEndpoint::local(false, 8031).origin(),
            "http://localhost:8031"
        );
    }

    fn serve_once(body: &'static str) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            let read = stream.read(&mut request).unwrap();
            assert!(String::from_utf8_lossy(&request[..read]).starts_with("GET /api/version "));
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        port
    }

    #[test]
    fn the_http_probe_reads_the_reported_identity() {
        let port = serve_once(
            r#"{"version":"1.2.3","git_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","socket_activated":true,"extra":1}"#,
        );
        let endpoint =
            HealthEndpoint::parse(&format!("http://127.0.0.1:{port}/api/version"), false, port)
                .unwrap();
        let report = HttpProbe.fetch(&endpoint, Duration::from_secs(5)).unwrap();
        assert_eq!(report.socket_activated, Some(true));
        assert_eq!(
            exact_identity(&report).unwrap().git_sha.as_str(),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
    }

    #[test]
    fn the_http_probe_reports_connection_failures() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let endpoint =
            HealthEndpoint::parse(&format!("http://127.0.0.1:{port}/api/version"), false, port)
                .unwrap();
        assert!(HttpProbe.fetch(&endpoint, Duration::from_secs(2)).is_err());
    }
}
