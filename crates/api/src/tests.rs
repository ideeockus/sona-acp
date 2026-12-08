use super::*;
use async_trait::async_trait;
use axum::body::Body as HttpBody;
use axum::http::{Method, Request};
use control_plane_common::broker::{Handoff, InboxStatus, StoppedChain, Thread};
use control_plane_common::memory::{AgentMemory, MemoryRecord};
use control_plane_common::registry::{Adapter, Adapters, Secret, Session};
use control_plane_common::runtime::{
    ActiveRun, KeyHeader, LimitSettings, ModelInfo, ModelRequest, ModelResponse, Price, RunFilter,
    RunRecord, TranscriptEntry,
};
use control_plane_common::schedules::{NewSchedule, Schedule, ScheduleUpdate, Schedules};
use control_plane_common::skills::{
    GitSkill, ProposedFile, Skill, SkillDetail, SkillLibrary, SkillSource,
};
use control_plane_common::web::{FetchRequest, Page, SearchResult, Web};
use control_plane_common::{Caller, MessageId, Result, Timestamp};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Mutex;
use tower::ServiceExt;

const OPERATOR: &str = "sona_plane_op_test";
const AGENT: &str = "sona_plane_rt_test";
const SESSION: &str = "sona_plane_ss_test";

fn alias(name: &str) -> Alias {
    name.parse().unwrap()
}

fn agent_caller() -> Caller {
    Caller::Agent {
        alias: alias("coder"),
        run_id: RunId::new(),
        correlation_id: CorrelationId::new(),
    }
}

/// Keeps what reaches the key proxy and answers with a stream of two chunks.
#[derive(Default)]
struct Models {
    requests: Mutex<Vec<(Caller, ModelRequest)>>,
}

#[async_trait]
impl ModelProxy for Models {
    async fn forward(&self, caller: &Caller, request: ModelRequest) -> Result<ModelResponse> {
        if request.model == "other" {
            return Err(Error::Forbidden("@coder runs on fake/fake-1".to_owned()));
        }
        self.requests
            .lock()
            .unwrap()
            .push((caller.clone(), request));
        let chunks = ["data: one\n\n", "data: two\n\n"].map(|c| Ok(axum::body::Bytes::from(c)));
        Ok(ModelResponse {
            status: 201,
            headers: vec![
                ("content-type".to_owned(), "text/event-stream".to_owned()),
                ("x-request-id".to_owned(), "r1".to_owned()),
                ("set-cookie".to_owned(), "provider=1".to_owned()),
                ("content-length".to_owned(), "999".to_owned()),
            ],
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }
}

/// Two known credentials: the operator's and one agent's.
struct Tokens;

#[async_trait]
impl Credentials for Tokens {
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
    async fn authenticate(&self, credential: &str) -> Result<Caller> {
        match credential {
            OPERATOR => Ok(Caller::Operator {
                alias: alias("user"),
            }),
            AGENT => Ok(agent_caller()),
            _ => Err(Error::Unauthenticated),
        }
    }
    async fn contains_active_run_token(&self, _: &str) -> Result<bool> {
        unimplemented!()
    }
    async fn open_session(&self, credential: &str) -> Result<Session> {
        match self.authenticate(credential).await? {
            Caller::Operator { .. } => Ok(Session {
                secret: Secret::new(SESSION.to_owned()),
                expires_at: Timestamp::from_unix_millis(
                    Timestamp::now().as_unix_millis() + 3_600_000,
                )?,
            }),
            _ => Err(Error::Forbidden("not the operator".to_owned())),
        }
    }
    async fn session_caller(&self, session: &str) -> Result<Caller> {
        match session {
            SESSION => Ok(Caller::Operator {
                alias: alias("user"),
            }),
            _ => Err(Error::Unauthenticated),
        }
    }
    async fn close_session(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

/// Only the operator manages agents, like the real Registry. Logs state changes.
struct Registry(Arc<Log>);

#[async_trait]
impl AgentRegistry for Registry {
    async fn create_agent(&self, caller: &Caller, _: AgentCard) -> Result<()> {
        operator_only(caller)
    }
    async fn get_agent(&self, caller: &Caller, _: &Alias) -> Result<Agent> {
        operator_only(caller)?;
        Err(Error::NotFound("agent @ghost".to_owned()))
    }
    async fn list_agents(&self, caller: &Caller) -> Result<Vec<Agent>> {
        operator_only(caller)?;
        Ok(Vec::new())
    }
    async fn update_agent(&self, caller: &Caller, edit: Agent) -> Result<Agent> {
        operator_only(caller)?;
        Err(Error::Conflict(format!(
            "{} is at version 3",
            edit.card.alias
        )))
    }
    async fn edit_links(&self, caller: &Caller, edit: LinkEdit) -> Result<()> {
        operator_only(caller)?;
        self.0.push(format!(
            "links +{} -{}",
            edit.allow.len(),
            edit.revoke.len()
        ));
        Ok(())
    }
    async fn agent_versions(&self, caller: &Caller, _: &Alias) -> Result<Vec<AgentVersion>> {
        operator_only(caller)?;
        Ok(Vec::new())
    }
    async fn disable_agent(&self, caller: &Caller, alias: &Alias) -> Result<()> {
        operator_only(caller)?;
        self.0.push(format!("disable {alias}"));
        Ok(())
    }
    async fn enable_agent(&self, caller: &Caller, alias: &Alias) -> Result<()> {
        operator_only(caller)?;
        self.0.push(format!("enable {alias}"));
        Ok(())
    }
    async fn delete_agent(&self, caller: &Caller, alias: &Alias) -> Result<()> {
        operator_only(caller)?;
        self.0.push(format!("delete {alias}"));
        Ok(())
    }
}

fn operator_only(caller: &Caller) -> Result<()> {
    match caller {
        Caller::Operator { .. } => Ok(()),
        _ => Err(Error::Forbidden("not the operator".to_owned())),
    }
}

fn agent_only(caller: &Caller) -> Result<()> {
    match caller {
        Caller::Agent { .. } => Ok(()),
        _ => Err(Error::Forbidden("not an agent".to_owned())),
    }
}

/// Stores the sender it was given, so tests can see who the API said was calling.
/// Every message is in one chain.
struct Broker {
    callers: Mutex<Vec<Caller>>,
    chain: CorrelationId,
}

#[async_trait]
impl MessageBroker for Broker {
    async fn send(&self, caller: &Caller, message: NewMessage) -> Result<Message> {
        self.callers.lock().unwrap().push(caller.clone());
        Ok(Message {
            id: MessageId::new(),
            from: caller.alias().clone(),
            to: message.to,
            body: message.body,
            subject: message.subject,
            task_id: message.task_id,
            in_reply_to: message.in_reply_to,
            attachments: Vec::new(),
            external: false,
            correlation_id: self.chain,
            created_at: Timestamp::now(),
        })
    }
    async fn read_messages(&self, _: &Caller, _: SessionKey) -> Result<Vec<Message>> {
        Ok(Vec::new())
    }
    async fn sent(&self, caller: &Caller) -> Result<Vec<Message>> {
        agent_only(caller)?;
        Ok(Vec::new())
    }
    async fn conversations(&self, caller: &Caller) -> Result<Vec<Conversation>> {
        operator_only(caller)?;
        Ok(Vec::new())
    }
    async fn threads(&self, caller: &Caller, agent: &Alias) -> Result<Vec<Thread>> {
        operator_only(caller)?;
        assert_eq!(agent.as_str(), "coder");
        Ok(Vec::new())
    }
    async fn conversation(
        &self,
        caller: &Caller,
        agent: &Alias,
        chain: Option<CorrelationId>,
        before: Option<MessageId>,
    ) -> Result<Vec<Message>> {
        operator_only(caller)?;
        self.callers.lock().unwrap().push(caller.clone());
        assert_eq!(
            (agent.as_str(), chain.is_some(), before.is_some()),
            ("coder", true, true)
        );
        Ok(Vec::new())
    }
    async fn handoffs(&self, _: &Caller, _: CorrelationId) -> Result<Vec<Handoff>> {
        unimplemented!()
    }
    async fn mark_read(&self, caller: &Caller, agent: &Alias, _: MessageId) -> Result<()> {
        operator_only(caller)?;
        assert_eq!(agent.as_str(), "coder");
        Ok(())
    }
}

/// Fails every call with an internal error that must not leak.
struct BrokenTasks;

#[async_trait]
impl TaskManager for BrokenTasks {
    async fn create_task(&self, _: &Caller, _: NewTask) -> Result<Task> {
        Err(Error::Internal(
            "database /srv/data/tasks.db is locked".to_owned(),
        ))
    }
    async fn get_task(&self, _: &Caller, _: TaskId) -> Result<TaskView> {
        Err(Error::Internal(
            "database /srv/data/tasks.db is locked".to_owned(),
        ))
    }
    async fn update_task(&self, _: &Caller, _: TaskId, _: TaskUpdate) -> Result<Task> {
        unimplemented!()
    }
    async fn list_tasks(&self, caller: &Caller, status: Option<TaskStatus>) -> Result<Vec<Task>> {
        operator_only(caller)?;
        assert_eq!(status, Some(TaskStatus::NeedsHuman));
        Ok(Vec::new())
    }
}

struct DenyBash;

#[async_trait]
impl ToolGateway for DenyBash {
    async fn check(&self, _: &Caller, call: ToolCall) -> Result<Verdict> {
        Ok(if call.tool == "bash" {
            Verdict::Deny {
                reason: "bash is not granted".to_owned(),
            }
        } else {
            Verdict::Allow
        })
    }
}

#[derive(Default)]
struct Journal(Mutex<Vec<JournalFilter>>);

#[async_trait]
impl JournalReader for Journal {
    async fn read(&self, _: &Caller, filter: JournalFilter) -> Result<Vec<JournalEntry>> {
        self.0.lock().unwrap().push(filter);
        Ok(Vec::new())
    }
}

/// What Broker and Runtime were asked to do, in order.
#[derive(Default)]
struct Log(Mutex<Vec<String>>);

impl Log {
    fn push(&self, entry: String) {
        self.0.lock().unwrap().push(entry);
    }
}

/// Logs what it is asked and keeps the stopped chains; the operator only.
struct Delivery {
    log: Arc<Log>,
    stopped: Mutex<Vec<CorrelationId>>,
}

#[async_trait]
impl DeliveryControl for Delivery {
    async fn inbox_status(&self, caller: &Caller) -> Result<Vec<InboxStatus>> {
        operator_only(caller)?;
        Ok(Vec::new())
    }
    async fn retry(&self, caller: &Caller, agent: &Alias, session: SessionKey) -> Result<()> {
        operator_only(caller)?;
        self.log.push(format!("retry {} {session}", agent.as_str()));
        Ok(())
    }
    async fn skip(&self, caller: &Caller, agent: &Alias, session: SessionKey) -> Result<()> {
        operator_only(caller)?;
        self.log.push(format!("skip {} {session}", agent.as_str()));
        Ok(())
    }
    async fn stop_chain(&self, caller: &Caller, chain: CorrelationId) -> Result<()> {
        operator_only(caller)?;
        self.log.push(format!("stop {chain}"));
        self.stopped.lock().unwrap().push(chain);
        Ok(())
    }
    async fn resume_chain(&self, caller: &Caller, chain: CorrelationId) -> Result<()> {
        operator_only(caller)?;
        self.log.push(format!("resume {chain}"));
        self.stopped.lock().unwrap().retain(|c| *c != chain);
        Ok(())
    }
    async fn stopped_chains(&self, caller: &Caller) -> Result<Vec<StoppedChain>> {
        operator_only(caller)?;
        let stopped = self.stopped.lock().unwrap();
        Ok(stopped
            .iter()
            .map(|&chain| StoppedChain {
                chain,
                stopped_at: Timestamp::now(),
                reason: None,
            })
            .collect())
    }
    async fn deliver_pending(&self, caller: &Caller, agent: &Alias) -> Result<()> {
        operator_only(caller)?;
        self.log.push(format!("deliver {agent}"));
        Ok(())
    }
}

/// No Run is active; aborts are logged.
struct Runs(Arc<Log>);

#[async_trait]
impl RunControl for Runs {
    async fn active_runs(&self, caller: &Caller) -> Result<Vec<ActiveRun>> {
        operator_only(caller)?;
        Ok(Vec::new())
    }
    async fn abort_chain(&self, caller: &Caller, chain: CorrelationId) -> Result<()> {
        operator_only(caller)?;
        self.0.push(format!("abort {chain}"));
        Ok(())
    }
    async fn transcript(&self, caller: &Caller, _: RunId) -> Result<Vec<TranscriptEntry>> {
        operator_only(caller)?;
        Ok(Vec::new())
    }
    async fn abort_agent(&self, caller: &Caller, agent: &Alias, reason: &str) -> Result<()> {
        operator_only(caller)?;
        self.0.push(format!("abort {agent}: {reason}"));
        Ok(())
    }
    async fn runs(&self, caller: &Caller, filter: RunFilter) -> Result<Vec<RunRecord>> {
        operator_only(caller)?;
        let agent = filter.agent.map(|a| a.as_str().to_owned());
        self.0.push(format!("runs {agent:?} {:?}", filter.chain));
        Ok(Vec::new())
    }
    async fn spend(&self, caller: &Caller, filter: RunFilter) -> Result<Spend> {
        operator_only(caller)?;
        let session = filter.session.map(|s| s.to_string());
        let since = filter.since.map(|t| t.to_string());
        self.0.push(format!("spend {session:?} {since:?}"));
        Ok(Spend {
            runs: 2,
            failed: 1,
            cost_micros: 1500,
        })
    }
    async fn chain_spend(&self, caller: &Caller, chain: CorrelationId) -> Result<ChainSpend> {
        operator_only(caller)?;
        self.0.push(format!("chain spend {chain}"));
        Ok(ChainSpend {
            runs: 3,
            cost_micros: 1_200_000,
            since: None,
            runs_limit: 100,
            cost_limit_micros: 5_000_000,
        })
    }
    async fn run(&self, caller: &Caller, run_id: RunId) -> Result<RunRecord> {
        operator_only(caller)?;
        Err(Error::NotFound(format!("run {run_id}")))
    }
    /// Pi has one model, `p/m`.
    async fn models(&self, caller: &Caller) -> Result<Vec<ModelInfo>> {
        operator_only(caller)?;
        Ok(vec![ModelInfo {
            provider: "p".to_owned(),
            id: "m".to_owned(),
            name: "M".to_owned(),
            context_window: 1000,
            price: Price::default(),
        }])
    }
    async fn limits(&self, caller: &Caller) -> Result<LimitSettings> {
        operator_only(caller)?;
        Ok(LimitSettings::default())
    }
    async fn set_limits(&self, caller: &Caller, limits: LimitSettings) -> Result<LimitSettings> {
        operator_only(caller)?;
        limits.check()?;
        Ok(limits)
    }
}

struct Setup {
    app: Router,
    broker: Arc<Broker>,
    log: Arc<Log>,
    journal: Arc<Journal>,
    models: Arc<Models>,
}

/// Two files: a page and a picture, both readable by everyone.
struct Files;

impl Files {
    fn file(name: &str, content_type: &str) -> FileInfo {
        FileInfo {
            id: FileId::new(),
            name: name.to_owned(),
            size: 4,
            content_type: content_type.to_owned(),
            owner: "coder".parse().unwrap(),
            task_id: None,
            created_at: Timestamp::now(),
        }
    }
}

#[async_trait]
impl FileStorage for Files {
    async fn upload(
        &self,
        caller: &Caller,
        name: &str,
        content_type: &str,
        content: Vec<u8>,
        task: Option<TaskId>,
    ) -> Result<FileInfo> {
        Ok(FileInfo {
            size: content.len() as u64,
            owner: caller.alias().clone(),
            task_id: task,
            ..Self::file(name, content_type)
        })
    }
    async fn info(&self, _: &Caller, _: FileId) -> Result<FileInfo> {
        Ok(Self::file("отчёт 1.html", "text/html"))
    }
    async fn download(&self, _: &Caller, id: FileId) -> Result<(FileInfo, Vec<u8>)> {
        // An id ending in an even digit is the picture: enough for a stand-in.
        let picture = id.to_string().ends_with(['0', '2', '4', '6', '8']);
        let file = if picture {
            Self::file("cat.png", "image/png")
        } else {
            Self::file("отчёт 1.html", "text/html")
        };
        Ok((file, b"data".to_vec()))
    }
    async fn list(&self, _: &Caller, _: Option<TaskId>) -> Result<Vec<FileInfo>> {
        Ok(Vec::new())
    }
    async fn share(&self, _: &Caller, files: &[FileId], _: &Alias) -> Result<Vec<FileInfo>> {
        Ok(files
            .iter()
            .map(|_| Self::file("a.txt", "text/plain"))
            .collect())
    }
}

/// No schedules; creating one echoes it.
struct NoSchedules;

#[async_trait]
impl Schedules for NoSchedules {
    async fn create_schedule(&self, caller: &Caller, new: NewSchedule) -> Result<Schedule> {
        operator_only(caller)?;
        Ok(Schedule {
            id: ScheduleId::new(),
            agent: new.agent,
            cron: new.cron,
            timezone: new.timezone.unwrap_or_else(|| "UTC".to_owned()),
            subject: new.subject,
            body: new.body,
            enabled: true,
            created_at: Timestamp::now(),
            last_fired_at: None,
            last_message: None,
            next_fire_at: None,
        })
    }
    async fn list_schedules(&self, caller: &Caller) -> Result<Vec<Schedule>> {
        operator_only(caller)?;
        Ok(Vec::new())
    }
    async fn get_schedule(&self, _: &Caller, id: ScheduleId) -> Result<Schedule> {
        Err(Error::NotFound(format!("schedule {id}")))
    }
    async fn update_schedule(
        &self,
        _: &Caller,
        id: ScheduleId,
        _: ScheduleUpdate,
    ) -> Result<Schedule> {
        Err(Error::NotFound(format!("schedule {id}")))
    }
    async fn delete_schedule(&self, _: &Caller, id: ScheduleId) -> Result<()> {
        Err(Error::NotFound(format!("schedule {id}")))
    }
}

/// Remembers nothing; says whose memory was asked for.
struct Forgetful;

#[async_trait]
impl AgentMemory for Forgetful {
    async fn add(&self, caller: &Caller, text: &str) -> Result<MemoryRecord> {
        Ok(MemoryRecord {
            id: MemoryId::new(),
            agent: caller.alias().clone(),
            text: text.to_owned(),
            run_id: None,
            correlation_id: None,
            created_at: Timestamp::now(),
        })
    }
    async fn list(&self, _: &Caller, agent: &Alias) -> Result<Vec<MemoryRecord>> {
        Err(Error::NotFound(format!("list {agent}")))
    }
    async fn search(&self, _: &Caller, agent: &Alias, query: &str) -> Result<Vec<MemoryRecord>> {
        Err(Error::NotFound(format!("search {agent} {query}")))
    }
    async fn delete(&self, _: &Caller, agent: &Alias, _: MemoryId) -> Result<()> {
        Err(Error::NotFound(format!("delete {agent}")))
    }
}

/// A library with one skill, `csv-export`.
struct Library;

#[async_trait]
impl SkillLibrary for Library {
    async fn list_skills(&self, caller: &Caller) -> Result<Vec<Skill>> {
        operator_only(caller)?;
        Ok(vec![Skill {
            name: "csv-export".to_owned(),
            description: "CSV".to_owned(),
            source: SkillSource::Proposed {
                by: "coder".parse().unwrap(),
            },
            version: "v1".to_owned(),
            enabled: false,
            added_by: "coder".parse().unwrap(),
            added_at: Timestamp::now(),
            updated_at: Timestamp::now(),
            update: None,
        }])
    }
    async fn get_skill(&self, _: &Caller, name: &str) -> Result<SkillDetail> {
        Err(Error::NotFound(format!("skill {name}")))
    }
    async fn add_from_git(&self, _: &Caller, _: GitSkill) -> Result<Skill> {
        unimplemented!()
    }
    async fn check_skill(&self, _: &Caller, _: &str) -> Result<Skill> {
        unimplemented!()
    }
    async fn accept_update(&self, _: &Caller, _: &str, _: &str) -> Result<Skill> {
        unimplemented!()
    }
    async fn reject_update(&self, _: &Caller, _: &str) -> Result<Skill> {
        unimplemented!()
    }
    async fn enable(&self, _: &Caller, _: &str, _: &str) -> Result<Skill> {
        unimplemented!()
    }
    async fn disable(&self, _: &Caller, _: &str) -> Result<Skill> {
        unimplemented!()
    }
    async fn delete_skill(&self, _: &Caller, _: &str) -> Result<()> {
        unimplemented!()
    }
    async fn propose(&self, _: &Caller, _: Vec<ProposedFile>) -> Result<Skill> {
        unimplemented!()
    }
}

/// No adapters; creating one issues a fixed credential.
struct NoAdapters;

#[async_trait]
impl Adapters for NoAdapters {
    async fn create_adapter(&self, caller: &Caller, _: Adapter) -> Result<Secret> {
        operator_only(caller)?;
        Ok(Secret::new("sona_plane_ad_test".to_owned()))
    }
    async fn list_adapters(&self, caller: &Caller) -> Result<Vec<Adapter>> {
        operator_only(caller)?;
        Ok(Vec::new())
    }
    async fn update_adapter(&self, _: &Caller, adapter: Adapter) -> Result<Adapter> {
        Ok(adapter)
    }
    async fn rotate_adapter(&self, _: &Caller, alias: &Alias) -> Result<Secret> {
        Err(Error::NotFound(format!("adapter {alias}")))
    }
    async fn delete_adapter(&self, _: &Caller, alias: &Alias) -> Result<()> {
        Err(Error::NotFound(format!("adapter {alias}")))
    }
}

/// Echoes the address it was asked for.
struct Echo;

#[async_trait]
impl Web for Echo {
    async fn fetch(&self, _: &Caller, request: FetchRequest) -> Result<Page> {
        Ok(Page {
            url: request.url,
            title: None,
            content: String::new(),
            total_chars: 0,
            offset: request.offset,
            next_offset: None,
        })
    }
    async fn search(&self, _: &Caller, query: &str) -> Result<Vec<SearchResult>> {
        Err(Error::InvalidInput(format!("searched {query}")))
    }
}

fn setup() -> Setup {
    let broker = Arc::new(Broker {
        callers: Mutex::default(),
        chain: CorrelationId::new(),
    });
    let log = Arc::new(Log::default());
    let delivery = Arc::new(Delivery {
        log: log.clone(),
        stopped: Mutex::default(),
    });
    let journal = Arc::new(Journal::default());
    let models = Arc::new(Models::default());
    let app = router(Services {
        credentials: Arc::new(Tokens),
        adapters: Arc::new(NoAdapters),
        registry: Arc::new(Registry(log.clone())),
        broker: broker.clone(),
        delivery,
        runs: Arc::new(Runs(log.clone())),
        models: models.clone(),
        tasks: Arc::new(BrokenTasks),
        gateway: Arc::new(DenyBash),
        journal: journal.clone(),
        files: Arc::new(Files),
        schedules: Arc::new(NoSchedules),
        memory: Arc::new(Forgetful),
        skills: Arc::new(Library),
        web: Arc::new(Echo),
    });
    Setup {
        app,
        broker,
        log,
        journal,
        models,
    }
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(json) => {
            request = request.header("content-type", "application/json");
            HttpBody::from(json.to_string())
        }
        None => HttpBody::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, json)
}

fn message_body() -> Value {
    json!({"to": "manager", "body": "done", "subject": null, "task_id": null, "in_reply_to": null})
}

#[tokio::test]
async fn requests_without_a_valid_credential_are_rejected() {
    let s = setup();
    for token in [None, Some("sona_plane_rt_forged")] {
        let (status, body) = call(&s.app, Method::GET, "/v1/agents", token, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, json!({"kind": "unauthenticated"}));
    }
}

#[tokio::test]
async fn the_sender_comes_from_the_credential_not_the_body() {
    let s = setup();
    let mut body = message_body();
    body["from"] = json!("user");
    let (status, sent) = call(
        &s.app,
        Method::POST,
        "/v1/messages",
        Some(AGENT),
        Some(body),
    )
    .await;

    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(sent["from"], "coder");
    assert_eq!(s.broker.callers.lock().unwrap()[0].alias(), &alias("coder"));
}

#[tokio::test]
async fn component_errors_map_to_status_codes() {
    let s = setup();
    let (status, body) = call(&s.app, Method::GET, "/v1/agents", Some(AGENT), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["kind"], "forbidden");

    let (status, _) = call(
        &s.app,
        Method::GET,
        "/v1/agents/ghost",
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let card = json!({"alias": "coder", "title": "", "model": {"provider": "p", "id": "m"},
                      "access": [], "allow_message_to": [], "prompt": ""});
    let (status, body) = call(
        &s.app,
        Method::POST,
        "/v1/agents",
        Some(OPERATOR),
        Some(card),
    )
    .await;
    assert_eq!((status, body), (StatusCode::CREATED, Value::Null));
}

#[tokio::test]
async fn an_edit_keeps_the_alias_and_a_stale_one_is_a_409() {
    let s = setup();
    let edit = |alias: &str| {
        json!({"alias": alias, "title": "", "model": {"provider": "p", "id": "m"},
               "access": [], "allow_message_to": [], "prompt": "", "version": 2})
    };
    let put = |path: &'static str, body: Value| {
        call(&s.app, Method::PUT, path, Some(OPERATOR), Some(body))
    };

    let (status, body) = put("/v1/agents/coder", edit("tester")).await;
    assert_eq!(
        (status, body["kind"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_input"))
    );

    // The stand-in Registry is always at a newer version.
    let (status, body) = put("/v1/agents/coder", edit("coder")).await;
    assert_eq!(
        (status, body["kind"].as_str()),
        (StatusCode::CONFLICT, Some("conflict"))
    );

    let (status, _) = call(
        &s.app,
        Method::GET,
        "/v1/agents/coder/versions",
        Some(AGENT),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn internal_details_stay_out_of_responses() {
    let s = setup();
    let task = TaskId::new();
    let (status, body) = call(
        &s.app,
        Method::GET,
        &format!("/v1/tasks/{task}"),
        Some(AGENT),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body,
        json!({"kind": "internal", "detail": "internal error"})
    );
}

#[tokio::test]
async fn bad_input_is_a_json_400() {
    let s = setup();
    let broken = json!({"to": "Not An Alias", "body": "x"});
    let (status, body) = call(
        &s.app,
        Method::POST,
        "/v1/messages",
        Some(AGENT),
        Some(broken),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["kind"], "invalid_input");

    for uri in [
        "/v1/sessions/job-1/messages",
        "/v1/tasks/not-a-uuid",
        "/v1/agents/Bad%20Alias",
    ] {
        let (status, body) = call(&s.app, Method::GET, uri, Some(OPERATOR), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(body["kind"], "invalid_input", "{uri}");
    }
}

#[tokio::test]
async fn gateway_verdicts_pass_through() {
    let s = setup();
    let (status, verdict) = call(
        &s.app,
        Method::POST,
        "/v1/gateway/check",
        Some(AGENT),
        Some(json!({"tool": "bash", "path": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        verdict,
        json!({"verdict": "deny", "reason": "bash is not granted"})
    );
}

#[tokio::test]
async fn journal_takes_at_most_one_filter() {
    let s = setup();
    let chain = CorrelationId::new();
    let (status, _) = call(
        &s.app,
        Method::GET,
        &format!("/v1/journal?chain={chain}"),
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(s.journal.0.lock().unwrap()[0], JournalFilter::Chain(chain));

    for (uri, filter) in [
        (
            "/v1/journal?agent=coder",
            JournalFilter::Agent(alias("coder")),
        ),
        ("/v1/journal", JournalFilter::Latest),
    ] {
        let (status, _) = call(&s.app, Method::GET, uri, Some(OPERATOR), None).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(s.journal.0.lock().unwrap().last(), Some(&filter));
    }

    let run = RunId::new();
    let uri = format!("/v1/journal?chain={chain}&run={run}");
    let (status, _) = call(&s.app, Method::GET, &uri, Some(OPERATOR), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
}

#[tokio::test]
async fn sessions_are_read_by_key() {
    let s = setup();
    let session = SessionKey::Chain(CorrelationId::new());
    let (status, messages) = call(
        &s.app,
        Method::GET,
        &format!("/v1/sessions/{session}/messages"),
        Some(AGENT),
        None,
    )
    .await;
    assert_eq!((status, messages), (StatusCode::OK, json!([])));
}

#[tokio::test]
async fn limits_are_read_and_set_by_the_operator() {
    let s = setup();
    let (status, limits) = call(&s.app, Method::GET, "/v1/limits", Some(OPERATOR), None).await;
    assert_eq!(
        (status, limits["runs_per_chain"].clone()),
        (StatusCode::OK, json!(100))
    );
    let set = json!({ "runs_per_chain": 200, "cost_per_chain_usd": 2.5 });
    let (status, limits) = call(
        &s.app,
        Method::PATCH,
        "/v1/limits",
        Some(OPERATOR),
        Some(set),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (
            limits["runs_per_chain"].clone(),
            limits["wakes_per_agent"].clone()
        ),
        (json!(200), json!(40))
    );
    let zero = json!({ "runs_per_chain": 0 });
    let (status, _) = call(
        &s.app,
        Method::PATCH,
        "/v1/limits",
        Some(OPERATOR),
        Some(zero),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&s.app, Method::GET, "/v1/limits", Some(AGENT), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn what_was_sent_is_for_an_agent() {
    let s = setup();
    let (status, sent) = call(&s.app, Method::GET, "/v1/sent", Some(AGENT), None).await;
    assert_eq!((status, sent), (StatusCode::OK, json!([])));
    let (status, _) = call(&s.app, Method::GET, "/v1/sent", Some(OPERATOR), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn status_is_for_the_operator() {
    let s = setup();
    let (status, body) = call(&s.app, Method::GET, "/v1/status", Some(OPERATOR), None).await;
    let empty = json!({ "agents": [], "stopped_chains": [] });
    assert_eq!((status, body), (StatusCode::OK, empty));
    let (status, _) = call(&s.app, Method::GET, "/v1/status", Some(AGENT), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn retry_and_skip_name_an_agent_and_a_session() {
    let s = setup();
    let session = SessionKey::Task(TaskId::new());
    for action in ["retry", "skip"] {
        let uri = format!("/v1/agents/coder/sessions/{session}/{action}");
        let (status, _) = call(&s.app, Method::POST, &uri, Some(OPERATOR), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    assert_eq!(
        *s.log.0.lock().unwrap(),
        [
            format!("retry coder {session}"),
            format!("skip coder {session}")
        ]
    );

    let uri = "/v1/agents/coder/sessions/inbox/retry";
    let (status, _) = call(&s.app, Method::POST, uri, Some(OPERATOR), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn stop_reaches_broker_before_runtime() {
    let s = setup();
    let chain = CorrelationId::new();
    for action in ["stop", "resume"] {
        let uri = format!("/v1/chains/{chain}/{action}");
        let (status, _) = call(&s.app, Method::POST, &uri, Some(OPERATOR), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    assert_eq!(
        *s.log.0.lock().unwrap(),
        [
            format!("stop {chain}"),
            format!("abort {chain}"),
            format!("resume {chain}")
        ]
    );
    let (status, _) = call(
        &s.app,
        Method::POST,
        "/v1/chains/42/stop",
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn disabling_and_deleting_reach_registry_before_runtime() {
    let s = setup();
    for (method, uri) in [
        (Method::POST, "/v1/agents/coder/disable"),
        (Method::POST, "/v1/agents/coder/enable"),
        (Method::DELETE, "/v1/agents/coder"),
    ] {
        let (status, _) = call(&s.app, method, uri, Some(OPERATOR), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{uri}");
    }
    assert_eq!(
        *s.log.0.lock().unwrap(),
        [
            "disable @coder",
            "abort @coder: the agent was disabled",
            "enable @coder",
            "deliver @coder",
            "delete @coder",
            "abort @coder: the agent was deleted",
        ]
    );
    let (status, _) = call(
        &s.app,
        Method::POST,
        "/v1/agents/coder/disable",
        Some(AGENT),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_operator_learns_that_the_chain_is_stopped() {
    let s = setup();
    let message = json!({ "to": "coder", "body": "hi", "subject": null,
                          "task_id": null, "in_reply_to": null });
    let send = |token| {
        call(
            &s.app,
            Method::POST,
            "/v1/messages",
            Some(token),
            Some(message.clone()),
        )
    };

    let (_, sent) = send(OPERATOR).await;
    assert_eq!(sent["chain_stopped"], false);
    let uri = format!("/v1/chains/{}/stop", s.broker.chain);
    call(&s.app, Method::POST, &uri, Some(OPERATOR), None).await;
    let (status, sent) = send(OPERATOR).await;
    assert_eq!(
        (status, &sent["chain_stopped"]),
        (StatusCode::CREATED, &json!(true))
    );
    assert_eq!(sent["body"], "hi");
}

#[tokio::test]
async fn runs_are_listed_by_agent_and_chain() {
    let s = setup();
    let (status, body) = call(
        &s.app,
        Method::GET,
        "/v1/runs?agent=coder",
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
    assert_eq!(*s.log.0.lock().unwrap(), [r#"runs Some("coder") None"#]);

    let (status, _) = call(
        &s.app,
        Method::GET,
        "/v1/runs?chain=42",
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let uri = format!("/v1/runs/{}", RunId::new());
    let (status, _) = call(&s.app, Method::GET, &uri, Some(OPERATOR), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&s.app, Method::GET, "/v1/runs", Some(AGENT), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn spend_sums_by_filter_and_by_chain() {
    let s = setup();
    let task = TaskId::new();
    let uri = format!("/v1/runs/spend?session=task-{task}&since=2026-12-08T00:00:00Z");
    let (status, body) = call(&s.app, Method::GET, &uri, Some(OPERATOR), None).await;
    assert_eq!(
        (status, body),
        (
            StatusCode::OK,
            json!({ "runs": 2, "failed": 1, "cost_micros": 1500 })
        )
    );
    let chain = CorrelationId::new();
    let uri = format!("/v1/chains/{chain}/spend");
    let (status, body) = call(&s.app, Method::GET, &uri, Some(OPERATOR), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cost_limit_micros"], 5_000_000);
    assert_eq!(
        *s.log.0.lock().unwrap(),
        [
            format!(r#"spend Some("task-{task}") Some("2026-12-08T00:00:00Z")"#),
            format!("chain spend {chain}"),
        ]
    );

    for uri in [
        "/v1/runs/spend?since=yesterday",
        "/v1/runs/spend?session=42",
    ] {
        let (status, _) = call(&s.app, Method::GET, uri, Some(OPERATOR), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
    }
    let (status, _) = call(&s.app, Method::GET, "/v1/runs/spend", Some(AGENT), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn tasks_are_listed_by_status() {
    let s = setup();
    let (status, body) = call(
        &s.app,
        Method::GET,
        "/v1/tasks?status=needs_human",
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
    let (status, body) = call(
        &s.app,
        Method::GET,
        "/v1/tasks?status=waiting",
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!(
        (status, body["kind"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_input"))
    );
}

#[tokio::test]
async fn conversations_page_and_mark_read() {
    let s = setup();
    let (status, body) = call(
        &s.app,
        Method::GET,
        "/v1/conversations",
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
    let before = MessageId::new();
    let (status, _) = call(
        &s.app,
        Method::GET,
        &format!(
            "/v1/conversations/coder/messages?chain={}&before={before}",
            CorrelationId::new()
        ),
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &s.app,
        Method::POST,
        "/v1/conversations/coder/read",
        Some(OPERATOR),
        Some(json!({ "up_to": before })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(
        &s.app,
        Method::GET,
        "/v1/conversations/coder/threads",
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
    let (status, _) = call(&s.app, Method::GET, "/v1/conversations", Some(AGENT), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_transcript_is_for_the_operator() {
    let s = setup();
    let uri = format!("/v1/runs/{}/transcript", RunId::new());
    let (status, body) = call(&s.app, Method::GET, &uri, Some(OPERATOR), None).await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
    let (status, _) = call(&s.app, Method::GET, &uri, Some(AGENT), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A request as the browser sends it: the session cookie and, maybe, an Origin.
async fn browser(
    app: &Router,
    method: Method,
    uri: &str,
    origin: Option<&str>,
) -> axum::response::Response {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "dash.example.com")
        .header("cookie", format!("theme=dark; sona_session={SESSION}"));
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    app.clone()
        .oneshot(request.body(HttpBody::empty()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_credential_opens_a_session_cookie() {
    let s = setup();
    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/session")
        .header("content-type", "application/json")
        .body(HttpBody::from(
            json!({ "credential": OPERATOR }).to_string(),
        ))
        .unwrap();
    let response = s.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        cookie.starts_with(&format!("sona_session={SESSION};")),
        "{cookie}"
    );
    for attribute in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/v1"] {
        assert!(cookie.contains(attribute), "{cookie}");
    }

    let (status, _) = call(
        &s.app,
        Method::POST,
        "/v1/session",
        None,
        Some(json!({ "credential": AGENT })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_session_reads_freely_but_changes_only_from_our_origin() {
    let s = setup();
    let response = browser(&s.app, Method::GET, "/v1/session", None).await;
    assert_eq!(response.status(), StatusCode::OK);

    let uri = format!("/v1/chains/{}/stop", CorrelationId::new());
    for origin in [
        None,
        Some("https://evil.example"),
        Some("https://dash.example.com.evil"),
    ] {
        let response = browser(&s.app, Method::POST, &uri, origin).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin:?}");
    }
    let response = browser(&s.app, Method::POST, &uri, Some("https://dash.example.com")).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let response = browser(&s.app, Method::DELETE, "/v1/session", None).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let cleared = response.headers()["set-cookie"].to_str().unwrap();
    assert!(cleared.starts_with("sona_session=;") && cleared.contains("Max-Age=0"));
}

#[tokio::test]
async fn a_card_needs_a_model_pi_has() {
    let s = setup();
    let (status, body) = call(&s.app, Method::GET, "/v1/models", Some(OPERATOR), None).await;
    assert_eq!(
        (status, body[0]["provider"].as_str()),
        (StatusCode::OK, Some("p"))
    );
    let (status, _) = call(&s.app, Method::GET, "/v1/models", Some(AGENT), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let card = json!({"alias": "coder", "title": "", "model": {"provider": "p", "id": "typo"},
                      "access": [], "allow_message_to": [], "prompt": ""});
    let (status, body) = call(
        &s.app,
        Method::POST,
        "/v1/agents",
        Some(OPERATOR),
        Some(card.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["detail"].as_str().unwrap().contains("p/typo"),
        "{body}"
    );

    let mut edit = card;
    edit["version"] = json!(2);
    let (status, _) = call(
        &s.app,
        Method::PUT,
        "/v1/agents/coder",
        Some(OPERATOR),
        Some(edit),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_file_goes_up_as_its_bytes() {
    let s = setup();
    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/files?name=calc.js")
        .header("authorization", format!("Bearer {OPERATOR}"))
        .header("content-type", "text/javascript")
        .body(HttpBody::from("1+1;"))
        .unwrap();
    let response = s.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let file: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        (file["name"].as_str(), file["size"].as_u64()),
        (Some("calc.js"), Some(4))
    );
}

#[tokio::test]
async fn a_downloaded_file_never_runs_as_our_page() {
    let s = setup();
    let get = |id: String| {
        let request = Request::builder()
            .uri(format!("/v1/files/{id}"))
            .header("authorization", format!("Bearer {OPERATOR}"))
            .body(HttpBody::empty())
            .unwrap();
        s.app.clone().oneshot(request)
    };
    let id_ending = |even: bool| loop {
        let id = FileId::new().to_string();
        if id.ends_with(['0', '2', '4', '6', '8']) == even {
            break id;
        }
    };

    let page = get(id_ending(false)).await.unwrap();
    let headers = page.headers();
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename*=UTF-8''%D0%BE%D1%82%D1%87%D1%91%D1%82%201.html"
    );
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert!(
        headers["content-security-policy"]
            .to_str()
            .unwrap()
            .starts_with("sandbox")
    );

    let picture = get(id_ending(true)).await.unwrap();
    assert_eq!(picture.headers()["content-type"], "image/png");
    assert!(
        picture.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("inline")
    );
}

#[tokio::test]
async fn schedules_are_created_and_listed_by_the_operator() {
    let s = setup();
    let schedule = json!({ "agent": "coder", "cron": "0 9 * * *", "body": "Report." });
    let (status, body) = call(
        &s.app,
        Method::POST,
        "/v1/schedules",
        Some(OPERATOR),
        Some(schedule.clone()),
    )
    .await;
    assert_eq!(
        (status, body["timezone"].as_str()),
        (StatusCode::CREATED, Some("UTC"))
    );
    let (status, _) = call(
        &s.app,
        Method::POST,
        "/v1/schedules",
        Some(AGENT),
        Some(schedule),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = call(&s.app, Method::GET, "/v1/schedules", Some(OPERATOR), None).await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
    let uri = format!("/v1/schedules/{}", ScheduleId::new());
    let (status, _) = call(&s.app, Method::DELETE, &uri, Some(OPERATOR), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_agents_memory_is_its_own_by_token_and_any_for_the_operator() {
    let s = setup();
    let (status, body) = call(
        &s.app,
        Method::POST,
        "/v1/memory",
        Some(AGENT),
        Some(json!({ "text": "fact" })),
    )
    .await;
    assert_eq!(
        (status, body["agent"].as_str()),
        (StatusCode::CREATED, Some("coder"))
    );
    // Whose memory comes from the token, not from the path.
    let (_, body) = call(&s.app, Method::GET, "/v1/memory?q=fact", Some(AGENT), None).await;
    assert_eq!(body["detail"], "search @coder fact");
    let (_, body) = call(
        &s.app,
        Method::GET,
        "/v1/agents/manager/memory",
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!(body["detail"], "list @manager");
    let uri = format!("/v1/agents/manager/memory/{}", MemoryId::new());
    let (_, body) = call(&s.app, Method::DELETE, &uri, Some(OPERATOR), None).await;
    assert_eq!(body["detail"], "delete @manager");
}

#[tokio::test]
async fn a_card_names_only_skills_the_library_has() {
    let s = setup();
    let card = |skills: Value| {
        json!({"alias": "coder", "title": "", "model": {"provider": "p", "id": "m"},
               "access": [], "allow_message_to": [], "prompt": "", "skills": skills})
    };
    let (status, _) = call(
        &s.app,
        Method::POST,
        "/v1/agents",
        Some(OPERATOR),
        Some(card(json!(["csv-export"]))),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = call(
        &s.app,
        Method::POST,
        "/v1/agents",
        Some(OPERATOR),
        Some(card(json!(["ghost"]))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["detail"].as_str().unwrap().contains("ghost"));
}

#[tokio::test]
async fn an_adapters_credential_is_shown_when_issued() {
    let s = setup();
    let adapter = json!({ "alias": "github", "title": "Issues", "allow_message_to": ["coder"] });
    let (status, body) = call(
        &s.app,
        Method::POST,
        "/v1/adapters",
        Some(OPERATOR),
        Some(adapter.clone()),
    )
    .await;
    assert_eq!(
        (status, body["credential"].as_str()),
        (StatusCode::CREATED, Some("sona_plane_ad_test"))
    );
    let (status, _) = call(
        &s.app,
        Method::POST,
        "/v1/adapters",
        Some(AGENT),
        Some(adapter.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &s.app,
        Method::PUT,
        "/v1/adapters/gitlab",
        Some(OPERATOR),
        Some(adapter),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn pages_and_searches_go_through_the_web_component() {
    let s = setup();
    let (status, body) = call(
        &s.app,
        Method::POST,
        "/v1/web/fetch",
        Some(AGENT),
        Some(json!({ "url": "https://docs.rs", "offset": 20 })),
    )
    .await;
    assert_eq!(
        (status, body["url"].as_str(), body["offset"].as_u64()),
        (StatusCode::OK, Some("https://docs.rs"), Some(20))
    );
    let (_, body) = call(
        &s.app,
        Method::POST,
        "/v1/web/search",
        Some(AGENT),
        Some(json!({ "query": "serde" })),
    )
    .await;
    assert_eq!(body["detail"], "searched serde");
}

#[tokio::test]
async fn links_change_by_one_call_of_the_operator() {
    let s = setup();
    let edit = json!({
        "allow": [{ "from": "coder", "to": "manager" }],
        "revoke": [{ "from": "github", "to": "coder" }, { "from": "coder", "to": "user" }],
    });
    let (status, _) = call(
        &s.app,
        Method::PATCH,
        "/v1/links",
        Some(OPERATOR),
        Some(edit.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(*s.log.0.lock().unwrap(), ["links +1 -2"]);
    let (status, _) = call(&s.app, Method::PATCH, "/v1/links", Some(AGENT), Some(edit)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let bad = json!({ "allow": [{ "from": "Not An Alias", "to": "coder" }] });
    let (status, _) = call(
        &s.app,
        Method::PATCH,
        "/v1/links",
        Some(OPERATOR),
        Some(bad),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// A request to the key proxy, the way Pi's SDKs send it.
async fn model_call(
    app: &Router,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, String) {
    let mut request = Request::builder().method(Method::POST).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(HttpBody::from("{\"stream\":true}")).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn model_requests_pass_through_with_the_token_where_the_key_goes() {
    let s = setup();
    let (status, headers, body) = model_call(
        &s.app,
        "/v1/llm/opencode-go/v1/messages?beta=true",
        &[
            ("x-api-key", AGENT),
            ("x-sona-model", "glm-5.3"),
            ("anthropic-version", "2023-06-01"),
            ("content-type", "application/json"),
            ("cookie", "sona_session=x"),
            ("accept-encoding", "gzip"),
        ],
    )
    .await;
    // The answer comes back as it was, minus what belongs to the connection.
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body, "data: one\n\ndata: two\n\n");
    assert_eq!(headers["content-type"], "text/event-stream");
    assert_eq!(headers["x-request-id"], "r1");
    assert!(headers.get("set-cookie").is_none());

    let (caller, request) = s.models.requests.lock().unwrap().remove(0);
    assert_eq!(caller.alias(), &alias("coder"));
    assert_eq!(
        (request.provider.as_str(), request.model.as_str()),
        ("opencode-go", "glm-5.3")
    );
    assert_eq!(request.path, "v1/messages?beta=true");
    assert_eq!(request.key_header, KeyHeader::XApiKey);
    assert_eq!(request.body.as_ref(), b"{\"stream\":true}");
    // The token, the cookie and our header stay here.
    let names: Vec<&str> = request.headers.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["anthropic-version", "content-type"]);

    // OpenAI-compatible SDKs send it as a bearer token.
    let (status, _, _) = model_call(
        &s.app,
        "/v1/llm/opencode-go/chat/completions",
        &[
            ("authorization", &format!("Bearer {AGENT}")),
            ("x-sona-model", "glm-5.3"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, request) = s.models.requests.lock().unwrap().remove(0);
    assert_eq!(request.key_header, KeyHeader::Bearer);
    assert_eq!(request.path, "chat/completions");
}

#[tokio::test]
async fn model_requests_need_a_token_and_the_model_header() {
    let s = setup();
    let uri = "/v1/llm/opencode-go/chat/completions";
    let (status, _, _) = model_call(&s.app, uri, &[("x-sona-model", "glm-5.3")]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = model_call(
        &s.app,
        uri,
        &[
            ("x-api-key", "sona_plane_rt_forged"),
            ("x-sona-model", "glm-5.3"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, body) = model_call(&s.app, uri, &[("x-api-key", AGENT)]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("x-sona-model"), "{body}");
    // The proxy's refusal reaches Pi as it is.
    let (status, _, _) = model_call(
        &s.app,
        uri,
        &[("x-api-key", AGENT), ("x-sona-model", "other")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(s.models.requests.lock().unwrap().is_empty());
}
