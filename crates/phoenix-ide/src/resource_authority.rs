use crate::db::{ConvMode, Conversation, Database, DbError};
use crate::work_scope::{
    EffectiveResourceAccess, EnvironmentContext, ResourceAuthority, ResourceScopeKey, RuntimeRole,
    WorkScopeLifecycle,
};

use phoenix_db::named_coordinators::CoordinatorIdentity;

pub(crate) async fn coordinator_identity_for_runtime(
    db: &Database,
    conversation: &Conversation,
) -> Result<Option<CoordinatorIdentity>, DbError> {
    if conversation.runtime_role == RuntimeRole::Coordinator {
        return db
            .coordinator_identity(&conversation.product_conversation_id)
            .await
            .map(Some);
    }
    Ok(None)
}

pub(crate) struct ResolvedResourceAuthority {
    pub(crate) scope: ResourceScopeKey,
    pub(crate) authority: ResourceAuthority,
    pub(crate) actor: EffectiveResourceAccess,
    runtime_role: RuntimeRole,
    lifecycle: Option<WorkScopeLifecycle>,
    environment: Option<EnvironmentContext>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskApprovalAuthority {
    ActiveWorkScope,
    NoWorkspace,
    SubAgent,
    Retired,
    Unattached,
}

impl ResolvedResourceAuthority {
    pub(crate) fn worktree_path(&self) -> Option<&str> {
        match &self.environment {
            Some(EnvironmentContext::AllocatedWorktree { worktree_path, .. }) => {
                Some(worktree_path)
            }
            Some(
                EnvironmentContext::None
                | EnvironmentContext::UnownedCwd { .. }
                | EnvironmentContext::CoordinatorHome { .. }
                | EnvironmentContext::ProjectComposition { .. },
            )
            | None => None,
        }
    }

    pub(crate) fn task_approval_authority(&self) -> TaskApprovalAuthority {
        if self.runtime_role == RuntimeRole::SubAgent {
            return TaskApprovalAuthority::SubAgent;
        }
        match (&self.scope, self.lifecycle, &self.environment) {
            (
                ResourceScopeKey::Work(_),
                Some(WorkScopeLifecycle::Active),
                Some(
                    EnvironmentContext::AllocatedWorktree { .. }
                    | EnvironmentContext::ProjectComposition { .. }
                    | EnvironmentContext::UnownedCwd { .. },
                ),
            ) => TaskApprovalAuthority::ActiveWorkScope,
            (ResourceScopeKey::Work(_), Some(WorkScopeLifecycle::Retired), _) => {
                TaskApprovalAuthority::Retired
            }
            (ResourceScopeKey::Work(_), _, _) => TaskApprovalAuthority::NoWorkspace,
            (
                ResourceScopeKey::Unattached(_)
                | ResourceScopeKey::Coordinator
                | ResourceScopeKey::GlobalTerminal,
                _,
                _,
            ) => TaskApprovalAuthority::Unattached,
        }
    }
}

pub(crate) async fn resolve_resource_authority(
    db: &Database,
    conversation: &Conversation,
) -> Result<ResolvedResourceAuthority, DbError> {
    if matches!(
        coordinator_identity_for_runtime(db, conversation).await?,
        Some(CoordinatorIdentity::Named { .. }),
    ) {
        return Err(DbError::CoordinatorWorkScope(
            "Named Coordinators have no resource authority".into(),
        ));
    }
    let (scope, authority, lifecycle, environment) =
        if let Some(work_scope_id) = &conversation.attached_work_scope_id {
            let (authority, lifecycle, environment) = db
                .get_conversation_work_scope_context(&conversation.id)
                .await?;
            let authority = if conversation.runtime_role == RuntimeRole::SubAgent
                && matches!(conversation.conv_mode, ConvMode::Explore { .. })
            {
                ResourceAuthority::Restricted
            } else {
                authority.into()
            };
            (
                ResourceScopeKey::Work(work_scope_id.clone()),
                authority,
                Some(lifecycle),
                Some(environment),
            )
        } else {
            let authority = match conversation.conv_mode {
                ConvMode::Explore { .. } | ConvMode::DetachedProductCreation { .. } => {
                    ResourceAuthority::Restricted
                }
                ConvMode::AttachedWorkChild
                | ConvMode::Direct
                | ConvMode::Work { .. }
                | ConvMode::Branch { .. }
                | ConvMode::DetachedApprovedTask { .. } => ResourceAuthority::Work,
            };
            (
                ResourceScopeKey::Unattached(conversation.id.clone()),
                authority,
                None,
                None,
            )
        };
    let actor = if authority == ResourceAuthority::Restricted
        && conversation.runtime_role == RuntimeRole::User
    {
        EffectiveResourceAccess::shared_restricted(conversation.id.clone())
    } else {
        EffectiveResourceAccess::new(conversation.id.clone(), authority)
    };
    Ok(ResolvedResourceAuthority {
        scope,
        authority,
        actor,
        runtime_role: conversation.runtime_role,
        lifecycle,
        environment,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::{ConvMode, Database};
    use phoenix_core::task_handoff::TaskApprovalHandoffData;
    use phoenix_core::work_scope::WorkScopeId;

    pub(crate) fn approval() -> TaskApprovalHandoffData {
        TaskApprovalHandoffData {
            task_id: "12345".to_string(),
            task_title: "Approved objective".to_string(),
            title: "Approved objective".to_string(),
            priority: crate::task_source::Priority::P1,
            plan: "Execute it".to_string(),
            task_file: "tasks/12345-p1-in-progress--approved-objective.md".to_string(),
            artifact_body: "# Approved objective".to_string(),
        }
    }

    #[test]
    fn task_approval_requires_active_allocated_worktree() {
        let scope = ResourceScopeKey::Work(WorkScopeId::new());
        let actor = EffectiveResourceAccess::new("approval", ResourceAuthority::Restricted);
        let resolved = |lifecycle, environment| ResolvedResourceAuthority {
            scope: scope.clone(),
            authority: ResourceAuthority::Restricted,
            actor: actor.clone(),
            runtime_role: RuntimeRole::User,
            lifecycle: Some(lifecycle),
            environment: Some(environment),
        };
        assert_eq!(
            resolved(
                WorkScopeLifecycle::Active,
                EnvironmentContext::AllocatedWorktree {
                    cwd: "/tmp/worktree".into(),
                    worktree_path: "/tmp/worktree".into(),
                    branch_name: Some("task-1".into()),
                    base_branch: Some("main".into()),
                },
            )
            .task_approval_authority(),
            TaskApprovalAuthority::ActiveWorkScope
        );
        assert_eq!(
            resolved(
                WorkScopeLifecycle::Active,
                EnvironmentContext::ProjectComposition {
                    cwd: "/tmp/project".into(),
                },
            )
            .task_approval_authority(),
            TaskApprovalAuthority::ActiveWorkScope
        );
        assert_eq!(
            resolved(
                WorkScopeLifecycle::Active,
                EnvironmentContext::UnownedCwd { cwd: "/tmp".into() },
            )
            .task_approval_authority(),
            TaskApprovalAuthority::ActiveWorkScope
        );
        assert_eq!(
            resolved(WorkScopeLifecycle::Active, EnvironmentContext::None)
                .task_approval_authority(),
            TaskApprovalAuthority::NoWorkspace
        );
        assert_eq!(
            resolved(WorkScopeLifecycle::Retired, EnvironmentContext::None)
                .task_approval_authority(),
            TaskApprovalAuthority::Retired
        );
    }

    #[tokio::test]
    async fn direct_continuation_preserves_work_resource_authority_and_environment() {
        use crate::db::ContinueOutcome;
        use phoenix_core::domain::sm_state::ConvState;

        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let root = db
            .create_conversation_with_project(
                "direct-resource-owner",
                "direct-resource-owner",
                cwd,
                true,
                None,
                None,
                None,
                &ConvMode::Direct,
                None,
                None,
                None,
                phoenix_core::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .unwrap();
        let scope = root.attached_work_scope_id.clone().unwrap();
        let original = resolve_resource_authority(&db, &root).await.unwrap();
        assert_eq!(original.scope, ResourceScopeKey::Work(scope));
        assert_eq!(original.authority, ResourceAuthority::Work);
        assert_eq!(original.lifecycle, Some(WorkScopeLifecycle::Active));
        assert_eq!(
            original.environment,
            Some(EnvironmentContext::UnownedCwd { cwd: cwd.into() })
        );
        assert_eq!(original.actor.conversation_id(), root.id);

        db.update_conversation_state(
            &root.id,
            &ConvState::ContextExhausted {
                summary: "Keep the original Direct resources".into(),
            },
        )
        .await
        .unwrap();
        let ContinueOutcome::Created(successor) = db.continue_conversation(&root.id).await.unwrap()
        else {
            panic!("expected a new Direct continuation");
        };
        db.update_conversation_state(
            &root.id,
            &ConvState::HandedOff {
                successor_conv_id: successor.id.clone(),
            },
        )
        .await
        .unwrap();
        let persisted = db.get_conversation(&successor.id).await.unwrap();
        let continued = resolve_resource_authority(&db, &persisted).await.unwrap();
        assert_eq!(
            persisted.product_conversation_id,
            root.product_conversation_id
        );
        assert_eq!(
            persisted.attached_work_scope_id,
            root.attached_work_scope_id
        );
        assert_eq!(continued.scope, original.scope);
        assert_eq!(continued.authority, original.authority);
        assert_eq!(continued.lifecycle, original.lifecycle);
        assert_eq!(continued.environment, original.environment);
        assert_eq!(continued.runtime_role, original.runtime_role);
        assert_ne!(
            continued.actor.conversation_id(),
            original.actor.conversation_id()
        );
        assert_eq!(continued.actor.conversation_id(), persisted.id);
        assert_eq!(continued.actor.authority(), original.actor.authority());
        assert!(continued.actor.can_control(&root.id, original.authority));
    }

    #[tokio::test]
    async fn unattached_subagent_authority_is_resolved_at_the_shared_boundary() {
        let db = Database::open_in_memory().await.unwrap();
        let parent = db
            .get_or_create_coordinator(
                Some("gpt-5.4"),
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .unwrap();
        let child = db
            .create_subagent_conversation(
                "unattached-authority",
                "unattached-authority",
                "/tmp",
                &parent.id,
                "gpt-5.4",
                &ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                phoenix_core::llm_language::LlmLanguage::default(),
                None,
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .unwrap();

        let resolved = resolve_resource_authority(&db, &child).await.unwrap();
        assert_eq!(
            resolved.scope,
            ResourceScopeKey::Unattached(child.id.clone())
        );
        assert_eq!(resolved.authority, ResourceAuthority::Restricted);
    }

    #[tokio::test]
    async fn attached_explore_subagent_stays_restricted_on_work_scope() {
        let db = Database::open_in_memory().await.unwrap();
        let parent_id = uuid::Uuid::new_v4().to_string();
        db.create_conversation(&parent_id, "parent", "/tmp", true, None, None)
            .await
            .unwrap();
        db.persist_approved_task_authority(&parent_id, &approval())
            .await
            .unwrap();
        let parent = db.get_conversation(&parent_id).await.unwrap();
        let scope = parent.attached_work_scope_id.clone().unwrap();
        let child = db
            .create_subagent_conversation(
                "attached-explore-child",
                "attached-explore-child",
                "/tmp",
                &parent_id,
                "gpt-5.4",
                &ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                phoenix_core::llm_language::LlmLanguage::default(),
                Some(&scope),
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .unwrap();

        let resolved = resolve_resource_authority(&db, &child).await.unwrap();
        assert_eq!(resolved.scope, ResourceScopeKey::Work(scope));
        assert_eq!(resolved.authority, ResourceAuthority::Restricted);
    }

    #[tokio::test]
    async fn persisted_scope_authority_promotes_explore_without_changing_mode() {
        let db = Database::open_in_memory().await.unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        db.create_conversation(
            &id,
            "approved-explore",
            "/tmp/approved-explore",
            true,
            None,
            None,
        )
        .await
        .unwrap();
        let before = db.get_conversation(id.as_str()).await.unwrap();
        let restricted = resolve_resource_authority(&db, &before).await.unwrap();
        assert_eq!(restricted.authority, ResourceAuthority::Restricted);

        db.persist_approved_task_authority(id.as_str(), &approval())
            .await
            .unwrap();
        let after = db.get_conversation(id.as_str()).await.unwrap();
        assert!(matches!(after.conv_mode, ConvMode::Explore { .. }));
        let promoted = resolve_resource_authority(&db, &after).await.unwrap();
        assert_eq!(promoted.authority, ResourceAuthority::Work);
    }
}
