//! The relay's log: one event per line on the standard error,
//! `<RFC 3339 UTC with milliseconds> <INFO|WARN|ERROR> <message>`, with no
//! level control. The standard output carries nothing. WARN comes with the
//! events that use it.

use std::io::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use relay_core::tls::der;

/// An event's level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// What the relay did.
    Info,
    /// What stops the relay, or fails what was asked of it.
    Error,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Error => "ERROR",
        }
    }
}

/// The line of `message` at `level`, `millis` after the Unix epoch.
fn line(millis: u128, level: Level, message: &str) -> String {
    let seconds = u64::try_from(millis / 1000).unwrap_or(u64::MAX);
    let stamp = der::rfc3339(seconds);
    let stamp = stamp.strip_suffix('Z').unwrap_or(&stamp);
    format!("{stamp}.{:03}Z {} {message}", millis % 1000, level.name())
}

/// Writes `message` at `level`, now.
pub fn event(level: Level, message: &str) {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let _ = writeln!(std::io::stderr(), "{}", line(millis, level, message));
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
        assert_eq!(line(0, Level::Info, "x"), "1970-01-01T00:00:00.000Z INFO x");
    }
}
