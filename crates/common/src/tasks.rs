//! The contract of Task Manager.

use crate::{Alias, Caller, CorrelationId, Result, TaskId, Timestamp};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Open,
    InProgress,
    /// Waiting for a decision of a human, the operator.
    NeedsHuman,
    Done,
    Cancelled,
}

impl TaskStatus {
    /// A closed task changes only by its creator or the operator reopening it (D72, D131).
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
}

/// What a task produced. Files live in the task's file space instead (D56).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskResult {
    pub text: String,
    pub links: Vec<String>,
}

/// A task as its creator submits it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTask {
    pub title: String,
    pub context: String,
    pub parent_id: Option<TaskId>,
    pub assignee: Option<Alias>,
    pub deadline: Option<Timestamp>,
    /// Tasks this one builds on: its participants may read them (D131).
    #[serde(default)]
    pub related: Vec<TaskId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    pub title: String,
    pub context: String,
    pub status: TaskStatus,
    pub creator: Alias,
    pub created_at: Timestamp,
    pub parent_id: Option<TaskId>,
    /// The one who moves the task forward.
    pub assignee: Option<Alias>,
    /// The other agents who took part: wrote or were written to in the task (D123).
    pub participants: Vec<Alias>,
    pub deadline: Option<Timestamp>,
    pub result: Option<TaskResult>,
    /// The chain the task was created in: an agent's Run, or none for the operator.
    #[serde(default)]
    pub correlation_id: Option<CorrelationId>,
    /// Tasks this one builds on: its participants may read them (D131).
    #[serde(default)]
    pub related: Vec<TaskId>,
}

impl Task {
    /// Creator, assignee and those who took part (D72, D123).
    pub fn is_participant(&self, alias: &Alias) -> bool {
        &self.creator == alias
            || self.assignee.as_ref() == Some(alias)
            || self.participants.contains(alias)
    }
}

/// One change to a task. At least one field must be set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskUpdate {
    pub status: Option<TaskStatus>,
    pub result: Option<TaskResult>,
    pub note: Option<String>,
    /// Tasks to link to this one, besides those linked already (D131).
    #[serde(default)]
    pub related: Vec<TaskId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    Created,
    Status { from: TaskStatus, to: TaskStatus },
    Result { result: TaskResult },
    Note { text: String },
    Related { task: TaskId },
}

/// An append-only history record. Who and when are set by Task Manager.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub at: Timestamp,
    pub who: Alias,
    pub change: Change,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskView {
    pub task: Task,
    pub history: Vec<HistoryEntry>,
    /// Set when the caller reads the task only through a link from this task, not as
    /// its participant: then it may read the task and its files, not change them (D131).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<TaskId>,
}

/// What agents and the operator call. Exposed through the external API.
///
/// Tasks never wake anyone: messages do (D53).
#[async_trait]
pub trait TaskManager: Send + Sync {
    async fn create_task(&self, caller: &Caller, task: NewTask) -> Result<Task>;

    /// Participants and the operator, and the participants of a task that links to it.
    async fn get_task(&self, caller: &Caller, id: TaskId) -> Result<TaskView>;

    /// Participants and the operator only. Closing and reopening are for the creator and
    /// the operator.
    async fn update_task(&self, caller: &Caller, id: TaskId, update: TaskUpdate) -> Result<Task>;

    /// The newest tasks, all or of one status, newest first. The operator only: an
    /// agent knows its tasks from its messages.
    async fn list_tasks(&self, caller: &Caller, status: Option<TaskStatus>) -> Result<Vec<Task>>;
}

/// What Broker tells Task Manager about messages under a task: any agent may write in
/// a task it knows the id of, but the task must exist (D122), and whoever writes or is
/// written to there takes part in it from then on (D123).
#[async_trait]
pub trait TaskDirectory: Send + Sync {
    async fn exists(&self, id: TaskId) -> Result<bool>;

    /// Adds those not on the task yet to its participants.
    async fn took_part(&self, id: TaskId, agents: &[Alias]) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    // Components hold each other as trait objects (D67).
    #[allow(dead_code)]
    struct DynCompatible(Arc<dyn TaskManager>, Arc<dyn TaskDirectory>);

    #[test]
    fn change_serializes_with_a_kind() {
        let change = Change::Status {
            from: TaskStatus::Open,
            to: TaskStatus::InProgress,
        };
        let json = serde_json::to_value(&change).unwrap();
        assert_eq!(json["kind"], "status");
        assert_eq!(json["to"], "in_progress");
    }
}
