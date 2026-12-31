use super::LlmToolSurface;
use super::{
    ConvContext, ConvState, ConversationRuntime, Event, LlmClient, Storage, ToolCall, ToolExecutor,
    ToolResult,
};
use crate::runtime::deny_gate::{CheckedToolCall, DenyGate};
use futures::FutureExt as _;
use std::{future::Future, sync::Arc};
use tokio::{sync::Semaphore, task::JoinHandle};
use tracing::Instrument as _;

pub(super) struct DispatchSelection {
    runtime: uuid::Uuid,
    assistant_message: Arc<phoenix_core::domain::sm_state::AssistantMessage>,
    pub(super) tool: ToolCall,
    pub(super) context: ConvContext,
    pub(super) direct_turn: Option<crate::runtime::traits::ActiveDirectTurn>,
}

impl DispatchSelection {
    pub(super) fn assistant_message_id(&self) -> &str {
        &self.assistant_message.message_id
    }

    fn owns(&self, runtime: uuid::Uuid, state: &ConvState) -> bool {
        self.runtime == runtime
            && match state {
                ConvState::ToolExecuting {
                    current_tool,
                    remaining_tools,
                    assistant_message,
                    ..
                } => {
                    (current_tool == &self.tool || remaining_tools.contains(&self.tool))
                        && assistant_message == self.assistant_message.as_ref()
                }
                ConvState::CancellingTool {
                    tool_use_id,
                    skipped_tools,
                    assistant_message,
                    ..
                } => {
                    (tool_use_id == &self.tool.id
                        || skipped_tools.iter().any(|tool| tool.id == self.tool.id))
                        && assistant_message == self.assistant_message.as_ref()
                }
                _ => false,
            }
    }
}

pub(super) struct CurrentSelection(Arc<DispatchSelection>);

impl CurrentSelection {
    pub(super) fn into_selection(self) -> Arc<DispatchSelection> {
        self.0
    }
}

pub(super) struct ClearedOrdinaryCall {
    checked: CheckedToolCall,
    schema: serde_json::Value,
    surface: LlmToolSurface,
    legacy_tmux_conversation_id: Option<String>,
}

impl ClearedOrdinaryCall {
    pub(super) fn into_parts(
        self,
    ) -> (
        CheckedToolCall,
        serde_json::Value,
        LlmToolSurface,
        Option<String>,
    ) {
        (
            self.checked,
            self.schema,
            self.surface,
            self.legacy_tmux_conversation_id,
        )
    }
}

pub(super) enum PreparedTool {
    Result(Box<Event>),
    Native(super::super::agent_execution::SpawnCatalog),
    ContinueSubagent,
    Ordinary(Box<ClearedOrdinaryCall>),
}

pub(super) enum PreparedOrdinaryTool {
    Result(ToolResult),
    Cleared(Box<ClearedOrdinaryCall>),
}

impl From<PreparedOrdinaryTool> for PreparedTool {
    fn from(prepared: PreparedOrdinaryTool) -> Self {
        match prepared {
            PreparedOrdinaryTool::Result(result) => prepared_result(Event::ToolComplete {
                tool_use_id: result.tool_use_id.clone(),
                result,
            }),
            PreparedOrdinaryTool::Cleared(cleared) => Self::Ordinary(cleared),
        }
    }
}

/// One storage read of a preparation, under that store's admission. Scoped to the
/// read: the rest of a preparation may wait on tool servers.
pub(super) async fn admitted_read<T, E: ToString>(
    admission: Option<Arc<Semaphore>>,
    read: impl Future<Output = Result<T, E>>,
) -> Result<T, String> {
    let _admitted = match admission {
        Some(admission) => Some(
            admission
                .acquire_owned()
                .await
                .map_err(|_| "tool preparation admission closed".to_string())?,
        ),
        None => None,
    };
    read.await.map_err(|error| error.to_string())
}

/// A preparation read that makes progress whether or not its owner is polling it,
/// and is aborted when that owner drops it.
struct PreparationRead<P>(JoinHandle<Result<P, String>>);

impl<P: Send + 'static> PreparationRead<P> {
    fn spawn(read: impl Future<Output = Result<P, String>> + Send + 'static) -> Self {
        Self(tokio::spawn(
            phoenix_db::operation("tool_preparation", read).in_current_span(),
        ))
    }

    /// The outcome, if the read has already produced one.
    fn take_finished(&mut self) -> Option<Result<P, String>> {
        if !self.0.is_finished() {
            return None;
        }
        tokio::task::unconstrained(self.finish()).now_or_never()
    }

    async fn finish(&mut self) -> Result<P, String> {
        match (&mut self.0).await {
            Ok(result) => result,
            Err(error) => match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                // Only this owner's drop or runtime teardown aborts the read.
                Err(_) => std::future::pending().await,
            },
        }
    }
}

impl<P> Drop for PreparationRead<P> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) struct ToolPreparation<P = PreparedTool> {
    selection: Arc<DispatchSelection>,
    failure_boundary: PreparationFailureBoundary,
    phase: PreparationPhase<P>,
}

#[derive(Clone, Copy)]
enum PreparationFailureBoundary {
    Caller,
    Required(super::RequiredSettlementBoundary),
}

enum PreparationPhase<P> {
    Reading(PreparationRead<P>),
    /// Produced before cancellation was selected, held until that cancellation
    /// commits: a rejected checkpoint must not advance the round.
    Parked(P),
    /// Owed to the committed cancellation; `None` once observed.
    Finished(Option<P>),
    Interrupted,
    NoRead,
}

enum PreparationDisposition<P> {
    Ready(Result<P, String>),
    Interrupted,
}

pub(super) struct PreparationObservation<P = PreparedTool> {
    selection: Arc<DispatchSelection>,
    result: PreparationDisposition<P>,
}

impl<P: Send + 'static> ToolPreparation<P> {
    fn reading(
        selection: Arc<DispatchSelection>,
        failure_boundary: PreparationFailureBoundary,
        read: impl Future<Output = Result<P, String>> + Send + 'static,
    ) -> Self {
        Self {
            selection,
            failure_boundary,
            phase: PreparationPhase::Reading(PreparationRead::spawn(read)),
        }
    }

    #[cfg(test)]
    fn is_finished(&self) -> bool {
        matches!(&self.phase, PreparationPhase::Reading(read) if read.0.is_finished())
    }

    /// Interrupt an unfinished read and return the outcome of a finished one. A
    /// failed read is no outcome: it is interrupted like an unfinished one.
    fn interrupt(&mut self) -> Option<P> {
        match std::mem::replace(&mut self.phase, PreparationPhase::Interrupted) {
            PreparationPhase::Reading(mut read) => read.take_finished().and_then(Result::ok),
            PreparationPhase::Parked(prepared) => Some(prepared),
            PreparationPhase::Finished(prepared) => prepared,
            PreparationPhase::Interrupted | PreparationPhase::NoRead => None,
        }
    }

    /// The cancellation that parked this result is committed; let it be observed.
    fn release_parked(&mut self) {
        self.phase = match std::mem::replace(&mut self.phase, PreparationPhase::Interrupted) {
            PreparationPhase::Parked(prepared) => PreparationPhase::Finished(Some(prepared)),
            phase => phase,
        };
    }

    pub(super) async fn observe(&mut self) -> PreparationObservation<P> {
        let result = match &mut self.phase {
            PreparationPhase::Reading(read) => PreparationDisposition::Ready(read.finish().await),
            PreparationPhase::Finished(prepared) => match prepared.take() {
                Some(prepared) => PreparationDisposition::Ready(Ok(prepared)),
                None => std::future::pending().await,
            },
            PreparationPhase::Interrupted => PreparationDisposition::Interrupted,
            PreparationPhase::Parked(_) | PreparationPhase::NoRead => std::future::pending().await,
        };
        PreparationObservation {
            selection: Arc::clone(&self.selection),
            result,
        }
    }
}

impl ToolPreparation {
    /// Cancellation keeps a typed result that already exists; a call that was
    /// only cleared to run, or whose effect is still owed, is interrupted.
    fn interrupt_keeping_result(&mut self) {
        if matches!(self.phase, PreparationPhase::Finished(_)) {
            return;
        }
        if let Some(PreparedTool::Result(event)) = self.interrupt() {
            if matches!(*event, Event::ToolComplete { .. }) {
                self.phase = PreparationPhase::Parked(PreparedTool::Result(event));
            }
        }
    }
}

impl<S: Storage + Clone + 'static, L: LlmClient + 'static, T: ToolExecutor + 'static>
    ConversationRuntime<S, L, T>
{
    pub(super) fn begin_tool_preparation(
        &mut self,
        tool: &ToolCall,
    ) -> Result<Option<Event>, String> {
        if self.begin_ordinary_batch(tool)? {
            return Ok(None);
        }
        let ConvState::ToolExecuting { current_tool, .. } = &self.state else {
            return Err("tool preparation outside executing state".into());
        };
        if current_tool != tool {
            return Err("tool preparation does not own the selected call".into());
        }
        let selection = self.own_serial_selection(tool)?;
        let failure_boundary = self
            .required_settlement_authority
            .as_ref()
            .map_or(PreparationFailureBoundary::Caller, |scope| {
                PreparationFailureBoundary::Required(scope.boundary)
            });
        let preparation = self.make_tool_preparation(selection, failure_boundary);
        self.serial_dispatch_mut().preparation = Some(preparation);
        Ok(None)
    }

    fn make_tool_preparation(
        &self,
        selection: Arc<DispatchSelection>,
        failure_boundary: PreparationFailureBoundary,
    ) -> ToolPreparation {
        let storage = self.storage.clone();
        let executor = self.tool_executor.clone();
        let surface = self.preparation_surface(&selection);
        if selection.context.is_named_coordinator() {
            let origin = Arc::clone(&selection);
            let follows_user_mcp_catalog = executor.follows_user_mcp_catalog();
            return ToolPreparation::reading(selection, failure_boundary, async move {
                prepare_ordinary_selected_tool(storage, origin, surface, follows_user_mcp_catalog)
                    .await
                    .map(Into::into)
            });
        }
        let catalog = super::super::agent_execution::SpawnCatalog::resolve(
            &self.agent_config,
            self.llm_registry.available_execution_routes(),
        );
        let builtin_model = self
            .llm_registry
            .is_builtin_model(&selection.context.model_id);
        let self_goal = self.prepare_self_goal(selection.tool.clone());
        let origin = Arc::clone(&selection);
        let read = prepare_selected_tool(
            storage,
            executor,
            origin,
            surface,
            (catalog, builtin_model),
            self_goal,
        );
        ToolPreparation::reading(selection, failure_boundary, read)
    }

    fn make_ordinary_tool_preparation(
        &self,
        selection: Arc<DispatchSelection>,
        failure_boundary: PreparationFailureBoundary,
    ) -> ToolPreparation<PreparedOrdinaryTool> {
        let read = prepare_ordinary_selected_tool(
            self.storage.clone(),
            Arc::clone(&selection),
            self.preparation_surface(&selection),
            self.tool_executor.follows_user_mcp_catalog(),
        );
        ToolPreparation::reading(selection, failure_boundary, read)
    }

    fn preparation_surface(&self, selection: &DispatchSelection) -> LlmToolSurface {
        if selection.context.is_sub_agent && self.grace_turn_granted {
            LlmToolSurface::SubAgentTerminal
        } else {
            LlmToolSurface::Full
        }
    }

    pub(super) fn accept_tool_preparation(
        &mut self,
        observation: PreparationObservation,
    ) -> Result<Option<Event>, String> {
        if self
            .fatal_local_authority_fence
            .fatal_authority_loss_is_latched()
        {
            return Err("runtime processing closed after fatal local authority loss".into());
        }
        if !self
            .serial_dispatch_mut()
            .preparation
            .as_ref()
            .is_some_and(|pending| Arc::ptr_eq(&pending.selection, &observation.selection))
        {
            return Ok(None);
        }
        let mut pending = self
            .serial_dispatch_mut()
            .preparation
            .take()
            .expect("exact observed preparation remains owned");
        if !pending
            .selection
            .owns(self.tool_preparation_runtime, &self.state)
        {
            return Ok(None);
        }
        let prepared = match observation.result {
            PreparationDisposition::Interrupted => {
                if matches!(self.state, ConvState::CancellingTool { .. }) {
                    return Ok(Some(Event::ToolAborted {
                        tool_use_id: pending.selection.tool.id.clone(),
                    }));
                }
                pending.phase = PreparationPhase::NoRead;
                self.serial_dispatch_mut().preparation = Some(pending);
                return Ok(None);
            }
            PreparationDisposition::Ready(Ok(PreparedTool::Result(event)))
                if matches!(self.state, ConvState::CancellingTool { .. })
                    && matches!(*event, Event::ToolComplete { .. }) =>
            {
                return Ok(Some(*event));
            }
            PreparationDisposition::Ready(_)
                if !matches!(self.state, ConvState::ToolExecuting { .. }) =>
            {
                return Ok(Some(Event::ToolAborted {
                    tool_use_id: pending.selection.tool.id.clone(),
                }));
            }
            PreparationDisposition::Ready(Ok(prepared)) => prepared,
            PreparationDisposition::Ready(Err(error)) => {
                match pending.failure_boundary {
                    PreparationFailureBoundary::Caller => {
                        pending.phase = PreparationPhase::NoRead;
                        self.serial_dispatch_mut().preparation = Some(pending);
                    }
                    PreparationFailureBoundary::Required(boundary) => {
                        self.fatal_local_authority_fence
                            .close(boundary.settlement());
                    }
                }
                return Err(error);
            }
        };
        let current = CurrentSelection(pending.selection);
        match prepared {
            PreparedTool::Result(event) => Ok(Some(*event)),
            PreparedTool::Native(catalog) => {
                self.spawn_catalog = Some(catalog);
                self.start_selected_spawn_agents_tool(current)
            }
            PreparedTool::ContinueSubagent => self.start_selected_continue_subagent_tool(current),
            PreparedTool::Ordinary(cleared) => {
                let mut admitted = self.admit_authoritative_effect()?;
                self.launch_cleared_tool(current, *cleared, &mut admitted);
                Ok(None)
            }
        }
    }

    pub(super) fn interrupt_read_preparation_before_cancellation_checkpoint(
        &mut self,
        event: &Event,
        next: &ConvState,
    ) {
        if !matches!(self.foreground_dispatch, ForegroundDispatch::Serial(_)) {
            return;
        }
        if matches!(event, Event::UserCancel { .. })
            && matches!(self.state, ConvState::ToolExecuting { .. })
            && matches!(next, ConvState::CancellingTool { .. })
        {
            let owns = self
                .serial_dispatch()
                .preparation
                .as_ref()
                .is_some_and(|pending| {
                    pending
                        .selection
                        .owns(self.tool_preparation_runtime, &self.state)
                        && pending.selection.owns(self.tool_preparation_runtime, next)
                });
            if owns {
                self.serial_dispatch_mut()
                    .preparation
                    .as_mut()
                    .expect("checked read owner")
                    .interrupt_keeping_result();
            }
        }
    }

    pub(super) fn interrupt_read_only_tool_preparation(&mut self, tool_use_id: &str) -> bool {
        if !matches!(self.foreground_dispatch, ForegroundDispatch::Serial(_)) {
            return false;
        }
        if self
            .serial_dispatch()
            .preparation
            .as_ref()
            .is_some_and(|pending| {
                pending.selection.tool.id == tool_use_id
                    && pending
                        .selection
                        .owns(self.tool_preparation_runtime, &self.state)
                    && matches!(self.state, ConvState::CancellingTool { .. })
            })
        {
            self.serial_dispatch_mut()
                .preparation
                .as_mut()
                .expect("exact read owner checked")
                .interrupt_keeping_result();
            return true;
        }
        false
    }
}

async fn prepare_selected_tool<S: Storage, T: ToolExecutor>(
    storage: S,
    executor: Arc<T>,
    origin: Arc<DispatchSelection>,
    surface: LlmToolSurface,
    (catalog, builtin_model): (super::super::agent_execution::SpawnCatalog, bool),
    self_goal: impl Future<Output = Result<Option<Event>, String>> + Send,
) -> Result<PreparedTool, String> {
    let schema = match prepare_selected_policy(&storage, &origin, surface, false).await? {
        SelectedToolPolicy::Result(result) => {
            return Ok(PreparedOrdinaryTool::Result(result).into());
        }
        SelectedToolPolicy::Allowed(schema) => schema,
    };
    let tool = &origin.tool;
    let context = &origin.context;
    if matches!(tool.name(), "create_goal" | "enable_auto_continuation") {
        if !executor.permits_self_goal_tools() {
            return Ok(PreparedOrdinaryTool::Result(unavailable(
                tool,
                "self-goal tools are unavailable under the current execution policy",
            ))
            .into());
        }
        return self_goal
            .await?
            .map(prepared_result)
            .ok_or_else(|| "self-goal preparation produced no disposition".into());
    }
    if tool.name() == "spawn_agents" {
        let advertised = executor
            .definitions()
            .await
            .iter()
            .any(|definition| definition.name == "spawn_agents");
        let definition =
            catalog.tool_definition(&context.model_id, builtin_model, context.is_ember());
        return Ok(if advertised && definition.input_schema == schema {
            PreparedTool::Native(catalog)
        } else {
            PreparedOrdinaryTool::Result(unavailable(
                tool,
                "spawn_agents no longer matches the originating request policy",
            ))
            .into()
        });
    }
    if tool.name() == "continue_subagent" {
        let advertised = executor.definitions().await.into_iter().any(|definition| {
            definition.name == "continue_subagent" && definition.input_schema == schema
        });
        return Ok(if advertised {
            PreparedTool::ContinueSubagent
        } else {
            PreparedOrdinaryTool::Result(unavailable(
                tool,
                "continue_subagent no longer matches the originating request policy",
            ))
            .into()
        });
    }
    prepare_ordinary_call(storage, origin, surface, schema)
        .await
        .map(Into::into)
}

enum SelectedToolPolicy {
    Result(ToolResult),
    Allowed(serde_json::Value),
}

async fn prepare_selected_policy<S: Storage>(
    storage: &S,
    origin: &DispatchSelection,
    surface: LlmToolSurface,
    follows_user_mcp_catalog: bool,
) -> Result<SelectedToolPolicy, String> {
    let tool = &origin.tool;
    if origin.context.is_named_coordinator()
        && !named_tool_is_eligible(tool.name(), follows_user_mcp_catalog)
    {
        return Ok(SelectedToolPolicy::Result(unavailable(
            tool,
            "tool is unavailable under the named Coordinator policy",
        )));
    }
    let policy = admitted_read(
        storage.tool_preparation_admission(),
        storage.load_tool_admission_policy(&origin.context.conversation_id),
    )
    .await?;
    let definition = policy
        .declarations()
        .iter()
        .find(|definition| definition.name == tool.name() && policy.is_callable(tool.name()));
    let Some(definition) = definition else {
        return Ok(SelectedToolPolicy::Result(unavailable(
            tool,
            "tool was unavailable in the originating request policy",
        )));
    };
    if surface == LlmToolSurface::SubAgentTerminal
        && !matches!(tool.name(), "submit_result" | "submit_error")
    {
        return Ok(SelectedToolPolicy::Result(unavailable(
            tool,
            "tool is unavailable under the current conversation policy",
        )));
    }
    Ok(SelectedToolPolicy::Allowed(definition.input_schema.clone()))
}

fn named_tool_is_eligible(name: &str, follows_user_mcp_catalog: bool) -> bool {
    (follows_user_mcp_catalog && name == phoenix_core::domain::tool_discovery::TOOL_SEARCH_NAME)
        || name == "previous_transcripts"
        || crate::runtime::traits::is_experimental_memory_tool(name)
        || name
            .split_once("__")
            .is_some_and(|(server, tool)| !server.is_empty() && !tool.is_empty())
}

async fn prepare_ordinary_selected_tool<S: Storage>(
    storage: S,
    origin: Arc<DispatchSelection>,
    surface: LlmToolSurface,
    follows_user_mcp_catalog: bool,
) -> Result<PreparedOrdinaryTool, String> {
    match prepare_selected_policy(&storage, &origin, surface, follows_user_mcp_catalog).await? {
        SelectedToolPolicy::Result(result) => Ok(PreparedOrdinaryTool::Result(result)),
        SelectedToolPolicy::Allowed(schema) => {
            prepare_ordinary_call(storage, origin, surface, schema).await
        }
    }
}

async fn prepare_ordinary_call<S: Storage>(
    storage: S,
    origin: Arc<DispatchSelection>,
    surface: LlmToolSurface,
    schema: serde_json::Value,
) -> Result<PreparedOrdinaryTool, String> {
    let tool = &origin.tool;
    let context = &origin.context;
    let legacy_tmux_conversation_id = if context.is_named_coordinator() {
        None
    } else {
        match &context.resource_scope {
            phoenix_core::work_scope::ResourceScopeKey::Work(scope_id) => {
                admitted_read(
                    storage.tool_preparation_admission(),
                    storage.get_work_scope_legacy_conversation_id(scope_id),
                )
                .await?
            }
            phoenix_core::work_scope::ResourceScopeKey::Unattached(id) => Some(id.clone()),
            phoenix_core::work_scope::ResourceScopeKey::Coordinator
            | phoenix_core::work_scope::ResourceScopeKey::GlobalTerminal => None,
        }
    };
    Ok(
        match DenyGate::check(tool.name().to_owned(), tool.input.to_value()) {
            Ok(checked) => PreparedOrdinaryTool::Cleared(Box::new(ClearedOrdinaryCall {
                checked,
                schema,
                surface,
                legacy_tmux_conversation_id,
            })),
            Err(denial) => PreparedOrdinaryTool::Result(ToolResult {
                tool_use_id: tool.id.clone(),
                outcome: super::tool_output_to_outcome(denial.into_tool_output()),
                duration_ms: Some(0),
            }),
        },
    )
}

fn prepared_result(event: Event) -> PreparedTool {
    PreparedTool::Result(Box::new(event))
}

fn unavailable(tool: &ToolCall, message: &str) -> ToolResult {
    ToolResult::error(tool.id.clone(), format!("EUNAVAIL: {message}"))
}

#[test]
fn named_catalog_opt_in_only_adds_the_exact_search_name() {
    let search = phoenix_core::domain::tool_discovery::TOOL_SEARCH_NAME;
    assert!(named_tool_is_eligible(search, true));
    assert!(!named_tool_is_eligible(search, false));
    for name in [
        "tool_search_tool_regex",
        "bash",
        "read_file",
        "tool_search__",
    ] {
        assert!(!named_tool_is_eligible(name, true), "{name}");
    }
    assert!(named_tool_is_eligible("server__lookup", false));
}

#[cfg(test)]
mod tests;

mod batch;
pub(super) use batch::ForegroundDispatch;
