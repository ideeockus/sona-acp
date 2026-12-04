//! Stand-ins the components' tests share: a credential check, a journal, a database.

use async_trait::async_trait;
use control_plane_common::journal::{Event, JournalWriter, Outcome};
use control_plane_common::registry::{Credentials, Secret, Session};
use control_plane_common::{Alias, Caller, CorrelationId, Result, RunId};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::sync::Mutex;

/// The one Run token [`OneActiveToken`] counts as active.
pub const LEAKED: &str = "sona_plane_rt_leaked";

/// Credentials that know one active Run token, [`LEAKED`], and nothing else.
pub struct OneActiveToken;

#[async_trait]
impl Credentials for OneActiveToken {
    async fn create_operator(&self, _: &Alias) -> Result<Secret> {
        unimplemented!()
    }
    async fn issue_run_token(&self, _: &Alias, _: RunId, _: CorrelationId) -> Result<Secret> {
        unimplemented!()
    }
    async fn revoke_run_token(&self, _: RunId) -> Result<()> {
        unimplemented!()
    }
    async fn revoke_all_run_tokens(&self) -> Result<()> {
        unimplemented!()
    }
    async fn authenticate(&self, _: &str) -> Result<Caller> {
        unimplemented!()
    }
    async fn contains_active_run_token(&self, content: &str) -> Result<bool> {
        Ok(content.contains(LEAKED))
    }
    async fn open_session(&self, _: &str) -> Result<Session> {
        unimplemented!()
    }
    async fn session_caller(&self, _: &str) -> Result<Caller> {
        unimplemented!()
    }
    async fn close_session(&self, _: &str) -> Result<()> {
        unimplemented!()
    }
}

/// A journal that keeps every event.
#[derive(Default)]
pub struct Recorded(pub Mutex<Vec<Event>>);

#[async_trait]
impl JournalWriter for Recorded {
    async fn record(&self, event: Event) -> Result<()> {
        self.0.lock().unwrap().push(event);
        Ok(())
    }
}

impl Recorded {
    /// Each event's action and result, in order.
    pub fn actions(&self) -> Vec<(String, Option<Outcome>)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|e| (e.action.clone(), e.result))
            .collect()
    }
}

/// An in-memory database that lives as long as the pool: one connection that never
/// closes, since every connection gets a database of its own.
pub async fn memory_pool() -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(SqliteConnectOptions::new().in_memory(true))
        .await
        .unwrap()
}
