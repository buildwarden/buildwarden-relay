//! The relay's log: one event per line on the standard error,
//! `<RFC 3339 UTC with milliseconds> <INFO|WARN|ERROR> <message>`, with no
//! level control. The standard output carries nothing.

use std::io::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

pub use relay_core::log::Level;
use relay_core::log::Log;
use relay_core::tls::der;

fn name(level: Level) -> &'static str {
    match level {
        Level::Info => "INFO",
        Level::Warn => "WARN",
        Level::Error => "ERROR",
    }
}

/// The log on the standard error, as relay-core writes to it.
pub struct Stderr;

impl Log for Stderr {
    fn event(&self, level: Level, message: &str) {
        event(level, message);
    }
}

/// The line of `message` at `level`, `millis` after the Unix epoch.
fn line(millis: u128, level: Level, message: &str) -> String {
    let seconds = u64::try_from(millis / 1000).unwrap_or(u64::MAX);
    let stamp = der::rfc3339(seconds);
    let stamp = stamp.strip_suffix('Z').unwrap_or(&stamp);
    format!("{stamp}.{:03}Z {} {message}", millis % 1000, name(level))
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
        assert_eq!(line(0, Level::Warn, "x"), "1970-01-01T00:00:00.000Z WARN x");
    }
}
