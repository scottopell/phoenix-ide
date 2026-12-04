//! Admission of work on a `ProductConversation`, and its continuation topology.

use phoenix_core::domain::close::{CloseMemberRole, ProductConversationId};
use sqlx::{Row, Sqlite, Transaction};

use crate::{parse_conversation_row, Conversation, Database, DbError, DbResult};

#[derive(Debug, Clone)]
pub struct CloseFoundationTopologyMember {
    pub conversation: Conversation,
    pub role: CloseMemberRole,
}

#[derive(Debug, Clone)]
pub struct CloseFoundationTopology {
    pub root: Conversation,
    pub latest: Conversation,
    pub members: Vec<CloseFoundationTopologyMember>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProductConversationAdmission {
    Accepted {
        product_conversation_id: ProductConversationId,
    },
    History(ProductConversationId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageTargetAdmission {
    Aggregate(ProductConversationAdmission),
    StandaloneAvailable,
    StandaloneArchived,
}

impl ProductConversationAdmission {
    #[must_use]
    pub fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }
}

impl CloseFoundationTopology {
    #[must_use]
    pub fn member_ids(&self) -> Vec<&str> {
        self.members
            .iter()
            .map(|member| member.conversation.id.as_str())
            .collect()
    }
}

pub(crate) async fn admit_product_conversation_operation_tx(
    tx: &mut Transaction<'_, Sqlite>,
    conversation_id: &str,
) -> DbResult<ProductConversationAdmission> {
    let product_conversation_id: String =
        sqlx::query_scalar("SELECT product_conversation_id FROM conversations WHERE id = ?1")
            .bind(conversation_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| DbError::ConversationNotFound(conversation_id.to_string()))?;
    let product_conversation_id = parse_product_conversation_id(
        product_conversation_id,
        "conversations.product_conversation_id",
    )?;
    let aggregate =
        sqlx::query("SELECT kind, ordinary_lifecycle FROM product_conversations WHERE id = ?1")
            .bind(product_conversation_id.as_str())
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| {
                DbError::Serialization(format!(
                    "missing product conversation {}",
                    product_conversation_id.as_str()
                ))
            })?;
    let kind: String = aggregate.try_get("kind")?;
    if kind == "coordinator" {
        return Ok(ProductConversationAdmission::Accepted {
            product_conversation_id,
        });
    }
    let lifecycle: String = aggregate.try_get("ordinary_lifecycle")?;
    if lifecycle == "history" {
        return Ok(ProductConversationAdmission::History(
            product_conversation_id,
        ));
    }
    Ok(ProductConversationAdmission::Accepted {
        product_conversation_id,
    })
}

pub(crate) async fn require_product_conversation_admission_tx(
    tx: &mut Transaction<'_, Sqlite>,
    conversation_id: &str,
) -> DbResult<ProductConversationId> {
    match admit_product_conversation_operation_tx(tx, conversation_id).await? {
        ProductConversationAdmission::Accepted {
            product_conversation_id,
        } => Ok(product_conversation_id),
        ProductConversationAdmission::History(product_conversation_id) => Err(
            DbError::ProductConversationUnavailable(product_conversation_id),
        ),
    }
}

fn parse_product_conversation_id(value: String, field: &str) -> DbResult<ProductConversationId> {
    ProductConversationId::parse(value)
        .map_err(|error| DbError::Serialization(format!("invalid {field}: {error}")))
}

fn parse_close_member_role(value: &str) -> DbResult<CloseMemberRole> {
    match value {
        "root" => Ok(CloseMemberRole::Root),
        "intermediate" => Ok(CloseMemberRole::Intermediate),
        "latest" => Ok(CloseMemberRole::Latest),
        "root_latest" => Ok(CloseMemberRole::RootLatest),
        other => Err(DbError::Serialization(format!(
            "unknown close member role {other}"
        ))),
    }
}

fn close_precondition(message: impl Into<String>) -> DbError {
    DbError::CloseFoundationPrecondition(message.into())
}

pub(crate) async fn read_topology_tx(
    tx: &mut Transaction<'_, Sqlite>,
    product_conversation_id: &ProductConversationId,
) -> DbResult<Option<CloseFoundationTopology>> {
    let rows = sqlx::query(
        "WITH RECURSIVE root AS (
             SELECT candidate.id
             FROM conversations candidate
             WHERE candidate.product_conversation_id = ?1
               AND candidate.parent_conversation_id IS NULL
               AND candidate.runtime_role = 'user'
               AND NOT EXISTS (
                   SELECT 1 FROM conversations predecessor
                   WHERE predecessor.continued_in_conv_id = candidate.id
               )
         ),
         forward(id, next_id, depth, path) AS (
             SELECT c.id, c.continued_in_conv_id, 0, json_array(c.id)
             FROM conversations c
             JOIN root r ON r.id = c.id
             UNION ALL
             SELECT c.id, c.continued_in_conv_id, forward.depth + 1,
                    json_insert(forward.path, '$[#]', c.id)
             FROM conversations c
             JOIN forward ON c.id = forward.next_id
             WHERE c.product_conversation_id = ?1
               AND c.parent_conversation_id IS NULL
               AND NOT EXISTS (
                   SELECT 1 FROM json_each(forward.path) visited WHERE visited.value = c.id
               )
         )
         SELECT c.id, c.product_conversation_id, c.slug, c.title,
                COALESCE(c.sub_agent_cwd_override, e.cwd, '') AS cwd,
                c.parent_conversation_id, c.user_initiated, c.state,
                c.state_updated_at, c.created_at, c.updated_at, c.archived,
                c.transcript_generation, c.model, c.effort,
                c.project_id, c.desired_base_branch,
                c.runtime_role, c.work_scope_id,
                c.cm_kind, e.branch_name AS env_branch_name,
                e.worktree_path AS env_worktree_path, e.base_branch AS env_base_branch,
                c.cm_task_id, c.cm_task_title, c.cm_next_taskmd_id_hint,
                c.seed_parent_id, c.seed_label, c.continued_in_conv_id,
                c.llm_language, c.spawned_from_conversation_id, c.access_plan,
                (SELECT COUNT(*) FROM messages m WHERE m.conversation_id = c.id) AS message_count,
                forward.depth AS close_depth,
                CASE
                    WHEN forward.depth = 0 AND forward.next_id IS NULL THEN 'root_latest'
                    WHEN forward.depth = 0 THEN 'root'
                    WHEN forward.next_id IS NULL THEN 'latest'
                    ELSE 'intermediate'
                END AS close_role
         FROM forward
         JOIN conversations c ON c.id = forward.id
         LEFT JOIN work_scope_environments e ON e.work_scope_id = c.work_scope_id
         ORDER BY forward.depth",
    )
    .bind(product_conversation_id.as_str())
    .fetch_all(&mut **tx)
    .await?;

    if rows.is_empty() {
        return Ok(None);
    }

    let mut members = Vec::with_capacity(rows.len());
    for row in rows {
        let role = parse_close_member_role(&row.try_get::<String, _>("close_role")?)?;
        let conversation = parse_conversation_row(row)?;
        members.push(CloseFoundationTopologyMember { conversation, role });
    }
    let root = members
        .first()
        .cloned()
        .ok_or_else(|| DbError::Serialization("topology missing root".to_string()))?;
    let latest = members
        .last()
        .cloned()
        .ok_or_else(|| DbError::Serialization("topology missing latest".to_string()))?;

    let topology = CloseFoundationTopology {
        root: root.conversation,
        latest: latest.conversation,
        members,
    };
    validate_topology_tx(tx, &topology, product_conversation_id).await?;
    Ok(Some(topology))
}

async fn validate_topology_tx(
    tx: &mut Transaction<'_, Sqlite>,
    topology: &CloseFoundationTopology,
    product_conversation_id: &ProductConversationId,
) -> DbResult<()> {
    if topology.members.is_empty() {
        return Err(close_precondition("topology is empty"));
    }
    if topology
        .members
        .iter()
        .any(|member| member.conversation.product_conversation_id != *product_conversation_id)
    {
        return Err(close_precondition(format!(
            "topology contains a conversation outside ProductConversation {product_conversation_id}"
        )));
    }

    let mut ids = std::collections::BTreeSet::new();
    for member in &topology.members {
        if !ids.insert(member.conversation.id.clone()) {
            return Err(close_precondition(format!(
                "topology contains duplicate member {}",
                member.conversation.id
            )));
        }
    }

    for (index, member) in topology.members.iter().enumerate() {
        let (predecessor_count, live_next): (i64, Option<String>) = sqlx::query_as(
            "SELECT
                 (SELECT COUNT(*) FROM conversations predecessor
                  WHERE predecessor.continued_in_conv_id = current.id) AS predecessor_count,
                 current.continued_in_conv_id AS live_next
             FROM conversations current
             WHERE current.id = ?1",
        )
        .bind(&member.conversation.id)
        .fetch_one(&mut **tx)
        .await?;
        if index == 0 {
            if predecessor_count != 0 {
                return Err(close_precondition(format!(
                    "topology root {} has {} predecessors",
                    member.conversation.id, predecessor_count
                )));
            }
        } else if predecessor_count != 1 {
            return Err(close_precondition(format!(
                "topology member {} has {} predecessors",
                member.conversation.id, predecessor_count
            )));
        }

        let expected_next = topology
            .members
            .get(index + 1)
            .map(|next| next.conversation.id.as_str());
        if live_next.as_deref() != expected_next {
            return Err(close_precondition(format!(
                "topology member {} next {:?} does not match expected {:?}",
                member.conversation.id, live_next, expected_next
            )));
        }
    }

    Ok(())
}

impl Database {
    /// # Errors
    /// Returns an error when the conversation is missing or the database operation fails.
    pub async fn product_conversation_admission(
        &self,
        conversation_id: &str,
    ) -> DbResult<ProductConversationAdmission> {
        let mut tx = self.pool.begin().await?;
        let admission = admit_product_conversation_operation_tx(&mut tx, conversation_id).await?;
        tx.commit().await?;
        Ok(admission)
    }

    /// # Errors
    /// Returns an error when the conversation is missing or the database operation fails.
    pub async fn message_target_admission(
        &self,
        conversation_id: &str,
    ) -> DbResult<MessageTargetAdmission> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT conversation.archived, product.kind
             FROM conversations conversation
             JOIN product_conversations product
               ON product.id = conversation.product_conversation_id
             WHERE conversation.id = ?1",
        )
        .bind(conversation_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| DbError::ConversationNotFound(conversation_id.to_string()))?;
        let admission = if row.try_get::<String, _>("kind")? == "ordinary" {
            MessageTargetAdmission::Aggregate(
                admit_product_conversation_operation_tx(&mut tx, conversation_id).await?,
            )
        } else if row.try_get::<bool, _>("archived")? {
            MessageTargetAdmission::StandaloneArchived
        } else {
            MessageTargetAdmission::StandaloneAvailable
        };
        tx.commit().await?;
        Ok(admission)
    }

    /// # Errors
    /// Returns an error when the conversation is missing or the database operation fails.
    pub async fn close_foundation_topology(
        &self,
        product_conversation_id: &ProductConversationId,
    ) -> DbResult<CloseFoundationTopology> {
        let mut tx = self.pool.begin().await?;
        let topology = read_topology_tx(&mut tx, product_conversation_id)
            .await?
            .ok_or_else(|| DbError::CloseFoundationNotFound(product_conversation_id.to_string()))?;
        tx.commit().await?;
        Ok(topology)
    }
}
