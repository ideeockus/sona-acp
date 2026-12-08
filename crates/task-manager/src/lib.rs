//! Task Manager on SQLite: tasks, their status, result and history.

use async_trait::async_trait;
use control_plane_common::journal::{Component, Decision, Event, JournalWriter};
use control_plane_common::registry::{AgentDirectory, Credentials};
use control_plane_common::tasks::{
    Change, HistoryEntry, NewTask, Task, TaskDirectory, TaskManager, TaskStatus, TaskUpdate,
    TaskView,
};
use control_plane_common::{Alias, Caller, Error, Result, TaskId, Timestamp, parse_stored};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::{SqliteExecutor, SqlitePool};
use std::sync::Arc;

/// The newest tasks a listing returns.
const LIST_LIMIT: i64 = 200;

/// The most tasks one task links to (D131).
const MAX_RELATED: usize = 20;

const COLUMNS: &str = "id, title, context, status, creator, created_at, parent_id, assignee, \
                       participants, deadline, result, correlation_id, related";

pub struct SqliteTaskManager {
    pool: SqlitePool,
    directory: Arc<dyn AgentDirectory>,
    credentials: Arc<dyn Credentials>,
    journal: Arc<dyn JournalWriter>,
}

impl SqliteTaskManager {
    /// Wraps a pool and brings the schema up to date.
    pub async fn new(
        pool: SqlitePool,
        directory: Arc<dyn AgentDirectory>,
        credentials: Arc<dyn Credentials>,
        journal: Arc<dyn JournalWriter>,
    ) -> Result<Self> {
        sqlx::migrate!().run(&pool).await.map_err(Error::internal)?;
        Ok(Self {
            pool,
            directory,
            credentials,
            journal,
        })
    }

    async fn list(&self, status: Option<TaskStatus>) -> Result<Vec<Task>> {
        let status = status.map(|s| to_json_str(&s)).transpose()?;
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM tasks WHERE ?1 IS NULL OR status = ?1
                 ORDER BY created_at DESC LIMIT ?2"
        ))
        .bind(status)
        .bind(LIST_LIMIT)
        .fetch_all(&self.pool)
        .await
        .map_err(Error::internal)?;
        rows.into_iter().map(Row::into_task).collect()
    }

    async fn task(&self, id: TaskId) -> Result<Task> {
        let row: Option<Row> = sqlx::query_as(&format!("SELECT {COLUMNS} FROM tasks WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(Error::internal)?;
        row.ok_or_else(|| Error::NotFound(format!("task {id}")))?
            .into_task()
    }

    /// The task, if `caller` may see it (D72).
    async fn visible_task(&self, caller: &Caller, id: TaskId) -> Result<Task> {
        let task = self.task(id).await?;
        match caller {
            Caller::Operator { .. } => Ok(task),
            Caller::Agent { alias, .. } if task.is_participant(alias) => Ok(task),
            // The same answer as for a missing task: others do not learn it exists.
            _ => Err(Error::NotFound(format!("task {id}"))),
        }
    }

    /// The task, if `caller` may read it: as a participant, or through a task it takes
    /// part in that links to this one (D131). The second answer is that task.
    async fn readable_task(&self, caller: &Caller, id: TaskId) -> Result<(Task, Option<TaskId>)> {
        let task = self.task(id).await?;
        let Caller::Agent { alias, .. } = caller else {
            return self.visible_task(caller, id).await.map(|task| (task, None));
        };
        if task.is_participant(alias) {
            return Ok((task, None));
        }
        let linking: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM tasks
             WHERE EXISTS (SELECT 1 FROM json_each(tasks.related) WHERE value = ?)"
        ))
        .bind(id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(Error::internal)?;
        for row in linking {
            let from = row.into_task()?;
            if from.is_participant(alias) {
                return Ok((task, Some(from.id)));
            }
        }
        Err(Error::NotFound(format!("task {id}")))
    }

    /// Links from `task` may go only to other tasks the caller can read itself: a link
    /// lends the participants no more than the caller could pass on as text.
    async fn check_related(
        &self,
        caller: &Caller,
        task: Option<TaskId>,
        linked: &[TaskId],
        adding: &[TaskId],
    ) -> Result<()> {
        if linked.len() + adding.len() > MAX_RELATED {
            return Err(Error::InvalidInput(format!(
                "a task links to at most {MAX_RELATED} tasks"
            )));
        }
        for (i, id) in adding.iter().enumerate() {
            if Some(*id) == task {
                return Err(Error::InvalidInput(
                    "a task does not link to itself".to_owned(),
                ));
            }
            if linked.contains(id) || adding[..i].contains(id) {
                return Err(Error::InvalidInput(format!("task {id} is linked already")));
            }
            self.readable_task(caller, *id).await?;
        }
        Ok(())
    }

    /// A Run token must not leave its agent (D24). A refusal is recorded in Agent Journal.
    async fn reject_tokens(
        &self,
        caller: &Caller,
        action: &str,
        task_id: Option<TaskId>,
        texts: &[&str],
    ) -> Result<()> {
        for text in texts {
            if self.credentials.contains_active_run_token(text).await? {
                let reason = "text contains an active Run token";
                self.journal
                    .record(Event {
                        decision: Some(Decision::Deny),
                        reason: Some(reason.to_owned()),
                        task_id,
                        ..Event::new(caller, Component::TaskManager, action)
                    })
                    .await?;
                return Err(Error::Forbidden(reason.to_owned()));
            }
        }
        Ok(())
    }
}

#[async_trait]
impl TaskDirectory for SqliteTaskManager {
    async fn exists(&self, id: TaskId) -> Result<bool> {
        match self.task(id).await {
            Ok(_) => Ok(true),
            Err(Error::NotFound(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn took_part(&self, id: TaskId, agents: &[Alias]) -> Result<()> {
        let task = self.task(id).await?;
        for agent in agents.iter().filter(|a| !task.is_participant(a)) {
            // One statement each, so two messages at once cannot drop a name.
            sqlx::query(
                "UPDATE tasks SET participants = json_insert(participants, '$[#]', ?1)
                 WHERE id = ?2 AND NOT EXISTS
                     (SELECT 1 FROM json_each(tasks.participants) WHERE value = ?1)",
            )
            .bind(agent.as_str())
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(Error::internal)?;
        }
        Ok(())
    }
}

#[async_trait]
impl TaskManager for SqliteTaskManager {
    async fn create_task(&self, caller: &Caller, new: NewTask) -> Result<Task> {
        if let Caller::Adapter { alias } = caller {
            // An adapter brings events in as messages (D110); tasks are for agents.
            return Err(Error::Forbidden(format!(
                "adapter {alias} does not create tasks"
            )));
        }
        self.reject_tokens(caller, "create_task", None, &[&new.title, &new.context])
            .await?;
        if let Some(parent) = new.parent_id {
            self.visible_task(caller, parent).await?;
        }
        if let Some(agent) = &new.assignee {
            self.directory.agent(agent).await?;
        }
        self.check_related(caller, None, &[], &new.related).await?;

        let task = Task {
            id: TaskId::new(),
            title: new.title,
            context: new.context,
            status: TaskStatus::Open,
            creator: caller.alias().clone(),
            created_at: Timestamp::now(),
            parent_id: new.parent_id,
            assignee: new.assignee,
            participants: Vec::new(),
            deadline: new.deadline,
            result: None,
            correlation_id: match caller {
                Caller::Agent { correlation_id, .. } => Some(*correlation_id),
                _ => None,
            },
            related: new.related,
        };

        let mut tx = self.pool.begin().await.map_err(Error::internal)?;
        sqlx::query(&format!(
            "INSERT INTO tasks ({COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?)"
        ))
        .bind(task.id.to_string())
        .bind(&task.title)
        .bind(&task.context)
        .bind(to_json_str(&task.status)?)
        .bind(task.creator.as_str())
        .bind(task.created_at.as_unix_millis())
        .bind(task.parent_id.map(|id| id.to_string()))
        .bind(task.assignee.as_ref().map(Alias::as_str))
        .bind(to_json(&task.participants)?)
        .bind(task.deadline.map(Timestamp::as_unix_millis))
        .bind(task.correlation_id.map(|c| c.to_string()))
        .bind(to_json(&task.related)?)
        .execute(&mut *tx)
        .await
        .map_err(Error::internal)?;
        record(&mut *tx, task.id, &task.creator, &Change::Created).await?;
        for linked in &task.related {
            record(
                &mut *tx,
                task.id,
                &task.creator,
                &Change::Related { task: *linked },
            )
            .await?;
        }
        tx.commit().await.map_err(Error::internal)?;
        Ok(task)
    }

    async fn get_task(&self, caller: &Caller, id: TaskId) -> Result<TaskView> {
        let (task, via) = self.readable_task(caller, id).await?;
        let rows: Vec<(i64, String, String)> =
            sqlx::query_as("SELECT at, who, change FROM history WHERE task_id = ? ORDER BY seq")
                .bind(id.to_string())
                .fetch_all(&self.pool)
                .await
                .map_err(Error::internal)?;
        let history = rows
            .into_iter()
            .map(|(at, who, change)| {
                Ok(HistoryEntry {
                    at: Timestamp::from_unix_millis(at)?,
                    who: parse_stored(&who)?,
                    change: from_json(&change)?,
                })
            })
            .collect::<Result<_>>()?;
        Ok(TaskView { task, history, via })
    }

    async fn update_task(&self, caller: &Caller, id: TaskId, update: TaskUpdate) -> Result<Task> {
        let mut task = self.visible_task(caller, id).await?;
        let may_close =
            matches!(caller, Caller::Operator { .. }) || caller.alias() == &task.creator;
        // A closed task changes only by being reopened, and only by those who close it:
        // the assignee then goes on in the session it did the task in (D131).
        let reopening = update.status.is_some_and(|to| !to.is_closed());
        if task.status.is_closed() && !reopening {
            return Err(Error::InvalidInput(format!(
                "task {id} is closed: its creator or the operator may reopen it"
            )));
        }
        if task.status.is_closed() && !may_close {
            return Err(Error::Forbidden(
                "only the creator or the operator reopens a task".to_owned(),
            ));
        }
        let mut changes = Vec::new();

        if let Some(to) = update.status {
            if to == task.status {
                return Err(Error::InvalidInput(format!("task {id} is already {to:?}")));
            }
            if to.is_closed() && !may_close {
                return Err(Error::Forbidden(
                    "only the creator or the operator closes a task".to_owned(),
                ));
            }
            changes.push(Change::Status {
                from: task.status,
                to,
            });
        }
        if let Some(result) = update.result {
            let mut texts = vec![result.text.as_str()];
            texts.extend(result.links.iter().map(String::as_str));
            self.reject_tokens(caller, "update_task", Some(id), &texts)
                .await?;
            changes.push(Change::Result { result });
        }
        if let Some(text) = update.note {
            self.reject_tokens(caller, "update_task", Some(id), &[&text])
                .await?;
            changes.push(Change::Note { text });
        }
        self.check_related(caller, Some(id), &task.related, &update.related)
            .await?;
        changes.extend(update.related.iter().map(|&task| Change::Related { task }));
        if changes.is_empty() {
            return Err(Error::InvalidInput("empty update".to_owned()));
        }

        let previous = (task.status, to_json(&task.related)?);
        for change in &changes {
            match change {
                Change::Status { to, .. } => task.status = *to,
                Change::Result { result } => task.result = Some(result.clone()),
                Change::Related { task: linked } => task.related.push(*linked),
                Change::Created | Change::Note { .. } => {}
            }
        }

        let mut tx = self.pool.begin().await.map_err(Error::internal)?;
        // Guarded by what was read above, so a concurrent close or link is not overwritten.
        let updated = sqlx::query(
            "UPDATE tasks SET status = ?, result = ?, related = ?
                 WHERE id = ? AND status = ? AND related = ?",
        )
        .bind(to_json_str(&task.status)?)
        .bind(task.result.as_ref().map(to_json).transpose()?)
        .bind(to_json(&task.related)?)
        .bind(id.to_string())
        .bind(to_json_str(&previous.0)?)
        .bind(&previous.1)
        .execute(&mut *tx)
        .await
        .map_err(Error::internal)?;
        if updated.rows_affected() == 0 {
            return Err(Error::Conflict(format!(
                "task {id} changed meanwhile: read it again"
            )));
        }
        for change in &changes {
            record(&mut *tx, id, caller.alias(), change).await?;
        }
        tx.commit().await.map_err(Error::internal)?;
        Ok(task)
    }

    async fn list_tasks(&self, caller: &Caller, status: Option<TaskStatus>) -> Result<Vec<Task>> {
        if !matches!(caller, Caller::Operator { .. }) {
            return Err(Error::Forbidden(format!(
                "{} may not list tasks",
                caller.alias()
            )));
        }
        self.list(status).await
    }
}

async fn record(
    db: impl SqliteExecutor<'_>,
    id: TaskId,
    who: &Alias,
    change: &Change,
) -> Result<()> {
    sqlx::query("INSERT INTO history (task_id, at, who, change) VALUES (?, ?, ?, ?)")
        .bind(id.to_string())
        .bind(Timestamp::now().as_unix_millis())
        .bind(who.as_str())
        .bind(to_json(change)?)
        .execute(db)
        .await
        .map_err(Error::internal)?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    title: String,
    context: String,
    status: String,
    creator: String,
    created_at: i64,
    parent_id: Option<String>,
    assignee: Option<String>,
    participants: String,
    deadline: Option<i64>,
    result: Option<String>,
    correlation_id: Option<String>,
    related: String,
}

impl Row {
    fn into_task(self) -> Result<Task> {
        Ok(Task {
            id: parse_stored(&self.id)?,
            title: self.title,
            context: self.context,
            status: from_json(&format!("\"{}\"", self.status))?,
            creator: parse_stored(&self.creator)?,
            created_at: Timestamp::from_unix_millis(self.created_at)?,
            parent_id: self.parent_id.as_deref().map(parse_stored).transpose()?,
            assignee: self.assignee.as_deref().map(parse_stored).transpose()?,
            participants: from_json(&self.participants)?,
            deadline: self.deadline.map(Timestamp::from_unix_millis).transpose()?,
            result: self.result.as_deref().map(from_json).transpose()?,
            correlation_id: self
                .correlation_id
                .as_deref()
                .map(parse_stored)
                .transpose()?,
            related: from_json(&self.related)?,
        })
    }
}

fn to_json(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(Error::internal)
}

/// A unit enum variant as its bare name, e.g. `in_progress`.
fn to_json_str(value: &impl Serialize) -> Result<String> {
    Ok(to_json(value)?.trim_matches('"').to_owned())
}

fn from_json<T: DeserializeOwned>(json: &str) -> Result<T> {
    serde_json::from_str(json).map_err(Error::internal)
}

#[cfg(test)]
mod tests;
