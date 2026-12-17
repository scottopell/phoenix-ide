use super::{
    check_metadata,
    local::MAX_REPLY_BYTES,
    policy::{AuthorizedGrant, Denial, Policy},
    Eligibility,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use phoenix_db::{Database, McpBrokerAccessGrant, McpBrokerGrantState};
use phoenix_mcp::broker::{Dispatch, ReadError, ReadErrorKind, ReadSession, Tool};
use phoenix_time::timer::{timeout_at, Instant};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;

#[cfg(test)]
mod tests;

pub(super) struct Service {
    policy: Policy,
    db: Database,
    #[cfg(test)]
    fixture_root: Option<Vec<u8>>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Discover {
        v: u32,
        token: String,
        server: String,
    },
    Call {
        v: u32,
        token: String,
        server: String,
        source_revision: String,
        tool: String,
        schema_revision: String,
        arguments: Map<String, Value>,
    },
}

#[derive(Serialize)]
struct AdvertisedTool {
    name: String,
    input_schema: Value,
    schema_revision: String,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Discovery {
        v: u8,
        ok: bool,
        source_revision: String,
        tools: Vec<AdvertisedTool>,
    },
    Result {
        v: u8,
        ok: bool,
        data: Map<String, Value>,
    },
    Error {
        v: u8,
        ok: bool,
        code: Code,
        dispatch: DispatchWire,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Code {
    Unauthenticated,
    Denied,
    InvalidRequest,
    UnsupportedVersion,
    Unavailable,
    StaleCapability,
    SourceChanged,
    ApprovalRequired,
    ReauthRequired,
    UpstreamForbidden,
    ToolRejected,
    InvalidResult,
    TooLarge,
    DeadlineExceeded,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum DispatchWire {
    NotSent,
    Sent,
    Unknown,
}

impl From<Dispatch> for DispatchWire {
    fn from(value: Dispatch) -> Self {
        match value {
            Dispatch::NotSent => Self::NotSent,
            Dispatch::Sent => Self::Sent,
            Dispatch::Unknown => Self::Unknown,
        }
    }
}

struct Failure(Code, Dispatch);

impl Failure {
    fn before(code: Code) -> Self {
        Self(code, Dispatch::NotSent)
    }
}

impl From<ReadError> for Failure {
    fn from(error: ReadError) -> Self {
        let code = match error.kind {
            ReadErrorKind::AuthRequired => Code::ReauthRequired,
            ReadErrorKind::Forbidden => Code::UpstreamForbidden,
            ReadErrorKind::ToolRejected => Code::ToolRejected,
            ReadErrorKind::InvalidResult => Code::InvalidResult,
            ReadErrorKind::TooLarge => Code::TooLarge,
            ReadErrorKind::StaleCatalog => Code::StaleCapability,
            ReadErrorKind::InvalidCatalog | ReadErrorKind::Transport => Code::Unavailable,
        };
        Self(code, error.dispatch)
    }
}

struct Selection {
    source_revision: String,
    tool: String,
    schema_revision: String,
    arguments: Map<String, Value>,
}

impl Service {
    pub(super) fn new(policy: Policy, db: Database) -> Self {
        Self {
            policy,
            db,
            #[cfg(test)]
            fixture_root: None,
        }
    }

    pub(super) async fn handle(&self, frame: Vec<u8>, deadline: Instant) -> Vec<u8> {
        let start = Instant::now();
        let deadline = deadline - Duration::from_millis(25);
        let dispatch = std::sync::atomic::AtomicU8::new(0);
        let result = match timeout_at(deadline, self.run(frame, &dispatch, deadline)).await {
            Ok(result) => result,
            Err(_) => Err(Failure(Code::DeadlineExceeded, dispatch_state(&dispatch))),
        };
        let reply = result.unwrap_or_else(|error| {
            tracing::debug!(code = ?error.0, elapsed_ms = start.elapsed().as_millis(), "local MCP broker request refused");
            error_reply(error)
        });
        match serde_json::to_vec(&reply) {
            Ok(bytes) if bytes.len() < MAX_REPLY_BYTES => bytes,
            _ => serde_json::to_vec(&error_reply(Failure(
                Code::TooLarge,
                dispatch_state(&dispatch),
            )))
            .expect("fixed error response is serializable"),
        }
    }

    async fn run(
        &self,
        frame: Vec<u8>,
        dispatch: &std::sync::atomic::AtomicU8,
        deadline: Instant,
    ) -> Result<Reply, Failure> {
        let request =
            serde_json::from_slice(&frame).map_err(|_| Failure::before(Code::InvalidRequest))?;
        let (v, token, alias, call) = match request {
            Request::Discover { v, token, server } => (v, token, server, None),
            Request::Call {
                v,
                token,
                server,
                source_revision,
                tool,
                schema_revision,
                arguments,
            } => (
                v,
                token,
                server,
                Some(Selection {
                    source_revision,
                    tool,
                    schema_revision,
                    arguments,
                }),
            ),
        };
        if v != 1 {
            return Err(Failure::before(Code::UnsupportedVersion));
        }
        let approved = self
            .policy
            .authorize(&token, &alias, call.as_ref().map(|c| c.tool.as_str()))
            .map_err(|error| {
                Failure::before(match error {
                    Denial::Unauthenticated => Code::Unauthenticated,
                    Denial::Denied => Code::Denied,
                })
            })?;
        let grant = self.eligible(&approved).await?;
        let source_revision = source_revision(&approved);
        if call
            .as_ref()
            .is_some_and(|call| call.source_revision != source_revision)
        {
            return Err(Failure::before(Code::SourceChanged));
        }
        let mut session = self
            .open(approved.endpoint.as_str(), &grant.access_token)
            .await?;
        let result = self
            .connected(
                &mut session,
                &approved,
                &grant,
                source_revision,
                call,
                dispatch,
            )
            .await;
        // Cleanup is optional and does not turn a completed read into a timeout.
        let cleanup = async {
            if self.check_bearer(&approved, &grant).await.is_ok() {
                session.close().await;
            }
        };
        let _ = timeout_at(
            deadline.min(Instant::now() + Duration::from_millis(100)),
            cleanup,
        )
        .await;
        // Even a valid old page cannot establish coverage after the slot changed.
        if result.is_ok() {
            self.eligible(&approved)
                .await
                .map_err(|error| Failure(error.0, dispatch_state(dispatch)))?;
        }
        result
    }

    async fn connected(
        &self,
        session: &mut ReadSession,
        approved: &AuthorizedGrant<'_>,
        grant: &McpBrokerAccessGrant,
        source_revision: String,
        call: Option<Selection>,
        dispatch: &std::sync::atomic::AtomicU8,
    ) -> Result<Reply, Failure> {
        let catalog = session.catalog().await?;
        let Some(call) = call else {
            let tools = catalog
                .into_iter()
                .filter(|tool| approved.tools.contains(&tool.name))
                .map(|tool| {
                    let schema_revision = schema_revision(&tool);
                    AdvertisedTool {
                        name: tool.name,
                        input_schema: tool.input_schema,
                        schema_revision,
                    }
                })
                .collect();
            return Ok(Reply::Discovery {
                v: 1,
                ok: true,
                source_revision,
                tools,
            });
        };
        let tool = catalog
            .iter()
            .find(|tool| tool.name == call.tool)
            .filter(|tool| schema_revision(tool) == call.schema_revision)
            .ok_or_else(|| Failure::before(Code::StaleCapability))?;
        self.check_bearer(approved, grant).await?;
        // A cancelled future has no more evidence until the transport classifies it.
        dispatch.store(1, std::sync::atomic::Ordering::Relaxed);
        let result = session.call(&tool.name, call.arguments).await;
        let evidence = result
            .as_ref()
            .map_or_else(|error| error.dispatch, |_| Dispatch::Sent);
        dispatch.store(
            match evidence {
                Dispatch::NotSent => 0,
                Dispatch::Unknown => 1,
                Dispatch::Sent => 2,
            },
            std::sync::atomic::Ordering::Relaxed,
        );
        Ok(Reply::Result {
            v: 1,
            ok: true,
            data: result?,
        })
    }

    async fn check_bearer(
        &self,
        approved: &AuthorizedGrant<'_>,
        previous: &McpBrokerAccessGrant,
    ) -> Result<(), Failure> {
        let current = self.eligible(approved).await?;
        if current.access_token != previous.access_token {
            return Err(Failure::before(Code::Unavailable));
        }
        Ok(())
    }

    async fn eligible(
        &self,
        approved: &AuthorizedGrant<'_>,
    ) -> Result<McpBrokerAccessGrant, Failure> {
        let state = self
            .db
            .mcp_broker_grant(approved.slot)
            .await
            .map_err(|_| Failure::before(Code::Unavailable))?;
        let grant = match state {
            McpBrokerGrantState::Available(grant) => grant,
            McpBrokerGrantState::Missing => return Err(Failure::before(Code::ReauthRequired)),
            McpBrokerGrantState::Disabled | McpBrokerGrantState::RemovalPending => {
                return Err(Failure::before(Code::Denied))
            }
        };
        if grant.metadata.grant_id != *approved.grant_id {
            return Err(Failure::before(Code::ApprovalRequired));
        }
        check_metadata(&grant.metadata, approved.endpoint).map_err(|reason| {
            Failure::before(match reason {
                Eligibility::Expired => Code::ReauthRequired,
                Eligibility::ResourceMismatch | Eligibility::ScopesMissing => Code::Denied,
            })
        })?;
        if !grant
            .metadata
            .scopes
            .iter()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .eq(approved.scopes.iter().map(String::as_str))
        {
            return Err(Failure::before(Code::Denied));
        }
        Ok(grant)
    }

    async fn open(&self, url: &str, bearer: &str) -> Result<ReadSession, ReadError> {
        #[cfg(test)]
        if let Some(root) = &self.fixture_root {
            return ReadSession::open_with_test_root(url, bearer, root).await;
        }
        ReadSession::open(url, bearer).await
    }
}

fn revision(value: &impl Serialize) -> String {
    let canonical = serde_json::to_vec(value).expect("revision inputs are JSON representable");
    URL_SAFE_NO_PAD.encode(Sha256::digest(canonical))
}

fn source_revision(approved: &AuthorizedGrant<'_>) -> String {
    revision(&(
        "source-v1",
        approved.principal,
        approved.alias,
        approved.endpoint.as_str(),
        approved.slot,
        approved.grant_id,
        approved.scopes,
    ))
}

fn schema_revision(tool: &Tool) -> String {
    revision(&("schema-v1", &tool.name, &tool.input_schema))
}

fn error_reply(error: Failure) -> Reply {
    Reply::Error {
        v: 1,
        ok: false,
        code: error.0,
        dispatch: error.1.into(),
    }
}

fn dispatch_state(dispatch: &std::sync::atomic::AtomicU8) -> Dispatch {
    match dispatch.load(std::sync::atomic::Ordering::Relaxed) {
        0 => Dispatch::NotSent,
        2 => Dispatch::Sent,
        _ => Dispatch::Unknown,
    }
}
