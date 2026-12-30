//! Durable conversation tool declarations and append-only provider policy context.
use std::collections::{BTreeMap, BTreeSet};

use phoenix_core::domain::llm_types::ToolDefinition;
use phoenix_core::domain::tool_availability::{
    PositionedToolChange, ToolAvailability, ToolChange, ToolPolicyMessage,
};
use phoenix_core::domain::tool_discovery::{ToolDiscoveryMode, TOOL_SEARCH_NAME};
use sqlx::Row;

use crate::{Database, DbError, DbResult};

pub(crate) fn definition(row: &sqlx::sqlite::SqliteRow) -> DbResult<ToolDefinition> {
    Ok(ToolDefinition {
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        input_schema: serde_json::from_str(&row.try_get::<String, _>("input_schema")?)
            .map_err(|e| DbError::Serialization(e.to_string()))?,
        defer_loading: row.try_get("defer_loading")?,
    })
}

fn identical(a: &ToolDefinition, b: &ToolDefinition) -> bool {
    a.name == b.name
        && a.description == b.description
        && a.input_schema == b.input_schema
        && a.defer_loading == b.defer_loading
}

fn legal_anchor(messages: &[ToolPolicyMessage], id: &str) -> bool {
    messages
        .iter()
        .position(|message| message.source_message_id.as_deref() == Some(id))
        .is_some_and(|index| {
            messages[index].role == phoenix_core::domain::llm_types::MessageRole::User
                && messages.get(index + 1).is_none_or(|next| {
                    next.role == phoenix_core::domain::llm_types::MessageRole::Assistant
                })
        })
}

type PolicyTransaction<'a> = sqlx::Transaction<'a, sqlx::Sqlite>;

struct NativePolicyState {
    initial: Vec<ToolDefinition>,
    changes: Vec<PositionedToolChange>,
    pending: Vec<ToolChange>,
}

async fn store_live_definitions(
    tx: &mut PolicyTransaction<'_>,
    conversation_id: &str,
    live_definitions: &[ToolDefinition],
) -> DbResult<()> {
    let mut live_names = BTreeSet::new();
    for tool in live_definitions {
        if !live_names.insert(&tool.name) {
            return Err(DbError::Serialization(
                "duplicate live tool declaration".into(),
            ));
        }
        sqlx::query("INSERT INTO conversation_tool_definitions (conversation_id,name,description,input_schema,defer_loading) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(conversation_id,name) DO UPDATE SET description=excluded.description,input_schema=excluded.input_schema,defer_loading=excluded.defer_loading")
                .bind(conversation_id).bind(&tool.name).bind(&tool.description)
                .bind(serde_json::to_string(&tool.input_schema).map_err(|e| DbError::Serialization(e.to_string()))?)
                .bind(tool.defer_loading).execute(&mut **tx).await?;
    }
    Ok(())
}

async fn store_callable_names(
    tx: &mut PolicyTransaction<'_>,
    conversation_id: &str,
    callable_names: &BTreeSet<String>,
) -> DbResult<()> {
    sqlx::query("DELETE FROM conversation_callable_tools WHERE conversation_id=?1")
        .bind(conversation_id)
        .execute(&mut **tx)
        .await?;
    for name in callable_names {
        sqlx::query(
            "INSERT INTO conversation_callable_tools (conversation_id,name) VALUES (?1,?2)",
        )
        .bind(conversation_id)
        .bind(name)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn retained_definitions(
    tx: &mut PolicyTransaction<'_>,
    conversation_id: &str,
) -> DbResult<Vec<ToolDefinition>> {
    sqlx::query("SELECT name,description,input_schema,defer_loading FROM conversation_tool_definitions WHERE conversation_id=?1 ORDER BY name")
        .bind(conversation_id)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(definition)
        .collect()
}

async fn restored_reference_requires_prefix(
    tx: &mut PolicyTransaction<'_>,
    conversation_id: &str,
    retained: &[ToolDefinition],
    visible_messages: &[ToolPolicyMessage],
    historical_tool_references: &[(String, String)],
) -> DbResult<bool> {
    let initial_names: BTreeSet<String> = sqlx::query_scalar(
        "SELECT name FROM conversation_tool_context_initial WHERE conversation_id=?1",
    )
    .bind(conversation_id)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect();
    let additions = sqlx::query(
            "SELECT name,after_message_id FROM conversation_tool_context_changes WHERE conversation_id=?1 AND kind='addition' ORDER BY ordinal",
        ).bind(conversation_id).fetch_all(&mut **tx).await?;
    let positions: BTreeMap<&str, usize> = visible_messages
        .iter()
        .enumerate()
        .filter_map(|(index, message)| message.source_message_id.as_deref().map(|id| (id, index)))
        .collect();
    let mut earliest_addition = BTreeMap::new();
    for addition in additions {
        let anchor: String = addition.try_get("after_message_id")?;
        if let Some(position) = positions.get(anchor.as_str()) {
            let name: String = addition.try_get("name")?;
            earliest_addition.entry(name).or_insert(*position);
        }
    }
    let restored_historical_schema = historical_tool_references.iter().any(|(message_id, name)| {
        !initial_names.contains(name)
            && retained.iter().any(|tool| tool.name == *name)
            && positions
                .get(message_id.as_str())
                .is_some_and(|reference_position| {
                    earliest_addition
                        .get(name)
                        .is_none_or(|addition_position| addition_position >= reference_position)
                })
    });
    Ok(restored_historical_schema)
}

async fn establish_context(
    tx: &mut PolicyTransaction<'_>,
    conversation_id: &str,
    route_key: &str,
    retained: &[ToolDefinition],
    visible_messages: &[ToolPolicyMessage],
    historical_tool_references: &[(String, String)],
) -> DbResult<()> {
    let previous_route: Option<String> = sqlx::query_scalar(
        "SELECT route_key FROM conversation_tool_contexts WHERE conversation_id=?1",
    )
    .bind(conversation_id)
    .fetch_optional(&mut **tx)
    .await?;
    let stored_anchors: Vec<String> = sqlx::query_scalar(
        "SELECT after_message_id FROM conversation_tool_context_changes WHERE conversation_id=?1",
    )
    .bind(conversation_id)
    .fetch_all(&mut **tx)
    .await?;
    let history_window_changed = stored_anchors
        .iter()
        .any(|id| !legal_anchor(visible_messages, id));
    let restored_historical_schema = restored_reference_requires_prefix(
        tx,
        conversation_id,
        retained,
        visible_messages,
        historical_tool_references,
    )
    .await?;
    if previous_route
        .as_deref()
        .is_some_and(|old| old != route_key)
    {
        sqlx::query("DELETE FROM active_provider_replay_state WHERE conversation_id=?1")
            .bind(conversation_id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM active_responses_replay_sets WHERE conversation_id=?1")
            .bind(conversation_id)
            .execute(&mut **tx)
            .await?;
    }
    if previous_route.as_deref() != Some(route_key)
        || history_window_changed
        || restored_historical_schema
    {
        sqlx::query("DELETE FROM conversation_tool_contexts WHERE conversation_id=?1")
            .bind(conversation_id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("INSERT INTO conversation_tool_contexts (conversation_id,continuation_id,route_key) VALUES (?1,?2,?3)")
                .bind(conversation_id).bind(uuid::Uuid::new_v4().to_string()).bind(route_key).execute(&mut **tx).await?;
        for (ordinal, tool) in retained.iter().enumerate() {
            sqlx::query("INSERT INTO conversation_tool_context_initial (conversation_id,ordinal,name,description,input_schema,defer_loading) VALUES (?1,?2,?3,?4,?5,?6)")
                    .bind(conversation_id).bind(i64::try_from(ordinal).map_err(|e| DbError::Serialization(e.to_string()))?).bind(&tool.name).bind(&tool.description)
                    .bind(serde_json::to_string(&tool.input_schema).map_err(|e| DbError::Serialization(e.to_string()))?)
                    .bind(tool.defer_loading).execute(&mut **tx).await?;
        }
    }
    Ok(())
}

async fn reconcile_native_policy(
    tx: &mut PolicyTransaction<'_>,
    conversation_id: &str,
    retained: &[ToolDefinition],
    callable_names: &BTreeSet<String>,
) -> DbResult<NativePolicyState> {
    let initial = sqlx::query("SELECT name,description,input_schema,defer_loading FROM conversation_tool_context_initial WHERE conversation_id=?1 ORDER BY ordinal")
            .bind(conversation_id).fetch_all(&mut **tx).await?
            .iter().map(definition).collect::<DbResult<Vec<_>>>()?;
    let mut effective: BTreeMap<String, ToolDefinition> = initial
        .iter()
        .cloned()
        .map(|tool| (tool.name.clone(), tool))
        .collect();
    let mut offered: BTreeSet<String> = effective.keys().cloned().collect();
    let rows = sqlx::query("SELECT after_message_id,kind,name,description,input_schema,defer_loading FROM conversation_tool_context_changes WHERE conversation_id=?1 ORDER BY ordinal")
            .bind(conversation_id).fetch_all(&mut **tx).await?;
    let mut changes = Vec::new();
    for row in &rows {
        let name: String = row.try_get("name")?;
        let change = if row.try_get::<String, _>("kind")? == "addition" {
            let tool = definition(row)?;
            effective.insert(name.clone(), tool.clone());
            offered.insert(name);
            ToolChange::Addition(tool)
        } else {
            offered.remove(&name);
            ToolChange::Removal { name }
        };
        changes.push(PositionedToolChange {
            after_message_id: row.try_get("after_message_id")?,
            change,
        });
    }
    let mut pending = Vec::new();
    for tool in retained {
        let schema_changed = effective
            .get(&tool.name)
            .is_none_or(|old| !identical(old, tool));
        if schema_changed || (callable_names.contains(&tool.name) && !offered.contains(&tool.name))
        {
            pending.push(ToolChange::Addition(tool.clone()));
            offered.insert(tool.name.clone());
        }
        if !callable_names.contains(&tool.name) && offered.remove(&tool.name) {
            pending.push(ToolChange::Removal {
                name: tool.name.clone(),
            });
        }
    }
    Ok(NativePolicyState {
        initial,
        changes,
        pending,
    })
}

async fn append_native_changes(
    tx: &mut PolicyTransaction<'_>,
    conversation_id: &str,
    anchor_message_id: Option<&str>,
    visible_messages: &[ToolPolicyMessage],
    changes: &mut Vec<PositionedToolChange>,
    pending: Vec<ToolChange>,
) -> DbResult<()> {
    if let Some(anchor) = anchor_message_id.filter(|_| !pending.is_empty()) {
        if !legal_anchor(visible_messages, anchor) {
            return Err(DbError::Serialization(
                "tool policy anchor is absent from projected history".into(),
            ));
        }
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE message_id=?1 AND conversation_id=?2)",
        )
        .bind(anchor)
        .bind(conversation_id)
        .fetch_one(&mut **tx)
        .await?;
        if !owned {
            return Err(DbError::Serialization(
                "tool policy anchor does not belong to conversation".into(),
            ));
        }
        for change in pending {
            let ordinal =
                i64::try_from(changes.len()).map_err(|e| DbError::Serialization(e.to_string()))?;
            let (kind, name, description, schema, defer_loading) = match &change {
                ToolChange::Addition(tool) => (
                    "addition",
                    tool.name.as_str(),
                    Some(tool.description.as_str()),
                    Some(
                        serde_json::to_string(&tool.input_schema)
                            .map_err(|e| DbError::Serialization(e.to_string()))?,
                    ),
                    Some(tool.defer_loading),
                ),
                ToolChange::Removal { name } => ("removal", name.as_str(), None, None, None),
            };
            sqlx::query("INSERT INTO conversation_tool_context_changes (conversation_id,ordinal,after_message_id,kind,name,description,input_schema,defer_loading) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)")
                    .bind(conversation_id).bind(ordinal).bind(anchor).bind(kind).bind(name).bind(description).bind(schema).bind(defer_loading).execute(&mut **tx).await?;
            changes.push(PositionedToolChange {
                after_message_id: anchor.into(),
                change,
            });
        }
    }
    Ok(())
}

impl Database {
    /// Load the policy frozen for the last provider request, without refreshing it.
    ///
    /// # Errors
    /// Returns database or persisted declaration validation failures.
    pub async fn load_tool_admission_policy(
        &self,
        conversation_id: &str,
    ) -> DbResult<ToolAvailability> {
        let mut tx = self.pool().begin().await?;
        let declarations = retained_definitions(&mut tx, conversation_id).await?;
        let callable_names = sqlx::query_scalar(
            "SELECT c.name FROM conversation_callable_tools c JOIN conversation_advertised_tools a USING(conversation_id,name) WHERE c.conversation_id=?1 ORDER BY c.name",
        )
        .bind(conversation_id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();
        let policy =
            ToolAvailability::new(declarations, callable_names).map_err(DbError::Serialization)?;
        tx.commit().await?;
        Ok(policy)
    }

    /// # Errors
    /// Rejects invalid policy, missing anchors for changes, or database failures.
    #[allow(clippy::too_many_arguments)]
    pub async fn prepare_tool_availability(
        &self,
        conversation_id: &str,
        route_key: &str,
        anchor_message_id: Option<&str>,
        live_definitions: &[ToolDefinition],
        callable_names: &BTreeSet<String>,
        visible_messages: &[ToolPolicyMessage],
        historical_tool_references: &[(String, String)],
        discovery_mode: ToolDiscoveryMode,
    ) -> DbResult<ToolAvailability> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let callable_names = callable_names
            .iter()
            .filter(|name| discovery_mode.uses_local_search() || name.as_str() != TOOL_SEARCH_NAME)
            .cloned()
            .collect::<BTreeSet<_>>();
        if crate::named_coordinators::fence_named_coordinator_admission_tx(&mut tx, conversation_id)
            .await?
        {
            let current = prepare_named_tools(
                &mut tx,
                conversation_id,
                live_definitions,
                callable_names,
                visible_messages,
                discovery_mode,
            )
            .await?;
            tx.commit().await?;
            return Ok(current);
        }
        store_live_definitions(&mut tx, conversation_id, live_definitions).await?;
        let retained = retained_definitions(&mut tx, conversation_id).await?;
        let policy = ToolAvailability::new(retained, callable_names.clone())
            .map_err(DbError::Serialization)?;
        store_callable_names(&mut tx, conversation_id, &callable_names).await?;
        establish_context(
            &mut tx,
            conversation_id,
            route_key,
            policy.declarations(),
            visible_messages,
            historical_tool_references,
        )
        .await?;
        let policy = if discovery_mode.uses_local_search() {
            policy
        } else {
            let NativePolicyState {
                initial,
                mut changes,
                pending,
            } = reconcile_native_policy(
                &mut tx,
                conversation_id,
                policy.declarations(),
                &callable_names,
            )
            .await?;
            append_native_changes(
                &mut tx,
                conversation_id,
                anchor_message_id,
                visible_messages,
                &mut changes,
                pending,
            )
            .await?;
            policy
                .with_anthropic_context(initial, changes)
                .map_err(DbError::Serialization)?
        };
        let continuation_id: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id=?1",
        )
        .bind(conversation_id)
        .fetch_one(&mut *tx)
        .await?;
        let snapshot = policy
            .with_continuation_id(continuation_id)
            .map_err(DbError::Serialization)?;
        let snapshot = crate::tool_discovery::project_tx(
            &mut tx,
            conversation_id,
            discovery_mode,
            snapshot,
            visible_messages,
        )
        .await?;
        tx.commit().await?;
        Ok(snapshot)
    }
}

async fn prepare_named_tools(
    tx: &mut PolicyTransaction<'_>,
    conversation_id: &str,
    live_definitions: &[ToolDefinition],
    callable_names: BTreeSet<String>,
    visible_messages: &[ToolPolicyMessage],
    discovery_mode: ToolDiscoveryMode,
) -> DbResult<ToolAvailability> {
    let use_local_search = discovery_mode == ToolDiscoveryMode::Local;
    let live = if use_local_search {
        ToolAvailability::new(
            live_definitions
                .iter()
                .filter(|tool| callable_names.contains(&tool.name))
                .cloned()
                .collect(),
            callable_names,
        )
    } else {
        ToolAvailability::live_eager(live_definitions.to_vec(), callable_names)
    }
    .map_err(DbError::Serialization)?;
    store_live_definitions(tx, conversation_id, live.declarations()).await?;
    store_callable_names(tx, conversation_id, live.callable_names()).await?;
    if use_local_search {
        crate::tool_discovery::project_named_local_tx(tx, conversation_id, &live, visible_messages)
            .await
    } else {
        crate::tool_discovery::project_tx(tx, conversation_id, ToolDiscoveryMode::Eager, live, &[])
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_core::domain::db_schema::{MessageContent, UserContent};

    #[tokio::test]
    async fn named_coordinator_eager_requests_do_not_readvertise_retained_tools() {
        let db = Database::open_in_memory().await.unwrap();
        let product = db
            .provision_named_coordinator(
                "helper",
                "mock",
                phoenix_core::llm_language::LlmLanguage::default(),
                "mock",
            )
            .await
            .unwrap();
        let transcript = db
            .read_coordinator_product_snapshot_by_id(&product, None, 0)
            .await
            .unwrap()
            .aggregate
            .latest_transcript_row_id;
        let mut allowed = tool("mock__allowed", 1);
        allowed.defer_loading = true;
        let mut definitions = vec![allowed, tool("mock__revoked", 1)];
        for expected in [2, 1] {
            let callable = definitions.iter().map(|tool| tool.name.clone()).collect();
            let request = db
                .prepare_tool_availability(
                    &transcript,
                    "route",
                    None,
                    &definitions,
                    &callable,
                    &[],
                    &[],
                    ToolDiscoveryMode::Eager,
                )
                .await
                .unwrap();
            assert_eq!(request.declarations().len(), expected);
            assert!(request
                .anthropic_initial_declarations()
                .iter()
                .all(|tool| !tool.defer_loading));
            assert!(request.anthropic_changes().is_empty());
            assert_eq!(request.is_callable("mock__revoked"), expected == 2);
            assert_eq!(
                db.load_tool_admission_policy(&transcript)
                    .await
                    .unwrap()
                    .is_callable("mock__revoked"),
                expected == 2
            );
            definitions.truncate(1);
        }
    }

    struct NamedDiscovery {
        db: Database,
        transcript: String,
        visible: Vec<ToolPolicyMessage>,
    }

    impl NamedDiscovery {
        async fn new() -> Self {
            let db = Database::open_in_memory().await.unwrap();
            let product = db
                .provision_named_coordinator(
                    "helper",
                    "mock",
                    phoenix_core::llm_language::LlmLanguage::default(),
                    "mock",
                )
                .await
                .unwrap();
            let transcript = db
                .read_coordinator_product_snapshot_by_id(&product, None, 0)
                .await
                .unwrap()
                .aggregate
                .latest_transcript_row_id;
            let mut fixture = Self {
                db,
                transcript,
                visible: Vec::new(),
            };
            fixture.user_turn(1).await;
            fixture
        }

        async fn user_turn(&mut self, sequence: i64) {
            let id = format!("user-{sequence}");
            self.db
                .add_message_with_seq(
                    &id,
                    &self.transcript,
                    sequence,
                    &MessageContent::user("Continue"),
                    None,
                    None,
                )
                .await
                .unwrap();
            self.visible.push(ToolPolicyMessage {
                source_message_id: Some(id),
                role: phoenix_core::domain::llm_types::MessageRole::User,
            });
        }

        async fn prepare(&self, definitions: &[ToolDefinition]) -> ToolAvailability {
            let callable = definitions.iter().map(|tool| tool.name.clone()).collect();
            self.db
                .prepare_tool_availability(
                    &self.transcript,
                    "route",
                    None,
                    definitions,
                    &callable,
                    &self.visible,
                    &[],
                    ToolDiscoveryMode::Local,
                )
                .await
                .unwrap()
        }

        async fn search(
            &mut self,
            sequence: i64,
            query: &str,
            limit: usize,
        ) -> Vec<ToolDefinition> {
            use phoenix_core::domain::{
                db_schema::{FinalizedToolResult, InputOrigin, Message, MessageType, ToolResult},
                llm_types::{ContentBlock, MessageRole},
                tool_discovery::{search_tools, tool_search_result_text, ToolSearchQuery},
            };
            let input = serde_json::json!({"query": query, "limit": limit});
            let selected = search_tools(
                &self
                    .db
                    .load_tool_search_catalog(&self.transcript)
                    .await
                    .unwrap(),
                &ToolSearchQuery::parse_input(&input).unwrap(),
            );
            let call = format!("call-{sequence}");
            let assistant = Message {
                message_id: format!("owner-{sequence}"),
                conversation_id: self.transcript.clone(),
                sequence_id: sequence,
                message_type: MessageType::Agent,
                content: MessageContent::Agent(vec![ContentBlock::ToolUse {
                    id: call.clone(),
                    name: TOOL_SEARCH_NAME.into(),
                    input,
                }]),
                display_data: None,
                usage_data: None,
                origin: InputOrigin::SystemGenerated,
                created_at: phoenix_time::utc_now(),
            };
            let result = FinalizedToolResult::new(
                &assistant.message_id,
                &self.transcript,
                sequence + 1,
                assistant.created_at,
                &ToolResult::success(call, tool_search_result_text(&selected)),
            );
            self.db
                .persist_tool_round(&self.transcript, &assistant, std::slice::from_ref(&result))
                .await
                .unwrap();
            self.visible.extend([
                ToolPolicyMessage {
                    source_message_id: Some(assistant.message_id),
                    role: MessageRole::Assistant,
                },
                ToolPolicyMessage {
                    source_message_id: Some(result.row().message_id.clone()),
                    role: MessageRole::User,
                },
            ]);
            selected
        }
    }

    fn named_discovery_catalog() -> Vec<ToolDefinition> {
        let mut definitions = vec![
            tool("mock__extension", 1),
            phoenix_core::domain::tool_discovery::tool_search_definition(),
        ];
        definitions.extend((0..160).map(|index| {
            let mut tool = tool(&format!("mock__bucket{}__lookup{index:03}", index / 20), 1);
            tool.defer_loading = true;
            tool
        }));
        definitions
    }

    #[tokio::test]
    async fn named_local_search_reaches_the_full_catalog_without_admitting_a_stale_schema() {
        let mut fixture = NamedDiscovery::new().await;
        let mut definitions = named_discovery_catalog();
        let target = definitions.last().unwrap().clone();
        let fresh = fixture.prepare(&definitions).await;
        assert_eq!(fresh.discovery_mode(), ToolDiscoveryMode::Local);
        assert_eq!(fresh.declarations(), &definitions[..2]);
        assert!(!fresh.is_callable(&target.name));
        let catalog = fixture
            .db
            .load_tool_search_catalog(&fixture.transcript)
            .await
            .unwrap();
        assert_eq!(
            catalog.iter().filter(|tool| tool.defer_loading).count(),
            160
        );
        assert_eq!(
            fixture.search(2, &target.name, 1).await,
            std::slice::from_ref(&target)
        );
        let discovered = fixture.prepare(&definitions).await;
        assert_eq!(discovered.declarations().len(), 3);
        assert_eq!(
            discovered.declarations()[2].input_schema,
            target.input_schema
        );
        assert!(!discovered.declarations()[2].defer_loading);
        assert!(discovered.is_callable(&target.name));

        let updated_schema = tool(&target.name, 2).input_schema;
        definitions.last_mut().unwrap().input_schema = updated_schema.clone();
        let revised = fixture.prepare(&definitions).await;
        assert_eq!(revised.declarations(), &definitions[..2]);
        assert!(!fixture
            .db
            .load_tool_admission_policy(&fixture.transcript)
            .await
            .unwrap()
            .is_callable(&target.name));
        assert_eq!(
            fixture.search(4, &target.name, 1).await[0].input_schema,
            updated_schema
        );
        assert!(fixture
            .prepare(&definitions)
            .await
            .is_callable(&target.name));

        definitions.pop();
        let revoked = fixture.prepare(&definitions).await;
        assert_eq!(revoked.declarations(), &definitions[..2]);
        assert!(!fixture
            .db
            .load_tool_search_catalog(&fixture.transcript)
            .await
            .unwrap()
            .iter()
            .any(|definition| definition.name == target.name));
        assert!(!fixture
            .db
            .load_tool_admission_policy(&fixture.transcript)
            .await
            .unwrap()
            .is_callable(&target.name));
    }

    #[tokio::test]
    async fn named_local_search_keeps_recent_selections_and_resets_at_the_next_user_turn() {
        let mut fixture = NamedDiscovery::new().await;
        let definitions = named_discovery_catalog();
        fixture.prepare(&definitions).await;
        for bucket in 0..8 {
            assert_eq!(
                fixture
                    .search(2 + 2 * bucket, &format!("bucket{bucket}"), 20)
                    .await
                    .len(),
                20
            );
        }
        let request = fixture.prepare(&definitions).await;
        assert_eq!(request.declarations().len(), 22);
        assert!(!request.is_callable("mock__bucket0__lookup000"));
        assert!(request.is_callable("mock__bucket7__lookup159"));

        fixture.user_turn(18).await;
        let next = fixture.prepare(&definitions).await;
        assert_eq!(next.declarations(), &definitions[..2]);
        let new_target = "mock__bucket0__lookup000";
        assert_eq!(fixture.search(19, new_target, 1).await[0].name, new_target);
        let after_search = fixture.prepare(&definitions).await;
        assert_eq!(after_search.declarations().len(), 3);
        assert!(after_search.is_callable(new_target));
        assert!(!after_search.is_callable("mock__bucket7__lookup159"));
    }

    fn visible() -> Vec<ToolPolicyMessage> {
        use phoenix_core::domain::llm_types::MessageRole::{Assistant, User};
        [
            ("user-a", User),
            ("assistant-a", Assistant),
            ("user-b", User),
            ("assistant-b", Assistant),
            ("anchor", User),
            ("foreign", Assistant),
        ]
        .into_iter()
        .map(|(id, role)| ToolPolicyMessage {
            source_message_id: Some(id.into()),
            role,
        })
        .collect()
    }
    fn tool(name: &str, revision: i32) -> ToolDefinition {
        ToolDefinition {
            name: name.into(),
            description: format!("revision {revision}"),
            input_schema: serde_json::json!({"type":"object","revision":revision}),
            defer_loading: false,
        }
    }
    async fn database() -> Database {
        let db = Database::open_in_memory().await.unwrap();
        db.create_conversation("policy", "policy", "/tmp", true, None, None)
            .await
            .unwrap();
        for id in ["user-a", "user-b"] {
            db.add_message(
                id,
                "policy",
                &MessageContent::User(UserContent::new("continue")),
                None,
                None,
            )
            .await
            .unwrap();
        }
        db
    }
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn withdrawal_retry_schema_change_and_switch_preserve_definitions() {
        let db = database().await;
        let first = db
            .prepare_tool_availability(
                "policy",
                "anthropic",
                Some("user-a"),
                &[tool("bash", 1), tool("plan", 1)],
                &BTreeSet::from(["bash".into(), "plan".into()]),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert!(first.anthropic_changes().is_empty());
        let withdrawn = db
            .prepare_tool_availability(
                "policy",
                "anthropic",
                Some("user-b"),
                &[tool("bash", 1)],
                &BTreeSet::from(["bash".into()]),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(withdrawn.declarations().len(), 2);
        assert!(!withdrawn.is_callable("plan"));
        assert!(
            matches!(&withdrawn.anthropic_changes()[0].change,ToolChange::Removal { name } if name == "plan")
        );
        let retry = db
            .prepare_tool_availability(
                "policy",
                "anthropic",
                Some("user-b"),
                &[tool("bash", 1)],
                &BTreeSet::from(["bash".into()]),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(retry.anthropic_changes().len(), 1);
        let changed = db
            .prepare_tool_availability(
                "policy",
                "anthropic",
                Some("user-b"),
                &[tool("bash", 2)],
                &BTreeSet::from(["bash".into()]),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(changed.anthropic_changes().len(), 2);
        assert_eq!(
            changed.anthropic_initial_declarations()[0].description,
            "revision 1"
        );
        assert_eq!(changed.declarations()[0].description, "revision 2");
        sqlx::query("INSERT INTO active_responses_replay_sets (conversation_id,response_id,ordinal,model,owner_message_id,public_content,api_format) VALUES ('policy','response',0,'gpt','owner','[]','responses')").execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO active_responses_replay_items (conversation_id,response_id,ordinal,payload) VALUES ('policy','response',0,'{}')").execute(db.pool()).await.unwrap();
        db.update_conversation_model_and_effort(
            "policy",
            "gpt-5",
            None,
            phoenix_core::domain::llm_types::ServiceTier::Standard,
            "openai_responses",
        )
        .await
        .unwrap();
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM active_responses_replay_items WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(count, 0);
        let switched = db
            .prepare_tool_availability(
                "policy",
                "responses",
                Some("user-b"),
                &[tool("bash", 2)],
                &BTreeSet::from(["bash".into()]),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(
            switched.anthropic_initial_declarations()[0].description,
            "revision 2"
        );
        assert_eq!(switched.anthropic_changes().len(), 1);
        assert_eq!(switched.declarations().len(), 2);
    }
    #[tokio::test]
    async fn paused_tail_defers_events_until_legal_anchor() {
        let db = database().await;
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("user-a"),
            &[tool("a", 1)],
            &BTreeSet::from(["a".into()]),
            &visible(),
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        let paused = db
            .prepare_tool_availability(
                "policy",
                "a",
                None,
                &[tool("a", 2)],
                &BTreeSet::new(),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert!(paused.anthropic_changes().is_empty());
        assert!(!paused.is_callable("a"));
        assert_eq!(
            paused.anthropic_initial_declarations()[0].description,
            "revision 1"
        );
        let resumed = db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-b"),
                &[tool("a", 2)],
                &BTreeSet::new(),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(resumed.anthropic_changes().len(), 2);
        assert!(resumed
            .anthropic_changes()
            .iter()
            .all(|change| change.after_message_id == "user-b"));
    }
    #[tokio::test]
    async fn reopening_retains_prefix_and_change_positions() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("policy.db");
        let db = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        db.create_conversation("policy", "policy", "/tmp", true, None, None)
            .await
            .unwrap();
        db.add_message(
            "anchor",
            "policy",
            &MessageContent::User(UserContent::new("continue")),
            None,
            None,
        )
        .await
        .unwrap();
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("anchor"),
            &[tool("a", 1)],
            &BTreeSet::from(["a".into()]),
            &visible(),
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("anchor"),
            &[],
            &BTreeSet::new(),
            &visible(),
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        let identity: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        db.pool().close().await;
        let reopened = Database::open(path.to_str().unwrap()).await.unwrap();
        let policy = reopened
            .prepare_tool_availability(
                "policy",
                "a",
                Some("anchor"),
                &[],
                &BTreeSet::new(),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(
            policy.anthropic_initial_declarations()[0].description,
            "revision 1"
        );
        assert_eq!(policy.anthropic_changes().len(), 1);
        assert_eq!(policy.anthropic_changes()[0].after_message_id, "anchor");
        let resumed_identity: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='policy'",
        )
        .fetch_one(reopened.pool())
        .await
        .unwrap();
        assert_eq!(identity, resumed_identity);
        reopened.pool().close().await;
    }
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn history_window_change_retires_whole_native_context() {
        let db = database().await;
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("user-a"),
            &[tool("a", 1)],
            &BTreeSet::from(["a".into()]),
            &visible(),
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("user-a"),
            &[],
            &BTreeSet::new(),
            &visible(),
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO active_provider_replay_state (conversation_id,provider,model,response_id,payload) VALUES ('policy','anthropic','model','response','{}')").execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO active_responses_replay_sets (conversation_id,response_id,ordinal,model,owner_message_id,public_content,api_format) VALUES ('policy','response',0,'gpt','owner','[]','responses')").execute(db.pool()).await.unwrap();
        let old: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        let projected = vec![ToolPolicyMessage {
            source_message_id: Some("user-b".into()),
            role: phoenix_core::domain::llm_types::MessageRole::User,
        }];
        let compacted = db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-b"),
                &[],
                &BTreeSet::new(),
                &projected,
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(compacted.declarations().len(), 1);
        assert_eq!(compacted.anthropic_changes().len(), 1);
        assert_eq!(compacted.anthropic_changes()[0].after_message_id, "user-b");
        let fresh: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_ne!(old, fresh);
        let private_count: i64 = sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM active_provider_replay_state WHERE conversation_id='policy') + (SELECT COUNT(*) FROM active_responses_replay_sets WHERE conversation_id='policy')").fetch_one(db.pool()).await.unwrap();
        assert_eq!(private_count, 2);

        let retry = db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-b"),
                &[],
                &BTreeSet::new(),
                &projected,
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(retry.anthropic_changes().len(), 1);
        let same: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(fresh, same);
        db.prepare_tool_availability(
            "policy",
            "b",
            Some("user-b"),
            &[],
            &BTreeSet::new(),
            &projected,
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        let private_count: i64 = sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM active_provider_replay_state WHERE conversation_id='policy') + (SELECT COUNT(*) FROM active_responses_replay_sets WHERE conversation_id='policy')").fetch_one(db.pool()).await.unwrap();
        assert_eq!(private_count, 0);

        assert!(db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-a"),
                &[tool("a", 2)],
                &BTreeSet::new(),
                &projected,
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .is_err());
    }
    #[tokio::test]
    async fn first_context_preserves_existing_private_replay() {
        let db = database().await;
        sqlx::query("INSERT INTO active_provider_replay_state (conversation_id,provider,model,response_id,payload) VALUES ('policy','anthropic','model','response','{}')").execute(db.pool()).await.unwrap();
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("user-a"),
            &[tool("a", 1)],
            &BTreeSet::from(["a".into()]),
            &visible(),
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM active_provider_replay_state WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(count, 1);
    }
    #[tokio::test]
    async fn authentic_reconnection_rebaselines_schema_before_old_reference() {
        let db = database().await;
        let references = vec![("user-a".into(), "slack".into())];
        let refused = db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-b"),
                &[tool("bash", 1)],
                &BTreeSet::from(["bash".into()]),
                &visible(),
                &references,
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert!(!refused
            .declarations()
            .iter()
            .any(|tool| tool.name == "slack"));
        let old: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        let restored = db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-b"),
                &[tool("bash", 1), tool("slack", 1)],
                &BTreeSet::from(["bash".into(), "slack".into()]),
                &visible(),
                &references,
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert!(restored
            .anthropic_initial_declarations()
            .iter()
            .any(|tool| tool.name == "slack"));
        assert!(restored.anthropic_changes().is_empty());
        let fresh: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_ne!(old, fresh);
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("user-b"),
            &[tool("bash", 1), tool("slack", 1)],
            &BTreeSet::from(["bash".into(), "slack".into()]),
            &visible(),
            &references,
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        let retry: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(fresh, retry);
    }
    #[tokio::test]
    async fn earlier_native_addition_preserves_valid_reference_context() {
        let db = database().await;
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("user-a"),
            &[tool("bash", 1)],
            &BTreeSet::from(["bash".into()]),
            &visible(),
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("user-a"),
            &[tool("bash", 1), tool("slack", 1)],
            &BTreeSet::from(["bash".into(), "slack".into()]),
            &visible(),
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        let old: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        let refs = vec![("user-b".into(), "slack".into())];
        let valid = db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-b"),
                &[tool("bash", 1), tool("slack", 1)],
                &BTreeSet::from(["bash".into(), "slack".into()]),
                &visible(),
                &refs,
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert!(!valid
            .anthropic_initial_declarations()
            .iter()
            .any(|tool| tool.name == "slack"));
        assert_eq!(valid.anthropic_changes().len(), 1);
        let same: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(old, same);
    }
    #[test]
    fn source_less_user_neighbor_prevents_native_insertion() {
        use phoenix_core::domain::llm_types::MessageRole::{Assistant, User};
        let messages = vec![
            ToolPolicyMessage {
                source_message_id: Some("anchor".into()),
                role: User,
            },
            ToolPolicyMessage {
                source_message_id: None,
                role: User,
            },
            ToolPolicyMessage {
                source_message_id: None,
                role: Assistant,
            },
        ];
        assert!(!legal_anchor(&messages, "anchor"));
    }
    #[tokio::test]
    async fn revised_input_after_failed_attempt_rebaselines_illegal_anchor() {
        use phoenix_core::domain::llm_types::MessageRole::User;
        let db = database().await;
        let first = vec![ToolPolicyMessage {
            source_message_id: Some("user-a".into()),
            role: User,
        }];
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("user-a"),
            &[tool("a", 1)],
            &BTreeSet::from(["a".into()]),
            &first,
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        let failed = db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-a"),
                &[],
                &BTreeSet::new(),
                &first,
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(failed.anthropic_changes()[0].after_message_id, "user-a");
        sqlx::query("INSERT INTO active_provider_replay_state (conversation_id,provider,model,response_id,payload) VALUES ('policy','anthropic','model','response','{}')").execute(db.pool()).await.unwrap();
        let revised = vec![
            ToolPolicyMessage {
                source_message_id: Some("user-a".into()),
                role: User,
            },
            ToolPolicyMessage {
                source_message_id: Some("user-b".into()),
                role: User,
            },
        ];
        let resumed = db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-b"),
                &[],
                &BTreeSet::new(),
                &revised,
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_ne!(failed.continuation_id(), resumed.continuation_id());
        assert_eq!(resumed.anthropic_changes().len(), 1);
        assert_eq!(resumed.anthropic_changes()[0].after_message_id, "user-b");
        assert_eq!(resumed.declarations().len(), 1);
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM active_provider_replay_state WHERE conversation_id='policy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(count, 1);
        let retry = db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-b"),
                &[],
                &BTreeSet::new(),
                &revised,
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(resumed.continuation_id(), retry.continuation_id());
        assert_eq!(retry.anthropic_changes().len(), 1);
    }
    #[tokio::test]
    async fn invalid_anchor_rolls_back_catalog_and_policy() {
        let db = database().await;
        db.prepare_tool_availability(
            "policy",
            "a",
            Some("user-a"),
            &[tool("a", 1)],
            &BTreeSet::from(["a".into()]),
            &visible(),
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
        assert!(db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("foreign"),
                &[tool("a", 2)],
                &BTreeSet::new(),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .is_err());
        let retry = db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-a"),
                &[tool("a", 1)],
                &BTreeSet::from(["a".into()]),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert!(retry.anthropic_changes().is_empty());
        assert_eq!(retry.declarations()[0].description, "revision 1");
        assert!(db
            .prepare_tool_availability(
                "policy",
                "a",
                Some("user-a"),
                &[],
                &BTreeSet::from(["missing".into()]),
                &visible(),
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .is_err());
    }
}
