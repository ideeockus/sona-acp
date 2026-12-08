//! The key proxy (D127): Pi reaches its model provider only through the control
//! plane, which checks the Run's token and model and adds the key on the way. The key
//! never enters the container.

use crate::runtime::{Active, Inner, Runtime};
use async_trait::async_trait;
use control_plane_common::journal::{Component, Decision, Event};
use control_plane_common::runtime::{KeyHeader, ModelProxy, ModelRequest, ModelResponse};
use control_plane_common::{Caller, Error, Result};
use futures_util::TryStreamExt;
use std::time::Duration;

/// A provider that does not accept the connection by then is down.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest silence of a provider within an answer: a model may think for a while
/// before its first token, but not forever.
const READ_TIMEOUT: Duration = Duration::from_secs(300);

/// The client for every provider. It follows no redirect: one could carry the key
/// to another host.
pub(crate) fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .build()
        .map_err(Error::internal)
}

#[async_trait]
impl ModelProxy for Runtime {
    async fn forward(&self, caller: &Caller, request: ModelRequest) -> Result<ModelResponse> {
        let checked = self.inner.check_model(caller, &request).await;
        if let Err(Error::Forbidden(reason)) = &checked {
            let event = Event {
                decision: Some(Decision::Deny),
                reason: Some(reason.clone()),
                target: Some(format!("{}/{}", request.provider, request.model)),
                ..Event::new(caller, Component::Runtime, "model_request")
            };
            self.inner.journal.record(event).await?;
        }
        let url = checked?;
        self.inner.send(url, request).await
    }
}

impl Inner {
    /// Where the request goes, if the caller may send it: the agent of an active Run,
    /// to the model of the card that Run runs.
    async fn check_model(&self, caller: &Caller, request: &ModelRequest) -> Result<reqwest::Url> {
        let Caller::Agent { alias, run_id, .. } = caller else {
            return Err(Error::Forbidden(format!(
                "{} has no Run: only a Run calls a model",
                caller.alias()
            )));
        };
        let model = {
            let active = self.active();
            match active.get(alias) {
                Some(Active { run, model, .. }) if run.run_id == *run_id => model.clone(),
                _ => return Err(Error::Forbidden(format!("{alias} has no such Run"))),
            }
        };
        if (request.provider.as_str(), request.model.as_str())
            != (model.provider.as_str(), model.id.as_str())
        {
            return Err(Error::Forbidden(format!(
                "{alias} runs on {}/{}, not {}/{}",
                model.provider, model.id, request.provider, request.model
            )));
        }
        let catalog = self.catalog().await?;
        let upstream = catalog
            .upstream(&model.provider, &model.id)
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "Pi has no model {}/{} the key proxy carries",
                    model.provider, model.id
                ))
            })?;
        upstream_url(&upstream.base_url, &request.path)
    }

    async fn send(&self, url: reqwest::Url, request: ModelRequest) -> Result<ModelResponse> {
        let provider = self
            .config
            .providers
            .iter()
            .find(|p| p.provider == request.provider)
            .ok_or_else(|| Error::Internal(format!("no key for {}", request.provider)))?;
        let mut outgoing = self.http.post(url).body(request.body);
        for (name, value) in &request.headers {
            outgoing = outgoing.header(name, value);
        }
        outgoing = match request.key_header {
            KeyHeader::Bearer => outgoing.bearer_auth(provider.key.expose()),
            KeyHeader::XApiKey => outgoing.header("x-api-key", provider.key.expose()),
        };
        // Without the URL: it is ours to know, and the error goes back to the model.
        let answer = outgoing.send().await.map_err(|e| {
            Error::Unavailable(format!(
                "{} did not answer: {}",
                request.provider,
                e.without_url()
            ))
        })?;
        let headers = answer
            .headers()
            .iter()
            .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
            .collect();
        Ok(ModelResponse {
            status: answer.status().as_u16(),
            headers,
            body: Box::pin(answer.bytes_stream().map_err(std::io::Error::other)),
        })
    }
}

/// The provider's base URL with the path Pi asked for. The result must stay on the
/// provider's host: the key goes there.
fn upstream_url(base: &str, path: &str) -> Result<reqwest::Url> {
    let base_url = reqwest::Url::parse(base).map_err(Error::internal)?;
    let joined = format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    );
    let url = reqwest::Url::parse(&joined)
        .map_err(|e| Error::InvalidInput(format!("not a path for the provider: {e}")))?;
    let same_place = url.scheme() == base_url.scheme()
        && url.host() == base_url.host()
        && url.port_or_known_default() == base_url.port_or_known_default()
        && url
            .path()
            .starts_with(base_url.path().trim_end_matches('/'))
        && url.username().is_empty()
        && url.password().is_none();
    if !same_place {
        return Err(Error::InvalidInput(
            "the path leads away from the provider".to_owned(),
        ));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_is_appended_and_stays_with_the_provider() {
        let url = |base, path| upstream_url(base, path).map(|u| u.to_string());
        assert_eq!(
            url("https://opencode.ai/zen/go/v1", "chat/completions").unwrap(),
            "https://opencode.ai/zen/go/v1/chat/completions"
        );
        assert_eq!(
            url("https://opencode.ai/zen/go/", "/v1/messages?beta=true").unwrap(),
            "https://opencode.ai/zen/go/v1/messages?beta=true"
        );
        assert_eq!(
            url("https://api.anthropic.com", "v1/messages").unwrap(),
            "https://api.anthropic.com/v1/messages"
        );
        for away in [
            "../../other/v1",
            "..%2F..%2Fother",
            "@evil.test/v1",
            "/@evil.test",
        ] {
            let result = url("https://opencode.ai/zen/go", away);
            if let Ok(url) = &result {
                // An encoded dot stays a name within the path, harmless.
                assert!(
                    url.starts_with("https://opencode.ai/zen/go/"),
                    "{away}: {url}"
                );
            }
        }
        assert!(url("https://opencode.ai/zen/go", "../../other").is_err());
    }
}
