use super::{
    grants::SavedGrants,
    local::MAX_REPLY_BYTES,
    policy::{AuthorizedGrant, Denial, Policy},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use phoenix_db::{
    McpBrokerAccessGrant, McpBrokerBearerKind, McpBrokerGrantFields, McpBrokerGrantState,
};
use phoenix_mcp::broker::{Dispatch, ReadError, ReadErrorKind, ReadSession, Tool};
use phoenix_mcp::{BrokerGrantPin, BrokerRenewalBinding, BrokerRenewalError, McpClientManager};
use phoenix_time::timer::{timeout_at, Instant};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod tests;

#[cfg(test)]
type RenewalVerificationEvents =
    tokio::sync::mpsc::UnboundedSender<tokio::sync::oneshot::Sender<()>>;

pub(super) struct Service {
    policy: Policy,
    grants: SavedGrants,
    renewal: Option<(Arc<McpClientManager>, CancellationToken)>,
    #[cfg(test)]
    fixture_root: Option<Vec<u8>>,
    #[cfg(test)]
    renewal_verification_events: Option<RenewalVerificationEvents>,
    #[cfg(test)]
    before_renewal_events: Option<RenewalVerificationEvents>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Discover {
        v: u32,
        token: String,
        server: String,
    },
    Check {
        v: u32,
        token: String,
        server: String,
        tool: String,
        source_revision: String,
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
    Check {
        v: u8,
        ok: bool,
        status: CheckStatus,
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

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum CheckStatus {
    LocallyEligible,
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

#[derive(Clone, Copy)]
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

struct Binding {
    source_revision: String,
    tool: String,
}

struct ReadAuthority<'a> {
    grant: &'a McpBrokerAccessGrant,
    renewal: Option<&'a BrokerRenewalBinding>,
}

struct Selection {
    binding: Binding,
    schema_revision: String,
    arguments: Map<String, Value>,
}

enum Operation {
    Discover,
    Check(Binding),
    Call(Selection),
}

impl Operation {
    fn binding(&self) -> Option<&Binding> {
        match self {
            Self::Discover => None,
            Self::Check(binding) => Some(binding),
            Self::Call(selection) => Some(&selection.binding),
        }
    }
}

impl Service {
    pub(super) fn new(policy: Policy, grants: SavedGrants) -> Self {
        Self {
            policy,
            grants,
            renewal: None,
            #[cfg(test)]
            fixture_root: None,
            #[cfg(test)]
            renewal_verification_events: None,
            #[cfg(test)]
            before_renewal_events: None,
        }
    }

    pub(super) fn with_renewal(
        mut self,
        manager: Arc<McpClientManager>,
        stop: CancellationToken,
    ) -> Self {
        self.renewal = Some((manager, stop));
        self
    }

    pub(super) async fn handle(&self, frame: Vec<u8>, deadline: Instant) -> Vec<u8> {
        let start = Instant::now();
        let deadline = deadline - Duration::from_millis(25);
        let dispatch = Mutex::new(Dispatch::NotSent);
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
        dispatch: &Mutex<Dispatch>,
        deadline: Instant,
    ) -> Result<Reply, Failure> {
        let request =
            serde_json::from_slice(&frame).map_err(|_| Failure::before(Code::InvalidRequest))?;
        let (v, token, alias, operation) = match request {
            Request::Discover { v, token, server } => (v, token, server, Operation::Discover),
            Request::Check {
                v,
                token,
                server,
                tool,
                source_revision,
            } => (
                v,
                token,
                server,
                Operation::Check(Binding {
                    source_revision,
                    tool,
                }),
            ),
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
                Operation::Call(Selection {
                    binding: Binding {
                        source_revision,
                        tool,
                    },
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
            .authorize(&token, &alias, operation.binding().map(|b| b.tool.as_str()))
            .map_err(|error| {
                Failure::before(match error {
                    Denial::Unauthenticated => Code::Unauthenticated,
                    Denial::Denied => Code::Denied,
                })
            })?;
        let source_revision = source_revision(&approved);
        let selection = match operation {
            Operation::Discover => None,
            Operation::Call(call) => Some(call),
            Operation::Check(binding) => {
                self.check_local(&approved, &binding, &source_revision)
                    .await?;
                return Ok(Reply::Check {
                    v: 1,
                    ok: true,
                    status: CheckStatus::LocallyEligible,
                });
            }
        };
        self.read_upstream(&approved, source_revision, selection, dispatch, deadline)
            .await
    }

    async fn read_upstream(
        &self,
        approved: &AuthorizedGrant<'_>,
        source_revision: String,
        selection: Option<Selection>,
        dispatch: &Mutex<Dispatch>,
        deadline: Instant,
    ) -> Result<Reply, Failure> {
        let metadata = self.saved_metadata(approved).await?;
        if let Some(call) = &selection {
            call.binding.require_revision(&source_revision)?;
        }
        let renewal = if expired(&metadata) {
            Some(self.renew_for_read(approved, deadline).await)
        } else {
            None
        };
        let grant = self.eligible(approved).await.map_err(|error| {
            if matches!(error.0, Code::Unavailable | Code::ReauthRequired) {
                if let Some(Err(renewal_error)) = &renewal {
                    return *renewal_error;
                }
            }
            error
        })?;
        let renewal = if grant.kind == McpBrokerBearerKind::Saved {
            // The separate read may see a same-grant refresh the ordinary lifecycle completed
            // while our earlier metadata was expired, even if broker renewal was refused.
            None
        } else if let Some(Ok(binding)) = renewal {
            Some(binding)
        } else {
            // The winning flight can publish its new epoch before clearing the old flight.
            // Rebind the accepted row and verify it below; do not retry the exchange.
            let (manager, _) = self
                .renewal
                .as_ref()
                .ok_or_else(|| Failure::before(Code::Unavailable))?;
            Some(
                self.renewal_outcome(
                    approved,
                    manager.broker_published_binding(broker_pin(approved)).await,
                )
                .await?,
            )
        };
        let authority = ReadAuthority {
            grant: &grant,
            renewal: renewal.as_ref(),
        };
        if authority.renewal.is_some() {
            self.verify_session_authority(approved, &authority).await?;
        }
        let mut session = self
            .open(approved.endpoint.as_str(), &grant.access_token)
            .await?;
        let result = self
            .connected(
                &mut session,
                approved,
                &authority,
                source_revision,
                selection,
                dispatch,
            )
            .await;
        // Cleanup is optional and does not turn a completed read into a timeout.
        let cleanup = async {
            if self
                .verify_session_authority(approved, &authority)
                .await
                .is_ok()
            {
                session.close().await;
            }
        };
        let now = Instant::now();
        if deadline.saturating_duration_since(now) > Duration::from_millis(200) {
            let _ = timeout_at(now + Duration::from_millis(100), cleanup).await;
        }
        // Even a valid old page cannot establish coverage after the slot changed.
        if result.is_ok() {
            let checked = async {
                self.eligible(approved).await?;
                self.verify_renewal(approved, authority.renewal, None).await
            }
            .await;
            checked.map_err(|error| Failure(error.0, dispatch_state(dispatch)))?;
        }
        result
    }

    async fn connected(
        &self,
        session: &mut ReadSession,
        approved: &AuthorizedGrant<'_>,
        authority: &ReadAuthority<'_>,
        source_revision: String,
        call: Option<Selection>,
        dispatch: &Mutex<Dispatch>,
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
            .find(|tool| tool.name == call.binding.tool)
            .filter(|tool| schema_revision(tool) == call.schema_revision)
            .ok_or_else(|| Failure::before(Code::StaleCapability))?;
        self.verify_session_authority(approved, authority).await?;
        // A cancelled future has no more evidence until the transport classifies it.
        *dispatch.lock().expect("dispatch evidence lock") = Dispatch::Unknown;
        let result = session.call(&tool.name, call.arguments).await;
        let evidence = result
            .as_ref()
            .map_or_else(|error| error.dispatch, |_| Dispatch::Sent);
        *dispatch.lock().expect("dispatch evidence lock") = evidence;
        Ok(Reply::Result {
            v: 1,
            ok: true,
            data: result?,
        })
    }

    async fn verify_session_authority(
        &self,
        approved: &AuthorizedGrant<'_>,
        authority: &ReadAuthority<'_>,
    ) -> Result<(), Failure> {
        let current = self.eligible(approved).await?;
        if current.access_token != authority.grant.access_token
            || current.kind != authority.grant.kind
        {
            return Err(Failure::before(Code::Unavailable));
        }
        self.verify_renewal(
            approved,
            authority.renewal,
            Some(&authority.grant.access_token),
        )
        .await
    }

    async fn eligible(
        &self,
        approved: &AuthorizedGrant<'_>,
    ) -> Result<McpBrokerAccessGrant, Failure> {
        let grant = available(approved, self.grants.lookup_access(approved.slot).await)?;
        validate_approval(approved, &grant.metadata)?;
        Ok(grant)
    }

    async fn saved_metadata(
        &self,
        approved: &AuthorizedGrant<'_>,
    ) -> Result<McpBrokerGrantFields, Failure> {
        let metadata = available(approved, self.grants.lookup_metadata(approved.slot).await)?;
        validate_binding(approved, &metadata)?;
        Ok(metadata)
    }

    async fn renew_for_read(
        &self,
        approved: &AuthorizedGrant<'_>,
        deadline: Instant,
    ) -> Result<BrokerRenewalBinding, Failure> {
        let (manager, stop) = self
            .renewal
            .as_ref()
            .ok_or_else(|| Failure::before(Code::ReauthRequired))?;
        #[cfg(test)]
        Self::pause_for_fixture(self.before_renewal_events.as_ref()).await;
        let result = manager
            .renew_broker_grant(broker_pin(approved), deadline, stop.clone())
            .await;
        self.renewal_outcome(approved, result).await
    }

    async fn verify_renewal(
        &self,
        approved: &AuthorizedGrant<'_>,
        binding: Option<&BrokerRenewalBinding>,
        session_bearer: Option<&str>,
    ) -> Result<(), Failure> {
        let Some(binding) = binding else {
            return Ok(());
        };
        let (manager, _) = self.renewal.as_ref().expect("renewed reads have a manager");
        #[cfg(test)]
        Self::pause_for_fixture(self.renewal_verification_events.as_ref()).await;
        let result = manager.verify_broker_renewal(binding, session_bearer).await;
        self.renewal_outcome(approved, result).await
    }

    #[cfg(test)]
    async fn pause_for_fixture(events: Option<&RenewalVerificationEvents>) {
        if let Some(events) = events {
            let (resume, wait) = tokio::sync::oneshot::channel();
            if events.send(resume).is_ok() {
                let _ = wait.await;
            }
        }
    }

    async fn renewal_outcome<T>(
        &self,
        approved: &AuthorizedGrant<'_>,
        result: Result<T, BrokerRenewalError>,
    ) -> Result<T, Failure> {
        match result {
            Ok(result) => Ok(result),
            Err(error) => {
                let state = self.grants.lookup_metadata(approved.slot).await;
                let metadata = match state {
                    Ok(
                        McpBrokerGrantState::RotationPending(metadata)
                        | McpBrokerGrantState::Available(metadata),
                    ) => metadata,
                    other => available(approved, other)?,
                };
                validate_binding(approved, &metadata)?;
                Err(Failure::before(match error {
                    BrokerRenewalError::Denied => Code::Denied,
                    BrokerRenewalError::ReauthRequired => Code::ReauthRequired,
                    BrokerRenewalError::Unavailable => Code::Unavailable,
                    BrokerRenewalError::Deadline => Code::DeadlineExceeded,
                }))
            }
        }
    }

    async fn check_local(
        &self,
        approved: &AuthorizedGrant<'_>,
        binding: &Binding,
        source_revision: &str,
    ) -> Result<(), Failure> {
        let metadata = self.saved_metadata(approved).await?;
        require_unexpired(&metadata)?;
        binding.require_revision(source_revision)
    }

    async fn open(&self, url: &str, bearer: &str) -> Result<ReadSession, ReadError> {
        #[cfg(test)]
        if let Some(root) = &self.fixture_root {
            return ReadSession::open_with_test_root(url, bearer, root).await;
        }
        ReadSession::open(url, bearer).await
    }
}

fn broker_pin(approved: &AuthorizedGrant<'_>) -> BrokerGrantPin {
    BrokerGrantPin {
        slot: approved.slot.into(),
        endpoint: approved.endpoint.clone(),
        grant_id: *approved.grant_id,
        scopes: approved.scopes.as_set().clone(),
    }
}

fn available<T>(
    approved: &AuthorizedGrant<'_>,
    state: phoenix_db::DbResult<McpBrokerGrantState<T>>,
) -> Result<T, Failure> {
    match state.map_err(|_| Failure::before(Code::Unavailable))? {
        McpBrokerGrantState::Available(grant) => Ok(grant),
        McpBrokerGrantState::RotationPending(metadata) => {
            validate_approval(approved, &metadata)?;
            Err(Failure::before(Code::Unavailable))
        }
        McpBrokerGrantState::Missing => Err(Failure::before(Code::ReauthRequired)),
        McpBrokerGrantState::Disabled
        | McpBrokerGrantState::RemovalPending
        | McpBrokerGrantState::ScopesMissing
        | McpBrokerGrantState::ScopeMetadataInvalid
        | McpBrokerGrantState::ScopeMetadataTooLarge => Err(Failure::before(Code::Denied)),
    }
}

fn validate_approval(
    approved: &AuthorizedGrant<'_>,
    grant: &McpBrokerGrantFields,
) -> Result<(), Failure> {
    validate_binding(approved, grant)?;
    require_unexpired(grant)
}

fn validate_binding(
    approved: &AuthorizedGrant<'_>,
    grant: &McpBrokerGrantFields,
) -> Result<(), Failure> {
    if grant.grant_id != *approved.grant_id {
        return Err(Failure::before(Code::ApprovalRequired));
    }
    if grant.resource_uri != phoenix_mcp::oauth::canonical_resource(approved.endpoint.as_str())
        || &grant.scopes != approved.scopes
    {
        return Err(Failure::before(Code::Denied));
    }
    Ok(())
}

fn expired(grant: &McpBrokerGrantFields) -> bool {
    grant.expires_at <= phoenix_time::utc_now().timestamp()
}

fn require_unexpired(grant: &McpBrokerGrantFields) -> Result<(), Failure> {
    if expired(grant) {
        return Err(Failure::before(Code::ReauthRequired));
    }
    Ok(())
}

impl Binding {
    fn require_revision(&self, current: &str) -> Result<(), Failure> {
        if self.source_revision == current {
            Ok(())
        } else {
            Err(Failure::before(Code::SourceChanged))
        }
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
        approved.scopes.as_set(),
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

fn dispatch_state(dispatch: &Mutex<Dispatch>) -> Dispatch {
    *dispatch.lock().expect("dispatch evidence lock")
}
