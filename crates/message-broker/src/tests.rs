use super::*;
use control_plane_common::files::FileInfo;
use control_plane_common::registry::{Adapter, Agent, AgentCard, AgentState, ModelRef};
use control_plane_common::{FileId, RunId};
use control_plane_test_support::{LEAKED, OneActiveToken, Recorded, memory_pool};
use std::sync::Mutex;

/// Agents keyed by alias, each allowed to message the listed aliases; some disabled.
struct Directory(Vec<AgentCard>, Mutex<Vec<Alias>>);

#[async_trait]
impl AgentDirectory for Directory {
    async fn agent(&self, alias: &Alias) -> Result<AgentCard> {
        self.0
            .iter()
            .find(|card| &card.alias == alias)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("agent {alias}")))
    }

    async fn record(&self, alias: &Alias) -> Result<Agent> {
        let card = self.agent(alias).await?;
        let disabled = self.1.lock().unwrap().contains(alias);
        Ok(Agent {
            card,
            version: 1,
            state: if disabled {
                AgentState::Disabled
            } else {
                AgentState::Active
            },
        })
    }
}

/// Shares any file but those listed as unreadable, and remembers with whom.
#[derive(Default)]
struct Files {
    unreadable: Mutex<Vec<FileId>>,
    shared: Mutex<Vec<(FileId, Alias)>>,
}

#[async_trait]
impl FileStorage for Files {
    async fn upload(
        &self,
        _: &Caller,
        _: &str,
        _: &str,
        _: Vec<u8>,
        _: Option<TaskId>,
    ) -> Result<FileInfo> {
        unimplemented!()
    }
    async fn info(&self, _: &Caller, _: FileId) -> Result<FileInfo> {
        unimplemented!()
    }
    async fn download(&self, _: &Caller, _: FileId) -> Result<(FileInfo, Vec<u8>)> {
        unimplemented!()
    }
    async fn list(&self, _: &Caller, _: Option<TaskId>) -> Result<Vec<FileInfo>> {
        unimplemented!()
    }
    async fn share(
        &self,
        caller: &Caller,
        files: &[FileId],
        with: &Alias,
    ) -> Result<Vec<FileInfo>> {
        if let Some(file) = files
            .iter()
            .find(|f| self.unreadable.lock().unwrap().contains(f))
        {
            return Err(Error::NotFound(format!("file {file}")));
        }
        let mut shared = Vec::new();
        for &id in files {
            self.shared.lock().unwrap().push((id, with.clone()));
            shared.push(FileInfo {
                id,
                name: format!("{id}.txt"),
                size: 3,
                content_type: "text/plain".to_owned(),
                owner: caller.alias().clone(),
                task_id: None,
                created_at: Timestamp::now(),
            });
        }
        Ok(shared)
    }
}

/// One registered adapter, `github`, which may write to `manager`.
struct OneAdapter;

#[async_trait]
impl AdapterDirectory for OneAdapter {
    async fn adapter(&self, alias: &Alias) -> Result<Adapter> {
        if alias.as_str() != "github" {
            return Err(Error::NotFound(format!("adapter {alias}")));
        }
        Ok(Adapter {
            alias: alias.clone(),
            title: "Issues".to_owned(),
            allow_message_to: vec![alias_of_github_target()],
        })
    }
}

fn alias_of_github_target() -> Alias {
    "manager".parse().unwrap()
}

struct Setup {
    broker: SqliteBroker,
    directory: Arc<Directory>,
    journal: Arc<Recorded>,
    files: Arc<Files>,
    tasks: Arc<Tasks>,
    subscription: Mutex<Notifications>,
}

impl Setup {
    /// Aliases notified since the last call.
    fn notified(&self) -> Vec<Alias> {
        let mut subscription = self.subscription.lock().unwrap();
        std::iter::from_fn(|| subscription.try_recv().ok()).collect()
    }
}

fn alias(name: &str) -> Alias {
    name.parse().unwrap()
}

fn card(name: &str, allow_message_to: &[&str]) -> AgentCard {
    AgentCard {
        alias: alias(name),
        title: String::new(),
        model: ModelRef {
            provider: "fake".to_owned(),
            id: "fake".to_owned(),
        },
        access: Vec::new(),
        allow_message_to: allow_message_to.iter().map(|a| alias(a)).collect(),
        prompt: String::new(),
        hue: None,
        skills: Vec::new(),
    }
}

/// Every task exists, except `missing_task()`; remembers who took part where.
#[derive(Default)]
struct Tasks(Mutex<Vec<(TaskId, Alias)>>);

fn missing_task() -> TaskId {
    "01900000-0000-7000-8000-000000000000".parse().unwrap()
}

#[async_trait]
impl TaskDirectory for Tasks {
    async fn exists(&self, id: TaskId) -> Result<bool> {
        Ok(id != missing_task())
    }
    async fn took_part(&self, id: TaskId, agents: &[Alias]) -> Result<()> {
        let mut seen = self.0.lock().unwrap();
        seen.extend(agents.iter().map(|a| (id, a.clone())));
        Ok(())
    }
}

/// `@manager` and `@coder` may message each other; `@coder` may also message the operator.
async fn setup() -> Setup {
    setup_on(memory_pool().await).await
}

async fn setup_on(pool: SqlitePool) -> Setup {
    let directory = Arc::new(Directory(
        vec![
            card("manager", &["coder"]),
            card("coder", &["manager", "user"]),
        ],
        Mutex::default(),
    ));
    let journal = Arc::new(Recorded::default());
    let files = Arc::new(Files::default());
    let tasks = Arc::new(Tasks::default());
    let broker = SqliteBroker::new(
        pool,
        directory.clone(),
        Arc::new(OneAdapter),
        Arc::new(OneActiveToken),
        files.clone(),
        tasks.clone(),
        journal.clone(),
    )
    .await
    .unwrap();
    let subscription = Mutex::new(broker.subscribe());
    Setup {
        broker,
        directory,
        journal,
        files,
        tasks,
        subscription,
    }
}

fn agent(name: &str, correlation_id: CorrelationId) -> Caller {
    Caller::Agent {
        alias: alias(name),
        run_id: RunId::new(),
        correlation_id,
    }
}

fn operator() -> Caller {
    Caller::Operator {
        alias: alias("user"),
    }
}

fn to(name: &str, body: &str, task_id: Option<TaskId>) -> NewMessage {
    NewMessage {
        to: alias(name),
        body: body.to_owned(),
        subject: None,
        task_id,
        in_reply_to: None,
        attachments: Vec::new(),
    }
}

#[tokio::test]
async fn agent_message_takes_sender_and_chain_from_the_run() {
    let s = setup().await;
    let chain = CorrelationId::new();
    let sent = s
        .broker
        .send(&agent("manager", chain), to("coder", "hi", None))
        .await
        .unwrap();
    assert_eq!(sent.from, alias("manager"));
    assert_eq!(sent.correlation_id, chain);
    assert_eq!(s.notified(), [alias("coder")]);
}

#[tokio::test]
async fn agent_cannot_message_outside_its_list() {
    let s = setup().await;
    let result = s
        .broker
        .send(
            &agent("manager", CorrelationId::new()),
            to("user", "hi", None),
        )
        .await;
    assert!(matches!(result, Err(Error::Forbidden(_))));
    assert!(s.broker.agents_with_unread().await.unwrap().is_empty());

    let events = s.journal.0.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].actor, alias("manager"));
    assert_eq!(events[0].action, "send_message");
    assert_eq!(events[0].decision, Some(Decision::Deny));
}

#[tokio::test]
async fn operator_starts_a_new_chain() {
    let s = setup().await;
    let first = s
        .broker
        .send(&operator(), to("manager", "one", None))
        .await
        .unwrap();
    let second = s
        .broker
        .send(&operator(), to("manager", "two", None))
        .await
        .unwrap();
    assert_ne!(first.correlation_id, second.correlation_id);
}

#[tokio::test]
async fn operator_reply_stays_in_the_chain() {
    let s = setup().await;
    let chain = CorrelationId::new();
    let question = s
        .broker
        .send(&agent("coder", chain), to("user", "which db?", None))
        .await
        .unwrap();
    let mut answer = to("coder", "sqlite", None);
    answer.in_reply_to = Some(question.id);
    let answer = s.broker.send(&operator(), answer).await.unwrap();
    assert_eq!(answer.correlation_id, chain);
}

#[tokio::test]
async fn reply_to_unknown_message_is_rejected() {
    let s = setup().await;
    let mut reply = to("coder", "hi", None);
    reply.in_reply_to = Some(MessageId::new());
    assert!(matches!(
        s.broker.send(&operator(), reply).await,
        Err(Error::InvalidInput(_))
    ));
}

#[tokio::test]
async fn operator_cannot_message_unknown_agent() {
    let s = setup().await;
    assert!(matches!(
        s.broker.send(&operator(), to("ghost", "hi", None)).await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn message_with_active_token_is_rejected() {
    let s = setup().await;
    let caller = agent("coder", CorrelationId::new());
    let mut message = to("manager", "fine", None);
    message.subject = Some(format!("token {LEAKED}"));
    assert!(matches!(
        s.broker.send(&caller, message).await,
        Err(Error::Forbidden(_))
    ));
    assert!(matches!(
        s.broker
            .send(&caller, to("manager", &format!("here: {LEAKED}"), None))
            .await,
        Err(Error::Forbidden(_))
    ));
    assert!(s.notified().is_empty());
    let events = s.journal.0.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|e| e.decision == Some(Decision::Deny)));
}

#[tokio::test]
async fn message_to_the_operator_notifies_nobody() {
    let s = setup().await;
    let chain = CorrelationId::new();
    s.broker
        .send(&agent("coder", chain), to("user", "done", None))
        .await
        .unwrap();
    assert!(s.notified().is_empty());
    assert!(s.broker.agents_with_unread().await.unwrap().is_empty());
    let inbox = s
        .broker
        .read_messages(&operator(), SessionKey::Chain(chain))
        .await
        .unwrap();
    assert_eq!(inbox.len(), 1);
}

#[tokio::test]
async fn an_adapter_writes_to_agents_and_a_read_message_shows_as_read() {
    let s = setup().await;
    let scheduler = Caller::Adapter {
        alias: alias("scheduler"),
    };
    let sent = s
        .broker
        .send(&scheduler, to("manager", "daily report", None))
        .await
        .unwrap();
    // A new chain of its own, and the agent is woken.
    assert_eq!(s.notified(), [alias("manager")]);
    assert!(!s.broker.is_read(sent.id).await.unwrap());
    s.broker
        .advance_cursor(&alias("manager"), sent.session(), sent.id)
        .await
        .unwrap();
    assert!(s.broker.is_read(sent.id).await.unwrap());
    assert!(matches!(
        s.broker.is_read(MessageId::new()).await,
        Err(Error::NotFound(_))
    ));
    // Only to agents.
    assert!(matches!(
        s.broker.send(&scheduler, to("user", "hi", None)).await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn reading_is_per_session_and_keeps_the_cursor() {
    let s = setup().await;
    let task = TaskId::new();
    s.broker
        .send(&operator(), to("coder", "on task", Some(task)))
        .await
        .unwrap();
    let no_task = s
        .broker
        .send(&operator(), to("coder", "no task", None))
        .await
        .unwrap();
    let coder = agent("coder", CorrelationId::new());

    let on_task = s
        .broker
        .read_messages(&coder, SessionKey::Task(task))
        .await
        .unwrap();
    assert_eq!(on_task.len(), 1);
    assert_eq!(on_task[0].body, "on task");
    // Reading again returns the same: only a finished Run moves the cursor (D49).
    assert_eq!(
        s.broker
            .read_messages(&coder, SessionKey::Task(task))
            .await
            .unwrap(),
        on_task
    );
    let chain = s
        .broker
        .read_messages(&coder, no_task.session())
        .await
        .unwrap();
    assert_eq!(chain, [no_task]);
    assert_eq!(
        s.broker
            .unread_in(&alias("coder"), SessionKey::Task(task))
            .await
            .unwrap(),
        on_task
    );
}

#[tokio::test]
async fn messages_without_a_task_are_split_by_chain() {
    let s = setup().await;
    let first = s
        .broker
        .send(&operator(), to("coder", "first chain", None))
        .await
        .unwrap();
    s.broker
        .send(&operator(), to("coder", "second chain", None))
        .await
        .unwrap();
    let mut reply = to("coder", "first chain again", None);
    reply.in_reply_to = Some(first.id);
    s.broker.send(&operator(), reply).await.unwrap();

    let batch = s.broker.next_batch(&alias("coder")).await.unwrap().unwrap();
    assert_eq!(batch.session, SessionKey::Chain(first.correlation_id));
    let bodies: Vec<_> = batch.messages.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, ["first chain", "first chain again"]);
}

#[tokio::test]
async fn batches_follow_the_oldest_message() {
    let s = setup().await;
    let (a, b) = (TaskId::new(), TaskId::new());
    for (body, task) in [("a1", a), ("b1", b), ("a2", a)] {
        s.broker
            .send(&operator(), to("coder", body, Some(task)))
            .await
            .unwrap();
    }
    let coder = alias("coder");

    let first = s.broker.next_batch(&coder).await.unwrap().unwrap();
    assert_eq!(first.session, SessionKey::Task(a));
    let bodies: Vec<_> = first.messages.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, ["a1", "a2"]);

    let last = first.messages.last().unwrap().id;
    s.broker
        .advance_cursor(&coder, first.session, last)
        .await
        .unwrap();

    let second = s.broker.next_batch(&coder).await.unwrap().unwrap();
    assert_eq!(second.session, SessionKey::Task(b));
    s.broker
        .advance_cursor(&coder, second.session, second.messages[0].id)
        .await
        .unwrap();

    assert_eq!(s.broker.next_batch(&coder).await.unwrap(), None);
    assert!(s.broker.agents_with_unread().await.unwrap().is_empty());
}

#[tokio::test]
async fn cursor_never_moves_back() {
    let s = setup().await;
    let task = TaskId::new();
    let first = s
        .broker
        .send(&operator(), to("coder", "1", Some(task)))
        .await
        .unwrap();
    let second = s
        .broker
        .send(&operator(), to("coder", "2", Some(task)))
        .await
        .unwrap();
    let coder = alias("coder");
    let session = SessionKey::Task(task);
    s.broker
        .advance_cursor(&coder, session, second.id)
        .await
        .unwrap();
    s.broker
        .advance_cursor(&coder, session, first.id)
        .await
        .unwrap();
    assert_eq!(s.broker.next_batch(&coder).await.unwrap(), None);
}

#[tokio::test]
async fn cursor_only_moves_within_its_session() {
    let s = setup().await;
    let message = s
        .broker
        .send(&operator(), to("coder", "hi", Some(TaskId::new())))
        .await
        .unwrap();
    let other_session = SessionKey::Chain(message.correlation_id);
    assert!(matches!(
        s.broker
            .advance_cursor(&alias("coder"), other_session, message.id)
            .await,
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        s.broker
            .advance_cursor(&alias("manager"), message.session(), message.id)
            .await,
        Err(Error::InvalidInput(_))
    ));
}

#[tokio::test]
async fn startup_reconcile_lists_agents_with_unread() {
    let s = setup().await;
    s.broker
        .send(&operator(), to("manager", "hi", None))
        .await
        .unwrap();
    s.broker
        .send(&operator(), to("coder", "hi", None))
        .await
        .unwrap();
    assert_eq!(
        s.broker.agents_with_unread().await.unwrap(),
        [alias("coder"), alias("manager")]
    );
}

#[tokio::test]
async fn failures_count_in_a_row_until_a_run_succeeds() {
    let s = setup().await;
    let sent = s
        .broker
        .send(&operator(), to("coder", "a", None))
        .await
        .unwrap();
    let (coder, session) = (alias("coder"), sent.session());

    assert_eq!(
        s.broker
            .record_failure(&coder, session, "boom")
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        s.broker
            .record_failure(&coder, session, "bang")
            .await
            .unwrap(),
        2
    );
    let status = s.broker.inbox_status(&operator()).await.unwrap();
    assert_eq!(status[0].failing[0].failures, 2);
    assert_eq!(status[0].failing[0].last_error, "bang");

    s.broker
        .advance_cursor(&coder, session, sent.id)
        .await
        .unwrap();
    assert_eq!(
        s.broker
            .record_failure(&coder, session, "again")
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn stuck_sessions_are_not_delivered_until_retried() {
    let s = setup().await;
    let first = s
        .broker
        .send(&operator(), to("coder", "a", None))
        .await
        .unwrap();
    let second = s
        .broker
        .send(&operator(), to("coder", "b", None))
        .await
        .unwrap();
    let coder = alias("coder");

    s.broker
        .record_failure(&coder, first.session(), "boom")
        .await
        .unwrap();
    s.broker.mark_stuck(&coder, first.session()).await.unwrap();
    // Other sessions go on.
    let batch = s.broker.next_batch(&coder).await.unwrap().unwrap();
    assert_eq!(batch.session, second.session());

    s.notified();
    s.broker
        .retry(&operator(), &coder, first.session())
        .await
        .unwrap();
    assert_eq!(s.notified(), std::slice::from_ref(&coder));
    let batch = s.broker.next_batch(&coder).await.unwrap().unwrap();
    assert_eq!(batch.session, first.session());
}

#[tokio::test]
async fn skip_marks_the_session_read_and_forgets_failures() {
    let s = setup().await;
    let sent = s
        .broker
        .send(&operator(), to("coder", "a", None))
        .await
        .unwrap();
    let coder = alias("coder");
    s.broker
        .record_failure(&coder, sent.session(), "boom")
        .await
        .unwrap();
    s.broker.mark_stuck(&coder, sent.session()).await.unwrap();

    s.broker
        .skip(&operator(), &coder, sent.session())
        .await
        .unwrap();
    assert!(s.broker.next_batch(&coder).await.unwrap().is_none());
    assert!(s.broker.inbox_status(&operator()).await.unwrap().is_empty());
    // Nothing is left to skip or retry.
    let skip = s.broker.skip(&operator(), &coder, sent.session()).await;
    assert!(matches!(skip, Err(Error::NotFound(_))));
    let retry = s.broker.retry(&operator(), &coder, sent.session()).await;
    assert!(matches!(retry, Err(Error::NotFound(_))));
}

#[tokio::test]
async fn inbox_status_shows_agents_only_to_the_operator() {
    let s = setup().await;
    s.broker
        .send(&operator(), to("coder", "a", None))
        .await
        .unwrap();
    let chain = CorrelationId::new();
    s.broker
        .send(&agent("coder", chain), to("user", "hi", None))
        .await
        .unwrap();

    let status = s.broker.inbox_status(&operator()).await.unwrap();
    // The operator's own mail is not listed.
    assert_eq!(status.len(), 1);
    assert_eq!((status[0].agent.as_str(), status[0].unread), ("coder", 1));

    let session = SessionKey::Chain(chain);
    for denied in [
        s.broker
            .inbox_status(&agent("coder", chain))
            .await
            .map(drop),
        s.broker
            .retry(&agent("coder", chain), &alias("coder"), session)
            .await,
        s.broker
            .skip(&agent("coder", chain), &alias("coder"), session)
            .await,
    ] {
        assert!(matches!(denied, Err(Error::Forbidden(_))));
    }
}

#[tokio::test]
async fn a_stopped_chain_waits_for_resume() {
    let s = setup().await;
    let stopped = s
        .broker
        .send(&operator(), to("coder", "a", None))
        .await
        .unwrap();
    let going = s
        .broker
        .send(&operator(), to("coder", "b", None))
        .await
        .unwrap();
    let (coder, chain) = (alias("coder"), stopped.correlation_id);

    s.broker.stop_chain(&operator(), chain).await.unwrap();
    s.broker.stop_chain(&operator(), chain).await.unwrap();
    assert!(s.broker.is_stopped(chain).await.unwrap());
    let chains = s.broker.stopped_chains(&operator()).await.unwrap();
    assert_eq!(chains.len(), 1);
    assert_eq!(
        (chains[0].chain, chains[0].reason.as_deref()),
        (chain, None)
    );
    let batch = s.broker.next_batch(&coder).await.unwrap().unwrap();
    assert_eq!(batch.session, going.session());
    s.broker
        .advance_cursor(&coder, going.session(), going.id)
        .await
        .unwrap();
    assert!(s.broker.next_batch(&coder).await.unwrap().is_none());

    s.notified();
    s.broker.resume_chain(&operator(), chain).await.unwrap();
    assert_eq!(s.notified(), std::slice::from_ref(&coder));
    let batch = s.broker.next_batch(&coder).await.unwrap().unwrap();
    assert_eq!(batch.messages[0].id, stopped.id);
    let again = s.broker.resume_chain(&operator(), chain).await;
    assert!(matches!(again, Err(Error::NotFound(_))));
}

#[tokio::test]
async fn stopping_a_chain_leaves_other_chains_of_the_task() {
    let s = setup().await;
    let task = Some(TaskId::new());
    let stopped = s
        .broker
        .send(&operator(), to("coder", "a", task))
        .await
        .unwrap();
    let going = s
        .broker
        .send(&operator(), to("coder", "b", task))
        .await
        .unwrap();
    let coder = alias("coder");

    s.broker
        .stop_chain(&operator(), stopped.correlation_id)
        .await
        .unwrap();
    let batch = s.broker.next_batch(&coder).await.unwrap().unwrap();
    assert_eq!(
        batch.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        [going.id]
    );
    let steerable = s.broker.unread_in(&coder, going.session()).await.unwrap();
    assert_eq!(steerable.len(), 1);
    let chain = going.correlation_id;
    let read = s
        .broker
        .read_messages(&agent("coder", chain), going.session())
        .await;
    assert_eq!(read.unwrap().len(), 1);
}

#[tokio::test]
async fn the_operator_still_reads_a_stopped_chain() {
    let s = setup().await;
    let chain = CorrelationId::new();
    let sent = s
        .broker
        .send(&agent("coder", chain), to("user", "done", None))
        .await
        .unwrap();
    s.broker.stop_chain(&operator(), chain).await.unwrap();

    let read = s
        .broker
        .read_messages(&operator(), sent.session())
        .await
        .unwrap();
    assert_eq!(read[0].id, sent.id);
}

#[tokio::test]
async fn agents_cannot_write_into_a_stopped_chain() {
    let s = setup().await;
    let chain = CorrelationId::new();
    s.broker.stop_chain(&operator(), chain).await.unwrap();

    let sent = s
        .broker
        .send(&agent("coder", chain), to("manager", "more", None))
        .await;
    assert!(matches!(sent, Err(Error::Forbidden(_))));
    let denied = s.journal.0.lock().unwrap().pop().unwrap();
    assert_eq!(denied.reason.as_deref(), Some("the chain is stopped"));
}

#[tokio::test]
async fn the_operator_may_write_into_a_stopped_chain() {
    let s = setup().await;
    let question = s
        .broker
        .send(
            &agent("coder", CorrelationId::new()),
            to("user", "which db?", None),
        )
        .await
        .unwrap();
    let chain = question.correlation_id;
    s.broker.stop_chain(&operator(), chain).await.unwrap();

    let mut answer = to("coder", "postgres", None);
    answer.in_reply_to = Some(question.id);
    let answer = s.broker.send(&operator(), answer).await.unwrap();
    assert_eq!(answer.correlation_id, chain);
    // Kept for later, delivered after `resume`.
    assert!(
        s.broker
            .next_batch(&alias("coder"))
            .await
            .unwrap()
            .is_none()
    );
    s.broker.resume_chain(&operator(), chain).await.unwrap();
    assert!(
        s.broker
            .next_batch(&alias("coder"))
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn only_the_operator_stops_and_resumes_chains() {
    let s = setup().await;
    let chain = CorrelationId::new();
    let coder = agent("coder", chain);
    for denied in [
        s.broker.stop_chain(&coder, chain).await,
        s.broker.resume_chain(&coder, chain).await,
        s.broker.stopped_chains(&coder).await.map(drop),
    ] {
        assert!(matches!(denied, Err(Error::Forbidden(_))));
    }
}

#[tokio::test]
async fn a_halted_chain_keeps_its_reason_and_resume_restarts_its_count() {
    let s = setup().await;
    let chain = CorrelationId::new();
    assert_eq!(s.broker.resumed_at(chain).await.unwrap(), None);

    s.broker
        .halt_chain(chain, "the chain reached its limit of 30 Runs")
        .await
        .unwrap();
    // A second trip, or the operator stopping it too, keeps the first reason.
    s.broker.halt_chain(chain, "another").await.unwrap();
    s.broker.stop_chain(&operator(), chain).await.unwrap();
    assert!(s.broker.is_stopped(chain).await.unwrap());
    let stopped = s.broker.stopped_chains(&operator()).await.unwrap();
    assert_eq!(
        stopped[0].reason.as_deref(),
        Some("the chain reached its limit of 30 Runs")
    );

    let before = Timestamp::now();
    s.broker.resume_chain(&operator(), chain).await.unwrap();
    let resumed = s.broker.resumed_at(chain).await.unwrap().unwrap();
    assert!(resumed >= before);
    assert!(
        s.broker
            .stopped_chains(&operator())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_disabled_agent_takes_no_mail_and_gets_the_waiting_mail_once_enabled() {
    let s = setup().await;
    let coder = alias("coder");
    let waiting = s
        .broker
        .send(&operator(), to("coder", "before", None))
        .await
        .unwrap();
    s.directory.1.lock().unwrap().push(coder.clone());

    // Nobody may write to it, the operator included, and each refusal is journaled.
    let chain = CorrelationId::new();
    for caller in [operator(), agent("manager", chain)] {
        let refused = s.broker.send(&caller, to("coder", "more", None)).await;
        assert!(matches!(refused, Err(Error::Forbidden(r)) if r == "@coder is disabled"));
    }
    assert_eq!(
        s.journal
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.decision.is_some())
            .count(),
        2
    );
    // What waits is kept but delivered to nobody.
    assert!(s.broker.next_batch(&coder).await.unwrap().is_none());
    assert!(s.broker.agents_with_unread().await.unwrap().is_empty());

    s.directory.1.lock().unwrap().clear();
    s.notified();
    s.broker.deliver_pending(&operator(), &coder).await.unwrap();
    assert_eq!(s.notified(), std::slice::from_ref(&coder));
    let batch = s.broker.next_batch(&coder).await.unwrap().unwrap();
    assert_eq!(batch.messages[0].id, waiting.id);
    assert!(matches!(
        s.broker
            .deliver_pending(&agent("coder", chain), &coder)
            .await,
        Err(Error::Forbidden(_))
    ));
}

#[tokio::test]
async fn the_operator_sees_one_thread_per_agent_and_what_is_unread() {
    let s = setup().await;
    let asked = s
        .broker
        .send(&operator(), to("coder", "parse the config", None))
        .await
        .unwrap();
    let chain = asked.correlation_id;
    let coder = agent("coder", chain);
    let reply = s
        .broker
        .send(&coder, to("user", "done", None))
        .await
        .unwrap();
    let task = TaskId::new();
    let question = s
        .broker
        .send(&coder, to("user", "which format?", Some(task)))
        .await
        .unwrap();
    s.broker
        .send(&operator(), to("manager", "status?", None))
        .await
        .unwrap();

    let conversations = s.broker.conversations(&operator()).await.unwrap();
    let summary: Vec<(&str, u32)> = conversations
        .iter()
        .map(|c| (c.agent.as_str(), c.unread))
        .collect();
    assert_eq!(summary, [("manager", 0), ("coder", 2)]);
    assert_eq!(conversations[1].last.id, question.id);

    // Every session of the agent, oldest first, or one of them.
    let all = s
        .broker
        .conversation(&operator(), &alias("coder"), None, None)
        .await
        .unwrap();
    let ids: Vec<MessageId> = all.iter().map(|m| m.id).collect();
    assert_eq!(ids, [asked.id, reply.id, question.id]);
    let older = s
        .broker
        .conversation(&operator(), &alias("coder"), None, Some(question.id))
        .await
        .unwrap();
    assert_eq!(older.len(), 2);
    // One thread per chain: the reply from the task the agent took up is in it.
    let chain_thread = s
        .broker
        .conversation(&operator(), &alias("coder"), Some(chain), None)
        .await
        .unwrap();
    let ids: Vec<MessageId> = chain_thread.iter().map(|m| m.id).collect();
    assert_eq!(ids, [asked.id, reply.id, question.id]);

    let threads = s
        .broker
        .threads(&operator(), &alias("coder"))
        .await
        .unwrap();
    assert_eq!(threads.len(), 1);
    let thread = &threads[0];
    assert_eq!(
        (thread.chain, thread.first.id, thread.last.id, thread.unread),
        (chain, asked.id, question.id, 2)
    );
    let mut sessions = thread.sessions.clone();
    sessions.sort_by_key(|s| s.to_string());
    assert_eq!(sessions, [SessionKey::Chain(chain), SessionKey::Task(task)]);

    // A second conversation, a thread of its own.
    let again = s
        .broker
        .send(&operator(), to("coder", "and the tests?", None))
        .await
        .unwrap();
    let other = again.correlation_id;
    s.broker
        .send(&agent("coder", other), to("user", "green", None))
        .await
        .unwrap();
    let unread = |threads: &[Thread]| -> Vec<(CorrelationId, u32)> {
        threads.iter().map(|t| (t.chain, t.unread)).collect()
    };
    let threads = s
        .broker
        .threads(&operator(), &alias("coder"))
        .await
        .unwrap();
    assert_eq!(unread(&threads), [(other, 1), (chain, 2)]);

    // Opening one thread leaves the other unread.
    s.broker
        .mark_read(&operator(), &alias("coder"), question.id)
        .await
        .unwrap();
    let threads = s
        .broker
        .threads(&operator(), &alias("coder"))
        .await
        .unwrap();
    assert_eq!(unread(&threads), [(other, 1), (chain, 0)]);
    let coder = |c: Vec<Conversation>| c.into_iter().find(|c| c.agent.as_str() == "coder").unwrap();
    assert_eq!(
        coder(s.broker.conversations(&operator()).await.unwrap()).unread,
        1
    );

    // Marking an older message read never moves a cursor back.
    s.broker
        .mark_read(&operator(), &alias("coder"), reply.id)
        .await
        .unwrap();
    let threads = s
        .broker
        .threads(&operator(), &alias("coder"))
        .await
        .unwrap();
    assert_eq!(unread(&threads), [(other, 1), (chain, 0)]);
}

#[tokio::test]
async fn conversations_are_the_operators_and_messages_must_belong_to_them() {
    let s = setup().await;
    let chain = CorrelationId::new();
    let between_agents = s
        .broker
        .send(&agent("manager", chain), to("coder", "hi", None))
        .await
        .unwrap();
    assert!(matches!(
        s.broker
            .mark_read(&operator(), &alias("coder"), between_agents.id)
            .await,
        Err(Error::NotFound(_))
    ));
    let coder = agent("coder", chain);
    assert!(matches!(
        s.broker.conversations(&coder).await,
        Err(Error::Forbidden(_))
    ));
    assert!(matches!(
        s.broker.threads(&coder, &alias("manager")).await,
        Err(Error::Forbidden(_))
    ));
    assert!(matches!(
        s.broker
            .conversation(&coder, &alias("manager"), None, None)
            .await,
        Err(Error::Forbidden(_))
    ));
}

#[tokio::test]
async fn what_was_read_before_stays_read() {
    let pool = memory_pool().await;
    let mut before = sqlx::migrate!();
    before.migrations = before.migrations[..5].to_vec().into();
    before.run(&pool).await.unwrap();
    // Two sessions with @coder, read up to the newest message.
    sqlx::query(
        "INSERT INTO messages (seq, id, sender, recipient, body, correlation_id, session, created_at)
         VALUES (1, ?1, 'coder', 'user', 'a', ?3, ?4, 0), (2, ?2, 'coder', 'user', 'b', ?3, ?5, 0)",
    )
    .bind(MessageId::new().to_string())
    .bind(MessageId::new().to_string())
    .bind(CorrelationId::new().to_string())
    .bind(SessionKey::Chain(CorrelationId::new()).to_string())
    .bind(SessionKey::Task(TaskId::new()).to_string())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO operator_reads (reader, agent, up_to) VALUES ('user', 'coder', 2)")
        .execute(&pool)
        .await
        .unwrap();

    let s = setup_on(pool).await;
    let threads = s
        .broker
        .threads(&operator(), &alias("coder"))
        .await
        .unwrap();
    // Both sessions are one chain: one thread, nothing unread.
    let unread: Vec<u32> = threads.iter().map(|t| t.unread).collect();
    assert_eq!(unread, [0]);
}

#[tokio::test]
async fn attachments_are_shared_with_the_recipient_and_kept_with_the_message() {
    let s = setup().await;
    let file = FileId::new();
    let mut message = to("coder", "the calculator", None);
    message.attachments = vec![file];
    let sent = s.broker.send(&operator(), message).await.unwrap();
    assert_eq!(sent.attachments.len(), 1);
    assert_eq!(sent.attachments[0].id, file);
    assert_eq!(*s.files.shared.lock().unwrap(), [(file, alias("coder"))]);

    // The recipient reads them with the message.
    let read = s
        .broker
        .read_messages(&agent("coder", sent.correlation_id), sent.session())
        .await
        .unwrap();
    assert_eq!(read[0].attachments, sent.attachments);
}

#[tokio::test]
async fn a_file_the_sender_cannot_read_stops_the_message() {
    let s = setup().await;
    let theirs = FileId::new();
    s.files.unreadable.lock().unwrap().push(theirs);
    let mut message = to("coder", "look", None);
    message.attachments = vec![FileId::new(), theirs];
    assert!(matches!(
        s.broker.send(&operator(), message).await,
        Err(Error::NotFound(_))
    ));
    // Nothing was shared and nothing was stored.
    assert!(s.files.shared.lock().unwrap().is_empty());
    assert!(
        s.broker
            .conversation(&operator(), &alias("coder"), None, None)
            .await
            .unwrap()
            .is_empty()
    );

    let mut many = to("coder", "lots", None);
    many.attachments = (0..21).map(|_| FileId::new()).collect();
    assert!(matches!(
        s.broker.send(&operator(), many).await,
        Err(Error::InvalidInput(_))
    ));
}

#[tokio::test]
async fn an_adapter_writes_only_where_it_may_and_its_text_is_external() {
    let s = setup().await;
    let github = Caller::Adapter {
        alias: alias("github"),
    };
    let sent = s
        .broker
        .send(&github, to("manager", "Issue #12 assigned to you", None))
        .await
        .unwrap();
    assert!(sent.external);
    let read = s
        .broker
        .read_messages(&agent("manager", sent.correlation_id), sent.session())
        .await
        .unwrap();
    assert!(read[0].external);
    assert!(matches!(
        s.broker.send(&github, to("coder", "hi", None)).await,
        Err(Error::Forbidden(_))
    ));
    // Scheduler's text is the operator's, not external.
    let scheduler = Caller::Adapter {
        alias: alias("scheduler"),
    };
    let scheduled = s
        .broker
        .send(&scheduler, to("coder", "report", None))
        .await
        .unwrap();
    assert!(!scheduled.external);
}

#[tokio::test]
async fn nobody_writes_to_senders_that_read_nothing() {
    let s = setup().await;
    let coder = agent("coder", CorrelationId::new());
    for (to_whom, says) in [("github", "is an adapter"), ("scheduler", "nobody reads")] {
        let refused = s
            .broker
            .send(&operator(), to(to_whom, "thanks", None))
            .await;
        assert!(
            matches!(&refused, Err(Error::Forbidden(reason)) if reason.contains(says)),
            "{refused:?}"
        );
        assert!(
            s.broker
                .send(&coder, to(to_whom, "ok", None))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn anyone_writes_in_a_task_that_exists_and_takes_part() {
    let s = setup().await;
    let coder = agent("coder", CorrelationId::new());
    let task = TaskId::new();
    s.broker
        .send(&coder, to("manager", "on it", Some(task)))
        .await
        .unwrap();
    s.broker
        .send(&operator(), to("coder", "thanks", Some(task)))
        .await
        .unwrap();
    // Both sides of an agent's message, and the agent the operator wrote to.
    assert_eq!(
        *s.tasks.0.lock().unwrap(),
        [
            (task, alias("manager")),
            (task, alias("coder")),
            (task, alias("coder"))
        ]
    );
    assert!(matches!(
        s.broker
            .send(&coder, to("manager", "made up", Some(missing_task())))
            .await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn participants_of_older_messages_are_reported_once() {
    let pool = memory_pool().await;
    let first = setup_on(pool.clone()).await;
    let task = TaskId::new();
    let coder = agent("coder", CorrelationId::new());
    for (caller, whom) in [
        (&coder, "manager"),
        (&operator(), "coder"),
        (&coder, "user"),
    ] {
        first
            .broker
            .send(caller, to(whom, "hi", Some(task)))
            .await
            .unwrap();
    }
    // As if they were sent before Broker reported participants.
    sqlx::query("DELETE FROM upgrades")
        .execute(&pool)
        .await
        .unwrap();

    let again = setup_on(pool.clone()).await;
    let mut named: Vec<String> = again
        .tasks
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|(id, a)| {
            assert_eq!(*id, task);
            a.as_str().to_owned()
        })
        .collect();
    named.sort();
    // Agents only, each once: the operator is not named.
    assert_eq!(named, ["coder", "manager"]);

    let third = setup_on(pool).await;
    assert!(third.tasks.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_thread_shows_what_agents_said_to_each_other_without_the_text() {
    let s = setup().await;
    let asked = s
        .broker
        .send(&operator(), to("manager", "build a calculator", None))
        .await
        .unwrap();
    let chain = asked.correlation_id;
    let task = TaskId::new();
    let manager = agent("manager", chain);
    s.broker
        .send(&manager, to("coder", "please build it", Some(task)))
        .await
        .unwrap();
    s.broker
        .send(&agent("coder", chain), to("manager", "done", Some(task)))
        .await
        .unwrap();
    // Elsewhere, and with the operator: not handoffs of this thread.
    s.broker
        .send(
            &agent("coder", CorrelationId::new()),
            to("manager", "other", None),
        )
        .await
        .unwrap();
    s.broker
        .send(&agent("coder", chain), to("user", "built", None))
        .await
        .unwrap();

    let handoffs = s.broker.handoffs(&operator(), chain).await.unwrap();
    let seen: Vec<(&str, &str, Option<TaskId>)> = handoffs
        .iter()
        .map(|h| (h.from.as_str(), h.to.as_str(), h.task_id))
        .collect();
    assert_eq!(
        seen,
        [
            ("manager", "coder", Some(task)),
            ("coder", "manager", Some(task))
        ]
    );
    assert!(matches!(
        s.broker.handoffs(&manager, chain).await,
        Err(Error::Forbidden(_))
    ));
}

#[tokio::test]
async fn an_agent_sees_what_it_sent_in_its_chain_from_every_session() {
    let s = setup().await;
    let chain = CorrelationId::new();
    let manager = agent("manager", chain);
    let task = TaskId::new();
    s.broker
        .send(&manager, to("coder", "in the chain's session", None))
        .await
        .unwrap();
    s.broker
        .send(&manager, to("coder", "in a task's session", Some(task)))
        .await
        .unwrap();
    // Another chain of the same agent, and another agent in this chain.
    s.broker
        .send(
            &agent("manager", CorrelationId::new()),
            to("coder", "elsewhere", None),
        )
        .await
        .unwrap();
    s.broker
        .send(&agent("coder", chain), to("manager", "not mine", None))
        .await
        .unwrap();

    let sent = s.broker.sent(&manager).await.unwrap();
    let bodies: Vec<_> = sent.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, ["in the chain's session", "in a task's session"]);
    assert!(matches!(
        s.broker.sent(&operator()).await,
        Err(Error::Forbidden(_))
    ));
}
