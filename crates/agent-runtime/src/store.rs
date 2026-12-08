//! Runs as Agent Runtime keeps them, on SQLite (D33, D97).

use control_plane_common::runtime::{
    LimitSettings, RunFilter, RunOutcome, RunRecord, Spend, Usage,
};
use control_plane_common::{Alias, CorrelationId, Error, Result, RunId, Timestamp, parse_stored};
use sqlx::SqlitePool;

/// The newest Runs a listing returns.
const LIST_LIMIT: i64 = 100;

/// A [`RunFilter`], bound as agent, chain, session and start in that order.
const MATCHES: &str = "(?1 IS NULL OR agent = ?1) AND (?2 IS NULL OR correlation_id = ?2)
     AND (?3 IS NULL OR session = ?3) AND (?4 IS NULL OR started_at >= ?4)";

pub(crate) struct RunStore {
    pool: SqlitePool,
}

impl RunStore {
    /// Wraps a pool and brings the schema up to date.
    pub(crate) async fn new(pool: SqlitePool) -> Result<Self> {
        sqlx::migrate!().run(&pool).await.map_err(Error::internal)?;
        Ok(Self { pool })
    }

    /// The safeguards the operator set, if any (D130).
    pub(crate) async fn limits(&self) -> Result<Option<LimitSettings>> {
        let value: Option<String> =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = 'limits'")
                .fetch_optional(&self.pool)
                .await
                .map_err(Error::internal)?;
        value
            .map(|v| serde_json::from_str(&v).map_err(Error::internal))
            .transpose()
    }

    pub(crate) async fn set_limits(&self, limits: &LimitSettings) -> Result<()> {
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES ('limits', ?)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(serde_json::to_string(limits).map_err(Error::internal)?)
        .execute(&self.pool)
        .await
        .map_err(Error::internal)?;
        Ok(())
    }

    pub(crate) async fn begin(&self, run: &RunRecord) -> Result<()> {
        sqlx::query(
            "INSERT INTO runs (id, agent, card_version, session, correlation_id, started_at,
                               outcome)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(run.run_id.to_string())
        .bind(run.agent.as_str())
        .bind(run.card_version)
        .bind(run.session.to_string())
        .bind(run.correlation_id.to_string())
        .bind(run.started_at.as_unix_millis())
        .bind(outcome_str(run.outcome))
        .execute(&self.pool)
        .await
        .map_err(Error::internal)?;
        Ok(())
    }

    /// Adds one model answer's usage, so a running Run shows what it spent so far.
    pub(crate) async fn add_usage(&self, run_id: RunId, usage: Usage) -> Result<()> {
        sqlx::query(
            "UPDATE runs SET tokens_in = tokens_in + ?, tokens_out = tokens_out + ?,
                             cost_micros = cost_micros + ?
             WHERE id = ?",
        )
        .bind(to_i64(usage.tokens_in)?)
        .bind(to_i64(usage.tokens_out)?)
        .bind(to_i64(usage.cost_micros)?)
        .bind(run_id.to_string())
        .execute(&self.pool)
        .await
        .map_err(Error::internal)?;
        Ok(())
    }

    pub(crate) async fn finish(
        &self,
        run_id: RunId,
        outcome: RunOutcome,
        reason: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE runs SET finished_at = ?, outcome = ?, reason = ? WHERE id = ?")
            .bind(Timestamp::now().as_unix_millis())
            .bind(outcome_str(outcome))
            .bind(reason)
            .bind(run_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(Error::internal)?;
        Ok(())
    }

    /// No Run survives a restart (D24), so one still marked running has failed.
    pub(crate) async fn abandon_unfinished(&self) -> Result<()> {
        sqlx::query(
            "UPDATE runs SET finished_at = ?, outcome = 'error',
                             reason = 'the control plane restarted'
             WHERE outcome = 'running'",
        )
        .bind(Timestamp::now().as_unix_millis())
        .execute(&self.pool)
        .await
        .map_err(Error::internal)?;
        Ok(())
    }

    /// The Runs a chain took since `since`, and what they spent (D100).
    pub(crate) async fn chain_spent(
        &self,
        chain: CorrelationId,
        since: Option<Timestamp>,
    ) -> Result<(u32, u64)> {
        let (runs, cost): (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COALESCE(SUM(cost_micros), 0) FROM runs
             WHERE correlation_id = ? AND started_at >= ?",
        )
        .bind(chain.to_string())
        .bind(since.map_or(0, Timestamp::as_unix_millis))
        .fetch_one(&self.pool)
        .await
        .map_err(Error::internal)?;
        Ok((to_u32(runs)?, to_u64(cost)?))
    }

    /// The Runs an agent started since `since`, in any chain (D100).
    pub(crate) async fn started_since(&self, agent: &Alias, since: Timestamp) -> Result<u32> {
        let runs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM runs WHERE agent = ? AND started_at >= ?")
                .bind(agent.as_str())
                .bind(since.as_unix_millis())
                .fetch_one(&self.pool)
                .await
                .map_err(Error::internal)?;
        to_u32(runs)
    }

    pub(crate) async fn list(&self, filter: &RunFilter) -> Result<Vec<RunRecord>> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT id, agent, card_version, session, correlation_id, started_at, finished_at,
                    outcome, reason, tokens_in, tokens_out, cost_micros
             FROM runs WHERE {MATCHES}
             ORDER BY started_at DESC
             LIMIT ?5"
        ))
        .bind(filter.agent.as_ref().map(|a| a.as_str().to_owned()))
        .bind(filter.chain.map(|c| c.to_string()))
        .bind(filter.session.map(|s| s.to_string()))
        .bind(filter.since.map(Timestamp::as_unix_millis))
        .bind(LIST_LIMIT)
        .fetch_all(&self.pool)
        .await
        .map_err(Error::internal)?;
        rows.into_iter().map(Row::into_record).collect()
    }

    /// Every Run that matches, summed rather than paged.
    pub(crate) async fn spend(&self, filter: &RunFilter) -> Result<Spend> {
        let (runs, failed, cost): (i64, i64, i64) = sqlx::query_as(&format!(
            "SELECT COUNT(*), COALESCE(SUM(outcome = 'error'), 0), COALESCE(SUM(cost_micros), 0)
             FROM runs WHERE {MATCHES}"
        ))
        .bind(filter.agent.as_ref().map(|a| a.as_str().to_owned()))
        .bind(filter.chain.map(|c| c.to_string()))
        .bind(filter.session.map(|s| s.to_string()))
        .bind(filter.since.map(Timestamp::as_unix_millis))
        .fetch_one(&self.pool)
        .await
        .map_err(Error::internal)?;
        Ok(Spend {
            runs: to_u32(runs)?,
            failed: to_u32(failed)?,
            cost_micros: to_u64(cost)?,
        })
    }

    pub(crate) async fn get(&self, run_id: RunId) -> Result<RunRecord> {
        let row: Option<Row> = sqlx::query_as(
            "SELECT id, agent, card_version, session, correlation_id, started_at, finished_at, outcome,
                    reason, tokens_in, tokens_out, cost_micros
             FROM runs WHERE id = ?",
        )
        .bind(run_id.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(Error::internal)?;
        row.ok_or_else(|| Error::NotFound(format!("run {run_id}")))?
            .into_record()
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    agent: String,
    card_version: i64,
    session: String,
    correlation_id: String,
    started_at: i64,
    finished_at: Option<i64>,
    outcome: String,
    reason: Option<String>,
    tokens_in: i64,
    tokens_out: i64,
    cost_micros: i64,
}

impl Row {
    fn into_record(self) -> Result<RunRecord> {
        Ok(RunRecord {
            run_id: parse_stored(&self.id)?,
            agent: parse_stored(&self.agent)?,
            card_version: u32::try_from(self.card_version).map_err(Error::internal)?,
            session: parse_stored(&self.session)?,
            correlation_id: parse_stored(&self.correlation_id)?,
            started_at: Timestamp::from_unix_millis(self.started_at)?,
            finished_at: self
                .finished_at
                .map(Timestamp::from_unix_millis)
                .transpose()?,
            outcome: match self.outcome.as_str() {
                "running" => RunOutcome::Running,
                "ok" => RunOutcome::Ok,
                "error" => RunOutcome::Error,
                "stopped" => RunOutcome::Stopped,
                other => return Err(Error::Internal(format!("unknown outcome {other}"))),
            },
            reason: self.reason,
            usage: Usage {
                tokens_in: to_u64(self.tokens_in)?,
                tokens_out: to_u64(self.tokens_out)?,
                cost_micros: to_u64(self.cost_micros)?,
            },
        })
    }
}

fn outcome_str(outcome: RunOutcome) -> &'static str {
    match outcome {
        RunOutcome::Running => "running",
        RunOutcome::Ok => "ok",
        RunOutcome::Error => "error",
        RunOutcome::Stopped => "stopped",
    }
}

fn to_i64(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(Error::internal)
}

fn to_u64(value: i64) -> Result<u64> {
    u64::try_from(value).map_err(Error::internal)
}

fn to_u32(value: i64) -> Result<u32> {
    u32::try_from(value).map_err(Error::internal)
}
