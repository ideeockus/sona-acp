use super::*;
use control_plane_common::registry::{Agent, AgentCard, ModelRef};
use control_plane_common::tasks::TaskResult;
use control_plane_common::{CorrelationId, RunId};
use control_plane_test_support::{LEAKED, OneActiveToken, Recorded, memory_pool};

struct Directory(Vec<Alias>);

#[async_trait]
impl AgentDirectory for Directory {
    async fn agent(&self, alias: &Alias) -> Result<AgentCard> {
        if !self.0.contains(alias) {
            return Err(Error::NotFound(format!("agent {alias}")));
        }
        Ok(AgentCard {
            alias: alias.clone(),
            title: String::new(),
            model: ModelRef {
                provider: "fake".to_owned(),
                id: "fake".to_owned(),
            },
            access: Vec::new(),
            allow_message_to: Vec::new(),
            prompt: String::new(),
            hue: None,
            skills: Vec::new(),
        })
    }

    async fn record(&self, alias: &Alias) -> Result<Agent> {
        let card = self.agent(alias).await?;
        Ok(Agent {
            card,
            version: 1,
            state: Default::default(),
        })
    }
}

async fn manager() -> SqliteTaskManager {
    manager_recording().await.0
}

async fn manager_recording() -> (SqliteTaskManager, Arc<Recorded>) {
    let pool = memory_pool().await;
    let agents = ["manager", "coder", "tester", "stranger"]
        .map(alias)
        .to_vec();
    let journal = Arc::new(Recorded::default());
    let manager = SqliteTaskManager::new(
        pool,
        Arc::new(Directory(agents)),
        Arc::new(OneActiveToken),
        journal.clone(),
    )
    .await
    .unwrap();
    (manager, journal)
}

fn alias(name: &str) -> Alias {
    name.parse().unwrap()
}

fn agent(name: &str) -> Caller {
    Caller::Agent {
        alias: alias(name),
        run_id: RunId::new(),
        correlation_id: CorrelationId::new(),
    }
}

fn operator() -> Caller {
    Caller::Operator {
        alias: alias("user"),
    }
}

/// Created by `@manager`, assigned to `@coder`; `@tester` took part.
fn new_task() -> NewTask {
    NewTask {
        title: "Parse config".to_owned(),
        context: "Use TOML.".to_owned(),
        parent_id: None,
        assignee: Some(alias("coder")),
        deadline: None,
        related: Vec::new(),
    }
}

async fn created(manager: &SqliteTaskManager) -> Task {
    let task = manager
        .create_task(&agent("manager"), new_task())
        .await
        .unwrap();
    manager
        .took_part(task.id, &[alias("tester")])
        .await
        .unwrap();
    manager.get_task(&operator(), task.id).await.unwrap().task
}

fn status(to: TaskStatus) -> TaskUpdate {
    TaskUpdate {
        status: Some(to),
        ..TaskUpdate::default()
    }
}

#[tokio::test]
async fn created_task_is_open_and_attributed() {
    let m = manager().await;
    let task = created(&m).await;
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(task.creator, alias("manager"));
    // Created in the manager's Run, so in its chain; the operator's has none.
    assert!(task.correlation_id.is_some());
    let by_operator = m.create_task(&operator(), new_task()).await.unwrap();
    assert_eq!(by_operator.correlation_id, None);

    let view = m.get_task(&agent("coder"), task.id).await.unwrap();
    assert_eq!(view.task, task);
    assert_eq!(view.history.len(), 1);
    assert_eq!(view.history[0].change, Change::Created);
    assert_eq!(view.history[0].who, alias("manager"));
}

#[tokio::test]
async fn only_participants_and_operator_see_a_task() {
    let m = manager().await;
    let task = created(&m).await;
    for who in [
        agent("manager"),
        agent("coder"),
        agent("tester"),
        operator(),
    ] {
        assert!(m.get_task(&who, task.id).await.is_ok());
    }
    // An outsider gets the same answer as for a missing task.
    assert!(matches!(
        m.get_task(&agent("stranger"), task.id).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        m.update_task(&agent("stranger"), task.id, status(TaskStatus::InProgress))
            .await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn participants_move_work_but_only_creator_closes() {
    let m = manager().await;
    let task = created(&m).await;

    m.update_task(&agent("coder"), task.id, status(TaskStatus::InProgress))
        .await
        .unwrap();
    m.update_task(&agent("tester"), task.id, status(TaskStatus::NeedsHuman))
        .await
        .unwrap();
    assert!(matches!(
        m.update_task(&agent("coder"), task.id, status(TaskStatus::Done))
            .await,
        Err(Error::Forbidden(_))
    ));
    let done = m
        .update_task(&agent("manager"), task.id, status(TaskStatus::Done))
        .await
        .unwrap();
    assert_eq!(done.status, TaskStatus::Done);
}

#[tokio::test]
async fn operator_may_close_any_task() {
    let m = manager().await;
    let task = created(&m).await;
    m.update_task(&operator(), task.id, status(TaskStatus::Cancelled))
        .await
        .unwrap();
}

#[tokio::test]
async fn closed_task_changes_only_by_reopening() {
    let m = manager().await;
    let task = created(&m).await;
    m.update_task(&agent("manager"), task.id, status(TaskStatus::Done))
        .await
        .unwrap();
    let note = TaskUpdate {
        note: Some("one more thing".to_owned()),
        ..TaskUpdate::default()
    };
    assert!(matches!(
        m.update_task(&agent("manager"), task.id, note.clone())
            .await,
        Err(Error::InvalidInput(_))
    ));
    // The assignee works on it but does not reopen it; neither does closing it again.
    assert!(matches!(
        m.update_task(&agent("coder"), task.id, status(TaskStatus::InProgress))
            .await,
        Err(Error::Forbidden(_))
    ));
    assert!(matches!(
        m.update_task(&agent("manager"), task.id, status(TaskStatus::Cancelled))
            .await,
        Err(Error::InvalidInput(_))
    ));

    // The creator reopens it with what to do next; the result stays until a new one.
    let reopened = m
        .update_task(
            &agent("manager"),
            task.id,
            TaskUpdate {
                status: Some(TaskStatus::InProgress),
                ..note
            },
        )
        .await
        .unwrap();
    assert_eq!(reopened.status, TaskStatus::InProgress);
    m.update_task(&operator(), task.id, status(TaskStatus::Cancelled))
        .await
        .unwrap();
    m.update_task(&operator(), task.id, status(TaskStatus::Open))
        .await
        .unwrap();

    let history = m.get_task(&operator(), task.id).await.unwrap().history;
    let reopen = &history[2];
    assert_eq!(reopen.who, alias("manager"));
    assert_eq!(
        reopen.change,
        Change::Status {
            from: TaskStatus::Done,
            to: TaskStatus::InProgress
        }
    );
    assert_eq!(
        history[3].change,
        Change::Note {
            text: "one more thing".to_owned()
        }
    );
}

/// `@manager` links its earlier task to one for `@stranger`.
async fn linked(m: &SqliteTaskManager) -> (Task, Task) {
    let earlier = created(m).await;
    let later = m
        .create_task(
            &agent("manager"),
            NewTask {
                assignee: Some(alias("stranger")),
                related: vec![earlier.id],
                ..new_task()
            },
        )
        .await
        .unwrap();
    (earlier, later)
}

#[tokio::test]
async fn a_link_lets_the_participants_read_a_task_but_not_change_it() {
    let m = manager().await;
    let (earlier, later) = linked(&m).await;
    assert_eq!(later.related, vec![earlier.id]);

    let view = m.get_task(&agent("stranger"), earlier.id).await.unwrap();
    assert_eq!(view.task.id, earlier.id);
    assert_eq!(view.via, Some(later.id));
    assert_eq!(
        m.get_task(&agent("coder"), earlier.id).await.unwrap().via,
        None
    );
    assert_eq!(m.get_task(&operator(), earlier.id).await.unwrap().via, None);
    assert!(matches!(
        m.update_task(
            &agent("stranger"),
            earlier.id,
            status(TaskStatus::InProgress)
        )
        .await,
        Err(Error::NotFound(_))
    ));
    // One step only: a task the earlier one links to stays closed to @stranger.
    let first = m.create_task(&agent("coder"), new_task()).await.unwrap();
    m.update_task(
        &agent("coder"),
        earlier.id,
        TaskUpdate {
            related: vec![first.id],
            ..TaskUpdate::default()
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        m.get_task(&agent("stranger"), first.id).await,
        Err(Error::NotFound(_))
    ));

    let history = m.get_task(&operator(), later.id).await.unwrap().history;
    assert_eq!(history[1].change, Change::Related { task: earlier.id });
}

#[tokio::test]
async fn only_tasks_the_linker_reads_are_linked_and_once() {
    let m = manager().await;
    let (earlier, later) = linked(&m).await;
    let link = |ids: Vec<TaskId>| TaskUpdate {
        related: ids,
        ..TaskUpdate::default()
    };
    let foreign = m
        .create_task(
            &agent("tester"),
            NewTask {
                assignee: None,
                ..new_task()
            },
        )
        .await
        .unwrap();

    for (ids, expected) in [
        (vec![foreign.id], "NotFound"),
        (vec![later.id], "InvalidInput"),
        (vec![earlier.id], "InvalidInput"),
        (vec![foreign.id, foreign.id], "NotFound"),
    ] {
        let error = m
            .update_task(&agent("manager"), later.id, link(ids))
            .await
            .unwrap_err();
        assert!(format!("{error:?}").starts_with(expected), "{error:?}");
    }
    // Who reads a task through a link may pass it on, as it could pass on its text.
    m.update_task(&operator(), later.id, link(vec![foreign.id]))
        .await
        .unwrap();
    let own = m.create_task(&agent("stranger"), new_task()).await.unwrap();
    m.update_task(&agent("stranger"), own.id, link(vec![earlier.id]))
        .await
        .unwrap();

    let many = (0..20).map(|_| TaskId::new()).collect::<Vec<_>>();
    assert!(matches!(
        m.update_task(&agent("manager"), later.id, link(many)).await,
        Err(Error::InvalidInput(_))
    ));
}

#[tokio::test]
async fn result_and_note_land_in_history() {
    let m = manager().await;
    let task = created(&m).await;
    let result = TaskResult {
        text: "Done with serde".to_owned(),
        links: vec!["https://example.com/mr/1".to_owned()],
    };
    let updated = m
        .update_task(
            &agent("coder"),
            task.id,
            TaskUpdate {
                status: Some(TaskStatus::InProgress),
                result: Some(result.clone()),
                note: Some("see the MR".to_owned()),
                related: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.result.as_ref(), Some(&result));

    let view = m.get_task(&operator(), task.id).await.unwrap();
    assert_eq!(view.task, updated);
    let changes: Vec<_> = view.history.into_iter().map(|e| e.change).collect();
    assert_eq!(
        changes,
        [
            Change::Created,
            Change::Status {
                from: TaskStatus::Open,
                to: TaskStatus::InProgress
            },
            Change::Result { result },
            Change::Note {
                text: "see the MR".to_owned()
            },
        ]
    );
}

#[tokio::test]
async fn empty_or_repeated_updates_are_rejected() {
    let m = manager().await;
    let task = created(&m).await;
    assert!(matches!(
        m.update_task(&agent("coder"), task.id, TaskUpdate::default())
            .await,
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        m.update_task(&agent("coder"), task.id, status(TaskStatus::Open))
            .await,
        Err(Error::InvalidInput(_))
    ));
}

#[tokio::test]
async fn texts_with_active_token_are_rejected() {
    let (m, journal) = manager_recording().await;
    let mut leaky = new_task();
    leaky.context = format!("token: {LEAKED}");
    assert!(matches!(
        m.create_task(&agent("manager"), leaky).await,
        Err(Error::Forbidden(_))
    ));

    let task = created(&m).await;
    let leaky_result = TaskUpdate {
        result: Some(TaskResult {
            text: "ok".to_owned(),
            links: vec![format!("https://x/?t={LEAKED}")],
        }),
        ..TaskUpdate::default()
    };
    assert!(matches!(
        m.update_task(&agent("coder"), task.id, leaky_result).await,
        Err(Error::Forbidden(_))
    ));
    let leaky_note = TaskUpdate {
        note: Some(LEAKED.to_owned()),
        ..TaskUpdate::default()
    };
    assert!(matches!(
        m.update_task(&agent("coder"), task.id, leaky_note).await,
        Err(Error::Forbidden(_))
    ));

    let events = journal.0.lock().unwrap();
    let recorded: Vec<_> = events
        .iter()
        .map(|e| (e.action.as_str(), e.task_id, e.decision))
        .collect();
    let deny = Some(Decision::Deny);
    assert_eq!(
        recorded,
        [
            ("create_task", None, deny),
            ("update_task", Some(task.id), deny),
            ("update_task", Some(task.id), deny),
        ]
    );
}

#[tokio::test]
async fn subtask_needs_a_visible_parent() {
    let m = manager().await;
    let parent = created(&m).await;
    let mut sub = new_task();
    sub.parent_id = Some(parent.id);

    let child = m.create_task(&agent("coder"), sub.clone()).await.unwrap();
    assert_eq!(child.parent_id, Some(parent.id));
    assert!(matches!(
        m.create_task(&agent("stranger"), sub).await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn the_assignee_must_be_an_agent() {
    let m = manager().await;
    let mut task = new_task();
    task.assignee = Some(alias("ghost"));
    assert!(matches!(
        m.create_task(&agent("manager"), task).await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn whoever_takes_part_is_named_once() {
    let m = manager().await;
    let task = created(&m).await;
    // The creator and assignee are on it already; tester is named once however often.
    m.took_part(
        task.id,
        &[
            alias("manager"),
            alias("coder"),
            alias("tester"),
            alias("stranger"),
        ],
    )
    .await
    .unwrap();
    m.took_part(task.id, &[alias("stranger")]).await.unwrap();
    let view = m.get_task(&agent("stranger"), task.id).await.unwrap();
    assert_eq!(view.task.participants, [alias("tester"), alias("stranger")]);
    assert!(matches!(
        m.took_part(TaskId::new(), &[alias("coder")]).await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn adapters_do_not_create_tasks() {
    let m = manager().await;
    let adapter = Caller::Adapter {
        alias: alias("gitlab"),
    };
    assert!(matches!(
        m.create_task(&adapter, new_task()).await,
        Err(Error::Forbidden(_))
    ));
}

#[tokio::test]
async fn the_operator_lists_tasks_by_status_newest_first() {
    let m = manager().await;
    let first = created(&m).await;
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let second = created(&m).await;
    m.update_task(&agent("coder"), second.id, status(TaskStatus::NeedsHuman))
        .await
        .unwrap();

    let all = m.list_tasks(&operator(), None).await.unwrap();
    let ids: Vec<TaskId> = all.iter().map(|t| t.id).collect();
    assert_eq!(ids, [second.id, first.id]);
    let waiting = m
        .list_tasks(&operator(), Some(TaskStatus::NeedsHuman))
        .await
        .unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].id, second.id);
    assert!(matches!(
        m.list_tasks(&agent("coder"), None).await,
        Err(Error::Forbidden(_))
    ));
}
