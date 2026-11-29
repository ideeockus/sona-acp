-- One-off steps that need another component, so they cannot be plain SQL here: each
-- runs once at start and is marked done (D123: participants of older tasks).
CREATE TABLE upgrades (
    name TEXT PRIMARY KEY
) STRICT;
