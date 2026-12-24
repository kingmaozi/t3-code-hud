ALTER TABLE companion_fleet_threads ADD COLUMN repeat_tool_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE companion_fleet_threads ADD COLUMN repeat_error_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE companion_fleet_threads ADD COLUMN zero_diff_turns INTEGER NOT NULL DEFAULT 0;
ALTER TABLE companion_fleet_threads ADD COLUMN spinning_on TEXT NOT NULL DEFAULT '';
ALTER TABLE companion_fleet_threads ADD COLUMN stall_severity TEXT NOT NULL DEFAULT 'ok' CHECK (stall_severity IN ('ok', 'warn', 'stuck'));
ALTER TABLE companion_fleet_threads ADD COLUMN suggested_action TEXT NOT NULL DEFAULT 'continue';
ALTER TABLE companion_fleet_threads ADD COLUMN stall_updated_at_ms INTEGER NOT NULL DEFAULT 0;
