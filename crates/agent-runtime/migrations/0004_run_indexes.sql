-- A task's Runs and the Runs of a period, summed without a scan (spend on Overview
-- and the task page).
CREATE INDEX runs_by_session ON runs (session, started_at);
CREATE INDEX runs_by_start ON runs (started_at);
