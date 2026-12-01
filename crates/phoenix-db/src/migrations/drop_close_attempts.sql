-- A pending event keeps its payload and stays deliverable; only its reference to the dropped failure row goes.

DROP TRIGGER close_retry_failure_event_requires_complete_pending_plan;
DROP TRIGGER conversation_goal_control_binding_admission;
DROP TRIGGER conversation_goal_control_request_source;
DROP TRIGGER conversations_reject_close_product_membership_change;
DROP TRIGGER conversations_reject_continuation_insert_during_close;
DROP TRIGGER conversations_reject_member_archival_while_close_is_cancellable;
DROP TRIGGER conversations_reject_owner_reactivation_during_close;
DROP TRIGGER conversations_reject_sealed_participant_delete;
DROP TRIGGER conversations_reject_work_scope_update_after_close_settlement;
DROP TRIGGER federation_accept_steering;
DROP TRIGGER federation_accept_turn;
DROP TRIGGER sub_agent_batches_validate_insert;
DROP TRIGGER watch_event_accept_steering;
DROP TRIGGER watch_event_accept_turn;
DROP TRIGGER watch_event_mandatory_source;
DROP TRIGGER work_scopes_reject_environment_change_during_close;

ALTER TABLE coordinator_watch_events DROP COLUMN pending_failure_occurrence_id;

DROP TRIGGER close_attempt_direct_turn_settlement_capture_requires_settlement_phase;
DROP TRIGGER close_attempt_direct_turn_settlement_target_requires_sealed_participant;
DROP TRIGGER close_attempt_direct_turn_settlements_immutable_identity;
DROP TRIGGER close_attempt_direct_turn_settlements_settle_once;
DROP TRIGGER close_attempt_members_preserve_target_scope_on_delete;
DROP TRIGGER close_attempt_members_preserve_target_scope_on_update;
DROP TRIGGER close_attempt_members_reject_delete_after_topology_seal;
DROP TRIGGER close_attempt_members_reject_insert_after_topology_seal;
DROP TRIGGER close_attempt_members_reject_invalid_timestamp;
DROP TRIGGER close_attempt_members_snapshot_is_immutable;
DROP TRIGGER close_attempt_participants_require_same_product_on_insert;
DROP TRIGGER close_attempt_scopes_preserve_captured_target_on_delete;
DROP TRIGGER close_attempt_scopes_reject_insert_after_topology_seal;
DROP TRIGGER close_attempt_scopes_reject_invalid_timestamp;
DROP TRIGGER close_attempt_scopes_reject_nul_git_path;
DROP TRIGGER close_attempt_scopes_require_captured_member_scope;
DROP TRIGGER close_attempt_scopes_require_exact_environment_snapshot;
DROP TRIGGER close_attempt_scopes_snapshot_is_immutable;
DROP TRIGGER close_cleanup_failure_completion_requires_disposition;
DROP TRIGGER close_cleanup_failure_resources_are_immutable;
DROP TRIGGER close_cleanup_failure_resources_reject_standalone_delete;
DROP TRIGGER close_cleanup_failure_resources_require_authority;
DROP TRIGGER close_cleanup_failures_are_immutable;
DROP TRIGGER close_cleanup_failures_reject_standalone_delete;
DROP TRIGGER close_cleanup_failures_reject_successful_process;
DROP TRIGGER close_cleanup_failures_require_initial_authority;
DROP TRIGGER close_cleanup_failures_stop_run;
DROP TRIGGER close_completion_retry_allowances_immutable_identity;
DROP TRIGGER close_completion_retry_allowances_monotonic_state;
DROP TRIGGER close_completion_retry_allowances_no_direct_delete;
DROP TRIGGER close_completion_retry_allowances_no_replacement;
DROP TRIGGER close_expected_retirement_resources_are_immutable;
DROP TRIGGER close_expected_retirement_resources_preserve_dispatched_delete;
DROP TRIGGER close_expected_retirement_resources_preserve_dispatched_update;
DROP TRIGGER close_expected_retirement_resources_reject_nul_git_path;
DROP TRIGGER close_expected_retirement_resources_reject_standalone_delete;
DROP TRIGGER close_expected_retirement_resources_require_open_inventory;
DROP TRIGGER close_obligations_cancelled_completion_clears_snapshot;
DROP TRIGGER close_obligations_chronology_must_be_database_allocated;
DROP TRIGGER close_obligations_chronology_ordinal_is_immutable;
DROP TRIGGER close_obligations_cleanup_native_completion_retry_owners;
DROP TRIGGER close_obligations_complete_running_run;
DROP TRIGGER close_obligations_completed_outcome_is_immutable;
DROP TRIGGER close_obligations_create_completion_retry_allowance;
DROP TRIGGER close_obligations_create_initial_run;
DROP TRIGGER close_obligations_created_at_is_immutable;
DROP TRIGGER close_obligations_invalidate_inspection_on_reentry;
DROP TRIGGER close_obligations_native_managed_monotonic;
DROP TRIGGER close_obligations_preserve_dependent_absence_on_delete;
DROP TRIGGER close_obligations_preserve_dependent_absence_on_snapshot_update;
DROP TRIGGER close_obligations_reject_active_standalone_delete;
DROP TRIGGER close_obligations_reject_inspection_pair_mismatch_on_update;
DROP TRIGGER close_obligations_reject_invalid_timestamps_on_insert;
DROP TRIGGER close_obligations_reject_invalid_timestamps_on_update;
DROP TRIGGER close_obligations_reject_missing_inspection_on_update;
DROP TRIGGER close_obligations_reject_replacement;
DROP TRIGGER close_obligations_require_admission_phase_on_insert;
DROP TRIGGER close_obligations_require_archived_members_for_completion;
DROP TRIGGER close_obligations_require_archived_run_proof;
DROP TRIGGER close_obligations_require_closed_timestamps;
DROP TRIGGER close_obligations_require_complete_inspection_scope_coverage;
DROP TRIGGER close_obligations_require_complete_retirement_proof;
DROP TRIGGER close_obligations_require_loss_consistent_branch_from_inspection;
DROP TRIGGER close_obligations_require_member_cleanup_before_delete;
DROP TRIGGER close_obligations_require_open_members_for_cancelled_completion;
DROP TRIGGER close_obligations_require_product_membership_on_insert;
DROP TRIGGER close_obligations_require_residual_before_needs_repair;
DROP TRIGGER close_obligations_require_topology_seal_before_phase_transition;
DROP TRIGGER close_obligations_root_is_immutable;
DROP TRIGGER close_obligations_snapshot_matches_inspection_aggregate;
DROP TRIGGER close_obligations_topology_seal_is_monotonic;
DROP TRIGGER close_obligations_touch_updated_at;
DROP TRIGGER close_obligations_transition_graph;
DROP TRIGGER close_obligations_validate_topology_before_seal;
DROP TRIGGER close_original_retirement_anchors_immutable;
DROP TRIGGER close_original_retirement_anchors_no_direct_delete;
DROP TRIGGER close_original_retirement_anchors_no_exclusion;
DROP TRIGGER close_original_retirement_anchors_no_replacement;
DROP TRIGGER close_original_retirement_anchors_require_complete_inventory;
DROP TRIGGER close_process_step_successes_immutable;
DROP TRIGGER close_process_step_successes_reject_standalone_delete;
DROP TRIGGER close_process_step_successes_require_running_run;
DROP TRIGGER close_retirement_anchor_exclusions_immutable;
DROP TRIGGER close_retirement_anchor_exclusions_no_anchor;
DROP TRIGGER close_retirement_anchor_exclusions_no_direct_delete;
DROP TRIGGER close_retirement_anchor_exclusions_no_duplicate;
DROP TRIGGER close_retirement_inspections_reject_invalid_timestamp;
DROP TRIGGER close_retirement_inspections_reject_sealed_delete;
DROP TRIGGER close_retirement_inspections_require_targeted_allocated_scope;
DROP TRIGGER close_retirement_inspections_snapshot_is_immutable;
DROP TRIGGER close_retirement_inventories_are_immutable;
DROP TRIGGER close_retirement_inventories_reject_distinct_owner_before_seal;
DROP TRIGGER close_retirement_inventories_reject_initial_seal;
DROP TRIGGER close_retirement_inventories_reject_invalid_timestamp;
DROP TRIGGER close_retirement_inventories_reject_standalone_delete;
DROP TRIGGER close_retirement_inventories_require_allocated_worktree_before_seal;
DROP TRIGGER close_retirement_inventories_require_exact_snapshot;
DROP TRIGGER close_retirement_losses_reject_nul_git_path;
DROP TRIGGER close_retirement_losses_reject_nul_git_path_on_update;
DROP TRIGGER close_retirement_losses_require_open_inspection_on_delete;
DROP TRIGGER close_retirement_losses_require_open_inspection_on_insert;
DROP TRIGGER close_retirement_losses_require_open_inspection_on_update;
DROP TRIGGER close_retirement_resource_dispatches_require_authority;
DROP TRIGGER close_retirement_resource_dispatches_require_full_membership;
DROP TRIGGER close_retirement_resource_dispatches_updates_require_full_membership;
DROP TRIGGER close_retirement_resource_history_reject_delete;
DROP TRIGGER close_retirement_resource_history_reject_invalid_timestamp;
DROP TRIGGER close_retirement_resource_history_reject_update;
DROP TRIGGER close_retirement_resources_allow_only_residual_resolution;
DROP TRIGGER close_retirement_resources_created_at_is_immutable;
DROP TRIGGER close_retirement_resources_identity_is_immutable;
DROP TRIGGER close_retirement_resources_outcome_is_monotonic;
DROP TRIGGER close_retirement_resources_preserve_dependent_absence_on_delete;
DROP TRIGGER close_retirement_resources_preserve_dependent_absence_on_update;
DROP TRIGGER close_retirement_resources_reject_invalid_timestamps;
DROP TRIGGER close_retirement_resources_reject_invalid_updated_at;
DROP TRIGGER close_retirement_resources_reject_nul_git_path;
DROP TRIGGER close_retirement_resources_reject_standalone_delete;
DROP TRIGGER close_retirement_resources_require_absence_proof_on_insert;
DROP TRIGGER close_retirement_resources_require_absence_proof_on_update;
DROP TRIGGER close_retirement_resources_require_authority_on_insert;
DROP TRIGGER close_retirement_resources_require_authority_on_update;
DROP TRIGGER close_retirement_resources_require_sealed_inventory_on_insert;
DROP TRIGGER close_retry_failure_child_requires_pending_effect;
DROP TRIGGER close_run_retry_effects_immutable;
DROP TRIGGER close_run_retry_effects_reject_standalone_delete;
DROP TRIGGER close_run_retry_effects_require_remaining_authority;
DROP TRIGGER close_run_retry_successes_immutable;
DROP TRIGGER close_run_retry_successes_reject_standalone_delete;
DROP TRIGGER close_run_retry_successes_require_running_plan;
DROP TRIGGER close_runs_reject_standalone_delete;
DROP TRIGGER close_runs_require_next_ordinal;
DROP TRIGGER close_runs_terminal_and_identity_immutable;
DROP TRIGGER close_worktree_absence_requires_cleanup_plan_on_insert;
DROP TRIGGER close_worktree_absence_requires_cleanup_plan_on_update;
DROP TRIGGER close_worktree_cleanup_plan_require_retry_authority;
DROP TRIGGER close_worktree_final_tombstone_is_complete_on_insert;
DROP TRIGGER close_worktree_final_tombstone_is_complete_on_update;
DROP TRIGGER close_worktree_tombstone_require_retry_authority;
DROP TRIGGER close_writer_observations_no_delete;
DROP TRIGGER close_writer_observations_no_replace;
DROP TRIGGER close_writer_observations_no_update;
DROP TRIGGER close_writer_observations_require_active_authority;
DROP TRIGGER native_close_captured_loss_retry_inspection_requires_fresh_scope;
DROP TRIGGER native_close_captured_loss_retry_inspections_immutable;
DROP TRIGGER native_close_captured_loss_retry_inspections_retained;
DROP TRIGGER native_close_captured_loss_retry_origin_requires_exact_stop;
DROP TRIGGER native_close_captured_loss_retry_plans_immutable;
DROP TRIGGER native_close_captured_loss_retry_plans_retained;
DROP TRIGGER native_close_captured_loss_retry_resource_requires_finite_identity;
DROP TRIGGER native_close_captured_loss_retry_resources_immutable;
DROP TRIGGER native_close_captured_loss_retry_resources_retained;
DROP TRIGGER native_close_completion_retry_admission_requires_proof;
DROP TRIGGER native_close_completion_retry_admissions_immutable;
DROP TRIGGER native_close_completion_retry_admissions_no_delete;
DROP TRIGGER native_close_completion_retry_consume_allowance;
DROP TRIGGER native_close_completion_retry_failure_requires_binding;
DROP TRIGGER native_close_completion_retry_failure_requires_disposition;
DROP TRIGGER native_close_completion_retry_no_explicit_plan;
DROP TRIGGER native_close_completion_retry_no_failure_children;
DROP TRIGGER native_close_completion_retry_no_process_successes;
DROP TRIGGER native_close_completion_retry_no_resource_effects;
DROP TRIGGER native_close_completion_retry_no_resource_successes;
DROP TRIGGER native_close_completion_retry_no_successor_receipt;
DROP TRIGGER native_close_completion_retry_origins_immutable;
DROP TRIGGER native_close_completion_retry_origins_no_delete;
DROP TRIGGER native_close_completion_retry_origins_require_fresh_receipt;
DROP TRIGGER native_close_completion_retry_receipt_requires_exact_origin;
DROP TRIGGER native_close_completion_retry_runs_require_binding;
DROP TRIGGER native_close_completion_retry_source_revocations_immutable;
DROP TRIGGER native_close_completion_retry_source_revocations_no_delete;
DROP TRIGGER native_close_completion_retry_source_revocations_no_replacement;
DROP TRIGGER native_close_initial_receipts_immutable;
DROP TRIGGER native_close_initial_receipts_no_direct_delete;
DROP TRIGGER native_close_initial_receipts_no_replacement;
DROP TRIGGER native_close_initial_receipts_require_native_parent;
DROP TRIGGER native_close_initial_result_acknowledgements_exact_initial;
DROP TRIGGER native_close_initial_result_acknowledgements_no_direct_delete;
DROP TRIGGER native_close_initial_result_acknowledgements_no_replacement;
DROP TRIGGER native_close_initial_result_acknowledgements_no_update;
DROP TRIGGER native_close_retry_effects_no_direct_delete;
DROP TRIGGER native_close_retry_failure_child_requires_exact_pending_tail;
DROP TRIGGER native_close_retry_failure_parent_requires_exact_plan;
DROP TRIGGER native_close_retry_plans_immutable;
DROP TRIGGER native_close_retry_plans_no_direct_delete;
DROP TRIGGER native_close_retry_plans_require_original;
DROP TRIGGER native_close_retry_receipts_require_plan;
DROP TRIGGER native_close_source_fence_children_require_pending_plan;
DROP TRIGGER native_close_source_fence_requires_exact_plan;

DROP VIEW native_close_completion_retry_finalizable;
DROP VIEW native_close_completion_retry_initial_failures;
DROP VIEW native_close_completion_retry_successors;
DROP VIEW native_close_initial_complete_retirement_proofs;
DROP VIEW native_close_retry_resource_authorities;
DROP VIEW native_close_retry_scope_authorities;
DROP VIEW native_close_retry_snapshot_authorities;

DROP TABLE close_attempt_direct_turn_settlements;
DROP TABLE close_attempt_members;
DROP TABLE close_attempt_participants;
DROP TABLE close_cleanup_failure_resources;
DROP TABLE close_completion_retry_allowances;
DROP TABLE close_original_retirement_anchors;
DROP TABLE close_process_step_successes;
DROP TABLE close_retirement_anchor_exclusions;
DROP TABLE close_retirement_losses;
DROP TABLE close_retirement_resource_history;
DROP TABLE close_retirement_resources;
DROP TABLE close_run_retry_successes;
DROP TABLE close_worktree_cleanup_plans;
DROP TABLE close_writer_observations;
DROP TABLE native_close_captured_loss_retry_inspections;
DROP TABLE native_close_captured_loss_retry_resources;
DROP TABLE native_close_completion_retry_admissions;
DROP TABLE native_close_completion_retry_source_revocations;
DROP TABLE native_close_initial_result_acknowledgements;
DROP TABLE close_attempt_direct_turn_settlement_captures;
DROP TABLE close_cleanup_failures;
DROP TABLE close_expected_retirement_resources;
DROP TABLE close_retirement_inspections;
DROP TABLE close_retirement_resource_dispatches;
DROP TABLE close_run_retry_effects;
DROP TABLE native_close_captured_loss_retry_plans;
DROP TABLE native_close_completion_retry_origins;
DROP TABLE close_retirement_inventories;
DROP TABLE native_close_retry_plans;
DROP TABLE close_attempt_scopes;
DROP TABLE native_close_initial_receipts;
DROP TABLE close_runs;
DROP TABLE close_obligations;

CREATE TRIGGER conversation_goal_control_binding_admission
BEFORE INSERT ON conversation_goal_control_bindings
WHEN NOT EXISTS (
    SELECT 1 FROM conversation_goal_controls ctl
    JOIN product_conversations p ON p.id = ctl.owner_id AND p.kind = 'ordinary' AND p.ordinary_lifecycle = 'open'
    JOIN durable_turns t ON t.turn_id = NEW.turn_id AND t.workflow_id = NEW.workflow_id
    JOIN conversations c ON c.id = t.conversation_id
    WHERE ctl.owner_id = NEW.owner_id AND c.product_conversation_id = NEW.owner_id
      AND ctl.control_version = NEW.control_version AND ctl.stopped = 0
      AND ctl.principal_id = NEW.principal_id AND ctl.request_id = NEW.request_id
      AND t.disposition = 'Runtime' AND t.terminal_kind IS NULL
      AND t.owns_conversation = 1 AND t.materialized = 0)
BEGIN SELECT RAISE(ABORT, 'control binding must match open admission'); END;

CREATE TRIGGER conversation_goal_control_request_source
BEFORE INSERT ON conversation_goal_control_requests
WHEN NOT EXISTS (SELECT 1 FROM product_conversations p WHERE p.id = NEW.owner_id
    AND p.kind = 'ordinary' AND p.ordinary_lifecycle = 'open')
 OR NEW.result_control_version <> COALESCE((SELECT control_version FROM conversation_goal_controls WHERE owner_id = NEW.owner_id), 0)
    + CASE NEW.outcome WHEN 'accepted' THEN 1 ELSE 0 END
 OR (NEW.outcome = 'rejected' AND NEW.result_stopped IS NOT
        (SELECT stopped FROM conversation_goal_controls WHERE owner_id = NEW.owner_id))
BEGIN SELECT RAISE(ABORT, 'control receipt must match ordinary owner state'); END;

CREATE TRIGGER federation_accept_steering
AFTER INSERT ON steering_messages
WHEN NEW.origin_subscription_event_id GLOB 'federation:*'
BEGIN
    SELECT CASE WHEN EXISTS (
        SELECT 1
        FROM federation_remote_admissions a
        JOIN federation_remote_subscriptions s
          ON s.destination_instance_id = a.destination_instance_id
         AND s.subscription_id = a.subscription_id
        WHERE a.admission_id = NEW.origin_subscription_event_id
          AND NOT (
              (a.kind = 'fact' AND s.state IN ('active','failed_gap'))
              OR (a.kind = 'gap' AND s.state = 'failed_gap')
          )
    ) THEN RAISE(ABORT, 'federation subscription locally stopped') END;

    UPDATE federation_remote_admissions SET accepted_transcript_id = NEW.conversation_id
    WHERE admission_id = NEW.origin_subscription_event_id
      AND accepted_transcript_id IS NULL AND suppression_reason IS NULL
      AND ((kind = 'fact' AND authorization_id IS NOT NULL)
        OR (kind = 'gap' AND authorization_requested = 0 AND authorization_id IS NULL))
      AND EXISTS (
          SELECT 1 FROM federation_remote_subscriptions s
          WHERE s.destination_instance_id = federation_remote_admissions.destination_instance_id
            AND s.subscription_id = federation_remote_admissions.subscription_id
            AND (
                (federation_remote_admissions.kind = 'fact'
                 AND s.state IN ('active','failed_gap'))
                OR (federation_remote_admissions.kind = 'gap'
                    AND s.state = 'failed_gap'
                    AND NOT EXISTS (
                        SELECT 1 FROM federation_remote_admissions prefix
                        WHERE prefix.destination_instance_id = federation_remote_admissions.destination_instance_id
                          AND prefix.subscription_id = federation_remote_admissions.subscription_id
                          AND prefix.kind = 'fact'
                          AND prefix.accepted_transcript_id IS NULL
                          AND prefix.suppression_reason IS NULL
                    ))
            )
      )
      AND ((kind = 'fact' AND EXISTS (
               SELECT 1 FROM federation_received_facts f
               WHERE f.admission_id = federation_remote_admissions.admission_id
           ))
        OR (kind = 'gap' AND EXISTS (
               SELECT 1 FROM federation_received_gaps g
               WHERE g.admission_id = federation_remote_admissions.admission_id
           )))
      AND EXISTS (
          SELECT 1 FROM conversations c
          JOIN product_conversations p ON p.id = c.product_conversation_id
          WHERE c.id = NEW.conversation_id AND p.kind = 'coordinator'
            AND c.parent_conversation_id IS NULL AND c.continued_in_conv_id IS NULL
            AND p.ordinary_lifecycle IS NULL
            AND EXISTS (
                SELECT 1 FROM conversations head
                WHERE head.product_conversation_id = p.id AND head.coordinator_head = 1
            )
      );
    SELECT CASE WHEN changes() != 1
        THEN RAISE(ABORT, 'remote fact no longer deliverable') END;
END;

CREATE TRIGGER federation_accept_turn
AFTER INSERT ON durable_turns
WHEN NEW.origin_subscription_event_id GLOB 'federation:*'
BEGIN
    SELECT CASE WHEN EXISTS (
        SELECT 1
        FROM federation_remote_admissions a
        JOIN federation_remote_subscriptions s
          ON s.destination_instance_id = a.destination_instance_id
         AND s.subscription_id = a.subscription_id
        WHERE a.admission_id = NEW.origin_subscription_event_id
          AND NOT (
              (a.kind = 'fact' AND s.state IN ('active','failed_gap'))
              OR (a.kind = 'gap' AND s.state = 'failed_gap')
          )
    ) THEN RAISE(ABORT, 'federation subscription locally stopped') END;

    UPDATE federation_remote_admissions SET accepted_transcript_id = NEW.conversation_id
    WHERE admission_id = NEW.origin_subscription_event_id
      AND accepted_transcript_id IS NULL AND suppression_reason IS NULL
      AND ((kind = 'fact' AND authorization_id IS NOT NULL)
        OR (kind = 'gap' AND authorization_requested = 0 AND authorization_id IS NULL))
      AND EXISTS (
          SELECT 1 FROM federation_remote_subscriptions s
          WHERE s.destination_instance_id = federation_remote_admissions.destination_instance_id
            AND s.subscription_id = federation_remote_admissions.subscription_id
            AND (
                (federation_remote_admissions.kind = 'fact'
                 AND s.state IN ('active','failed_gap'))
                OR (federation_remote_admissions.kind = 'gap'
                    AND s.state = 'failed_gap'
                    AND NOT EXISTS (
                        SELECT 1 FROM federation_remote_admissions prefix
                        WHERE prefix.destination_instance_id = federation_remote_admissions.destination_instance_id
                          AND prefix.subscription_id = federation_remote_admissions.subscription_id
                          AND prefix.kind = 'fact'
                          AND prefix.accepted_transcript_id IS NULL
                          AND prefix.suppression_reason IS NULL
                    ))
            )
      )
      AND ((kind = 'fact' AND EXISTS (
               SELECT 1 FROM federation_received_facts f
               WHERE f.admission_id = federation_remote_admissions.admission_id
           ))
        OR (kind = 'gap' AND EXISTS (
               SELECT 1 FROM federation_received_gaps g
               WHERE g.admission_id = federation_remote_admissions.admission_id
           )))
      AND EXISTS (
          SELECT 1 FROM conversations c
          JOIN product_conversations p ON p.id = c.product_conversation_id
          WHERE c.id = NEW.conversation_id AND p.kind = 'coordinator'
            AND c.parent_conversation_id IS NULL AND c.continued_in_conv_id IS NULL
            AND p.ordinary_lifecycle IS NULL
            AND EXISTS (
                SELECT 1 FROM conversations head
                WHERE head.product_conversation_id = p.id AND head.coordinator_head = 1
            )
      );
    SELECT CASE WHEN changes() != 1
        THEN RAISE(ABORT, 'remote fact no longer deliverable') END;
END;

CREATE TRIGGER sub_agent_batches_validate_insert
BEFORE INSERT ON sub_agent_batches
FOR EACH ROW WHEN
    NOT EXISTS (
        SELECT 1 FROM conversations parent
        JOIN product_conversations product ON product.id = parent.product_conversation_id
        WHERE parent.id = NEW.parent_conversation_id
          AND parent.runtime_role IN ('user', 'coordinator')
          AND (product.kind = 'coordinator'
               OR (product.kind = 'ordinary' AND product.ordinary_lifecycle = 'open'))
    )
BEGIN
    SELECT RAISE(ABORT, 'sub-agent batch parent is not open for admission');
END;

CREATE TRIGGER watch_event_accept_steering AFTER INSERT ON steering_messages
WHEN NEW.origin_subscription_event_id IS NOT NULL AND NEW.origin_subscription_event_id NOT GLOB 'federation:*'
BEGIN
    UPDATE coordinator_watch_events SET delivery_state = 'accepted', accepted_transcript_id = NEW.conversation_id
    WHERE event_id = NEW.origin_subscription_event_id AND delivery_state = 'pending'
      AND continuation_state = 'none'
      AND (route_kind = 'mandatory_close_failure' OR
           (route_kind = 'subscription' AND EXISTS (
                SELECT 1 FROM coordinator_watches w JOIN product_conversations p
                    ON p.id = w.source_product_conversation_id
                WHERE w.id = coordinator_watch_events.watch_id AND w.ended_at_us IS NULL
                  AND p.ordinary_lifecycle = 'open')))
      AND EXISTS (SELECT 1 FROM product_conversations p JOIN conversations c
                    ON c.product_conversation_id = p.id
                  WHERE c.id = NEW.conversation_id AND p.kind = 'coordinator'
                    AND c.parent_conversation_id IS NULL AND c.continued_in_conv_id IS NULL
                    AND EXISTS (SELECT 1 FROM conversations head
                                WHERE head.product_conversation_id = p.id AND head.coordinator_head = 1));
    SELECT CASE WHEN changes() != 1 THEN RAISE(ABORT, 'watch event no longer deliverable') END;
END;

CREATE TRIGGER watch_event_accept_turn AFTER INSERT ON durable_turns
WHEN NEW.origin_subscription_event_id IS NOT NULL AND NEW.origin_subscription_event_id NOT GLOB 'federation:*'
BEGIN
    UPDATE coordinator_watch_events SET delivery_state = 'accepted', accepted_transcript_id = NEW.conversation_id
    WHERE event_id = NEW.origin_subscription_event_id AND delivery_state = 'pending'
      AND continuation_state = 'none'
      AND (route_kind = 'mandatory_close_failure' OR
           (route_kind = 'subscription' AND EXISTS (
                SELECT 1 FROM coordinator_watches w JOIN product_conversations p
                    ON p.id = w.source_product_conversation_id
                WHERE w.id = coordinator_watch_events.watch_id AND w.ended_at_us IS NULL
                  AND p.ordinary_lifecycle = 'open')))
      AND EXISTS (SELECT 1 FROM product_conversations p JOIN conversations c
                    ON c.product_conversation_id = p.id
                  WHERE c.id = NEW.conversation_id AND p.kind = 'coordinator'
                    AND c.parent_conversation_id IS NULL AND c.continued_in_conv_id IS NULL
                    AND EXISTS (SELECT 1 FROM conversations head
                                WHERE head.product_conversation_id = p.id AND head.coordinator_head = 1));
    SELECT CASE WHEN changes() != 1 THEN RAISE(ABORT, 'watch event no longer deliverable') END;
END;

CREATE TRIGGER watch_event_mandatory_source BEFORE INSERT ON coordinator_watch_events
WHEN NEW.route_kind = 'mandatory_close_failure'
BEGIN SELECT RAISE(ABORT, 'mandatory Close events are historical'); END;
