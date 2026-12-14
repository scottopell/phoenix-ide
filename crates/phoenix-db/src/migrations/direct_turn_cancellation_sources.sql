ALTER TABLE durable_turns ADD COLUMN cancellation_source TEXT
    CHECK (cancellation_source IS NULL OR (terminal_kind IS 'Cancelled' AND cancellation_source IN (
        'owner_authenticated_stop', 'owner_channel_stop', 'runtime_tool_cycle_cap'
    )));
ALTER TABLE direct_turn_terminal_obligations ADD COLUMN cancellation_source TEXT
    CHECK (cancellation_source IS NULL OR (terminal_kind IS 'Cancelled' AND cancellation_source IN (
        'owner_authenticated_stop', 'owner_channel_stop', 'runtime_tool_cycle_cap'
    )));
ALTER TABLE coordinator_watch_events ADD COLUMN cancellation_source TEXT
    CHECK (cancellation_source IS NULL OR (terminal_kind IS 'cancelled' AND cancellation_source IN (
        'owner_authenticated_stop', 'owner_channel_stop', 'runtime_tool_cycle_cap'
    )));
