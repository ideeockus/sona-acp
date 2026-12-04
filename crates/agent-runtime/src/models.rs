//! The models Pi can run with the control plane's keys and providers (D104).
//!
//! Pi knows its catalog, so a short-lived Pi answers. It runs like a Run, in the same
//! image, minus the agent, and with a stand-in for each key: Pi lists a provider only
//! when it has a key for it, and this Pi calls no model (D127).

use crate::launcher::{Mount, RunSpec};
use crate::rpc::{self, Command, CommandWriter, Event, EventReader, Upstream};
use crate::runtime::Inner;
use control_plane_common::layout::PI_DIR;
use control_plane_common::runtime::ModelInfo;
use control_plane_common::{Error, Result, RunId};
use std::path::Path;
use std::time::Duration;

/// Pi answers in a second or two; longer means a stuck Docker.
const ASK_TIMEOUT: Duration = Duration::from_secs(60);

/// What this Pi gets in place of each key.
const STAND_IN_KEY: &str = "sona-plane-no-key";

/// The APIs the key proxy carries: each takes its key in a header (D127).
const PROXIED_APIS: [&str; 3] = [
    "anthropic-messages",
    "openai-completions",
    "openai-responses",
];

/// Pi's models of our providers, each with where its requests go.
#[derive(Debug, Default)]
pub(crate) struct Catalog {
    models: Vec<(ModelInfo, Upstream)>,
}

impl Catalog {
    pub(crate) fn models(&self) -> Vec<ModelInfo> {
        self.models.iter().map(|(info, _)| info.clone()).collect()
    }

    pub(crate) fn upstream(&self, provider: &str, id: &str) -> Option<&Upstream> {
        self.models
            .iter()
            .find(|(info, _)| info.provider == provider && info.id == id)
            .map(|(_, upstream)| upstream)
    }
}

impl Inner {
    pub(crate) async fn read_models(&self) -> Result<Catalog> {
        // Pi writes its auth and model stores here; nothing in it outlives the answer.
        let pi_dir = self
            .config
            .data_dir
            .join("models")
            .join(RunId::new().to_string());
        self.prepare_pi_dir(&pi_dir).await?;
        let models = self.ask_pi(&pi_dir).await;
        let _ = tokio::fs::remove_dir_all(&pi_dir).await;
        // Pi may know more providers without a key, local ones say: only ours count.
        let ours = |(m, _): &(ModelInfo, Upstream)| {
            self.config
                .providers
                .iter()
                .any(|p| p.provider == m.provider)
        };
        let (models, other_api): (Vec<_>, Vec<_>) = models?
            .into_iter()
            .filter(ours)
            .partition(|(_, upstream)| PROXIED_APIS.contains(&upstream.api.as_str()));
        for (model, upstream) in other_api {
            tracing::warn!(
                provider = model.provider,
                model = model.id,
                api = upstream.api,
                "model left out: the key proxy does not carry its API"
            );
        }
        Ok(Catalog { models })
    }

    async fn ask_pi(&self, pi_dir: &Path) -> Result<Vec<(ModelInfo, Upstream)>> {
        let spec = RunSpec {
            name: format!("sona-models-{}", RunId::new()),
            args: ["--mode", "rpc", "--no-session"]
                .map(str::to_owned)
                .to_vec(),
            env: self
                .pi_home_env()
                .into_iter()
                .chain(
                    self.config
                        .providers
                        .iter()
                        .map(|p| (p.variable.clone(), STAND_IN_KEY.to_owned())),
                )
                .collect(),
            mounts: vec![Mount {
                host: pi_dir.to_path_buf(),
                inside: PI_DIR.to_owned(),
                read_only: false,
            }],
        };
        let launched = self.launcher.start(spec).await?;
        let mut commands = CommandWriter::new(launched.stdin);
        let mut events = EventReader::new(launched.stdout);
        let mut process = launched.process;

        let answer = tokio::time::timeout(ASK_TIMEOUT, async {
            commands.send(&Command::GetAvailableModels).await?;
            answer(&mut events).await
        })
        .await
        .unwrap_or_else(|_| {
            Err(Error::Internal(
                "Pi did not list its models in time".to_owned(),
            ))
        });
        let _ = commands.close().await;
        // Dropping the CLI would leave the container running: kill it by name.
        if answer.is_err() {
            let _ = process.kill().await;
        }
        let _ = process.wait().await;
        answer
    }
}

async fn answer<R: tokio::io::AsyncRead + Unpin>(
    events: &mut EventReader<R>,
) -> Result<Vec<(ModelInfo, Upstream)>> {
    loop {
        match events.next().await? {
            Some(Event::Response {
                command,
                success,
                error,
                data,
            }) if command == "get_available_models" => {
                return match (success, data) {
                    (true, Some(data)) => rpc::available_models(data),
                    _ => Err(Error::Internal(format!(
                        "Pi refused to list models: {}",
                        error.unwrap_or_default()
                    ))),
                };
            }
            Some(_) => {}
            None => return Err(Error::Internal("Pi exited without its models".to_owned())),
        }
    }
}
