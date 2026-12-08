//! A point in time.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// An instant, serialized as RFC 3339 in UTC, e.g. `2026-11-11T10:00:00.123Z` (D73).
///
/// Precision is milliseconds, so a value survives storage as Unix milliseconds unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(jiff::Timestamp);

impl Timestamp {
    pub fn now() -> Self {
        let millis = jiff::Timestamp::now().as_millisecond();
        Self(jiff::Timestamp::from_millisecond(millis).expect("current time is in range"))
    }

    pub fn from_unix_millis(millis: i64) -> Result<Self> {
        jiff::Timestamp::from_millisecond(millis)
            .map(Self)
            .map_err(Error::internal)
    }

    pub fn as_unix_millis(self) -> i64 {
        self.0.as_millisecond()
    }

    pub fn as_jiff(self) -> jiff::Timestamp {
        self.0
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// RFC 3339, as the API writes it; finer than a millisecond is cut off.
impl FromStr for Timestamp {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        let at: jiff::Timestamp = value
            .parse()
            .map_err(|_| Error::InvalidInput(format!("invalid time {value:?}")))?;
        Self::from_unix_millis(at.as_millisecond())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_as_rfc3339() {
        let at = Timestamp::from_unix_millis(1_794_138_926_400).unwrap();
        assert_eq!(
            serde_json::to_string(&at).unwrap(),
            "\"2026-11-08T11:55:26.4Z\""
        );
    }

    #[test]
    fn parses_what_it_writes() {
        let at = Timestamp::from_unix_millis(1_794_138_926_400).unwrap();
        assert_eq!(at.to_string().parse::<Timestamp>().unwrap(), at);
        assert_eq!(
            "2026-11-08T11:55:26.4009Z".parse::<Timestamp>().unwrap(),
            at
        );
        assert!("yesterday".parse::<Timestamp>().is_err());
    }

    #[test]
    fn now_survives_storage() {
        let now = Timestamp::now();
        assert_eq!(
            Timestamp::from_unix_millis(now.as_unix_millis()).unwrap(),
            now
        );
    }
}
