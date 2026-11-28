//! Building every component from the configuration and wiring them together (D87).
//!
//! The order is the order of dependencies: Registry and Journal first, then those
//! that ask them, the background loops last.

use crate::config::{Config, Storage};
use crate::{Failure, database};
use control_plane_agent_journal::{Clock, FileJournal};
use control_plane_agent_memory::SqliteMemory;
use control_plane_agent_registry::SqliteRegistry;
use control_plane_agent_runtime::launcher::{ContainerUser, DockerLauncher};
use control_plane_agent_runtime::{Collaborators, Runtime, RuntimeConfig};
use control_plane_api::Services;
use control_plane_common::Timestamp;
use control_plane_common::files::FileStorage;
use control_plane_common::journal::JournalWriter;
use control_plane_common::registry::Credentials;
use control_plane_common::tasks::TaskManager;
use control_plane_file_storage::{NoFileStorage, S3Config, S3Store, SqliteFileStorage};
use control_plane_message_broker::SqliteBroker;
use control_plane_scheduler::SqliteScheduler;
use control_plane_skills::SqliteSkills;
use control_plane_task_manager::SqliteTaskManager;
use control_plane_tool_gateway::Gateway;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Every component, built and started: Runtime follows Broker, Scheduler fires.
pub async fn assemble(config: Config) -> Result<Services, Failure> {
    let data = config.data_dir.clone();
    let clock: Clock = Arc::new(Timestamp::now);
    let journal = Arc::new(
        FileJournal::open(data.join("journal"), config.journal_retention_days, clock).await?,
    );
    let registry = Arc::new(SqliteRegistry::new(database(&data, "registry").await?).await?);
    let tasks = Arc::new(
        SqliteTaskManager::new(
            database(&data, "tasks").await?,
            registry.clone(),
            registry.clone(),
            journal.clone(),
        )
        .await?,
    );
    let files = file_storage(
        &data,
        config.storage.as_ref(),
        registry.clone(),
        tasks.clone(),
        journal.clone(),
    )
    .await?;
    let broker = Arc::new(
        SqliteBroker::new(
            database(&data, "broker").await?,
            registry.clone(),
            registry.clone(),
            registry.clone(),
            files.clone(),
            journal.clone(),
        )
        .await?,
    );
    let skills =
        Arc::new(SqliteSkills::new(database(&data, "skills").await?, data.join("skills")).await?);
    let memory =
        Arc::new(SqliteMemory::new(database(&data, "memory").await?, registry.clone()).await?);

    let runtime = runtime(
        config,
        registry.clone(),
        broker.clone(),
        journal.clone(),
        skills.clone(),
    )
    .await?;
    runtime.start().await?;

    let schedules = Arc::new(
        SqliteScheduler::new(
            database(&data, "scheduler").await?,
            broker.clone(),
            broker.clone(),
            registry.clone(),
            journal.clone(),
            Arc::new(Timestamp::now),
        )
        .await?,
    );
    schedules.start().await?;

    Ok(Services {
        credentials: registry.clone(),
        adapters: registry.clone(),
        gateway: Arc::new(Gateway::new(registry.clone(), journal.clone())),
        registry,
        broker: broker.clone(),
        delivery: broker,
        runs: runtime,
        tasks,
        journal,
        files,
        schedules,
        memory,
        skills,
    })
}

/// RustFS behind File Storage when `[storage]` is there; files are off otherwise.
async fn file_storage(
    data: &Path,
    storage: Option<&Storage>,
    credentials: Arc<dyn Credentials>,
    tasks: Arc<dyn TaskManager>,
    journal: Arc<dyn JournalWriter>,
) -> Result<Arc<dyn FileStorage>, Failure> {
    let Some(storage) = storage else {
        return Ok(Arc::new(NoFileStorage));
    };
    let objects = S3Store::connect(S3Config {
        endpoint: storage.endpoint.clone(),
        bucket: storage.bucket.clone(),
        access_key: required_env("SONA_S3_ACCESS_KEY")?,
        secret_key: required_env("SONA_S3_SECRET_KEY")?,
    })
    .await?;
    Ok(Arc::new(
        SqliteFileStorage::new(
            database(data, "files").await?,
            Arc::new(objects),
            credentials,
            tasks,
            journal,
        )
        .await?,
    ))
}

/// Agent Runtime with Pi in a container per Run, as the configuration says.
async fn runtime(
    config: Config,
    registry: Arc<SqliteRegistry>,
    broker: Arc<SqliteBroker>,
    journal: Arc<FileJournal>,
    skills: Arc<SqliteSkills>,
) -> Result<Arc<Runtime>, Failure> {
    let with = Collaborators {
        directory: registry.clone(),
        credentials: registry,
        inbox: broker,
        journal,
        launcher: Arc::new(DockerLauncher::new(
            config.agent_image,
            config.agent_network,
            ContainerUser::owner_of(&config.data_dir)?,
            config.container.to_resources(),
        )),
        skills,
    };
    let pool = database(&config.data_dir, "runtime").await?;
    let runtime = Runtime::new(
        RuntimeConfig {
            data_dir: config.data_dir,
            extension: config.extension,
            api_url: config.api_url,
            models_json: config.models_json,
            provider_env: provider_env(&config.provider_env)?,
            // Numbers to be tuned on the first real runs (D91).
            retry_delays: vec![Duration::from_secs(30), Duration::from_secs(120)],
            limits: config.limits.to_runtime(),
        },
        pool,
        with,
    )
    .await?;
    Ok(Arc::new(runtime))
}

/// Takes the named variables from our environment. A missing one fails the start.
fn provider_env(names: &[String]) -> Result<Vec<(String, String)>, String> {
    names
        .iter()
        .map(|name| Ok((name.clone(), required_env(name)?)))
        .collect()
}

fn required_env(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is not set"))
}
