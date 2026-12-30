# Continue a Direct parent's Work sub-agent

A real sub-agent journey admitted a Direct parent's Work child, ran it to a budget-exhausted terminal result, and then rejected `continue_subagent` with "Sub-agent is not available to this parent". The parent has a `direct` WorkScope, and the child has `write_capable` execution authority; `sub_agent_continuation_parents` currently admits that child only when `scope.authority_kind = 'work'`. Ordinary Direct runtime authority does permit the initial Work spawn.

Confirm the intended durable ownership contract, correct the current-schema view through a forward migration, and exercise the real manager-to-child continuation, exact replay, cancellation and foreign/stale-parent rejection for both Direct and allocated Work scopes. Preserve the Direct scope's unscoped semantics and never broaden access to another parent's child.
