-- The chain a task was created in, so its thread shows it (D122). None for tasks the
-- operator created outside a chain, and for those created before.
ALTER TABLE tasks ADD COLUMN correlation_id TEXT;
