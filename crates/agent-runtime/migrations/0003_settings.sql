-- What the operator set at run time, as JSON by key; the config gives the rest (D130).
CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;
