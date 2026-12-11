//! The relay's log, for the operator and the CI provider: what it did and
//! how it read its configuration, which the ledger does not hold. The
//! platform writes it (relay-native: one line per event on stderr). Neither
//! token, no `Authorization` or `Cookie` value and no body is ever logged.

/// An event's level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// What the relay did.
    Info,
    /// What went wrong without failing what was asked.
    Warn,
    /// What failed what was asked, or stops the relay.
    Error,
}

/// Where events go.
pub trait Log: Send + Sync {
    /// Writes `message` at `level`.
    fn event(&self, level: Level, message: &str);
}
