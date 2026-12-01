Reconcile the bedrock Allium Close model with ADR-300 and ADR-338. `specs/bedrock/bedrock.allium` still specifies the ADR-286 retained Close operation: attempts, runs, retry admission, cleanup failures and the mandatory Global delivery (CloseFailureGlobalDelivery, CloseFailureStopsRunAndCreatesMandatoryGlobalDelivery, MandatoryGlobalFailureDeliveryRecordsAcceptance, EachFailureHasExactlyOneMandatoryGlobalDelivery). Its code and tables are gone. Replace it with the re-runnable model, and update specs/.allium-findings-baseline.json and the work-actions-bar references (next_close_attempt_id).

Also reconcile `specs/durable-workflows/direct-chat-profile.allium`, which still models `active_close_obligation` and `direct_chat_close_settlement_request`, and the Close-attempt wording in the commission-review, pr-association and conversation-identity requirements.

Also check REQ-MLRU-016 and the Close wording near line 1642 of `specs/bedrock/requirements.md`.
