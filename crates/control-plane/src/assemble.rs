//! Building every component from the configuration and wiring them together (D87).
//!
//! The order is the order of dependencies: Registry and Journal first, then those
//! that ask them, the background loops last.

use crate::config::{Config, SearchKind, Storage};
use crate::{Failure, database};
use control_plane_agent_journal::{Clock, FileJournal};
use control_plane_agent_memory::SqliteMemory;
use control_plane_agent_registry::SqliteRegistry;
use control_plane_agent_runtime::launcher::{ContainerUser, DockerLauncher};
use control_plane_agent_runtime::{Collaborators, ProviderKey, Runtime, RuntimeConfig};
use control_plane_api::Services;
use control_plane_common::Timestamp;
use control_plane_common::files::FileStorage;
use control_plane_common::journal::JournalWriter;
use control_plane_common::registry::{Credentials, Secret};
use control_plane_common::tasks::TaskManager;
use control_plane_file_storage::{NoFileStorage, S3Config, S3Store, SqliteFileStorage};
use control_plane_message_broker::SqliteBroker;
use control_plane_scheduler::SqliteScheduler;
use control_plane_skills::SqliteSkills;
use control_plane_task_manager::SqliteTaskManager;
use control_plane_tool_gateway::Gateway;
use control_plane_web::{Brave, HttpWeb, RenderConfig, Renderer, SearXng, SearchProvider};
use std::collections::BTreeMap;
use std::net::SocketAddr;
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
            tasks.clone(),
            journal.clone(),
        )
        .await?,
    );
    let skills =
        Arc::new(SqliteSkills::new(database(&data, "skills").await?, data.join("skills")).await?);
    let memory = Arc::new(
        SqliteMemory::new(
            database(&data, "memory").await?,
            registry.clone(),
            journal.clone(),
        )
        .await?,
    );
    let web = Arc::new(HttpWeb::new(
        registry.clone(),
        journal.clone(),
        search_provider(config.web.search, &config.web.searxng)?,
        renderer(&config).await?,
    )?);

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
        runs: runtime.clone(),
        models: runtime,
        tasks,
        journal,
        files,
        schedules,
        memory,
        skills,
        web,
    })
}

/// Lightpanda for pages that need JavaScript, when `[web]` names its image. Its proxy
/// listens on the API's address, and the browser reaches it the way agents reach the
/// API (D88).
async fn renderer(config: &Config) -> Result<Option<Renderer>, Failure> {
    let Some(image) = config.web.render_image.clone() else {
        return Ok(None);
    };
    let host = host_of(&config.api_url).ok_or("api_url has no host")?;
    Ok(Some(
        Renderer::start(RenderConfig {
            image,
            network: config.agent_network.clone(),
            listen: SocketAddr::new(
                config.listen.ip(),
                config.web.render_proxy_port.unwrap_or(0),
            ),
            reach_host: host.to_owned(),
        })
        .await?,
    ))
}

/// The host of an `http://host:port/...` address, brackets of an IPv6 one kept.
fn host_of(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    let host = match authority.strip_prefix('[') {
        Some(v6) => &authority[..v6.find(']')? + 2],
        None => authority.split(':').next()?,
    };
    (!host.is_empty()).then_some(host)
}

/// The search behind web_search, as `[web]` names it.
fn search_provider(
    kind: Option<SearchKind>,
    searxng: &str,
) -> Result<Option<Arc<dyn SearchProvider>>, Failure> {
    Ok(match kind {
        None => None,
        Some(SearchKind::Searxng) => Some(Arc::new(SearXng::new(searxng)?)),
        Some(SearchKind::Brave) => Some(Arc::new(Brave::new(required_env("SONA_BRAVE_API_KEY")?)?)),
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
            config.data_dir.display().to_string(),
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
            providers: providers(&config.providers)?,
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

/// Each provider's key, from the variable the configuration names. A missing one
/// fails the start.
fn providers(names: &BTreeMap<String, String>) -> Result<Vec<ProviderKey>, String> {
    names
        .iter()
        .map(|(provider, variable)| {
            Ok(ProviderKey {
                provider: provider.clone(),
                variable: variable.clone(),
                key: Secret::new(required_env(variable)?),
            })
        })
        .collect()
}

fn required_env(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is not set"))
}
