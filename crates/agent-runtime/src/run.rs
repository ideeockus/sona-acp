//! One Run: issue a token, start Pi, deliver messages until it settles, clean up.

use crate::context::{notification, run_context};
use crate::launcher::{Mount, RunSpec};
use crate::rpc::{Command, CommandWriter, Event, EventReader};
use crate::runtime::{Active, Inner, ProviderKey};
use control_plane_common::broker::{InboxBatch, Message};
use control_plane_common::journal::{Component, Event as JournalEvent, Outcome};
use control_plane_common::layout::{EXTENSION_DIR, PI_DIR, SESSIONS_DIR, SKILLS_DIR, WORKDIR};
use control_plane_common::registry::{AgentCard, AgentState, ModelRef, Secret};
use control_plane_common::runtime::{ActiveRun, MODEL_HEADER, RunOutcome, RunRecord, Usage};
use control_plane_common::{
    Alias, Caller, CorrelationId, Error, MessageId, Result, RunId, SessionKey, TaskId, Timestamp,
};
use std::collections::HashSet;

/// Where Pi finds the Run token: our extension reads it, and `models.json` names it
/// as the key for the key proxy (D127).
const RUN_TOKEN_ENV: &str = "SONA_PLANE_RUN_TOKEN";
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

/// Pi closed its output before the Run's work was done.
const EXITED_EARLY: &str = "Pi exited before settling";
/// The exit code of a process killed by SIGKILL.
const KILLED: i32 = 137;
/// How long an aborted Pi has to settle before it is killed.
const ABORT_GRACE: Duration = Duration::from_secs(30);

type Commands = CommandWriter<Box<dyn AsyncWrite + Send + Unpin>>;
type Events = EventReader<Box<dyn AsyncRead + Send + Unpin>>;

/// How Pi stopped talking.
enum Ended {
    /// It settled; the newest message it was told about.
    Settled(MessageId),
    /// Pi was aborted, for the reason given to the stop (D27, D101).
    Stopped,
}

/// The signal to abort a Run, with why. The first reason given wins.
#[derive(Default)]
pub(crate) struct Stop {
    notify: Notify,
    reason: OnceLock<String>,
}

impl Stop {
    pub(crate) fn signal(&self, reason: &str) {
        let _ = self.reason.set(reason.to_owned());
        self.notify.notify_one();
    }

    fn reason(&self) -> &str {
        self.reason.get().map_or("stopped", String::as_str)
    }
}

/// What one Run is about.
struct Run {
    /// The agent as it acts in this Run: its alias, `run_id` and chain.
    caller: Caller,
    /// The card as it was when the Run began: a later edit applies to the next (D95).
    card: AgentCard,
    card_version: u32,
    batch: InboxBatch,
    run_id: RunId,
    correlation_id: CorrelationId,
    /// Per-Run files, removed afterwards (D81).
    dir: PathBuf,
}

impl Run {
    fn task_id(&self) -> Option<TaskId> {
        match self.batch.session {
            SessionKey::Task(id) => Some(id),
            SessionKey::Chain(_) => None,
        }
    }
}

impl Inner {
    /// Runs Pi for one batch. On success the session's cursor moves past everything
    /// the Run was told about (D49); on failure or a stop the messages stay unread.
    pub(crate) async fn run(&self, agent: &Alias, batch: InboxBatch, wake: &Notify) -> Result<()> {
        let run_id = RunId::new();
        // The Run continues the chain of the message that triggered it (D41).
        let correlation_id = batch
            .messages
            .first()
            .map(|m| m.correlation_id)
            .ok_or_else(|| Error::Internal("empty batch".to_owned()))?;
        let current = match self.directory.record(agent).await {
            Ok(current) if current.state == AgentState::Active => current,
            // Disabled or deleted since Broker gave the batch: nothing to run (D96).
            Ok(_) | Err(Error::NotFound(_)) => return Ok(()),
            Err(error) => return Err(error),
        };
        let run = Run {
            caller: Caller::Agent {
                alias: agent.clone(),
                run_id,
                correlation_id,
            },
            card: current.card,
            card_version: current.version,
            batch,
            run_id,
            correlation_id,
            dir: self.config.data_dir.join("runs").join(run_id.to_string()),
        };

        // Visible to the aborts before checking the chain and the agent: the operator
        // changes them first, so either this check or the abort catches the Run (D27).
        let stop = Arc::new(Stop::default());
        let active = ActiveRun {
            agent: agent.clone(),
            run_id,
            session: run.batch.session,
            correlation_id,
            started_at: Timestamp::now(),
        };
        self.active().insert(
            agent.clone(),
            Active {
                run: active,
                stop: stop.clone(),
                model: run.card.model.clone(),
            },
        );
        let outcome = match self.admit(&run).await {
            Ok(true) => self.issue_and_drive(&run, wake, &stop).await.map(Some),
            Ok(false) => Ok(None),
            Err(error) => Err(error),
        };
        self.active().remove(agent);

        match outcome {
            Ok(Some(Ended::Settled(last))) => {
                self.inbox
                    .advance_cursor(agent, run.batch.session, last)
                    .await?;
                self.runs.finish(run_id, RunOutcome::Ok, None).await?;
                self.record(&run, "run_finished", Some(Outcome::Ok), None)
                    .await
            }
            Ok(Some(Ended::Stopped)) => {
                let reason = stop.reason();
                self.runs
                    .finish(run_id, RunOutcome::Stopped, Some(reason))
                    .await?;
                self.record(&run, "run_finished", None, Some(reason.to_owned()))
                    .await
            }
            // The chain or the agent was stopped, or a safeguard stopped the chain now:
            // nothing happened.
            Ok(None) => Ok(()),
            Err(error) => {
                let reason = error.to_string();
                // The Run may have failed before it was stored; then nothing is updated.
                self.runs
                    .finish(run_id, RunOutcome::Error, Some(&reason))
                    .await?;
                self.record(&run, "run_finished", Some(Outcome::Error), Some(reason))
                    .await?;
                Err(error)
            }
        }
    }

    /// Whether the chain may take the Run: it is not stopped, and no safeguard trips.
    /// A trip stops the chain until the operator resumes it (D100).
    async fn admit(&self, run: &Run) -> Result<bool> {
        if self.inbox.is_stopped(run.correlation_id).await? {
            return Ok(false);
        }
        match self.directory.record(run.caller.alias()).await {
            Ok(agent) if agent.state == AgentState::Active => {}
            Ok(_) | Err(Error::NotFound(_)) => return Ok(false),
            Err(error) => return Err(error),
        }
        let Some(reason) = self.tripped(run).await? else {
            return Ok(true);
        };
        self.inbox.halt_chain(run.correlation_id, &reason).await?;
        self.record(run, "chain_halted", None, Some(reason)).await?;
        Ok(false)
    }

    /// The safeguard this Run would break, if any (D100).
    async fn tripped(&self, run: &Run) -> Result<Option<String>> {
        let limits = &self.config.limits;
        let since = self.inbox.resumed_at(run.correlation_id).await?;
        let (runs, cost) = self.runs.chain_spent(run.correlation_id, since).await?;
        if runs >= limits.runs_per_chain {
            return Ok(Some(format!(
                "the chain reached its limit of {} Runs",
                limits.runs_per_chain
            )));
        }
        if let Some(reason) = self.over_budget(cost) {
            return Ok(Some(reason));
        }
        let window = i64::try_from(limits.wake_window.as_millis()).map_err(Error::internal)?;
        let window_start = Timestamp::from_unix_millis(Timestamp::now().as_unix_millis() - window)?;
        let agent = run.caller.alias();
        let wakes = self.runs.started_since(agent, window_start).await?;
        if wakes >= limits.wakes_per_window {
            return Ok(Some(format!(
                "{agent} reached its limit of {} wakes in {} minutes",
                limits.wakes_per_window,
                limits.wake_window.as_secs() / 60
            )));
        }
        Ok(None)
    }

    fn over_budget(&self, cost: u64) -> Option<String> {
        let limit = self.config.limits.cost_per_chain_micros;
        (cost >= limit).then(|| {
            format!(
                "the chain reached its limit of {} (spent {})",
                dollars(limit),
                dollars(cost)
            )
        })
    }

    /// Halts the chain mid-Run once its spending reaches the limit (D100); the reason,
    /// for the Run to stop with too.
    async fn halt_if_over_budget(&self, run: &Run) -> Result<Option<String>> {
        let since = self.inbox.resumed_at(run.correlation_id).await?;
        let (_, cost) = self.runs.chain_spent(run.correlation_id, since).await?;
        let Some(reason) = self.over_budget(cost) else {
            return Ok(None);
        };
        self.inbox.halt_chain(run.correlation_id, &reason).await?;
        self.record(run, "chain_halted", None, Some(reason.clone()))
            .await?;
        Ok(Some(reason))
    }

    /// Records the start, issues the token and runs Pi; the token dies with the Run.
    async fn issue_and_drive(&self, run: &Run, wake: &Notify, stop: &Stop) -> Result<Ended> {
        let agent = run.caller.alias();
        self.runs
            .begin(&RunRecord {
                run_id: run.run_id,
                agent: agent.clone(),
                card_version: run.card_version,
                session: run.batch.session,
                correlation_id: run.correlation_id,
                started_at: Timestamp::now(),
                finished_at: None,
                outcome: RunOutcome::Running,
                reason: None,
                usage: Usage::default(),
            })
            .await?;
        self.record(run, "run_started", None, None).await?;
        let token = self
            .credentials
            .issue_run_token(agent, run.run_id, run.correlation_id)
            .await?;
        let outcome = self.drive(run, &token, wake, stop).await;

        // Whatever happened, the token dies with the Run (D24).
        let revoked = self.credentials.revoke_run_token(run.run_id).await;
        // Nothing secret is left there once the token is revoked, so a failed removal is harmless.
        let _ = tokio::fs::remove_dir_all(&run.dir).await;
        outcome.and_then(|ended| revoked.map(|()| ended))
    }

    /// Starts Pi and talks to it.
    async fn drive(&self, run: &Run, token: &Secret, wake: &Notify, stop: &Stop) -> Result<Ended> {
        let agent_dir = self.agent_dir(&run.card.alias);
        let work = agent_dir.join("work");
        let sessions = agent_dir.join("sessions");
        let pi_dir = run.dir.join("pi");
        for dir in [&work, &sessions] {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(Error::internal)?;
        }
        self.prepare_run_pi_dir(&pi_dir, &run.card.model).await?;

        let context = run_context(
            &run.card.alias,
            run.batch.session,
            run.correlation_id,
            &self.addressees(&run.card).await,
        );
        let mount = |host: &Path, inside: &str, read_only| Mount {
            host: host.to_path_buf(),
            inside: inside.to_owned(),
            read_only,
        };
        let mut spec = RunSpec {
            name: format!("sona-run-{}", run.run_id),
            args: self.pi_args(run, context),
            env: self.pi_env(run, token),
            mounts: vec![
                mount(&work, WORKDIR, false),
                mount(&sessions, SESSIONS_DIR, false),
                mount(&pi_dir, PI_DIR, false),
                mount(&self.config.extension, EXTENSION_DIR, true),
            ],
        };
        // Only the card's skills the library has enabled, each on its own (D109).
        for (name, dir) in self.skills.enabled(&run.card.skills).await? {
            let inside = format!("{SKILLS_DIR}/{name}");
            spec.args.extend(["--skill".to_owned(), inside.clone()]);
            spec.mounts.push(mount(&dir, &inside, true));
        }

        let launched = self.launcher.start(spec).await?;
        let mut commands = CommandWriter::new(launched.stdin);
        let mut events = EventReader::new(launched.stdout);
        let mut process = launched.process;

        let talked = self
            .converse(run, &mut commands, &mut events, wake, stop)
            .await;
        // Closing stdin lets a settled Pi exit; a broken one is killed.
        let _ = commands.close().await;
        if talked.is_err() {
            let _ = process.kill().await;
        }
        let exit = process.wait().await?;
        // SIGKILL on a Pi that stopped by itself: the kernel, at the memory limit (D113).
        if exit == Some(KILLED) && matches!(&talked, Err(Error::Internal(e)) if e == EXITED_EARLY) {
            return Err(Error::Internal(
                "Pi was killed (exit 137): most likely its container ran out of memory".to_owned(),
            ));
        }
        let ended = talked?;
        if exit != Some(0) {
            return Err(Error::Internal(format!("Pi exited with {exit:?}")));
        }
        Ok(ended)
    }

    /// Prompts Pi and follows it until `agent_settled`, steering in new messages
    /// of the same session as they arrive (D12) and aborting it on a stop (D27).
    async fn converse(
        &self,
        run: &Run,
        commands: &mut Commands,
        events: &mut Events,
        wake: &Notify,
        stop: &Stop,
    ) -> Result<Ended> {
        let messages = &run.batch.messages;
        commands
            .send(&Command::Prompt {
                message: notification(messages),
            })
            .await?;
        let mut delivered: HashSet<MessageId> = messages.iter().map(|m| m.id).collect();
        let mut last = newest(messages)?;
        // How the model's latest answer ended. Pi retries the provider itself and settles
        // normally when it gives up, so this is how a failed model reaches us (D77).
        let mut model_error = None;
        let mut stopping = false;
        // An abort before Pi starts working is a no-op, and the prompt would run anyway:
        // a stop that early is sent once Pi starts (D27).
        let mut working = false;
        let tools = run.card.tools();
        let run_time = self.config.limits.run_time;
        // Past it the Run is aborted; once aborting, past it Pi is killed.
        let mut deadline = Instant::now() + run_time;
        // A Run out of time fails rather than stops: its messages are retried after a
        // pause and the session ends stuck, instead of a new Run starting at once.
        let mut timed_out = None;

        loop {
            tokio::select! {
                event = events.next() => match event? {
                    Some(Event::MessageEnd { message }) if message.role == "assistant" => {
                        model_error = message.model_error();
                        if let Some(usage) = &message.usage {
                            self.runs.add_usage(run.run_id, usage.to_usage()).await?;
                            if !stopping && let Some(reason) = self.halt_if_over_budget(run).await? {
                                stop.signal(&reason);
                                abort(commands, working, &mut stopping, &mut deadline).await?;
                            }
                        }
                    }
                    Some(Event::AgentStart) => {
                        working = true;
                        if stopping {
                            commands.send(&Command::Abort).await?;
                        }
                    }
                    Some(Event::AgentSettled) if stopping => {
                        return match timed_out {
                            Some(reason) => Err(Error::Internal(reason)),
                            None => Ok(Ended::Stopped),
                        };
                    }
                    Some(Event::AgentSettled) => {
                        return match model_error {
                            Some(error) => Err(Error::Internal(format!("the model failed: {error}"))),
                            None => Ok(Ended::Settled(last)),
                        };
                    }
                    // Anything in the container can print to Pi's stdout (G13): only a
                    // tool the agent has becomes a Journal record in Runtime's name.
                    Some(Event::ToolExecutionEnd { tool_name, is_error, .. })
                        if tools.contains(&tool_name.as_str()) =>
                    {
                        let result = if is_error { Outcome::Error } else { Outcome::Ok };
                        self.record(run, &tool_name, Some(result), None).await?;
                    }
                    Some(Event::Response { success: false, command, error, .. }) => {
                        let error = error.unwrap_or_default();
                        return Err(Error::Internal(format!("Pi refused {command}: {error}")));
                    }
                    Some(_) => {}
                    None => return Err(Error::Internal(EXITED_EARLY.to_owned())),
                },
                () = stop.notify.notified(), if !stopping => {
                    abort(commands, working, &mut stopping, &mut deadline).await?;
                }
                () = sleep_until(deadline) => {
                    if stopping {
                        return Err(Error::Internal(format!(
                            "Pi did not stop within {} s of the abort",
                            ABORT_GRACE.as_secs()
                        )));
                    }
                    timed_out = Some(format!(
                        "the Run reached its limit of {} minutes",
                        run_time.as_secs() / 60
                    ));
                    abort(commands, working, &mut stopping, &mut deadline).await?;
                }
                () = wake.notified(), if !stopping => {
                    let fresh: Vec<Message> = self
                        .inbox
                        .unread_in(run.caller.alias(), run.batch.session)
                        .await?
                        .into_iter()
                        .filter(|m| !delivered.contains(&m.id))
                        .collect();
                    // Mail for other sessions waits for its own Run (D57).
                    if !fresh.is_empty() {
                        commands
                            .send(&Command::Steer { message: notification(&fresh) })
                            .await?;
                        last = newest(&fresh)?;
                        delivered.extend(fresh.iter().map(|m| m.id));
                    }
                }
            }
        }
    }

    /// Pi's command line for this agent and session, in container paths (D62, D80).
    fn pi_args(&self, run: &Run, context: String) -> Vec<String> {
        let card = &run.card;
        [
            "--mode",
            "rpc",
            "--model",
            &format!("{}/{}", card.model.provider, card.model.id),
            "--session-dir",
            SESSIONS_DIR,
            "--session-id",
            &run.batch.session.to_string(),
            "--system-prompt",
            &card.prompt,
            "--append-system-prompt",
            &context,
            // The model sees only granted tools; Gateway checks every call anyway (D22).
            "--tools",
            &card.tools().join(","),
            "--no-extensions",
            "-e",
            EXTENSION_DIR,
            "--no-skills",
            "--no-context-files",
            "--no-approve",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    /// The complete environment of Pi: nothing comes from the host (spec §5.4).
    fn pi_env(&self, run: &Run, token: &Secret) -> Vec<(String, String)> {
        let session = run.batch.session.to_string();
        let mut env: Vec<(String, String)> = [
            (RUN_TOKEN_ENV, token.expose()),
            ("SONA_PLANE_API_URL", &self.config.api_url),
            // What `read_messages` reads, so the model never has to copy it (D78).
            ("SONA_PLANE_SESSION", &session),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .to_vec();
        env.extend(self.pi_home_env());
        env
    }

    /// What every Pi gets, a Run or not: its own directory and no calls home.
    pub(crate) fn pi_home_env(&self) -> Vec<(String, String)> {
        [
            ("PI_CODING_AGENT_DIR", PI_DIR),
            ("HOME", PI_DIR),
            ("PI_OFFLINE", "1"),
            ("PI_SKIP_VERSION_CHECK", "1"),
            ("PI_TELEMETRY", "0"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .to_vec()
    }

    /// Pi's directory for a Run (D62), with a `models.json` that sends each of our
    /// providers to the key proxy (D127).
    async fn prepare_run_pi_dir(&self, pi_dir: &Path, model: &ModelRef) -> Result<()> {
        tokio::fs::create_dir_all(pi_dir)
            .await
            .map_err(Error::internal)?;
        let operators = match &self.config.models_json {
            Some(path) => {
                let text = tokio::fs::read_to_string(path)
                    .await
                    .map_err(Error::internal)?;
                serde_json::from_str(&text)
                    .map_err(|e| Error::Internal(format!("{}: {e}", path.display())))?
            }
            None => serde_json::json!({}),
        };
        let models = through_proxy(
            operators,
            &self.config.providers,
            &self.config.api_url,
            model,
        )?;
        tokio::fs::write(pi_dir.join("models.json"), models.to_string())
            .await
            .map_err(Error::internal)
    }

    /// Pi's directory as the operator's `models.json` leaves it: for Pi that lists
    /// models (D104).
    pub(crate) async fn prepare_pi_dir(&self, pi_dir: &Path) -> Result<()> {
        tokio::fs::create_dir_all(pi_dir)
            .await
            .map_err(Error::internal)?;
        if let Some(models) = &self.config.models_json {
            tokio::fs::copy(models, pi_dir.join("models.json"))
                .await
                .map_err(Error::internal)?;
        }
        Ok(())
    }

    /// The agent's allowed recipients, with titles for those who are agents.
    async fn addressees(&self, card: &AgentCard) -> Vec<(Alias, Option<String>)> {
        let mut addressees = Vec::new();
        for alias in &card.allow_message_to {
            let title = self.directory.agent(alias).await.ok().map(|c| c.title);
            addressees.push((alias.clone(), title));
        }
        addressees
    }

    async fn record(
        &self,
        run: &Run,
        action: &str,
        result: Option<Outcome>,
        reason: Option<String>,
    ) -> Result<()> {
        self.journal
            .record(JournalEvent {
                result,
                reason,
                task_id: run.task_id(),
                ..JournalEvent::new(&run.caller, Component::Runtime, action)
            })
            .await
    }
}

/// The operator's `models.json` with each of our providers sent to the key proxy:
/// its address in place of the provider's, the Run token in place of the key, and
/// the agent's model named in every request (D127). A model's own address would go
/// around the proxy, so it is dropped: the proxy knows it from Pi's catalog.
fn through_proxy(
    mut models: serde_json::Value,
    providers: &[ProviderKey],
    api_url: &str,
    model: &ModelRef,
) -> Result<serde_json::Value> {
    use serde_json::{Map, Value, json};
    fn object<'a>(value: &'a mut Value, what: &str) -> Result<&'a mut Map<String, Value>> {
        value
            .as_object_mut()
            .ok_or_else(|| Error::Internal(format!("models.json: {what} is not an object")))
    }
    let all = object(&mut models, "the file")?
        .entry("providers")
        .or_insert_with(|| json!({}));
    let all = object(all, "providers")?;
    for provider in providers {
        let entry = all
            .entry(provider.provider.clone())
            .or_insert_with(|| json!({}));
        let entry = object(entry, &provider.provider)?;
        entry.insert(
            "baseUrl".to_owned(),
            json!(format!(
                "{}/v1/llm/{}",
                api_url.trim_end_matches('/'),
                provider.provider
            )),
        );
        entry.insert("apiKey".to_owned(), json!(format!("${RUN_TOKEN_ENV}")));
        if let Some(Value::Array(list)) = entry.get_mut("models") {
            for listed in list.iter_mut().filter_map(Value::as_object_mut) {
                listed.remove("baseUrl");
            }
        }
        if provider.provider == model.provider {
            let overrides = entry.entry("modelOverrides").or_insert_with(|| json!({}));
            let ours = object(overrides, "modelOverrides")?
                .entry(model.id.clone())
                .or_insert_with(|| json!({}));
            let headers = object(ours, &model.id)?
                .entry("headers")
                .or_insert_with(|| json!({}));
            object(headers, "headers")?.insert(MODEL_HEADER.to_owned(), json!(model.id));
        }
    }
    Ok(models)
}

/// Starts a stop: Pi is aborted now if it works, else once it starts (D27), and has
/// `ABORT_GRACE` to settle.
async fn abort(
    commands: &mut Commands,
    working: bool,
    stopping: &mut bool,
    deadline: &mut Instant,
) -> Result<()> {
    *stopping = true;
    *deadline = Instant::now() + ABORT_GRACE;
    if working {
        commands.send(&Command::Abort).await?;
    }
    Ok(())
}

fn dollars(micros: u64) -> String {
    format!("${:.2}", micros as f64 / 1e6)
}

fn newest(messages: &[Message]) -> Result<MessageId> {
    messages
        .last()
        .map(|m| m.id)
        .ok_or_else(|| Error::Internal("empty batch".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(provider: &str) -> ProviderKey {
        ProviderKey {
            provider: provider.to_owned(),
            variable: "KEY".to_owned(),
            key: Secret::new("real-key".to_owned()),
        }
    }

    #[test]
    fn models_json_sends_our_providers_through_the_proxy() {
        let operators = json!({ "providers": {
            "fake": {
                "baseUrl": "http://provider.test/v1",
                "api": "openai-completions",
                "apiKey": "$FAKE_KEY",
                "models": [{ "id": "fake-1", "baseUrl": "http://elsewhere.test/v1" }],
            },
            "local": { "baseUrl": "http://localhost:11434/v1", "apiKey": "ollama" },
        } });
        let model = ModelRef {
            provider: "fake".to_owned(),
            id: "fake-1".to_owned(),
        };
        let models = through_proxy(
            operators,
            &[key("fake"), key("anthropic")],
            "http://172.30.0.1:7700/",
            &model,
        )
        .unwrap();
        assert_eq!(
            models["providers"]["fake"],
            json!({
                "baseUrl": "http://172.30.0.1:7700/v1/llm/fake",
                "api": "openai-completions",
                "apiKey": "$SONA_PLANE_RUN_TOKEN",
                "models": [{ "id": "fake-1" }],
                "modelOverrides": { "fake-1": { "headers": { "x-sona-model": "fake-1" } } },
            })
        );
        // A built-in provider keeps its models; it is not the agent's, so no header.
        assert_eq!(
            models["providers"]["anthropic"],
            json!({
                "baseUrl": "http://172.30.0.1:7700/v1/llm/anthropic",
                "apiKey": "$SONA_PLANE_RUN_TOKEN",
            })
        );
        // Not ours: left as it is.
        assert_eq!(models["providers"]["local"]["apiKey"], "ollama");
        assert!(!models.to_string().contains("real-key"));
    }

    #[test]
    fn a_models_json_of_another_shape_is_refused() {
        let model = ModelRef {
            provider: "fake".to_owned(),
            id: "fake-1".to_owned(),
        };
        for broken in [
            json!([]),
            json!({ "providers": [] }),
            json!({ "providers": { "fake": 1 } }),
        ] {
            let result = through_proxy(broken.clone(), &[key("fake")], "http://api.test", &model);
            assert!(matches!(result, Err(Error::Internal(_))), "{broken}");
        }
    }
}
