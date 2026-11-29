//! The contract of Tool Gateway.

use crate::{Caller, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A tool call as our Pi extension reports it, before Pi runs it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub tool: String,
    /// What the call is about, the one argument that is recorded: for file tools the
    /// path the extension resolved inside the agent's environment (D76), for the web
    /// the URL or the search query.
    pub target: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    Allow,
    /// Pi blocks the call, and the model sees the reason.
    Deny {
        reason: String,
    },
}

/// What our Pi extension calls on every tool call. Exposed through the external API.
///
/// Of the call's arguments only its target reaches the Gateway and the journal.
#[async_trait]
pub trait ToolGateway: Send + Sync {
    /// Agents only. Every call is recorded in Agent Journal, allowed or not.
    async fn check(&self, caller: &Caller, call: ToolCall) -> Result<Verdict>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    // Components hold each other as trait objects (D67).
    #[allow(dead_code)]
    struct DynCompatible(Arc<dyn ToolGateway>);

    #[test]
    fn verdict_serializes_with_a_tag() {
        let deny = Verdict::Deny {
            reason: "not granted".to_owned(),
        };
        let json = serde_json::to_value(&deny).unwrap();
        assert_eq!(json["verdict"], "deny");
        assert_eq!(json["reason"], "not granted");
    }
}
