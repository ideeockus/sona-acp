//! `/v1/llm/<provider>/…`: Pi's requests to its model provider, carried by the key
//! proxy of Agent Runtime (D127). Pi sends the Run token where the provider's SDK
//! puts a key; the answer streams back as the provider gives it.

use crate::Services;
use crate::extract::ApiError;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use control_plane_common::Error;
use control_plane_common::runtime::{KeyHeader, MODEL_HEADER, ModelRequest};
use std::sync::Arc;

/// A long conversation with a few images fits; a runaway one does not.
pub const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;

/// Not passed on to the provider: credentials, our own header and what belongs to
/// one connection. The body is not compressed by request: Pi gets it as it is.
const REQUEST_DROPPED: &[&str] = &[
    "authorization",
    "x-api-key",
    MODEL_HEADER,
    "cookie",
    "host",
    "content-length",
    "accept-encoding",
    "connection",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Not passed back to Pi: what belongs to the provider's connection.
const RESPONSE_DROPPED: &[&str] = &[
    "content-length",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "set-cookie",
];

pub async fn forward(
    State(services): State<Arc<Services>>,
    Path((provider, path)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (key_header, credential) = credential(&headers).ok_or(Error::Unauthenticated)?;
    let caller = services.credentials.authenticate(credential).await?;
    let model = headers
        .get(MODEL_HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            Error::InvalidInput(format!(
                "no {MODEL_HEADER} header: the Run's models.json names the model"
            ))
        })?
        .to_owned();
    let path = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path,
    };
    let request = ModelRequest {
        provider,
        model,
        path,
        key_header,
        headers: headers
            .iter()
            .filter(|(name, _)| !REQUEST_DROPPED.contains(&name.as_str()))
            .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
            .collect(),
        body,
    };
    let answer = services.models.forward(&caller, request).await?;
    let mut response = Response::new(Body::from_stream(answer.body));
    *response.status_mut() = StatusCode::from_u16(answer.status).map_err(Error::internal)?;
    for (name, value) in answer.headers {
        if RESPONSE_DROPPED.contains(&name.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (name.parse(), value.parse()) {
            response
                .headers_mut()
                .append::<axum::http::HeaderName>(name, value);
        }
    }
    Ok(response)
}

/// The Run token, from where the provider's SDK puts its key.
fn credential(headers: &HeaderMap) -> Option<(KeyHeader, &str)> {
    let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
    if let Some(token) = header(AUTHORIZATION.as_str()).and_then(|v| v.strip_prefix("Bearer ")) {
        return Some((KeyHeader::Bearer, token));
    }
    header("x-api-key").map(|token| (KeyHeader::XApiKey, token))
}
