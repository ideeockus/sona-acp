-- Members are no longer named at creation: whoever writes or is written to in a task
-- takes part in it, and Broker reports them (D123). Those named so far stay.
ALTER TABLE tasks RENAME COLUMN members TO participants;
