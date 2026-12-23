//! The relay's log, for the operator and the CI provider: what it did and
//! how it read its configuration, which the ledger does not hold. The
//! platform writes it, one line per event on the standard error ([`Stderr`]).
//! Neither token, no `Authorization` or `Cookie` value and no body is ever
//! logged.
//!
//! A line is `<RFC 3339 UTC with milliseconds> <INFO|WARN|ERROR> <message>`,
//! with no level control.

use std::io::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::tls::der;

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

/// The log on the standard error, which every entry point writes: a native
/// relay's stream, and the unikernel's serial console.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stderr;

impl Log for Stderr {
    fn event(&self, level: Level, message: &str) {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let _ = writeln!(std::io::stderr(), "{}", line(millis, level, message));
    }
}

/// The line of `message` at `level`, `millis` after the Unix epoch.
fn line(millis: u128, level: Level, message: &str) -> String {
    let name = match level {
        Level::Info => "INFO",
        Level::Warn => "WARN",
        Level::Error => "ERROR",
    };
    let seconds = u64::try_from(millis / 1000).unwrap_or(u64::MAX);
    let stamp = der::rfc3339(seconds);
    let stamp = stamp.strip_suffix('Z').unwrap_or(&stamp);
    format!("{stamp}.{:03}Z {name} {message}", millis % 1000)
}

/// A log that keeps its lines, `<Level:?> <message>`, for tests.
#[cfg(test)]
#[derive(Default)]
pub struct Lines(std::sync::Mutex<Vec<String>>);

#[cfg(test)]
impl Lines {
    /// The lines so far.
    pub fn lines(&self) -> Vec<String> {
        self.0.lock().map(|l| l.clone()).unwrap_or_default()
    }
}

#[cfg(test)]
impl Log for Lines {
    fn event(&self, level: Level, message: &str) {
        if let Ok(mut lines) = self.0.lock() {
            lines.push(format!("{level:?} {message}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Level, line};

    #[test]
    fn a_line_is_utc_to_the_millisecond_then_the_level_then_the_message() {
        assert_eq!(
            line(1_800_000_000_007, Level::Info, "relay 0.0.0 started"),
            "2027-01-15T08:00:00.007Z INFO relay 0.0.0 started"
        );
        assert_eq!(
            line(1_800_000_000_999, Level::Error, "x"),
            "2027-01-15T08:00:00.999Z ERROR x"
        );
        assert_eq!(line(0, Level::Warn, "x"), "1970-01-01T00:00:00.000Z WARN x");
    }
}
