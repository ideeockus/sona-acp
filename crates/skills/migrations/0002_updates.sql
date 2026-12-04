-- New content for a skill waits beside the version in use until the operator accepts
-- or rejects it (D125). All four are set together, or none.
ALTER TABLE skills ADD COLUMN update_description TEXT;
ALTER TABLE skills ADD COLUMN update_source TEXT;
ALTER TABLE skills ADD COLUMN update_version TEXT;
ALTER TABLE skills ADD COLUMN update_found_at INTEGER;
