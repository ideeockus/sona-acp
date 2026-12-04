//! The error returned by component calls.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A component call failure.
///
/// Serializable, so it survives moving a component into its own service (D11).
#[derive(Clone, Debug, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum Error {
    #[error("unauthenticated")]
    Unauthenticated,
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// The call was based on a state that has changed since, such as an older card.
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("internal error: {0}")]
    Internal(String),
    /// A service beyond the control plane did not answer, such as a model provider.
    #[error("unavailable: {0}")]
    Unavailable(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// A failure of our own side, such as storage or I/O: `.map_err(Error::internal)`.
    pub fn internal(error: impl std::fmt::Display) -> Self {
        Self::Internal(error.to_string())
    }
}

/// A value a component stored itself, read back: one that does not parse is our fault,
/// not the caller's.
pub fn parse_stored<T: std::str::FromStr>(value: &str) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    value.parse().map_err(|e: T::Err| Error::internal(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_json() {
        let error = Error::Forbidden("@coder may not message @ops".to_owned());
        let json = serde_json::to_value(&error).unwrap();
        assert_eq!(json["kind"], "forbidden");
        assert_eq!(serde_json::from_value::<Error>(json).unwrap(), error);
    }
}
