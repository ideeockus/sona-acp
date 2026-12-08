//! The contract of Agent Runtime towards the operator.

use crate::{Alias, Caller, CorrelationId, Error, Result, RunId, SessionKey, Timestamp};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A Run in progress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveRun {
    pub agent: Alias,
    pub run_id: RunId,
    pub session: SessionKey,
    pub correlation_id: CorrelationId,
    pub started_at: Timestamp,
}

/// A model Pi can run with the control plane's keys and providers (D104).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub context_window: u64,
    /// As Pi prices it; zero when Pi does not know the price.
    pub price: Price,
}

/// US dollars per million tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
}

/// Tokens and money a Run spent, summed over the model's answers (D97).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens, cache reads and writes included.
    pub tokens_in: u64,
    pub tokens_out: u64,
    /// US dollars times a million, so sums stay exact.
    pub cost_micros: u64,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.tokens_in += other.tokens_in;
        self.tokens_out += other.tokens_out;
        self.cost_micros += other.cost_micros;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Running,
    Ok,
    Error,
    /// Aborted: its chain was stopped (D27) or its agent disabled or deleted (D101).
    Stopped,
}

/// A Run as Agent Runtime keeps it (D97).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: RunId,
    pub agent: Alias,
    /// The version of the agent's card the Run ran with (D95).
    pub card_version: u32,
    pub session: SessionKey,
    pub correlation_id: CorrelationId,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub outcome: RunOutcome,
    pub reason: Option<String>,
    pub usage: Usage,
}

/// One step of a Run as the model saw it, from Pi's session (D102). Our own shape, so
/// the UI does not depend on Pi's format.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub at: Timestamp,
    #[serde(flatten)]
    pub step: Step,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    /// What Runtime told the agent: the prompt, or mail delivered while it worked.
    Prompt {
        text: String,
        truncated: bool,
    },
    Thinking {
        text: String,
        truncated: bool,
    },
    Answer {
        text: String,
        truncated: bool,
    },
    ToolCall {
        tool: String,
        arguments: serde_json::Value,
    },
    ToolResult {
        tool: String,
        text: String,
        truncated: bool,
        is_error: bool,
    },
}

/// Which Runs to list or sum. Empty means all; a list is newest first either way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunFilter {
    pub agent: Option<Alias>,
    pub chain: Option<CorrelationId>,
    pub session: Option<SessionKey>,
    /// Runs started at or after it.
    pub since: Option<Timestamp>,
}

/// What the Runs that match a filter took, all of them rather than a page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spend {
    pub runs: u32,
    pub failed: u32,
    pub cost_micros: u64,
}

/// What a chain spent against its safeguards: counted since it began or was last
/// resumed, as the safeguards count it (D100).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainSpend {
    pub runs: u32,
    pub cost_micros: u64,
    /// When the chain was last resumed; none when it never was.
    pub since: Option<Timestamp>,
    pub runs_limit: u32,
    pub cost_limit_micros: u64,
}

/// What the operator asks of Agent Runtime. Exposed through the API.
#[async_trait]
pub trait RunControl: Send + Sync {
    /// The operator only. At most one per agent (D30).
    async fn active_runs(&self, caller: &Caller) -> Result<Vec<ActiveRun>>;

    /// Aborts the chain's active Runs (D27). Stop the chain in Broker first, so that
    /// nothing starts it again.
    async fn abort_chain(&self, caller: &Caller, chain: CorrelationId) -> Result<()>;

    /// Aborts the agent's Run, as when it is disabled or deleted (D101). The Run is
    /// kept as stopped with `reason`. Operator only.
    async fn abort_agent(&self, caller: &Caller, agent: &Alias, reason: &str) -> Result<()>;

    /// The newest Runs that match, at most a hundred. The operator only.
    async fn runs(&self, caller: &Caller, filter: RunFilter) -> Result<Vec<RunRecord>>;

    /// What every Run that matches spent. The operator only.
    async fn spend(&self, caller: &Caller, filter: RunFilter) -> Result<Spend>;

    /// What the chain spent against its safeguards. The operator only.
    async fn chain_spend(&self, caller: &Caller, chain: CorrelationId) -> Result<ChainSpend>;

    async fn run(&self, caller: &Caller, run_id: RunId) -> Result<RunRecord>;

    /// What the model saw and did in the Run, oldest first (D102). Empty when Pi
    /// wrote nothing. Operator only.
    async fn transcript(&self, caller: &Caller, run_id: RunId) -> Result<Vec<TranscriptEntry>>;

    /// The models Pi has a key for, from its catalog and `models.json` (D104). Read
    /// from Pi once and kept: keys and providers change only with a restart. Operator only.
    async fn models(&self, caller: &Caller) -> Result<Vec<ModelInfo>>;

    /// The safeguards in force (D100, D130). Operator only.
    async fn limits(&self, caller: &Caller) -> Result<LimitSettings>;

    /// Sets the safeguards; they hold from the next Run on and outlive a restart
    /// (D130). Operator only.
    async fn set_limits(&self, caller: &Caller, limits: LimitSettings) -> Result<LimitSettings>;
}

/// The header that names the model in a request to the key proxy. Each Run's
/// `models.json` sets it on the agent's model (D127).
pub const MODEL_HEADER: &str = "x-sona-model";

/// A request of Pi to its model provider, on its way through the key proxy (D127).
#[derive(Debug)]
pub struct ModelRequest {
    /// From the path: `/v1/llm/<provider>/…`.
    pub provider: String,
    /// From [`MODEL_HEADER`].
    pub model: String,
    /// What follows the provider in the path, with the query: the provider's base URL
    /// gets it appended.
    pub path: String,
    /// The header the Run token came in: the key goes in the same one.
    pub key_header: KeyHeader,
    /// The request's headers to pass on: no credential, nothing of the connection.
    pub headers: Vec<(String, String)>,
    pub body: bytes::Bytes,
}

/// Where an API wants its key: OpenAI-compatible ones in `Authorization: Bearer`,
/// Anthropic's in `x-api-key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyHeader {
    Bearer,
    XApiKey,
}

/// The provider's answer, passed back as it comes: its status, headers and a body
/// that streams.
pub struct ModelResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: ByteStream,
}

impl std::fmt::Debug for ModelResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

pub type ByteStream =
    std::pin::Pin<Box<dyn futures_core::Stream<Item = std::io::Result<bytes::Bytes>> + Send>>;

/// The key proxy (D127): a Run reaches its model only through it, and only the
/// model of its agent's card.
#[async_trait]
pub trait ModelProxy: Send + Sync {
    /// The agent of an active Run only. A refusal goes to Journal.
    async fn forward(&self, caller: &Caller, request: ModelRequest) -> Result<ModelResponse>;
}

/// Safeguards against a runaway chain (D100), in the units the operator sets them:
/// `[limits]` in the config, then the API (D130). Each key is optional.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LimitSettings {
    /// Runs one chain may take since it began or was last resumed.
    pub runs_per_chain: u32,
    /// Dollars one chain may spend since it began or was last resumed.
    pub cost_per_chain_usd: f64,
    /// Runs one agent may start within `wake_window_minutes`.
    pub wakes_per_agent: u32,
    pub wake_window_minutes: u32,
    /// Minutes one Run may work before it is aborted.
    pub run_minutes: u32,
}

impl Default for LimitSettings {
    fn default() -> Self {
        Self {
            runs_per_chain: 100,
            cost_per_chain_usd: 5.0,
            wakes_per_agent: 40,
            wake_window_minutes: 10,
            run_minutes: 120,
        }
    }
}

impl LimitSettings {
    /// A zero limit would stop every chain at once.
    pub fn check(&self) -> Result<()> {
        if [
            self.runs_per_chain,
            self.wakes_per_agent,
            self.wake_window_minutes,
            self.run_minutes,
        ]
        .contains(&0)
        {
            return Err(Error::InvalidInput("limits must be above zero".to_owned()));
        }
        if !(self.cost_per_chain_usd.is_finite() && self.cost_per_chain_usd > 0.0) {
            return Err(Error::InvalidInput(
                "cost_per_chain_usd must be a positive number".to_owned(),
            ));
        }
        Ok(())
    }
}

/// A change of some safeguards; what it leaves out stays as it is (D130).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsEdit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_per_chain: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_per_chain_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wakes_per_agent: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_window_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_minutes: Option<u32>,
}

impl LimitsEdit {
    pub fn apply(self, to: LimitSettings) -> LimitSettings {
        LimitSettings {
            runs_per_chain: self.runs_per_chain.unwrap_or(to.runs_per_chain),
            cost_per_chain_usd: self.cost_per_chain_usd.unwrap_or(to.cost_per_chain_usd),
            wakes_per_agent: self.wakes_per_agent.unwrap_or(to.wakes_per_agent),
            wake_window_minutes: self.wake_window_minutes.unwrap_or(to.wake_window_minutes),
            run_minutes: self.run_minutes.unwrap_or(to.run_minutes),
        }
    }
}
