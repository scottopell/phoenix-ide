use crate::{
    CallContext, McpCatalog, McpConfigSource, McpOneShotError, McpRequestError, McpServer,
    McpServerConfig, McpToolDef, NativeDispatchGuard, OAuthBearer, OAuthRecoveryKind,
    ToolResultMode, TransportError, USER_CATALOG_UNAVAILABLE,
};
use serde_json::Value;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

const MAILBOX_CAPACITY: usize = 64;

#[derive(Clone)]
pub(crate) enum SupervisorState {
    Ready(Arc<McpServer>),
    Connecting,
    Recovering,
    Failed,
    Removed,
}

#[derive(Debug, Clone)]
pub(crate) enum RecoveryTarget {
    Configured,
    Remove,
}

#[derive(Clone)]
pub(crate) struct OAuthRetryPlan {
    pub(crate) scopes: Vec<String>,
    pub(crate) www_authenticate: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Snapshot {
    pub(crate) recovery_target: RecoveryTarget,
    pub(crate) epoch: u64,
    pub(crate) owner_reauthorization_epoch: Option<u64>,
    pub(crate) source: McpConfigSource,
    pub(crate) state: SupervisorState,
    pub(crate) config: McpServerConfig,
    pub(crate) last_error: Option<String>,
    pub(crate) pending_oauth_url: Option<String>,
    pub(crate) next_retry_at: Option<i64>,
}

impl std::fmt::Debug for SupervisorState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready(_) => formatter.write_str("Ready(..)"),
            Self::Connecting => formatter.write_str("Connecting"),
            Self::Recovering => formatter.write_str("Recovering"),
            Self::Failed => formatter.write_str("Failed"),
            Self::Removed => formatter.write_str("Removed"),
        }
    }
}

impl Snapshot {
    pub(crate) fn is_ready(&self) -> bool {
        matches!(self.state, SupervisorState::Ready(_))
    }
}

#[derive(Debug)]
pub(crate) enum CallRecovery {
    None,
    Transport,
    OAuth(OAuthRecoveryKind),
    CancelledTransport,
}

pub(crate) struct CallOutcome {
    pub(crate) epoch: u64,
    pub(crate) result: Result<String, McpRequestError>,
    pub(crate) recovery: CallRecovery,
}

pub(crate) struct CallFailure {
    pub(crate) error: McpOneShotError,
    pub(crate) completion: Option<oneshot::Receiver<Result<CallOutcome, McpOneShotError>>>,
}

impl From<McpOneShotError> for CallFailure {
    fn from(error: McpOneShotError) -> Self {
        Self {
            error,
            completion: None,
        }
    }
}

pub(crate) struct DefinitionsOutcome {
    pub(crate) epoch: u64,
    pub(crate) result: Result<Vec<McpToolDef>, McpRequestError>,
    pub(crate) recoverable: bool,
}

#[derive(Clone)]
pub(crate) struct SupervisorHandle {
    mailbox: mpsc::Sender<Command>,
    snapshots: watch::Receiver<Snapshot>,
    pub(crate) incarnation: uuid::Uuid,
}

#[derive(Clone, Copy)]
pub(crate) enum DispatchEpoch {
    #[cfg(test)]
    Any,
    Exact(u64),
    OwnerGrant(McpCatalog, Option<u64>),
}

impl DispatchEpoch {
    pub(crate) fn catalog(self) -> McpCatalog {
        match self {
            Self::OwnerGrant(catalog, _) => catalog,
            Self::Exact(_) => McpCatalog::Ordinary,
            #[cfg(test)]
            Self::Any => McpCatalog::Ordinary,
        }
    }
}

pub(crate) enum ReadyCutover {
    Serve,
    SaveManagement,
}

pub(crate) enum ReadyReplacement {
    Refused(McpServer),
    SessionConflict(McpServer),
    SaveFailed(McpServer),
    Published(u64),
    CommittedButUnavailable(McpServer, u64),
    SavedManagement(McpServer),
}

pub(crate) type CommitReady = futures::future::BoxFuture<'static, Result<bool, String>>;
type CommitReadyReplacement =
    futures::future::BoxFuture<'static, Result<Option<ReadyCutover>, String>>;

pub(crate) enum BrokerReconciliation {
    Preserve(crate::BrokerRenewalError),
    Install {
        bearer: OAuthBearer,
        publish: CommitReady,
    },
    Retire(crate::BrokerRenewalError),
}

type CommitBrokerRotation = futures::future::BoxFuture<'static, BrokerReconciliation>;

impl SupervisorHandle {
    pub(crate) fn same_actor(&self, other: &Self) -> bool {
        self.mailbox.same_channel(&other.mailbox)
    }

    pub(crate) fn connecting(config: McpServerConfig) -> Self {
        Self::connecting_from_source(config, McpConfigSource::Other)
    }

    pub(crate) fn connecting_from_source(config: McpServerConfig, source: McpConfigSource) -> Self {
        Self::spawn(config, SupervisorState::Connecting, source)
    }

    #[cfg(test)]
    pub(crate) fn connected(server: McpServer) -> Self {
        Self::connected_from_source(server, false)
    }

    #[cfg(test)]
    pub(crate) fn connected_from_source(server: McpServer, native_user_source: bool) -> Self {
        let config = server.config();
        Self::spawn(
            config,
            SupervisorState::Ready(Arc::new(server)),
            if native_user_source {
                McpConfigSource::TrustedNativeUser
            } else {
                McpConfigSource::User
            },
        )
    }

    fn spawn(config: McpServerConfig, state: SupervisorState, source: McpConfigSource) -> Self {
        let initial = Snapshot {
            recovery_target: RecoveryTarget::Configured,
            epoch: 0,
            owner_reauthorization_epoch: None,
            source,
            state: state.clone(),
            config,
            last_error: None,
            pending_oauth_url: None,
            next_retry_at: None,
        };
        let (mailbox, commands) = mpsc::channel(MAILBOX_CAPACITY);
        let (snapshots, snapshot) = watch::channel(initial.clone());
        tokio::spawn(
            Actor {
                mailbox: mailbox.downgrade(),
                commands,
                snapshots,
                snapshot: initial,
                state,
                epoch: 0,
                recovery_from: None,
                broker_reconciled_epoch: None,
                next_call_id: 1,
                stdio_active: false,
                stdio_queue: VecDeque::new(),
                active_calls: HashMap::new(),
                teardown_retry: Vec::new(),
                retry_attempt: 0,
                oauth_plan: None,
            }
            .run(),
        );
        Self {
            mailbox,
            snapshots: snapshot,
            incarnation: uuid::Uuid::new_v4(),
        }
    }

    /// Read the current snapshot without going through the mailbox.
    pub(crate) fn snapshot(&self) -> Snapshot {
        self.snapshots.borrow().clone()
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<Snapshot> {
        self.snapshots.clone()
    }

    pub(crate) async fn schedule_retry(
        &self,
        epoch: u64,
        error: String,
        minimum: Duration,
    ) -> Option<Duration> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::ScheduleRetry {
                epoch,
                error,
                minimum,
                reply,
            })
            .await
            .ok()?;
        receive.await.ok().flatten()
    }

    pub(crate) async fn begin_retry(&self, epoch: u64) -> bool {
        let (reply, receive) = oneshot::channel();
        if self
            .mailbox
            .send(Command::BeginRetry { epoch, reply })
            .await
            .is_err()
        {
            return false;
        }
        receive.await.unwrap_or(false)
    }

    pub(crate) async fn wait_for_settled(&self) {
        let mut snapshots = self.subscribe();
        loop {
            let snapshot = snapshots.borrow().clone();
            if snapshot.pending_oauth_url.is_some()
                || !matches!(
                    snapshot.state,
                    SupervisorState::Connecting | SupervisorState::Recovering
                )
            {
                return;
            }
            if snapshots.changed().await.is_err() {
                return;
            }
        }
    }

    pub(crate) async fn status(&self) -> Option<Snapshot> {
        let (reply, receive) = oneshot::channel();
        self.mailbox.send(Command::Status { reply }).await.ok()?;
        receive.await.ok()
    }

    /// Advance the epoch and set the actor to Connecting, terminating
    /// any existing server.  Returns the new epoch for the caller to
    /// use when publishing or failing the connect attempt.
    pub(crate) async fn reconfigure(&self, config: McpServerConfig) -> Result<u64, String> {
        self.reconfigure_from_source(config, None).await
    }

    pub(crate) async fn reconfigure_from_source(
        &self,
        config: McpServerConfig,
        source: Option<McpConfigSource>,
    ) -> Result<u64, String> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::Reconfigure {
                config,
                source,
                reply,
            })
            .await
            .map_err(|_| stopped())?;
        receive.await.map_err(|_| stopped())?
    }

    pub(crate) async fn set_source(&self, source: McpConfigSource) -> Result<(), String> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::SetSource { source, reply })
            .await
            .map_err(|_| stopped())?;
        receive.await.map_err(|_| stopped())
    }

    #[cfg(test)]
    pub(crate) async fn call(
        &self,
        tool: String,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<CallOutcome, String> {
        self.call_for_config(self.snapshot().config, tool, arguments, cancel, None)
            .await
            .map_err(|error| error.message().to_string())
    }

    #[cfg(test)]
    pub(crate) async fn call_for_config(
        &self,
        config: McpServerConfig,
        tool: String,
        arguments: Value,
        cancel: CancellationToken,
        expected_schema: Option<Value>,
    ) -> Result<CallOutcome, McpOneShotError> {
        self.call_bound(
            config,
            DispatchEpoch::Any,
            tool,
            arguments,
            cancel,
            expected_schema,
        )
        .await
    }

    pub(crate) async fn call_bound(
        &self,
        config: McpServerConfig,
        expected_epoch: DispatchEpoch,
        tool: String,
        arguments: Value,
        cancel: CancellationToken,
        expected_schema: Option<Value>,
    ) -> Result<CallOutcome, McpOneShotError> {
        let deadline = config.tool_call_deadline()?;
        self.call_bound_retaining_completion(
            config,
            expected_epoch,
            tool,
            arguments,
            cancel,
            expected_schema,
            None,
            deadline,
            ToolResultMode::ProjectedText,
        )
        .await
        .map_err(|failure| failure.error)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn call_bound_retaining_completion(
        &self,
        config: McpServerConfig,
        expected_epoch: DispatchEpoch,
        tool: String,
        arguments: Value,
        cancel: CancellationToken,
        expected_schema: Option<Value>,
        dispatch_guard: Option<NativeDispatchGuard>,
        deadline: phoenix_time::timer::Instant,
        result_mode: ToolResultMode,
    ) -> Result<CallOutcome, CallFailure> {
        let (reply, mut receive) = oneshot::channel();
        let call_cancel = cancel.child_token();
        let command = Command::Call {
            config,
            expected_epoch,
            expected_schema,
            tool,
            arguments,
            dispatch_guard,
            result_mode,
            cancel: call_cancel.clone(),
            reply,
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(McpOneShotError::NotDispatched("MCP tool call cancelled".into()).into()),
            () = phoenix_time::timer::sleep_until(deadline) => {
                return Err(McpOneShotError::NotDispatched("MCP tool call timed out while enqueueing".into()).into());
            }
            result = self.mailbox.send(command) => result.map_err(|_| McpOneShotError::NotDispatched(stopped()))?,
        }
        let completed = tokio::select! {
            biased;
            result = &mut receive => Some(result),
            () = phoenix_time::timer::sleep_until(deadline) => None,
        };
        if let Some(result) = completed {
            result
                .unwrap_or_else(|_| Err(McpOneShotError::Uncertain(stopped())))
                .map_err(Into::into)
        } else {
            call_cancel.cancel();
            Err(CallFailure {
                error: McpOneShotError::Uncertain("MCP tool call timed out".into()),
                completion: Some(receive),
            })
        }
    }

    #[cfg(test)]
    pub(crate) async fn inspect(&self) -> Result<DefinitionsOutcome, String> {
        self.inspect_in_catalog(McpCatalog::Ordinary).await
    }

    pub(crate) async fn inspect_in_catalog(
        &self,
        catalog: McpCatalog,
    ) -> Result<DefinitionsOutcome, String> {
        self.inspect_with(Inspection::Catalog(catalog)).await
    }

    pub(crate) async fn inspect_guarded(
        &self,
        epoch: u64,
        guard: NativeDispatchGuard,
    ) -> Result<DefinitionsOutcome, String> {
        self.inspect_with(Inspection::Native { epoch, guard }).await
    }

    async fn inspect_with(&self, inspection: Inspection) -> Result<DefinitionsOutcome, String> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::Inspect { inspection, reply })
            .await
            .map_err(|_| stopped())?;
        receive.await.unwrap_or_else(|_| Err(stopped()))
    }

    /// Attempt to claim recovery leadership for `observed_epoch`.
    #[cfg(test)]
    pub(crate) async fn claim_recovery(&self, observed_epoch: u64) -> RecoveryClaim {
        self.claim_recovery_in_catalog(observed_epoch, McpCatalog::Ordinary)
            .await
    }

    pub(crate) async fn claim_recovery_in_catalog(
        &self,
        observed_epoch: u64,
        catalog: McpCatalog,
    ) -> RecoveryClaim {
        self.claim(observed_epoch, RecoveryKind::Transport(catalog))
            .await
    }

    #[cfg(test)]
    pub(crate) async fn claim_oauth_recovery(&self, observed_epoch: u64) -> RecoveryClaim {
        self.claim_oauth_recovery_in_catalog(observed_epoch, McpCatalog::Ordinary)
            .await
    }

    pub(crate) async fn claim_oauth_recovery_in_catalog(
        &self,
        observed_epoch: u64,
        catalog: McpCatalog,
    ) -> RecoveryClaim {
        self.claim(observed_epoch, RecoveryKind::OAuth(catalog))
            .await
    }

    pub(crate) async fn claim_pinned_recovery(&self, observed_epoch: u64) -> RecoveryClaim {
        self.claim(observed_epoch, RecoveryKind::Pinned).await
    }

    async fn claim(&self, observed_epoch: u64, kind: RecoveryKind) -> RecoveryClaim {
        let (reply, receive) = oneshot::channel();
        if self
            .mailbox
            .send(Command::Claim {
                observed_epoch,
                kind,
                reply,
            })
            .await
            .is_err()
        {
            return RecoveryClaim::Unavailable(stopped());
        }
        receive
            .await
            .unwrap_or_else(|_| RecoveryClaim::Unavailable(stopped()))
    }

    pub(crate) async fn reconcile_broker_rotation(
        &self,
        epoch: u64,
        grant: crate::McpOAuthGrantId,
        commit: CommitBrokerRotation,
    ) -> Result<u64, crate::BrokerRenewalError> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::ReconcileBrokerRotation {
                epoch,
                grant,
                commit,
                reply,
            })
            .await
            .map_err(|_| crate::BrokerRenewalError::Unavailable)?;
        receive
            .await
            .map_err(|_| crate::BrokerRenewalError::Unavailable)?
    }

    pub(crate) async fn finish_oauth_recovery(
        &self,
        epoch: u64,
        bearer: OAuthBearer,
    ) -> Result<bool, String> {
        self.oauth_recovery(epoch, bearer, OAuthRecoveryNext::Recovering)
            .await
            .map(|epoch| epoch.is_some())
    }

    pub(crate) async fn restart_after_oauth(
        &self,
        epoch: u64,
        bearer: OAuthBearer,
        config: McpServerConfig,
    ) -> Result<Option<u64>, String> {
        self.oauth_recovery(
            epoch,
            bearer,
            OAuthRecoveryNext::Reconnect(Box::new(config)),
        )
        .await
    }

    async fn oauth_recovery(
        &self,
        epoch: u64,
        bearer: OAuthBearer,
        next: OAuthRecoveryNext,
    ) -> Result<Option<u64>, String> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::FinishOAuthRecovery {
                epoch,
                bearer,
                next,
                reply,
            })
            .await
            .map_err(|_| stopped())?;
        receive.await.map_err(|_| stopped())?
    }

    pub(crate) async fn await_oauth(&self, epoch: u64, url: String, error: String) -> bool {
        let (reply, receive) = oneshot::channel();
        if self
            .mailbox
            .send(Command::AwaitOAuth {
                epoch,
                url,
                error,
                reply,
            })
            .await
            .is_err()
        {
            return false;
        }
        receive.await.unwrap_or(false)
    }

    pub(crate) async fn replace_ready(
        &self,
        epoch: u64,
        predecessor: crate::McpOAuthGrantId,
        server: McpServer,
        commit: CommitReadyReplacement,
    ) -> Result<ReadyReplacement, String> {
        let (reply, receive) = oneshot::channel();
        if let Err(error) = self
            .mailbox
            .send(Command::ReplaceReady {
                epoch,
                predecessor,
                server,
                commit,
                reply,
            })
            .await
        {
            let Command::ReplaceReady { server, .. } = error.0 else {
                unreachable!()
            };
            return Ok(ReadyReplacement::Refused(server));
        }
        receive.await.map_err(|_| stopped())
    }

    /// Publish a freshly connected server for `epoch`.  Returns false
    /// (and terminates the server) if the epoch is stale.
    pub(crate) async fn publish(&self, epoch: u64, server: McpServer) -> bool {
        let (reply, receive) = oneshot::channel();
        if let Err(error) = self
            .mailbox
            .send(Command::Publish {
                epoch,
                server,
                reply,
            })
            .await
        {
            if let Command::Publish { server, .. } = error.0 {
                if let Err(error) = server.terminate().await {
                    tracing::warn!(%error, "MCP transport teardown failed after supervisor stopped");
                }
            }
            return false;
        }
        receive.await.unwrap_or(false)
    }

    pub(crate) async fn fail(&self, epoch: u64, error: String) -> bool {
        self.fail_with_teardown_retry(epoch, error, None).await
    }

    pub(crate) async fn retain_quiescence_failure(
        &self,
        epoch: u64,
        error: String,
        server: McpServer,
        oauth_plan: Option<OAuthRetryPlan>,
    ) {
        let (reply, receive) = oneshot::channel();
        if self
            .mailbox
            .send(Command::RetainQuiescenceFailure {
                epoch,
                error,
                server,
                oauth_plan,
                reply,
            })
            .await
            .is_ok()
        {
            let _ = receive.await;
        }
    }

    pub(crate) async fn retain_oauth_handshake_failure(
        &self,
        epoch: u64,
        error: String,
        server: McpServer,
        plan: OAuthRetryPlan,
    ) -> bool {
        let (reply, receive) = oneshot::channel();
        if let Err(error) = self
            .mailbox
            .send(Command::RetainOAuthHandshakeFailure {
                epoch,
                error,
                server,
                plan,
                reply,
            })
            .await
        {
            if let Command::RetainOAuthHandshakeFailure { server, .. } = error.0 {
                if let Err(error) = server.terminate().await {
                    tracing::warn!(%error, "MCP OAuth handshake cleanup failed after supervisor stopped");
                }
            }
            return false;
        }
        receive.await.unwrap_or(false)
    }

    pub(crate) async fn oauth_retry_plan(&self, epoch: u64) -> Option<OAuthRetryPlan> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::OAuthRetryPlan { epoch, reply })
            .await
            .ok()?;
        receive.await.ok().flatten()
    }

    pub(crate) async fn retain_oauth_plan(
        &self,
        epoch: u64,
        config: &McpServerConfig,
        plan: OAuthRetryPlan,
    ) -> bool {
        self.retain_oauth_plan_in_catalog(epoch, config, plan, McpCatalog::Ordinary)
            .await
    }

    pub(crate) async fn retain_oauth_plan_in_catalog(
        &self,
        epoch: u64,
        config: &McpServerConfig,
        plan: OAuthRetryPlan,
        catalog: McpCatalog,
    ) -> bool {
        let (reply, receive) = oneshot::channel();
        if self
            .mailbox
            .send(Command::RetainOAuthPlan {
                epoch,
                config: config.clone(),
                plan,
                catalog,
                reply,
            })
            .await
            .is_err()
        {
            return false;
        }
        receive.await.unwrap_or(false)
    }

    pub(crate) async fn deny_oauth(&self, epoch: u64, error: String, plan: OAuthRetryPlan) {
        let (reply, receive) = oneshot::channel();
        if self
            .mailbox
            .send(Command::DenyOAuth {
                epoch,
                error,
                plan,
                reply,
            })
            .await
            .is_ok()
        {
            let _ = receive.await;
        }
    }

    pub(crate) async fn retry_oauth(&self) -> Option<(RecoveryPermit, OAuthRetryPlan)> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::RetryOAuth { reply })
            .await
            .ok()?;
        receive.await.ok().flatten()
    }

    pub(crate) async fn prepare_removal(&self) -> Result<u64, String> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::PrepareRemoval { reply })
            .await
            .map_err(|_| "MCP supervisor stopped".to_owned())?;
        receive
            .await
            .map_err(|_| "MCP supervisor stopped".to_owned())?
    }

    pub(crate) async fn retain_configured(&self) {
        let (reply, receive) = oneshot::channel();
        if self
            .mailbox
            .send(Command::RetainConfigured { reply })
            .await
            .is_ok()
        {
            let _ = receive.await;
        }
    }

    pub(crate) async fn fail_with_teardown_retry(
        &self,
        epoch: u64,
        error: String,
        teardown_retry: Option<McpServer>,
    ) -> bool {
        let (reply, receive) = oneshot::channel();
        if self
            .mailbox
            .send(Command::Fail {
                epoch,
                error,
                teardown_retry,
                reply,
            })
            .await
            .is_err()
        {
            return false;
        }
        receive.await.unwrap_or(false)
    }

    #[cfg(test)]
    pub(crate) async fn unauthorized(&self, epoch: u64, url: String, error: String) -> bool {
        self.unauthorized_with_teardown_retry(epoch, url, error, None)
            .await
    }

    pub(crate) async fn unauthorized_with_teardown_retry(
        &self,
        epoch: u64,
        url: String,
        error: String,
        teardown_retry: Option<McpServer>,
    ) -> bool {
        let (reply, receive) = oneshot::channel();
        if self
            .mailbox
            .send(Command::Unauthorized {
                epoch,
                url,
                error,
                teardown_retry,
                reply,
            })
            .await
            .is_err()
        {
            return false;
        }
        receive.await.unwrap_or(false)
    }

    pub(crate) async fn remove(&self) -> Result<(), String> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::Remove { reply })
            .await
            .map_err(|_| stopped())?;
        receive.await.map_err(|_| stopped())?
    }

    pub(crate) async fn shutdown(&self) -> Result<(), String> {
        let (reply, receive) = oneshot::channel();
        self.mailbox
            .send(Command::Shutdown { reply })
            .await
            .map_err(|_| stopped())?;
        receive.await.map_err(|_| stopped())?
    }
}

fn stopped() -> String {
    "MCP supervisor stopped".to_string()
}

#[derive(Debug, Clone)]
pub(crate) struct RecoveryPermit {
    pub(crate) epoch: u64,
    pub(crate) config: McpServerConfig,
}

pub(crate) enum RecoveryClaim {
    Leader(RecoveryPermit),
    Follow(watch::Receiver<Snapshot>),
    Stale,
    Unavailable(String),
}

enum OAuthRecoveryNext {
    Recovering,
    Reconnect(Box<McpServerConfig>),
}

#[derive(Clone, Copy)]
enum RecoveryKind {
    Transport(McpCatalog),
    OAuth(McpCatalog),
    Pinned,
}

enum Inspection {
    Catalog(McpCatalog),
    Native {
        epoch: u64,
        guard: NativeDispatchGuard,
    },
}

struct QueuedCall {
    catalog: McpCatalog,
    expected_schema: Option<Value>,
    result_mode: ToolResultMode,
    epoch: u64,
    context: CallContext,
    call_id: u64,
    tool: String,
    arguments: Value,
    cancel: CancellationToken,
    reply: oneshot::Sender<Result<CallOutcome, McpOneShotError>>,
    cancellation_watch: tokio::task::JoinHandle<()>,
}

enum Command {
    ScheduleRetry {
        epoch: u64,
        error: String,
        minimum: Duration,
        reply: oneshot::Sender<Option<Duration>>,
    },
    BeginRetry {
        epoch: u64,
        reply: oneshot::Sender<bool>,
    },
    PrepareRemoval {
        reply: oneshot::Sender<Result<u64, String>>,
    },
    OAuthRetryPlan {
        epoch: u64,
        reply: oneshot::Sender<Option<OAuthRetryPlan>>,
    },
    RetainOAuthPlan {
        epoch: u64,
        config: McpServerConfig,
        plan: OAuthRetryPlan,
        catalog: McpCatalog,
        reply: oneshot::Sender<bool>,
    },
    RetainOAuthHandshakeFailure {
        epoch: u64,
        error: String,
        server: McpServer,
        plan: OAuthRetryPlan,
        reply: oneshot::Sender<bool>,
    },
    RetainConfigured {
        reply: oneshot::Sender<()>,
    },
    DenyOAuth {
        epoch: u64,
        error: String,
        plan: OAuthRetryPlan,

        reply: oneshot::Sender<()>,
    },
    RetryOAuth {
        reply: oneshot::Sender<Option<(RecoveryPermit, OAuthRetryPlan)>>,
    },
    Status {
        reply: oneshot::Sender<Snapshot>,
    },
    ReplaceReady {
        epoch: u64,
        predecessor: crate::McpOAuthGrantId,
        server: McpServer,
        commit: CommitReadyReplacement,
        reply: oneshot::Sender<ReadyReplacement>,
    },
    Reconfigure {
        config: McpServerConfig,
        source: Option<McpConfigSource>,
        reply: oneshot::Sender<Result<u64, String>>,
    },
    SetSource {
        source: McpConfigSource,
        reply: oneshot::Sender<()>,
    },
    Call {
        config: McpServerConfig,
        expected_epoch: DispatchEpoch,
        expected_schema: Option<Value>,
        tool: String,
        arguments: Value,
        dispatch_guard: Option<NativeDispatchGuard>,
        result_mode: ToolResultMode,
        cancel: CancellationToken,
        reply: oneshot::Sender<Result<CallOutcome, McpOneShotError>>,
    },
    CallCompleted {
        call_id: u64,
        epoch: u64,
        context: CallContext,
        result: Result<String, McpRequestError>,
        reply: oneshot::Sender<Result<CallOutcome, McpOneShotError>>,
    },
    CancelQueued {
        call_id: u64,
    },
    Inspect {
        inspection: Inspection,
        reply: oneshot::Sender<Result<DefinitionsOutcome, String>>,
    },
    InspectCompleted {
        epoch: u64,
        context: CallContext,
        result: Result<Vec<McpToolDef>, McpRequestError>,
        reply: oneshot::Sender<Result<DefinitionsOutcome, String>>,
    },
    Claim {
        observed_epoch: u64,
        kind: RecoveryKind,
        reply: oneshot::Sender<RecoveryClaim>,
    },
    ReconcileBrokerRotation {
        epoch: u64,
        grant: crate::McpOAuthGrantId,
        commit: CommitBrokerRotation,
        reply: oneshot::Sender<Result<u64, crate::BrokerRenewalError>>,
    },
    FinishOAuthRecovery {
        epoch: u64,
        bearer: OAuthBearer,
        next: OAuthRecoveryNext,
        reply: oneshot::Sender<Result<Option<u64>, String>>,
    },
    AwaitOAuth {
        epoch: u64,
        url: String,
        error: String,
        reply: oneshot::Sender<bool>,
    },
    Publish {
        epoch: u64,
        server: McpServer,
        reply: oneshot::Sender<bool>,
    },
    Fail {
        epoch: u64,
        error: String,
        teardown_retry: Option<McpServer>,
        reply: oneshot::Sender<bool>,
    },
    RetainQuiescenceFailure {
        epoch: u64,
        error: String,
        server: McpServer,
        oauth_plan: Option<OAuthRetryPlan>,
        reply: oneshot::Sender<()>,
    },
    Unauthorized {
        epoch: u64,
        url: String,
        error: String,
        teardown_retry: Option<McpServer>,
        reply: oneshot::Sender<bool>,
    },
    Remove {
        reply: oneshot::Sender<Result<(), String>>,
    },
    Shutdown {
        reply: oneshot::Sender<Result<(), String>>,
    },
}

enum RetainedTransport {
    TransportRecovery(Arc<McpServer>),
    PinnedRecovery(Arc<McpServer>),
    OAuthRecovery { server: Arc<McpServer> },
    Other(Arc<McpServer>),
}

impl RetainedTransport {
    fn server(&self) -> &McpServer {
        match self {
            Self::OAuthRecovery { server, .. }
            | Self::TransportRecovery(server)
            | Self::PinnedRecovery(server)
            | Self::Other(server) => server,
        }
    }
}

struct Actor {
    retry_attempt: u32,
    oauth_plan: Option<OAuthRetryPlan>,
    mailbox: mpsc::WeakSender<Command>,
    commands: mpsc::Receiver<Command>,
    snapshots: watch::Sender<Snapshot>,
    snapshot: Snapshot,
    state: SupervisorState,
    epoch: u64,
    recovery_from: Option<u64>,
    broker_reconciled_epoch: Option<u64>,
    next_call_id: u64,
    stdio_active: bool,
    stdio_queue: VecDeque<QueuedCall>,
    active_calls: HashMap<u64, CancellationToken>,
    teardown_retry: Vec<RetainedTransport>,
}

impl Actor {
    fn merge_oauth_plan(&mut self, mut plan: OAuthRetryPlan) {
        if let Some(previous) = &self.oauth_plan {
            crate::extend_unique(&mut plan.scopes, previous.scopes.iter().map(String::as_str));
            plan.www_authenticate = crate::merge_oauth_challenges(
                [
                    previous.www_authenticate.as_deref(),
                    plan.www_authenticate.as_deref(),
                ]
                .into_iter()
                .flatten(),
            );
        }
        self.oauth_plan = Some(plan);
    }

    async fn run(mut self) {
        while let Some(command) = self.commands.recv().await {
            self.handle(command).await;
        }
        loop {
            match self.stop_server().await {
                Ok(()) => return,
                Err(error) => {
                    tracing::warn!(%error, "MCP supervisor transport teardown failed after mailbox close; retrying");
                    phoenix_time::timer::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn handle(&mut self, command: Command) {
        match command {
            Command::ScheduleRetry {
                epoch,
                error,
                minimum,
                reply,
            } => {
                if epoch != self.epoch
                    || !matches!(
                        self.state,
                        SupervisorState::Connecting | SupervisorState::Recovering
                    )
                    || !matches!(self.snapshot.recovery_target, RecoveryTarget::Configured)
                    || self.snapshot.pending_oauth_url.is_some()
                    || self.snapshot.next_retry_at.is_some()
                {
                    let _ = reply.send(None);
                    return;
                }
                let base_ms = 5_000_u64
                    .saturating_mul(1_u64 << self.retry_attempt.min(4))
                    .min(60_000);
                let random = u64::from(uuid::Uuid::new_v4().as_bytes()[0]);
                let jitter_ms = base_ms * random / 255 / 5;
                let delay = Duration::from_millis((base_ms + jitter_ms).min(60_000)).max(minimum);
                self.retry_attempt = self.retry_attempt.saturating_add(1);
                self.state = SupervisorState::Recovering;
                self.snapshot.next_retry_at = Some(
                    phoenix_time::utc_now()
                        .timestamp()
                        .saturating_add(i64::try_from(delay.as_secs()).unwrap_or(i64::MAX)),
                );
                self.publish_snapshot(Some(error), None);
                let _ = reply.send(Some(delay));
            }
            Command::BeginRetry { epoch, reply } => {
                let current = epoch == self.epoch
                    && matches!(self.state, SupervisorState::Recovering)
                    && self.snapshot.next_retry_at.is_some()
                    && matches!(self.snapshot.recovery_target, RecoveryTarget::Configured);
                if current {
                    self.snapshot.next_retry_at = None;
                    self.publish_snapshot(self.snapshot.last_error.clone(), None);
                }
                let _ = reply.send(current);
            }
            Command::RetainConfigured { reply } => {
                self.snapshot.recovery_target = RecoveryTarget::Configured;
                self.publish_snapshot(
                    self.snapshot.last_error.clone(),
                    self.snapshot.pending_oauth_url.clone(),
                );
                let _ = reply.send(());
            }
            Command::RetainOAuthHandshakeFailure {
                epoch,
                error,
                server,
                plan,
                reply,
            } => {
                let current = epoch == self.epoch;
                if current {
                    self.recovery_from = None;
                    if let SupervisorState::Ready(server) =
                        std::mem::replace(&mut self.state, SupervisorState::Recovering)
                    {
                        self.teardown_retry.push(RetainedTransport::Other(server));
                    }
                    self.merge_oauth_plan(plan);
                    self.teardown_retry.push(RetainedTransport::OAuthRecovery {
                        server: Arc::new(server),
                    });
                    self.publish_snapshot(Some(error), None);
                } else {
                    self.retain_unresolved_stale_teardown(Arc::new(server), error)
                        .await;
                }
                let _ = reply.send(current);
            }
            Command::OAuthRetryPlan { epoch, reply } => {
                let plan = (epoch == self.epoch)
                    .then(|| self.oauth_plan.clone())
                    .flatten();
                let _ = reply.send(plan);
            }
            Command::RetainOAuthPlan {
                epoch,
                config,
                plan,
                catalog,
                reply,
            } => {
                let retained = catalog.includes(&self.snapshot)
                    && epoch == self.epoch
                    && config == self.snapshot.config
                    && matches!(self.state, SupervisorState::Recovering);
                if retained {
                    self.merge_oauth_plan(plan);
                }
                let _ = reply.send(retained);
            }
            Command::DenyOAuth {
                epoch,
                error,
                plan,
                reply,
            } => {
                if epoch == self.epoch {
                    self.merge_oauth_plan(plan);
                    let error = compose_teardown_error(error, self.stop_server().await);
                    self.state = SupervisorState::Failed;
                    self.recovery_from = None;
                    self.publish_snapshot(Some(error), None);
                }
                let _ = reply.send(());
            }
            Command::RetryOAuth { reply } => {
                let scopes = if matches!(self.state, SupervisorState::Failed) {
                    self.oauth_plan.take()
                } else {
                    None
                };
                let permit = scopes.map(|scopes| {
                    self.epoch = self.epoch.wrapping_add(1);
                    self.state = SupervisorState::Recovering;
                    self.publish_snapshot(None, None);
                    (
                        RecoveryPermit {
                            epoch: self.epoch,
                            config: self.snapshot.config.clone(),
                        },
                        scopes,
                    )
                });
                let _ = reply.send(permit);
            }
            Command::Status { reply } => {
                let _ = reply.send(self.snapshot.clone());
            }
            Command::ReplaceReady {
                epoch,
                predecessor,
                server,
                commit,
                reply,
            } => {
                let ready = matches!(&self.state, SupervisorState::Ready(old)
                    if old.matches_replacement_predecessor(predecessor));
                if !ready
                    || epoch != self.epoch
                    || !self.snapshot.source.trusted_native()
                    || self.snapshot.config != server.config
                    || !self.teardown_retry.is_empty()
                    || !matches!(self.snapshot.recovery_target, RecoveryTarget::Configured)
                {
                    let _ = reply.send(ReadyReplacement::Refused(server));
                    return;
                }
                // Both transports target the same configured endpoint. Do not
                // retire a remote session that the candidate also identifies as its own.
                if matches!(&self.state, SupervisorState::Ready(old)
                    if old.transport.remote_session_id().is_some_and(|id|
                        server.transport.remote_session_id().as_ref() == Some(&id)))
                {
                    let _ = reply.send(ReadyReplacement::SessionConflict(server));
                    return;
                }
                let cutover = match commit.await {
                    Ok(Some(cutover)) => cutover,
                    Ok(None) => {
                        let _ = reply.send(ReadyReplacement::Refused(server));
                        return;
                    }
                    Err(_) => {
                        tracing::warn!("MCP ready authorization replacement could not be saved");
                        let _ = reply.send(ReadyReplacement::SaveFailed(server));
                        return;
                    }
                };
                for cancellation in self.active_calls.values() {
                    cancellation.cancel();
                }
                self.active_calls.clear();
                self.epoch = self.epoch.wrapping_add(1);
                self.snapshot.owner_reauthorization_epoch = Some(self.epoch);
                self.recovery_from = None;
                self.oauth_plan = None;
                self.retry_attempt = 0;
                self.snapshot.next_retry_at = None;
                let teardown = self.stop_server().await;
                if matches!(cutover, ReadyCutover::SaveManagement) {
                    self.state = SupervisorState::Failed;
                    let message = "Gmail Desktop management login saved; the connection requires the exact Ember grant pin";
                    self.publish_snapshot(
                        Some(compose_teardown_error(message.into(), teardown)),
                        None,
                    );
                    let _ = reply.send(ReadyReplacement::SavedManagement(server));
                    return;
                }
                if let Err(error) = teardown {
                    self.publish_snapshot(Some(error), None);
                    let _ = reply.send(ReadyReplacement::CommittedButUnavailable(
                        server, self.epoch,
                    ));
                    return;
                }
                if !server.is_alive()
                    || !server
                        .oauth_bearer
                        .read()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|bearer| {
                            !bearer.rejected
                                && !bearer.suspended
                                && bearer.is_unexpired()
                                && bearer.can_dispatch()
                        })
                {
                    self.state = SupervisorState::Failed;
                    self.publish_snapshot(
                        Some("The replacement OAuth connection is no longer usable".into()),
                        None,
                    );
                    let _ = reply.send(ReadyReplacement::CommittedButUnavailable(
                        server, self.epoch,
                    ));
                    return;
                }
                let server = Arc::new(server);
                self.state = SupervisorState::Ready(Arc::clone(&server));
                self.publish_snapshot(None, None);
                server.transport.on_published();
                let _ = reply.send(ReadyReplacement::Published(self.epoch));
            }
            Command::Reconfigure {
                config,
                source,
                reply,
            } => {
                self.oauth_plan = None;
                self.retry_attempt = 0;
                self.snapshot.next_retry_at = None;
                self.snapshot.recovery_target = RecoveryTarget::Configured;
                for cancellation in self.active_calls.values() {
                    cancellation.cancel();
                }
                self.active_calls.clear();
                self.epoch = self.epoch.wrapping_add(1);
                let teardown = self.stop_server().await;
                self.recovery_from = None;
                match teardown {
                    Ok(()) => {
                        self.snapshot.config = config;
                        if let Some(source) = source {
                            self.snapshot.source = source;
                        }
                        self.state = SupervisorState::Connecting;
                        self.publish_snapshot(None, None);
                        let _ = reply.send(Ok(self.epoch));
                    }
                    Err(error) => {
                        self.publish_snapshot(Some(error.clone()), None);
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Command::SetSource { source, reply } => {
                self.snapshot.source = source;
                self.snapshots.send_replace(self.snapshot.clone());
                let _ = reply.send(());
            }
            Command::Call {
                config,
                expected_epoch,
                expected_schema,
                tool,
                arguments,
                dispatch_guard,
                result_mode,
                cancel,
                reply,
            } => {
                let catalog = expected_epoch.catalog();
                if !catalog.includes(&self.snapshot) {
                    let _ = reply.send(Err(McpOneShotError::NotDispatched(
                        USER_CATALOG_UNAVAILABLE.into(),
                    )));
                    return;
                }
                if self.snapshot.config != config {
                    let _ = reply.send(Err(McpOneShotError::NotDispatched(
                        "MCP tool invocation was superseded by a configuration change".to_owned(),
                    )));
                    return;
                }
                if match expected_epoch {
                    #[cfg(test)]
                    DispatchEpoch::Any => false,
                    DispatchEpoch::Exact(epoch) => epoch != self.epoch,
                    DispatchEpoch::OwnerGrant(_, epoch) => {
                        epoch != self.snapshot.owner_reauthorization_epoch
                    }
                } {
                    let _ = reply.send(Err(McpOneShotError::NotDispatched(
                        "Verified MCP connection was replaced".into(),
                    )));
                    return;
                }
                let SupervisorState::Ready(server) = &self.state else {
                    let _ = reply.send(Err(McpOneShotError::NotDispatched(
                        self.not_ready_message(),
                    )));
                    return;
                };
                if server.transport.requires_reviewed_pin() && dispatch_guard.is_none() {
                    let _ = reply.send(Err(McpOneShotError::NotDispatched(
                        "Gmail Desktop management calls require a verified selection".into(),
                    )));
                    return;
                }
                if let Some(guard) = &dispatch_guard {
                    let current = server.installed_grant() == Some(guard.grant_id())
                        && tokio::select! {
                            biased;
                            () = cancel.cancelled() => {
                                let _ = reply.send(Err(McpOneShotError::NotDispatched(
                                    "MCP tool call cancelled".into(),
                                )));
                                return;
                            }
                            current = guard.is_current() => current,
                        };
                    if !current {
                        let _ = reply.send(Err(McpOneShotError::NotDispatched(
                            "Verified native MCP OAuth grant was replaced or revoked".into(),
                        )));
                        return;
                    }
                }
                let context = server.call_context();
                let epoch = self.epoch;
                let call_id = self.next_call_id;
                self.next_call_id = self.next_call_id.wrapping_add(1);
                self.active_calls.insert(call_id, cancel.clone());
                if context.is_http() {
                    let Some(mailbox) = self.mailbox.upgrade() else {
                        let _ = reply.send(Err(McpOneShotError::NotDispatched(stopped())));
                        return;
                    };
                    tokio::spawn(async move {
                        let result = context
                            .call_tool_with_schema(
                                &tool,
                                arguments,
                                &cancel,
                                expected_schema.as_ref(),
                                dispatch_guard.as_ref(),
                                result_mode,
                            )
                            .await;
                        if dispatch_guard.is_some()
                            && matches!(
                                &result,
                                Err(McpRequestError::Cancelled
                                    | McpRequestError::Transport(TransportError::Timeout(_)))
                            )
                        {
                            tracing::debug!(target: "phoenix_mcp::native_call_interrupted", "Native MCP HTTP call stopped locally");
                        }
                        if let Err(error) = mailbox
                            .send(Command::CallCompleted {
                                call_id,
                                epoch,
                                context,
                                result,
                                reply,
                            })
                            .await
                        {
                            if let Command::CallCompleted { reply, .. } = error.0 {
                                let _ = reply.send(Err(McpOneShotError::Uncertain(stopped())));
                            }
                        }
                    });
                } else {
                    let cancellation = cancel.clone();
                    let Some(mailbox) = self.mailbox.upgrade() else {
                        let _ = reply.send(Err(McpOneShotError::NotDispatched(stopped())));
                        return;
                    };
                    let cancellation_watch = tokio::spawn(async move {
                        cancellation.cancelled().await;
                        let _ = mailbox.send(Command::CancelQueued { call_id }).await;
                    });
                    self.stdio_queue.push_back(QueuedCall {
                        catalog,
                        expected_schema,
                        result_mode,
                        epoch,
                        context,
                        call_id,
                        tool,
                        arguments,
                        cancel,
                        reply,
                        cancellation_watch,
                    });
                    self.start_next_stdio_call();
                }
            }
            Command::CallCompleted {
                call_id,
                epoch,
                context,
                result,
                reply,
            } => {
                self.active_calls.remove(&call_id);
                let is_stdio = !context.is_http();
                let mut outcome = context.outcome(epoch, result);
                if self
                    .broker_reconciled_epoch
                    .is_some_and(|fence| epoch < fence)
                {
                    outcome.recovery = CallRecovery::None;
                }
                let _ = reply.send(Ok(outcome));
                if is_stdio {
                    self.stdio_active = false;
                    self.start_next_stdio_call();
                }
            }
            Command::CancelQueued { call_id } => {
                if let Some(position) = self
                    .stdio_queue
                    .iter()
                    .position(|queued| queued.call_id == call_id)
                {
                    let queued = self
                        .stdio_queue
                        .remove(position)
                        .expect("queued call exists");
                    queued.cancellation_watch.abort();
                    self.active_calls.remove(&call_id);
                    let _ = queued.reply.send(Ok(CallOutcome {
                        result: Err(McpRequestError::Cancelled),
                        epoch: queued.epoch,
                        recovery: CallRecovery::None,
                    }));
                }
            }
            Command::Inspect { inspection, reply } => {
                let binding = match inspection {
                    Inspection::Catalog(catalog) if !catalog.includes(&self.snapshot) => {
                        let _ = reply.send(Err(USER_CATALOG_UNAVAILABLE.into()));
                        return;
                    }
                    Inspection::Catalog(_) => None,
                    Inspection::Native { epoch, guard } => Some((epoch, guard)),
                };
                let SupervisorState::Ready(server) = &self.state else {
                    let _ = reply.send(Err(self.not_ready_message()));
                    return;
                };
                if server.transport.requires_reviewed_pin() && binding.is_none() {
                    let _ = reply.send(Err(
                        "Gmail Desktop management inspection requires a verified selection".into(),
                    ));
                    return;
                }
                let epoch = self.epoch;
                let guard = if let Some((expected_epoch, guard)) = binding {
                    if epoch != expected_epoch
                        || server.installed_grant() != Some(guard.grant_id())
                        || !guard.is_current().await
                    {
                        let _ = reply.send(Err(
                            "Verified native MCP OAuth grant was replaced or revoked".into(),
                        ));
                        return;
                    }
                    Some(guard)
                } else {
                    None
                };
                let cached = if guard.is_some() {
                    server
                        .tools
                        .read()
                        .unwrap()
                        .current_native()
                        .map(<[_]>::to_vec)
                } else if !server
                    .tools_changed
                    .swap(false, std::sync::atomic::Ordering::AcqRel)
                {
                    Some(server.tools())
                } else {
                    None
                };
                if let Some(tools) = cached {
                    let _ = reply.send(Ok(DefinitionsOutcome {
                        epoch,
                        result: Ok(tools),
                        recoverable: false,
                    }));
                    return;
                }
                let context = server.call_context();
                let server = Arc::clone(server);
                let Some(mailbox) = self.mailbox.upgrade() else {
                    let _ = reply.send(Err(stopped()));
                    return;
                };
                tokio::spawn(async move {
                    let result = if let Some(guard) = &guard {
                        server
                            .list_tools_for(crate::ToolListing::Native(guard))
                            .await
                    } else {
                        server.list_tools().await
                    };
                    if guard.is_none() && result.is_err() {
                        server
                            .tools_changed
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                    let _ = mailbox
                        .send(Command::InspectCompleted {
                            epoch,
                            context,
                            result,
                            reply,
                        })
                        .await;
                });
            }
            Command::InspectCompleted {
                epoch,
                context,
                result,
                reply,
            } => {
                let recoverable = result
                    .as_ref()
                    .err()
                    .is_some_and(|error| context.should_reestablish(error));
                let _ = reply.send(Ok(DefinitionsOutcome {
                    epoch,
                    result,
                    recoverable,
                }));
            }
            Command::Claim {
                observed_epoch,
                kind,
                reply,
            } => {
                if matches!(kind, RecoveryKind::Transport(catalog) | RecoveryKind::OAuth(catalog) if !catalog.includes(&self.snapshot))
                {
                    let _ = reply.send(RecoveryClaim::Unavailable(USER_CATALOG_UNAVAILABLE.into()));
                    return;
                }
                if self
                    .broker_reconciled_epoch
                    .is_some_and(|fence| observed_epoch < fence)
                {
                    let _ = reply.send(RecoveryClaim::Unavailable(
                        "MCP credential changed during the request".into(),
                    ));
                    return;
                }
                if matches!(kind, RecoveryKind::OAuth(_))
                    && matches!(self.state, SupervisorState::Failed)
                    && self.recovery_from == Some(observed_epoch)
                    && self
                        .teardown_retry
                        .iter()
                        .any(|retained| matches!(retained, RetainedTransport::TransportRecovery(_)))
                {
                    for cancellation in self.active_calls.values() {
                        cancellation.cancel();
                    }
                    self.active_calls.clear();
                    for retained in &mut self.teardown_retry {
                        if let RetainedTransport::TransportRecovery(server) = retained {
                            *retained = RetainedTransport::OAuthRecovery {
                                server: Arc::clone(server),
                            };
                        }
                    }
                    self.epoch = self.epoch.wrapping_add(1);
                    self.state = SupervisorState::Recovering;
                    for retained in &self.teardown_retry {
                        if matches!(retained, RetainedTransport::OAuthRecovery { .. }) {
                            if let Err(error) = retained.server().transport.quiesce().await {
                                let error = error.to_string();
                                self.state = SupervisorState::Failed;
                                self.recovery_from = None;
                                self.publish_snapshot(Some(error.clone()), None);
                                let _ = reply.send(RecoveryClaim::Unavailable(error));
                                return;
                            }
                        }
                    }
                    self.publish_snapshot(None, None);
                    let _ = reply.send(RecoveryClaim::Leader(RecoveryPermit {
                        epoch: self.epoch,
                        config: self.snapshot.config.clone(),
                    }));
                } else if matches!(self.state, SupervisorState::Recovering)
                    && self.recovery_from == Some(observed_epoch)
                {
                    let _ = reply.send(RecoveryClaim::Follow(self.snapshots.subscribe()));
                } else if observed_epoch != self.epoch {
                    let _ = reply.send(RecoveryClaim::Stale);
                } else if matches!(self.state, SupervisorState::Ready(_)) {
                    self.recovery_from = Some(observed_epoch);
                    self.epoch = self.epoch.wrapping_add(1);
                    let teardown = match kind {
                        RecoveryKind::Transport(_) | RecoveryKind::Pinned => {
                            if let SupervisorState::Ready(server) =
                                std::mem::replace(&mut self.state, SupervisorState::Recovering)
                            {
                                self.teardown_retry
                                    .push(if matches!(kind, RecoveryKind::Pinned) {
                                        RetainedTransport::PinnedRecovery(server)
                                    } else {
                                        RetainedTransport::TransportRecovery(server)
                                    });
                            }
                            self.publish_snapshot(None, None);
                            self.stop_server().await
                        }
                        RecoveryKind::OAuth(_) => {
                            for cancellation in self.active_calls.values() {
                                cancellation.cancel();
                            }
                            self.active_calls.clear();
                            if let SupervisorState::Ready(server) =
                                std::mem::replace(&mut self.state, SupervisorState::Recovering)
                            {
                                self.teardown_retry.push(RetainedTransport::OAuthRecovery {
                                    server: Arc::clone(&server),
                                });
                                server
                                    .transport
                                    .quiesce()
                                    .await
                                    .map_err(|error| error.to_string())
                            } else {
                                Ok(())
                            }
                        }
                    };
                    match teardown {
                        Ok(()) => {
                            self.state = SupervisorState::Recovering;
                            self.publish_snapshot(None, None);
                            let _ = reply.send(RecoveryClaim::Leader(RecoveryPermit {
                                epoch: self.epoch,
                                config: self.snapshot.config.clone(),
                            }));
                        }
                        Err(error) => {
                            self.state = SupervisorState::Failed;
                            if matches!(kind, RecoveryKind::OAuth(_)) {
                                self.recovery_from = None;
                            }
                            self.publish_snapshot(Some(error.clone()), None);
                            let _ = reply.send(RecoveryClaim::Unavailable(error));
                        }
                    }
                } else {
                    let _ = reply.send(RecoveryClaim::Unavailable(self.not_ready_message()));
                }
            }
            Command::ReconcileBrokerRotation {
                epoch,
                grant,
                commit,
                reply,
            } => {
                let _ = reply.send(self.reconcile_broker_rotation(epoch, grant, commit).await);
            }
            Command::FinishOAuthRecovery {
                epoch,
                bearer,
                next,
                reply,
            } => {
                if epoch != self.epoch || !matches!(self.state, SupervisorState::Recovering) {
                    let _ = reply.send(Ok(None));
                    return;
                }
                for retained in &mut self.teardown_retry {
                    if let RetainedTransport::OAuthRecovery { server } = retained {
                        *server.oauth_bearer.write().unwrap() = Some(bearer.clone());
                    }
                }
                match self.stop_server().await {
                    Ok(()) => {
                        match next {
                            OAuthRecoveryNext::Recovering => {
                                self.state = SupervisorState::Recovering;
                            }
                            OAuthRecoveryNext::Reconnect(config) => {
                                for cancellation in self.active_calls.values() {
                                    cancellation.cancel();
                                }
                                self.active_calls.clear();
                                self.epoch = self.epoch.wrapping_add(1);
                                self.recovery_from = None;
                                self.snapshot.config = *config;
                                self.snapshot.recovery_target = RecoveryTarget::Configured;
                                self.state = SupervisorState::Connecting;
                            }
                        }
                        self.publish_snapshot(None, None);
                        let _ = reply.send(Ok(Some(self.epoch)));
                    }
                    Err(error) => {
                        self.recovery_from = None;
                        self.publish_snapshot(Some(error.clone()), None);
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Command::AwaitOAuth {
                epoch,
                url,
                error,
                reply,
            } => {
                let current = epoch == self.epoch;
                if current {
                    self.state = SupervisorState::Recovering;
                    self.publish_snapshot(Some(error), Some(url));
                }
                let _ = reply.send(current);
            }
            Command::Publish {
                epoch,
                server,
                reply,
            } => {
                if epoch == self.epoch
                    && self.teardown_retry.is_empty()
                    && matches!(
                        self.state,
                        SupervisorState::Connecting
                            | SupervisorState::Recovering
                            | SupervisorState::Failed
                    )
                {
                    self.recovery_from = None;
                    let server = Arc::new(server);
                    self.state = SupervisorState::Ready(Arc::clone(&server));
                    self.oauth_plan = None;
                    self.retry_attempt = 0;
                    self.snapshot.next_retry_at = None;
                    self.publish_snapshot(None, None);
                    server.transport.on_published();
                    let _ = reply.send(true);
                } else {
                    let server = Arc::new(server);
                    if let Err(error) = server.terminate().await {
                        self.retain_unresolved_stale_teardown(
                            server,
                            format!("stale replacement teardown failed: {error}"),
                        )
                        .await;
                    }
                    let _ = reply.send(false);
                }
            }
            Command::RetainQuiescenceFailure {
                epoch,
                error,
                server,
                oauth_plan,
                reply,
            } => {
                let current = epoch == self.epoch;
                for cancellation in self.active_calls.values() {
                    cancellation.cancel();
                }
                self.active_calls.clear();
                if let SupervisorState::Ready(server) =
                    std::mem::replace(&mut self.state, SupervisorState::Failed)
                {
                    self.teardown_retry.push(RetainedTransport::Other(server));
                }
                let server = Arc::new(server);
                let retained = match oauth_plan {
                    Some(plan) if current => {
                        self.merge_oauth_plan(plan);
                        RetainedTransport::OAuthRecovery { server }
                    }
                    Some(_) | None => RetainedTransport::Other(server),
                };
                self.teardown_retry.push(retained);
                if !current {
                    self.epoch = self.epoch.wrapping_add(1);
                }
                self.recovery_from = None;
                self.publish_snapshot(Some(error), None);
                let _ = reply.send(());
            }
            Command::Fail {
                epoch,
                error,
                teardown_retry,
                reply,
            } => {
                let current = epoch == self.epoch;
                if current {
                    self.recovery_from = None;
                    if let Some(server) = teardown_retry {
                        self.teardown_retry
                            .push(RetainedTransport::Other(Arc::new(server)));
                    }
                    let error = compose_teardown_error(error, self.stop_server().await);
                    self.state = SupervisorState::Failed;
                    self.publish_snapshot(Some(error), None);
                } else if let Some(server) = teardown_retry {
                    self.retain_unresolved_stale_teardown(Arc::new(server), error)
                        .await;
                }
                let _ = reply.send(current);
            }
            Command::Unauthorized {
                epoch,
                url,
                error,
                teardown_retry,
                reply,
            } => {
                let current = epoch == self.epoch;
                if current {
                    self.recovery_from = None;
                    if let Some(server) = teardown_retry {
                        self.teardown_retry
                            .push(RetainedTransport::Other(Arc::new(server)));
                    }
                    let error = compose_teardown_error(error, self.stop_server().await);
                    if self.teardown_retry.is_empty() {
                        self.state = SupervisorState::Recovering;
                    } else {
                        self.state = SupervisorState::Failed;
                    }
                    self.publish_snapshot(Some(error), Some(url));
                } else if let Some(server) = teardown_retry {
                    self.retain_unresolved_stale_teardown(Arc::new(server), error)
                        .await;
                }
                let _ = reply.send(current);
            }
            Command::PrepareRemoval { reply } => {
                for cancellation in self.active_calls.values() {
                    cancellation.cancel();
                }
                self.active_calls.clear();
                self.epoch = self.epoch.wrapping_add(1);
                self.snapshot.recovery_target = RecoveryTarget::Remove;
                let result = self.stop_server().await;
                self.recovery_from = None;
                if result.is_ok() {
                    self.state = SupervisorState::Recovering;
                }
                self.publish_snapshot(result.as_ref().err().cloned(), None);
                let _ = reply.send(result.map(|()| self.epoch));
            }
            Command::Remove { reply } | Command::Shutdown { reply } => {
                for cancellation in self.active_calls.values() {
                    cancellation.cancel();
                }
                self.active_calls.clear();
                self.epoch = self.epoch.wrapping_add(1);
                let teardown = self.stop_server().await;
                self.recovery_from = None;
                self.publish_snapshot(teardown.as_ref().err().cloned(), None);
                let _ = reply.send(teardown);
            }
        }
    }

    fn start_next_stdio_call(&mut self) {
        if self.stdio_active {
            return;
        }
        while let Some(call) = self.stdio_queue.pop_front() {
            if !call.catalog.includes(&self.snapshot) {
                call.cancellation_watch.abort();
                self.active_calls.remove(&call.call_id);
                let _ = call.reply.send(Err(McpOneShotError::NotDispatched(
                    USER_CATALOG_UNAVAILABLE.into(),
                )));
                continue;
            }
            if call.cancel.is_cancelled() {
                self.active_calls.remove(&call.call_id);
                let _ = call.reply.send(Ok(CallOutcome {
                    result: Err(McpRequestError::Cancelled),
                    epoch: call.epoch,
                    recovery: CallRecovery::None,
                }));
                continue;
            }
            call.cancellation_watch.abort();
            self.stdio_active = true;
            let Some(mailbox) = self.mailbox.upgrade() else {
                let _ = call
                    .reply
                    .send(Err(McpOneShotError::NotDispatched(stopped())));
                self.stdio_active = false;
                continue;
            };
            tokio::spawn(async move {
                let result = call
                    .context
                    .call_tool_with_schema(
                        &call.tool,
                        call.arguments,
                        &call.cancel,
                        call.expected_schema.as_ref(),
                        None,
                        call.result_mode,
                    )
                    .await;
                if let Err(error) = mailbox
                    .send(Command::CallCompleted {
                        epoch: call.epoch,
                        call_id: call.call_id,
                        context: call.context,
                        result,
                        reply: call.reply,
                    })
                    .await
                {
                    if let Command::CallCompleted { reply, .. } = error.0 {
                        let _ = reply.send(Err(McpOneShotError::Uncertain(stopped())));
                    }
                }
            });
            break;
        }
    }

    fn not_ready_message(&self) -> String {
        self.snapshot.last_error.clone().unwrap_or_else(|| {
            format!(
                "MCP server is {}",
                match self.state {
                    SupervisorState::Connecting => "connecting",
                    SupervisorState::Ready(_) => "ready",
                    SupervisorState::Recovering if self.snapshot.pending_oauth_url.is_some() => {
                        "awaiting authorization"
                    }
                    SupervisorState::Recovering => "recovering",
                    SupervisorState::Failed => "failed",
                    SupervisorState::Removed => "removed",
                }
            )
        })
    }

    async fn retain_unresolved_stale_teardown(&mut self, stale: Arc<McpServer>, primary: String) {
        self.teardown_retry.push(RetainedTransport::Other(stale));
        let current = match std::mem::replace(&mut self.state, SupervisorState::Failed) {
            SupervisorState::Ready(server) => Some(server),
            SupervisorState::Connecting
            | SupervisorState::Recovering
            | SupervisorState::Failed
            | SupervisorState::Removed => None,
        };
        let mut error = primary;
        if let Some(current) = current {
            if let Err(teardown) = current.terminate().await {
                error = format!("{error}; current transport teardown also failed: {teardown}");
                self.teardown_retry.push(RetainedTransport::Other(current));
            }
        }
        self.recovery_from = None;
        self.publish_snapshot(Some(error), None);
    }

    async fn reconcile_broker_rotation(
        &mut self,
        epoch: u64,
        grant: crate::McpOAuthGrantId,
        commit: CommitBrokerRotation,
    ) -> Result<u64, crate::BrokerRenewalError> {
        use crate::BrokerRenewalError::Unavailable;
        let SupervisorState::Ready(server) = &self.state else {
            return Err(Unavailable);
        };
        if self.epoch != epoch || server.installed_grant() != Some(grant) || !server.is_alive() {
            return Err(Unavailable);
        }
        let server = Arc::clone(server);
        if let Some(current) = &mut *server.oauth_bearer.write().unwrap() {
            current.suspended = true;
        }
        let result = commit.await;
        if let BrokerReconciliation::Preserve(error) = result {
            if let Some(current) = &mut *server.oauth_bearer.write().unwrap() {
                current.suspended = false;
            }
            return Err(error);
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.broker_reconciled_epoch = Some(self.epoch);
        self.recovery_from = None;
        let error = match result {
            BrokerReconciliation::Install {
                mut bearer,
                publish,
            } if server.is_alive() && bearer.grant_id == grant => {
                bearer.generation = self.epoch;
                bearer.suspended = true;
                *server.oauth_bearer.write().unwrap() = Some(bearer);
                if matches!(publish.await, Ok(true)) {
                    if let Some(installed) = &mut *server.oauth_bearer.write().unwrap() {
                        installed.suspended = false;
                    }
                    self.publish_snapshot(None, None);
                    return Ok(self.epoch);
                }
                Unavailable
            }
            BrokerReconciliation::Install { .. } => Unavailable,
            BrokerReconciliation::Retire(error) => error,
            BrokerReconciliation::Preserve(_) => unreachable!(),
        };
        self.state = SupervisorState::Failed;
        self.publish_snapshot(Some("MCP OAuth credential must be reloaded".into()), None);
        for cancellation in self.active_calls.drain().map(|(_, value)| value) {
            cancellation.cancel();
        }
        if server.transport.shutdown_pinned().await.is_err() {
            self.teardown_retry
                .push(RetainedTransport::PinnedRecovery(server));
        }
        Err(error)
    }

    async fn stop_server(&mut self) -> Result<(), String> {
        if let SupervisorState::Ready(server) =
            std::mem::replace(&mut self.state, SupervisorState::Removed)
        {
            self.teardown_retry.push(RetainedTransport::Other(server));
        }

        let mut failed = Vec::new();
        let mut errors = Vec::new();
        for retained in std::mem::take(&mut self.teardown_retry) {
            let retired = match &retained {
                RetainedTransport::PinnedRecovery(server) => {
                    server.transport.shutdown_pinned().await
                }
                other @ (RetainedTransport::TransportRecovery(_)
                | RetainedTransport::OAuthRecovery { .. }
                | RetainedTransport::Other(_)) => other.server().terminate().await,
            };
            if let Err(error) = retired {
                errors.push(error.to_string());
                failed.push(retained);
            }
        }
        self.teardown_retry = failed;
        if errors.is_empty() {
            self.state = SupervisorState::Removed;
            Ok(())
        } else {
            self.state = SupervisorState::Failed;
            Err(errors.join("; "))
        }
    }

    fn publish_snapshot(&mut self, error: Option<String>, auth_url: Option<String>) {
        if self.snapshot.epoch != self.epoch
            || !matches!(self.state, SupervisorState::Recovering)
            || auth_url.is_some()
            || !matches!(self.snapshot.recovery_target, RecoveryTarget::Configured)
        {
            self.snapshot.next_retry_at = None;
        }
        self.snapshot.epoch = self.epoch;
        self.snapshot.state = self.state.clone();
        self.snapshot.last_error = error;
        self.snapshot.pending_oauth_url = auth_url;
        self.snapshots.send_replace(self.snapshot.clone());
    }
}

fn compose_teardown_error(primary: String, teardown: Result<(), String>) -> String {
    match teardown {
        Ok(()) => primary,
        Err(teardown) => format!("{primary}; transport teardown also failed: {teardown}"),
    }
}

#[cfg(test)]
mod epoch_tests {
    use super::*;
    use crate::{HttpAuth, McpTransport, SharedBearer, TransportError, DEFAULT_TOOL_CALL_TIMEOUT};
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::{mpsc, RwLock, Semaphore};

    struct GatedTransport {
        started: mpsc::UnboundedSender<()>,
        releases: Arc<Semaphore>,
    }

    struct RetryShutdownTransport {
        attempts: Arc<AtomicUsize>,
        fail_quiesce: bool,
        failures_remaining: AtomicUsize,
        shutdown_gate: Option<(mpsc::UnboundedSender<()>, Arc<Semaphore>)>,
    }

    #[async_trait]
    impl McpTransport for RetryShutdownTransport {
        async fn quiesce(&self) -> Result<(), TransportError> {
            if self.fail_quiesce {
                Err(TransportError::Disconnected(
                    "injected quiescence failure".into(),
                ))
            } else {
                Ok(())
            }
        }
        async fn request(
            &self,
            _method: &str,
            _params: Value,
            _timeout: Duration,
            _sink: &dyn crate::ServerMessageSink,
        ) -> Result<Value, TransportError> {
            Ok(Value::Null)
        }

        async fn notify(&self, _notification: &Value) -> Result<(), TransportError> {
            Ok(())
        }

        fn requested_protocol_version(&self) -> &'static str {
            "2025-03-26"
        }

        fn is_alive(&self) -> bool {
            true
        }

        async fn shutdown(&self) -> Result<(), TransportError> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            if let Some((started, releases)) = &self.shutdown_gate {
                started.send(()).unwrap();
                releases.acquire().await.unwrap().forget();
            }
            if self
                .failures_remaining
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
            {
                Err(TransportError::Disconnected(
                    "injected teardown failure".to_string(),
                ))
            } else {
                Ok(())
            }
        }
    }

    fn retry_shutdown_server(failures: usize) -> (McpServer, Arc<AtomicUsize>) {
        let attempts = Arc::new(AtomicUsize::new(0));
        (
            McpServer {
                name: "retry".to_string(),
                transport: Arc::new(RetryShutdownTransport {
                    attempts: Arc::clone(&attempts),
                    fail_quiesce: false,
                    failures_remaining: AtomicUsize::new(failures),
                    shutdown_gate: None,
                }),
                tools: crate::SharedToolCatalog::default(),
                config: stdio_config(),
                tools_changed: Arc::new(AtomicBool::new(false)),
                session_reset: Arc::new(crate::SessionReset::default()),
                pending_oauth_urls: Arc::new(RwLock::new(HashMap::new())),
                legacy_without_bearer: None,
                oauth_bearer: SharedBearer::default(),
            },
            attempts,
        )
    }

    #[async_trait]
    impl McpTransport for GatedTransport {
        async fn request(
            &self,
            _method: &str,
            _params: Value,
            _timeout: Duration,
            _sink: &dyn crate::ServerMessageSink,
        ) -> Result<Value, TransportError> {
            let _ = self.started.send(());
            self.releases
                .acquire()
                .await
                .expect("test semaphore open")
                .forget();
            Ok(serde_json::json!({
                "content": [{"type": "text", "text": "ok"}]
            }))
        }

        async fn notify(&self, _notification: &Value) -> Result<(), TransportError> {
            Ok(())
        }

        fn requested_protocol_version(&self) -> &'static str {
            "2025-03-26"
        }

        fn is_alive(&self) -> bool {
            true
        }

        async fn shutdown(&self) -> Result<(), TransportError> {
            Ok(())
        }
    }

    fn server(config: McpServerConfig) -> (McpServer, mpsc::UnboundedReceiver<()>, Arc<Semaphore>) {
        let (started, receiver) = mpsc::unbounded_channel();
        let releases = Arc::new(Semaphore::new(0));
        (
            McpServer {
                name: "test".to_string(),
                transport: Arc::new(GatedTransport {
                    started,
                    releases: Arc::clone(&releases),
                }),
                tools: crate::SharedToolCatalog::default(),
                config,
                tools_changed: Arc::new(AtomicBool::new(false)),
                session_reset: Arc::new(crate::SessionReset::default()),
                pending_oauth_urls: Arc::new(RwLock::new(HashMap::new())),
                legacy_without_bearer: None,
                oauth_bearer: SharedBearer::default(),
            },
            receiver,
            releases,
        )
    }

    fn http_config() -> McpServerConfig {
        McpServerConfig::Http {
            url: "https://example.test/mcp".to_string(),
            headers: HashMap::new(),
            auth: HttpAuth::None,
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        }
    }

    fn stdio_config() -> McpServerConfig {
        McpServerConfig::Stdio {
            command: "test".to_string(),
            args: Vec::new(),
            env: HashMap::new(),
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        }
    }

    #[tokio::test]
    async fn broker_rotation_fences_queued_old_recovery_and_declines_an_invalid_install() {
        for valid in [true, false] {
            let (mut server, _, _) = server(http_config());
            let old = OAuthBearer::for_test("synthetic-old");
            let grant = old.grant_id;
            server.oauth_bearer = Arc::new(std::sync::RwLock::new(Some(old.clone())));
            let installed = Arc::clone(&server.oauth_bearer);
            let actor = SupervisorHandle::connected(server);
            let epoch = actor.snapshot().epoch;
            let (entered, enter) = oneshot::channel();
            let (release, released) = oneshot::channel();
            let task = tokio::spawn({
                let actor = actor.clone();
                async move {
                    actor
                        .reconcile_broker_rotation(
                            epoch,
                            grant,
                            Box::pin(async move {
                                entered.send(()).unwrap();
                                released.await.unwrap();
                                let mut next = OAuthBearer::for_test("synthetic-new");
                                if valid {
                                    next.grant_id = grant;
                                }
                                BrokerReconciliation::Install {
                                    bearer: next,
                                    publish: Box::pin(async { Ok(true) }),
                                }
                            }),
                        )
                        .await
                }
            });
            enter.await.unwrap();
            assert!(installed.read().unwrap().as_ref().unwrap().suspended);
            let mut old_claim = Box::pin(actor.claim_oauth_recovery(epoch));
            assert!(futures::poll!(old_claim.as_mut()).is_pending());
            release.send(()).unwrap();
            let result = task.await.unwrap();
            assert!(matches!(old_claim.await, RecoveryClaim::Unavailable(_)));
            assert!(matches!(
                actor
                    .call_bound(
                        http_config(),
                        DispatchEpoch::Exact(epoch),
                        "old pinned call".into(),
                        serde_json::json!({}),
                        CancellationToken::new(),
                        None
                    )
                    .await,
                Err(McpOneShotError::NotDispatched(_))
            ));
            if valid {
                assert_ne!(result.unwrap(), epoch);
                assert!(actor.snapshot().is_ready());
                let installed = installed.read().unwrap();
                let current = installed.as_ref().unwrap();
                assert_eq!(current.access_token, "synthetic-new");
                assert!(!current.suspended);
            } else {
                assert_eq!(result, Err(crate::BrokerRenewalError::Unavailable));
                assert!(matches!(actor.snapshot().state, SupervisorState::Failed));
                assert!(installed.read().unwrap().as_ref().unwrap().suspended);
            }
        }
    }

    #[tokio::test]
    async fn connection_retry_has_one_deadline_capped_backoff_and_epoch_reset() {
        let handle = SupervisorHandle::connecting(http_config());
        for base in [5, 10, 20, 40, 60, 60] {
            let delay = handle
                .schedule_retry(0, "temporary outage".into(), Duration::ZERO)
                .await
                .unwrap();
            assert!(delay >= Duration::from_secs(base));
            assert!(delay <= Duration::from_millis((base * 1200).min(60000)));
            assert!(handle.snapshot().next_retry_at.is_some());
            assert!(handle
                .schedule_retry(0, "another caller".into(), Duration::ZERO)
                .await
                .is_none());
            assert!(handle.begin_retry(0).await);
        }
        assert_eq!(
            handle
                .schedule_retry(0, "throttled".into(), Duration::from_secs(90))
                .await,
            Some(Duration::from_secs(90))
        );
        let epoch = handle.reconfigure(http_config()).await.unwrap();
        assert!(!handle.begin_retry(0).await);
        let delay = handle
            .schedule_retry(epoch, "new endpoint".into(), Duration::ZERO)
            .await
            .unwrap();
        assert!(delay >= Duration::from_secs(5) && delay <= Duration::from_secs(6));
        handle.remove().await.unwrap();
        assert!(!handle.begin_retry(epoch).await);
    }

    #[tokio::test]
    async fn queued_native_call_rechecks_grant_at_actual_dispatch() {
        let (server, mut started, _releases) = server(stdio_config());
        let handle = SupervisorHandle::connected(server);
        let guard = NativeDispatchGuard {
            grant: crate::McpOAuthGrantId::generate(),
            verify: Arc::new(|| Box::pin(async { Ok(false) })),
        };
        let failure = handle
            .call_bound_retaining_completion(
                handle.snapshot().config,
                DispatchEpoch::Exact(handle.snapshot().epoch),
                "report".into(),
                serde_json::json!({}),
                CancellationToken::new(),
                None,
                Some(guard),
                handle.snapshot().config.tool_call_deadline().unwrap(),
                ToolResultMode::ProjectedText,
            )
            .await;
        let Err(failure) = failure else {
            panic!("guard admitted an ineligible call")
        };
        assert!(matches!(failure.error, McpOneShotError::NotDispatched(_)));
        assert!(started.try_recv().is_err());
    }

    #[tokio::test]
    async fn queued_bound_call_rechecks_actor_schema_at_actual_dispatch() {
        let (server, mut started, releases) = server(stdio_config());
        let tools = Arc::clone(&server.tools);
        let original = serde_json::json!({"type":"object"});
        tools.write().unwrap().publish(
            0,
            &[crate::McpToolDef {
                name: "report".into(),
                description: String::new(),
                input_schema: original.clone(),
            }],
        );
        let handle = SupervisorHandle::connected(server);
        let first_handle = handle.clone();
        let first = tokio::spawn(async move {
            first_handle
                .call(
                    "report".into(),
                    serde_json::json!({}),
                    CancellationToken::new(),
                )
                .await
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), started.recv())
            .await
            .unwrap()
            .unwrap();
        let (reply, receive) = oneshot::channel();
        handle
            .mailbox
            .send(Command::Call {
                config: handle.snapshot().config,
                expected_epoch: DispatchEpoch::Any,
                expected_schema: Some(original),
                tool: "report".into(),
                arguments: serde_json::json!({}),
                dispatch_guard: None,
                result_mode: ToolResultMode::ProjectedText,
                cancel: CancellationToken::new(),
                reply,
            })
            .await
            .map_err(|_| "actor mailbox closed")
            .unwrap();
        handle.status().await.unwrap();
        tools.write().unwrap().publish(
            0,
            &[crate::McpToolDef {
                name: "report".into(),
                description: String::new(),
                input_schema: serde_json::json!({"type":"object","required":["new"]}),
            }],
        );
        releases.add_permits(2);
        first.await.unwrap().unwrap();
        let result = phoenix_time::timer::timeout(Duration::from_secs(5), receive)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            matches!(result.result,Err(McpRequestError::NotDispatched(message)) if message.contains("EUNAVAIL"))
        );
        assert!(started.try_recv().is_err());
        handle.remove().await.unwrap();
    }

    #[tokio::test]
    async fn queued_user_catalog_call_cannot_dispatch_after_its_source_changes() {
        let (server, mut started, releases) = server(stdio_config());
        let handle = SupervisorHandle::connected(server);
        let running = tokio::spawn({
            let handle = handle.clone();
            async move {
                handle
                    .call("active".into(), Value::Null, CancellationToken::new())
                    .await
            }
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), started.recv())
            .await
            .unwrap()
            .unwrap();
        let (reply, receive) = oneshot::channel();
        handle
            .mailbox
            .send(Command::Call {
                config: handle.snapshot().config,
                expected_epoch: DispatchEpoch::OwnerGrant(McpCatalog::User, None),
                expected_schema: None,
                tool: "queued".into(),
                arguments: Value::Null,
                dispatch_guard: None,
                result_mode: ToolResultMode::ProjectedText,
                cancel: CancellationToken::new(),
                reply,
            })
            .await
            .map_err(|_| "actor mailbox closed")
            .unwrap();
        handle.set_source(McpConfigSource::Other).await.unwrap();
        assert!(handle.inspect_in_catalog(McpCatalog::User).await.is_err());
        releases.add_permits(2);
        running.await.unwrap().unwrap();
        let result = phoenix_time::timer::timeout(Duration::from_secs(5), receive)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(result, Err(McpOneShotError::NotDispatched(message)) if message == USER_CATALOG_UNAVAILABLE)
        );
        assert!(started.try_recv().is_err());
        handle.remove().await.unwrap();
    }

    #[tokio::test]
    async fn recovery_claims_recheck_catalog_without_restricting_ordinary_calls() {
        let (server, _, _) = server(http_config());
        let handle = SupervisorHandle::connected(server);
        let epoch = handle.snapshot().epoch;
        handle.set_source(McpConfigSource::Other).await.unwrap();
        for claim in [
            handle
                .claim_recovery_in_catalog(epoch, McpCatalog::User)
                .await,
            handle
                .claim_oauth_recovery_in_catalog(epoch, McpCatalog::User)
                .await,
        ] {
            assert!(
                matches!(claim, RecoveryClaim::Unavailable(message) if message == USER_CATALOG_UNAVAILABLE)
            );
        }
        assert_eq!(handle.snapshot().epoch, epoch);
        assert!(matches!(
            handle.claim_oauth_recovery(epoch).await,
            RecoveryClaim::Leader(_)
        ));
        handle.remove().await.unwrap();
    }

    #[tokio::test]
    async fn http_calls_run_concurrently_but_stdio_calls_queue() {
        let (http, mut http_started, http_releases) = server(http_config());
        let http = SupervisorHandle::connected(http);
        let first = tokio::spawn({
            let http = http.clone();
            async move {
                http.call(
                    "one".to_string(),
                    serde_json::json!({}),
                    CancellationToken::new(),
                )
                .await
            }
        });
        let second = tokio::spawn({
            let http = http.clone();
            async move {
                http.call(
                    "two".to_string(),
                    serde_json::json!({}),
                    CancellationToken::new(),
                )
                .await
            }
        });
        () = phoenix_time::timer::timeout(Duration::from_secs(5), http_started.recv())
            .await
            .expect("first HTTP call starts in time")
            .expect("first HTTP call started");
        () = phoenix_time::timer::timeout(Duration::from_secs(5), http_started.recv())
            .await
            .expect("second HTTP call starts in time")
            .expect("second HTTP call starts concurrently");
        http_releases.add_permits(2);
        first.await.expect("first task").expect("first call");
        second.await.expect("second task").expect("second call");

        let (stdio, mut stdio_started, stdio_releases) = server(stdio_config());
        let stdio = SupervisorHandle::connected(stdio);
        let first = tokio::spawn({
            let stdio = stdio.clone();
            async move {
                stdio
                    .call(
                        "one".to_string(),
                        serde_json::json!({}),
                        CancellationToken::new(),
                    )
                    .await
            }
        });
        let second = tokio::spawn({
            let stdio = stdio.clone();
            async move {
                stdio
                    .call(
                        "two".to_string(),
                        serde_json::json!({}),
                        CancellationToken::new(),
                    )
                    .await
            }
        });
        () = phoenix_time::timer::timeout(Duration::from_secs(5), stdio_started.recv())
            .await
            .expect("first stdio call starts in time")
            .expect("first stdio call started");
        assert!(
            stdio_started.try_recv().is_err(),
            "the actor queues stdio calls sequentially"
        );
        stdio_releases.add_permits(1);
        () = phoenix_time::timer::timeout(Duration::from_secs(5), stdio_started.recv())
            .await
            .expect("second stdio call starts in time")
            .expect("second stdio call started");
        stdio_releases.add_permits(1);
        first.await.expect("first task").expect("first call");
        second.await.expect("second task").expect("second call");
    }

    #[tokio::test]
    async fn same_config_reconfigure_supersedes_late_connect() {
        let handle = SupervisorHandle::connecting(stdio_config());
        let first_epoch = handle
            .reconfigure(stdio_config())
            .await
            .expect("first connect");
        let second_epoch = handle
            .reconfigure(stdio_config())
            .await
            .expect("second connect");
        let (late, _, _) = server(stdio_config());
        assert!(!handle.publish(first_epoch, late).await);
        let (current, _, _) = server(stdio_config());
        assert!(handle.publish(second_epoch, current).await);
        assert!(handle.snapshot().is_ready());
    }

    #[tokio::test]
    async fn remove_supersedes_late_connect() {
        let handle = SupervisorHandle::connecting(stdio_config());
        let epoch = handle
            .reconfigure(stdio_config())
            .await
            .expect("connect epoch");
        handle.remove().await.expect("remove succeeds");
        let (late, _, _) = server(stdio_config());
        assert!(!handle.publish(epoch, late).await);
        assert!(matches!(handle.snapshot().state, SupervisorState::Removed));
    }

    #[tokio::test]
    async fn teardown_failure_is_private_and_blocks_replacement_until_retry_succeeds() {
        let (serving, attempts) = retry_shutdown_server(1);
        let handle = SupervisorHandle::connected(serving);

        let error = handle.remove().await.expect_err("first teardown fails");
        assert!(error.contains("injected teardown failure"));
        assert!(matches!(handle.snapshot().state, SupervisorState::Failed));
        assert!(
            handle.inspect().await.is_err(),
            "retry-owned server is no longer callable"
        );

        let epoch = handle
            .reconfigure(http_config())
            .await
            .expect("reconfigure retries terminal teardown");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(matches!(
            handle.snapshot().state,
            SupervisorState::Connecting
        ));
        let (replacement, _, _) = server(http_config());
        assert!(handle.publish(epoch, replacement).await);
    }

    #[tokio::test]
    async fn stale_teardown_failure_makes_fresh_server_non_callable_and_retry_owned() {
        let handle = SupervisorHandle::connecting(stdio_config());
        let epoch = handle
            .reconfigure(stdio_config())
            .await
            .expect("connect epoch");
        let (fresh, fresh_attempts) = retry_shutdown_server(0);
        assert!(handle.publish(epoch, fresh).await);
        let (stale, stale_attempts) = retry_shutdown_server(1);

        assert!(!handle.publish(epoch.wrapping_sub(1), stale).await);

        assert_eq!(fresh_attempts.load(Ordering::SeqCst), 1);
        assert_eq!(stale_attempts.load(Ordering::SeqCst), 1);
        assert!(matches!(handle.snapshot().state, SupervisorState::Failed));
        assert!(handle.inspect().await.is_err());

        handle
            .reconfigure(http_config())
            .await
            .expect("reconfigure retries stale teardown");
        assert_eq!(stale_attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn recovery_does_not_issue_permit_when_teardown_fails() {
        let (serving, attempts) = retry_shutdown_server(1);
        let handle = SupervisorHandle::connected(serving);

        let claim = handle.claim_recovery(0).await;

        assert!(
            matches!(claim, RecoveryClaim::Unavailable(ref error) if error.contains("injected teardown failure"))
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(matches!(handle.snapshot().state, SupervisorState::Failed));
    }

    #[tokio::test]
    async fn oauth_recovery_has_one_leader_before_authenticated_cleanup() {
        let (serving, attempts) = retry_shutdown_server(0);
        let bearer = Arc::clone(&serving.oauth_bearer);
        *bearer.write().unwrap() = Some(OAuthBearer::for_test("expired"));
        let handle = SupervisorHandle::connected(serving);
        let RecoveryClaim::Leader(permit) = handle.claim_oauth_recovery(0).await else {
            panic!("OAuth recovery leads before teardown");
        };
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        assert!(handle.inspect().await.is_err());
        assert!(matches!(
            handle.claim_oauth_recovery(0).await,
            RecoveryClaim::Follow(_)
        ));
        assert!(matches!(
            handle.claim_recovery(0).await,
            RecoveryClaim::Follow(_)
        ));
        assert!(handle
            .finish_oauth_recovery(permit.epoch, OAuthBearer::for_test("fresh"))
            .await
            .unwrap());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(
            bearer
                .read()
                .unwrap()
                .as_ref()
                .map(|bearer| bearer.access_token.as_str()),
            Some("fresh")
        );
        let (replacement, _, _) = server(http_config());
        assert!(handle.publish(permit.epoch, replacement).await);
        handle.remove().await.unwrap();
    }

    #[tokio::test]
    async fn oauth_recovery_cancels_active_calls_before_session_cleanup() {
        let (serving, mut started, _) = server(http_config());
        let handle = SupervisorHandle::connected(serving);
        let call = tokio::spawn({
            let handle = handle.clone();
            async move {
                handle
                    .call(
                        "report".into(),
                        serde_json::json!({}),
                        CancellationToken::new(),
                    )
                    .await
            }
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), started.recv())
            .await
            .unwrap()
            .unwrap();
        let RecoveryClaim::Leader(permit) = handle.claim_oauth_recovery(0).await else {
            panic!("OAuth recovery owner");
        };
        let outcome = phoenix_time::timer::timeout(Duration::from_secs(5), call)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(outcome.result, Err(McpRequestError::Cancelled)));
        assert!(matches!(outcome.recovery, CallRecovery::None));
        assert!(handle
            .finish_oauth_recovery(permit.epoch, OAuthBearer::for_test("fresh"))
            .await
            .unwrap());
        handle.remove().await.unwrap();
    }

    #[tokio::test]
    async fn oauth_cleanup_never_rotates_a_stale_transport_bearer() {
        let (serving, _) = retry_shutdown_server(0);
        let current_bearer = Arc::clone(&serving.oauth_bearer);
        *current_bearer.write().unwrap() = Some(OAuthBearer::for_test("expired"));
        let handle = SupervisorHandle::connected(serving);
        let RecoveryClaim::Leader(permit) = handle.claim_oauth_recovery(0).await else {
            panic!("OAuth recovery owner");
        };
        let (stale, _) = retry_shutdown_server(2);
        let stale_bearer = Arc::clone(&stale.oauth_bearer);
        *stale_bearer.write().unwrap() = Some(OAuthBearer::for_test("old-resource-token"));
        assert!(!handle.publish(0, stale).await);
        assert!(!handle
            .finish_oauth_recovery(permit.epoch, OAuthBearer::for_test("fresh"))
            .await
            .unwrap());
        assert_eq!(
            current_bearer
                .read()
                .unwrap()
                .as_ref()
                .map(|bearer| bearer.access_token.as_str()),
            Some("expired")
        );
        assert!(
            handle
                .await_oauth(permit.epoch, "https://auth.test".into(), "retry".into())
                .await
        );
        assert!(handle
            .finish_oauth_recovery(permit.epoch, OAuthBearer::for_test("fresh"))
            .await
            .is_err());
        assert_eq!(
            current_bearer
                .read()
                .unwrap()
                .as_ref()
                .map(|bearer| bearer.access_token.as_str()),
            Some("fresh")
        );
        assert_eq!(
            stale_bearer
                .read()
                .unwrap()
                .as_ref()
                .map(|bearer| bearer.access_token.as_str()),
            Some("old-resource-token")
        );
        handle.remove().await.unwrap();
    }

    #[tokio::test]
    async fn oauth_cleanup_failure_retains_non_callable_retry_ownership() {
        let (serving, attempts) = retry_shutdown_server(1);
        let handle = SupervisorHandle::connected(serving);
        let RecoveryClaim::Leader(permit) = handle.claim_oauth_recovery(0).await else {
            panic!("OAuth recovery leads before teardown");
        };
        let error = handle
            .finish_oauth_recovery(permit.epoch, OAuthBearer::for_test("fresh"))
            .await
            .unwrap_err();
        assert!(error.contains("injected teardown failure"));
        assert!(matches!(handle.snapshot().state, SupervisorState::Failed));
        assert!(handle.inspect().await.is_err());
        let epoch = handle.reconfigure(http_config()).await.unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        let (replacement, _, _) = server(http_config());
        let bearer = Arc::clone(&replacement.oauth_bearer);
        assert!(handle.publish(epoch, replacement).await);
        assert!(!handle
            .finish_oauth_recovery(permit.epoch, OAuthBearer::for_test("stale"))
            .await
            .unwrap());
        assert!(bearer.read().unwrap().is_none());
        assert!(handle.snapshot().is_ready());
        handle.remove().await.unwrap();
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn ready_replacement_owns_the_commit_against_queued_recovery_and_replay() {
        let (mut old, stopped) = retry_shutdown_server(0);
        old.config = http_config();
        let old_bearer = OAuthBearer::for_test("old");
        let old_grant = old_bearer.grant_id;
        *old.oauth_bearer.write().unwrap() = Some(old_bearer);
        let config = old.config.clone();
        let actor = SupervisorHandle::connecting(config.clone());
        let epoch = actor
            .reconfigure_from_source(config.clone(), Some(McpConfigSource::TrustedNativeUser))
            .await
            .unwrap();
        assert!(actor.publish(epoch, old).await);

        let (rejected, _, _) = server(config.clone());
        assert!(matches!(
            actor
                .replace_ready(
                    epoch,
                    old_grant,
                    rejected,
                    Box::pin(async { Err("injected save failure".into()) })
                )
                .await
                .unwrap(),
            ReadyReplacement::SaveFailed(_)
        ));
        assert!(actor.snapshot().is_ready());
        assert_eq!(stopped.load(Ordering::SeqCst), 0);

        let (mut candidate, mut calls, releases) = server(config.clone());
        let new_bearer = OAuthBearer::expiring(
            "new".into(),
            crate::McpOAuthGrantId::generate(),
            crate::oauth::now_unix() + 60,
        );
        let new_grant = new_bearer.grant_id;
        candidate.oauth_bearer = Arc::new(std::sync::RwLock::new(Some(new_bearer)));
        let (saving, waiting) = oneshot::channel();
        let (allow_save, save_allowed) = oneshot::channel();
        let install = tokio::spawn({
            let actor = actor.clone();
            async move {
                actor
                    .replace_ready(
                        epoch,
                        old_grant,
                        candidate,
                        Box::pin(async move {
                            saving.send(()).unwrap();
                            save_allowed.await.unwrap();
                            Ok(Some(ReadyCutover::Serve))
                        }),
                    )
                    .await
                    .unwrap()
            }
        });
        waiting.await.unwrap();
        assert_eq!(stopped.load(Ordering::SeqCst), 0);
        let mut recovery = Box::pin(actor.claim_oauth_recovery(epoch));
        assert!(futures::poll!(recovery.as_mut()).is_pending());
        allow_save.send(()).unwrap();
        let ReadyReplacement::Published(next_epoch) = install.await.unwrap() else {
            panic!("expected publication")
        };
        assert_ne!(epoch, next_epoch);
        assert!(matches!(recovery.await, RecoveryClaim::Stale));
        assert_eq!(stopped.load(Ordering::SeqCst), 1);
        let SupervisorState::Ready(new) = actor.snapshot().state else {
            panic!("expected ready")
        };
        assert_eq!(new.installed_grant(), Some(new_grant));
        assert!(matches!(
            actor
                .call_bound(
                    config.clone(),
                    DispatchEpoch::OwnerGrant(McpCatalog::Ordinary, None),
                    "old call".into(),
                    serde_json::json!({}),
                    CancellationToken::new(),
                    None
                )
                .await,
            Err(McpOneShotError::NotDispatched(_))
        ));
        assert!(calls.try_recv().is_err());
        let new_call = tokio::spawn({
            let actor = actor.clone();
            async move {
                actor
                    .call_bound(
                        config,
                        DispatchEpoch::OwnerGrant(McpCatalog::Ordinary, Some(next_epoch)),
                        "new call".into(),
                        serde_json::json!({}),
                        CancellationToken::new(),
                        None,
                    )
                    .await
            }
        });
        phoenix_time::timer::timeout(Duration::from_secs(10), calls.recv())
            .await
            .expect("replacement call reached the test transport")
            .expect("test transport kept its call channel open");
        releases.add_permits(1);
        assert!(new_call.await.unwrap().is_ok());
        actor.remove().await.unwrap();
    }

    #[tokio::test]
    async fn ready_replacement_expired_during_retirement_is_committed_but_not_published() {
        let (mut old, attempts) = retry_shutdown_server(0);
        let config = http_config();
        old.config = config.clone();
        let old_grant = crate::McpOAuthGrantId::generate();
        *old.oauth_bearer.write().unwrap() = Some(OAuthBearer::expiring(
            "old".into(),
            old_grant,
            crate::oauth::now_unix() + 60,
        ));
        let (started, mut retiring) = mpsc::unbounded_channel();
        let release = Arc::new(Semaphore::new(0));
        old.transport = Arc::new(RetryShutdownTransport {
            attempts,
            fail_quiesce: false,
            failures_remaining: AtomicUsize::new(0),
            shutdown_gate: Some((started, Arc::clone(&release))),
        });
        let actor = SupervisorHandle::connecting(config.clone());
        let epoch = actor
            .reconfigure_from_source(config.clone(), Some(McpConfigSource::TrustedNativeUser))
            .await
            .unwrap();
        assert!(actor.publish(epoch, old).await);
        let (candidate, _, _) = server(config);
        let bearer = Arc::clone(&candidate.oauth_bearer);
        let replacement = crate::McpOAuthGrantId::generate();
        *bearer.write().unwrap() = Some(OAuthBearer::expiring(
            "new".into(),
            replacement,
            crate::oauth::now_unix() + 60,
        ));
        let install = tokio::spawn({
            let actor = actor.clone();
            async move {
                actor
                    .replace_ready(
                        epoch,
                        old_grant,
                        candidate,
                        Box::pin(async { Ok(Some(ReadyCutover::Serve)) }),
                    )
                    .await
                    .unwrap()
            }
        });
        assert_eq!(retiring.recv().await, Some(()));
        bearer.write().unwrap().as_mut().unwrap().expires_at = Some(0);
        release.add_permits(1);
        let ReadyReplacement::CommittedButUnavailable(candidate, new_epoch) =
            install.await.unwrap()
        else {
            panic!("expired replacement must not be published");
        };
        assert_eq!(
            candidate
                .oauth_bearer
                .read()
                .unwrap()
                .as_ref()
                .unwrap()
                .grant_id,
            replacement
        );
        assert_eq!(
            actor.snapshot().owner_reauthorization_epoch,
            Some(new_epoch)
        );
        assert!(matches!(actor.snapshot().state, SupervisorState::Failed));
        actor.remove().await.unwrap();
    }

    #[tokio::test]
    async fn ready_management_save_stays_nonserving_even_when_predecessor_teardown_fails() {
        for failures in [0, 1] {
            let (mut old, retirements) = retry_shutdown_server(failures);
            let config = http_config();
            old.config = config.clone();
            let old_bearer = OAuthBearer::for_test("read-only");
            let predecessor = old_bearer.grant_id;
            *old.oauth_bearer.write().unwrap() = Some(old_bearer);
            let actor = SupervisorHandle::connected_from_source(old, true);

            let (candidate, _, _) = server(config.clone());
            *candidate.oauth_bearer.write().unwrap() = Some(OAuthBearer::for_test("management"));
            let result = actor
                .replace_ready(
                    0,
                    predecessor,
                    candidate,
                    Box::pin(async { Ok(Some(ReadyCutover::SaveManagement)) }),
                )
                .await
                .unwrap();
            let ReadyReplacement::SavedManagement(candidate) = result else {
                panic!("a saved management candidate must not be published or reconnected");
            };
            candidate.transport.shutdown_pinned().await.unwrap();
            let snapshot = actor.snapshot();
            assert_eq!(snapshot.config, config);
            assert_eq!(snapshot.epoch, 1);
            assert!(matches!(snapshot.state, SupervisorState::Failed));
            assert!(snapshot.pending_oauth_url.is_none());
            assert!(snapshot.next_retry_at.is_none());
            assert_eq!(retirements.load(Ordering::SeqCst), 1);
            actor.remove().await.unwrap();
            assert_eq!(retirements.load(Ordering::SeqCst), 1 + failures);
        }
    }

    #[tokio::test]
    async fn queued_oauth_claim_upgrades_failed_transport_recovery() {
        let (mut serving, attempts) = retry_shutdown_server(0);
        let bearer = Arc::clone(&serving.oauth_bearer);
        let (started, mut started_rx) = mpsc::unbounded_channel();
        let releases = Arc::new(Semaphore::new(0));
        serving.transport = Arc::new(RetryShutdownTransport {
            attempts: Arc::clone(&attempts),
            fail_quiesce: false,
            failures_remaining: AtomicUsize::new(1),
            shutdown_gate: Some((started, Arc::clone(&releases))),
        });
        let handle = SupervisorHandle::connected(serving);
        let transport_claim = tokio::spawn({
            let handle = handle.clone();
            async move { handle.claim_recovery(0).await }
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let mut oauth_claim = Box::pin(handle.claim_oauth_recovery(0));
        assert!(futures::poll!(oauth_claim.as_mut()).is_pending());
        releases.add_permits(1);
        assert!(matches!(
            transport_claim.await.unwrap(),
            RecoveryClaim::Unavailable(_)
        ));
        let RecoveryClaim::Leader(permit) = oauth_claim.await else {
            panic!("OAuth takeover");
        };
        assert_eq!(permit.epoch, 2);
        releases.add_permits(1);
        assert!(handle
            .finish_oauth_recovery(permit.epoch, OAuthBearer::for_test("fresh"))
            .await
            .unwrap());
        assert_eq!(
            bearer
                .read()
                .unwrap()
                .as_ref()
                .map(|bearer| bearer.access_token.as_str()),
            Some("fresh")
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        let (replacement, _, _) = server(http_config());
        assert!(handle.publish(permit.epoch, replacement).await);
        handle.remove().await.unwrap();
    }

    #[tokio::test]
    async fn oauth_quiescence_failure_settles_failed_and_retains_cleanup() {
        let (mut serving, attempts) = retry_shutdown_server(0);
        serving.transport = Arc::new(RetryShutdownTransport {
            attempts: Arc::clone(&attempts),
            fail_quiesce: true,
            failures_remaining: AtomicUsize::new(0),
            shutdown_gate: None,
        });
        let handle = SupervisorHandle::connected(serving);
        let RecoveryClaim::Unavailable(error) = handle.claim_oauth_recovery(0).await else {
            panic!("quiescence should fail");
        };
        assert!(error.contains("injected quiescence failure"));
        assert!(matches!(handle.snapshot().state, SupervisorState::Failed));
        assert!(handle.snapshot().pending_oauth_url.is_none());
        assert!(handle.inspect().await.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        handle.remove().await.unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn oauth_callback_cleanup_and_restart_cannot_supersede_queued_reload() {
        let (mut serving, attempts) = retry_shutdown_server(0);
        let (started, mut started_rx) = mpsc::unbounded_channel();
        let releases = Arc::new(Semaphore::new(0));
        serving.transport = Arc::new(RetryShutdownTransport {
            attempts,
            fail_quiesce: false,
            failures_remaining: AtomicUsize::new(0),
            shutdown_gate: Some((started, Arc::clone(&releases))),
        });
        let handle = SupervisorHandle::connected(serving);
        let RecoveryClaim::Leader(permit) = handle.claim_oauth_recovery(0).await else {
            panic!("OAuth claim");
        };
        let callback = tokio::spawn({
            let handle = handle.clone();
            let config = permit.config.clone();
            async move {
                handle
                    .restart_after_oauth(permit.epoch, OAuthBearer::for_test("fresh"), config)
                    .await
            }
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let (reply, reload) = oneshot::channel();
        handle
            .mailbox
            .send(Command::Reconfigure {
                config: http_config(),
                source: None,
                reply,
            })
            .await
            .unwrap();
        releases.add_permits(1);
        let callback_epoch = callback.await.unwrap().unwrap().unwrap();
        let reload_epoch = reload.await.unwrap().unwrap();
        assert!(reload_epoch > callback_epoch);
        assert_eq!(handle.snapshot().config, http_config());
        assert_eq!(handle.snapshot().epoch, reload_epoch);
        assert!(handle
            .restart_after_oauth(
                callback_epoch,
                OAuthBearer::for_test("stale"),
                stdio_config()
            )
            .await
            .unwrap()
            .is_none());
        assert_eq!(handle.snapshot().config, http_config());
        assert_eq!(handle.snapshot().epoch, reload_epoch);
        handle.remove().await.unwrap();
    }

    #[tokio::test]
    async fn primary_and_teardown_failures_are_both_preserved() {
        let (serving, _) = retry_shutdown_server(1);
        let handle = SupervisorHandle::connected(serving);

        assert!(
            handle
                .fail(0, "primary handshake failure".to_string())
                .await
        );
        let error = handle.snapshot().last_error.expect("failure reason");
        assert!(error.contains("primary handshake failure"), "{error}");
        assert!(error.contains("injected teardown failure"), "{error}");
    }

    #[tokio::test]
    async fn unauthorized_and_teardown_failures_are_both_preserved() {
        let (serving, _) = retry_shutdown_server(1);
        let handle = SupervisorHandle::connected(serving);

        assert!(
            handle
                .unauthorized(
                    0,
                    "https://auth.example/authorize".to_string(),
                    "primary unauthorized failure".to_string(),
                )
                .await
        );
        let snapshot = handle.snapshot();
        let error = snapshot.last_error.expect("failure reason");
        assert!(error.contains("primary unauthorized failure"), "{error}");
        assert!(error.contains("injected teardown failure"), "{error}");
        assert!(matches!(snapshot.state, SupervisorState::Failed));
        assert_eq!(
            snapshot.pending_oauth_url.as_deref(),
            Some("https://auth.example/authorize")
        );
    }

    #[tokio::test]
    async fn changed_config_supersedes_recovery_epoch() {
        let (serving, _, _) = server(stdio_config());
        let handle = SupervisorHandle::connected(serving);
        let RecoveryClaim::Leader(recovery) = handle.claim_recovery(0).await else {
            panic!("recovery leader");
        };
        let changed_epoch = handle
            .reconfigure(http_config())
            .await
            .expect("changed config epoch");
        let (stale, _, _) = server(stdio_config());
        assert!(!handle.publish(recovery.epoch, stale).await);
        let (replacement, _, _) = server(http_config());
        assert!(handle.publish(changed_epoch, replacement).await);
        assert_eq!(handle.snapshot().config, http_config());
    }

    #[tokio::test]
    async fn recovery_has_one_epoch_fenced_leader_and_followers() {
        let (serving, _, _) = server(stdio_config());
        let handle = SupervisorHandle::connected(serving);

        let RecoveryClaim::Leader(permit) = handle.claim_recovery(0).await else {
            panic!("first claimant leads recovery");
        };
        assert_eq!(permit.epoch, 1);
        assert!(matches!(
            handle.claim_recovery(0).await,
            RecoveryClaim::Follow(_)
        ));

        let new_epoch = handle
            .reconfigure(http_config())
            .await
            .expect("reconfigure");
        assert_eq!(new_epoch, 2);
        let (late, _, _) = server(stdio_config());
        assert!(!handle.publish(permit.epoch, late).await);
        let snapshot = handle.snapshot();
        assert_eq!(snapshot.epoch, new_epoch);
        assert!(matches!(snapshot.state, SupervisorState::Connecting));
        assert_eq!(snapshot.config, http_config());
    }

    #[tokio::test]
    async fn transport_recovery_follower_exits_when_native_sign_in_is_pending() {
        let mut config = http_config();
        let McpServerConfig::Http { auth, .. } = &mut config else {
            unreachable!();
        };
        *auth = HttpAuth::OAuth(crate::OAuthConfig {
            client_id: Some("fixture-public-client".into()),
            require_sign_in: true,
            ..crate::OAuthConfig::default()
        });
        let (serving, _, _) = server(config);
        let handle = SupervisorHandle::connected(serving);
        let RecoveryClaim::Leader(permit) = handle.claim_recovery(0).await else {
            panic!("first claimant leads recovery");
        };
        assert!(
            handle
                .await_oauth(
                    permit.epoch,
                    "https://issuer.example.test/authorize".into(),
                    "fixture requires authorization".into(),
                )
                .await
        );
        assert!(matches!(
            handle.claim_recovery(0).await,
            RecoveryClaim::Follow(_)
        ));

        let manager = crate::McpClientManager::new();
        let error = phoenix_time::timer::timeout(
            Duration::from_secs(5),
            manager.recover_actor("test", &handle, 0, None),
        )
        .await
        .expect("recovery follower must not wait for the operator")
        .unwrap_err();
        assert!(error.contains("MCP sign-in required"));
    }

    #[tokio::test]
    async fn http_completion_is_fenced_by_the_serving_epoch() {
        let (serving, mut started, releases) = server(http_config());
        let handle = SupervisorHandle::connected(serving);
        let call = tokio::spawn({
            let handle = handle.clone();
            async move {
                handle
                    .call(
                        "report".to_string(),
                        serde_json::json!({}),
                        CancellationToken::new(),
                    )
                    .await
            }
        });
        () = phoenix_time::timer::timeout(Duration::from_secs(5), started.recv())
            .await
            .expect("HTTP call starts in time")
            .expect("HTTP call started");

        let RecoveryClaim::Leader(permit) = handle.claim_recovery(0).await else {
            panic!("recovery advances the actor epoch");
        };
        releases.add_permits(1);
        let outcome = call
            .await
            .expect("call task")
            .expect("correlated success reaches its waiter");
        assert_eq!(outcome.result.expect("successful call"), "ok");
        assert_eq!(
            handle.snapshot().epoch,
            permit.epoch,
            "stale completion does not mutate lifecycle epoch"
        );

        let (replacement, _, _) = server(http_config());
        assert!(handle.publish(permit.epoch, replacement).await);
        assert!(handle.snapshot().is_ready());
    }
}
