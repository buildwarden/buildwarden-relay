//! The session's signals to the collector after the claim: the heartbeat
//! (GUEST-20, COLLIN-30) and the completion (GUEST-21, COLLIN-32).
//!
//! The completion runs once: it closes the gates, so that nothing more is
//! recorded (D18), finishes the ledger and awaits the collector's reply to
//! it, and only then sends `complete` (COLLIN-35), whose `error` names a
//! ledger failure (Decision 12), the build running past the CA (N19) and an
//! exit code that could not be read (N21), joined by `; `. A signal that is
//! not delivered changes nothing (COLLIN-33, COLLIN-34). The log says the
//! exit code, and whether the ledger and the completion were delivered.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior};

use crate::clock::Clock;
use crate::collector::Client;
use crate::io::BoxFuture;
use crate::ledger::writer::Writer;
use crate::log::Level;
use crate::proxy::{Activity, Complete, Gates};
use crate::tls::{Interceptor, der};

/// The heartbeat's beat (COLLIN-30).
pub const BEAT: Duration = Duration::from_secs(2);

/// How recent the build's last activity must be for a beat to be sent.
pub const ALIVE: Duration = Duration::from_secs(4);

/// The build's last activity, and the beat that reports it.
#[derive(Debug, Default)]
pub struct Heartbeat {
    last: Mutex<Option<Instant>>,
}

impl Activity for Heartbeat {
    fn touch(&self) {
        if let Ok(mut last) = self.last.lock() {
            *last = Some(Instant::now());
        }
    }
}

impl Heartbeat {
    /// Whether the last activity is recent enough for a beat now.
    fn alive(&self) -> bool {
        self.last
            .lock()
            .ok()
            .and_then(|last| *last)
            .is_some_and(|at| at.elapsed() < ALIVE)
    }

    /// Beats for ever: at each beat, `POST /v1/heartbeat` when the build
    /// was active within [`ALIVE`]. A beat waits for the previous reply.
    pub async fn run(&self, client: &Client) {
        let mut beat = tokio::time::interval(BEAT);
        beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            beat.tick().await;
            if self.alive() {
                // A heartbeat not delivered is not the build's failure.
                let _ = client.signal("/v1/heartbeat", None).await;
            }
        }
    }
}

/// `text` as a JSON string.
#[must_use]
pub fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The body of `POST /v1/complete` (COLLIN-23).
#[must_use]
pub fn complete_body(code: i64, error: &str) -> Vec<u8> {
    format!(
        "{{\"exit_code\":{code},\"message\":\"\",\"error\":{}}}",
        json_string(error)
    )
    .into_bytes()
}

/// The build's completion.
pub struct Completion {
    client: Client,
    writer: Writer,
    gates: Arc<Gates>,
    interceptor: Arc<Interceptor>,
    clock: Arc<dyn Clock>,
    done: AtomicBool,
    ended: OnceLock<Result<(), String>>,
}

impl Completion {
    /// A completion that finishes `writer`'s ledger, closes `gates`, and
    /// reports to `client`, the CA's expiry read from `interceptor` and
    /// `clock`.
    #[must_use]
    pub fn new(
        client: Client,
        writer: Writer,
        gates: Arc<Gates>,
        interceptor: Arc<Interceptor>,
        clock: Arc<dyn Clock>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            writer,
            gates,
            interceptor,
            clock,
            done: AtomicBool::new(false),
            ended: OnceLock::new(),
        })
    }

    /// Whether the build has completed.
    #[must_use]
    pub fn done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    /// How the completion ended: `None` until it has, then whether the
    /// ledger was finished and acknowledged and the completion sent, or
    /// why not. A relay stopped after an `Ok` exits 0, otherwise 1.
    #[must_use]
    pub fn ended(&self) -> Option<Result<(), String>> {
        self.ended.get().cloned()
    }

    async fn run(&self, code: i64, unreadable: Option<String>) {
        if self.done.swap(true, Ordering::SeqCst) {
            return;
        }
        self.gates.complete();
        let mut errors = Vec::new();
        let finished = self.writer.finish().await;
        if let Err(why) = &finished {
            errors.push(match self.gates.failed.cause() {
                Some(cause) => format!("ledger stream failed: {cause}"),
                None => why.clone(),
            });
        }
        let until = self.interceptor.authority().not_after();
        if self.interceptor.expired() || self.clock.now() > until {
            errors.push(format!(
                "the build ran past the relay's CA, valid until {}",
                der::rfc3339(until)
            ));
        }
        errors.extend(unreadable);
        let body = complete_body(code, &errors.join("; "));
        // The completion's reply is not waited on beyond the signal's bound,
        // and its failure changes nothing (COLLIN-34).
        let sent = self.client.signal("/v1/complete", Some(body)).await;
        let ledger = match &finished {
            Ok(()) => "the ledger finished and acknowledged".to_owned(),
            Err(why) => format!("the ledger not finished: {why}"),
        };
        let delivered = match &sent {
            Ok(()) => "the completion delivered".to_owned(),
            Err(why) => format!("the completion not delivered: {why}"),
        };
        let level = if finished.is_ok() && sent.is_ok() {
            Level::Info
        } else {
            Level::Error
        };
        self.client.log().event(
            level,
            &format!("completed with exit code {code}: {ledger}, {delivered}"),
        );
        let ended = match (finished, sent) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(why), _) => Err(format!("the ledger was not finished: {why}")),
            (Ok(()), Err(why)) => Err(format!("the completion was not delivered: {why}")),
        };
        let _ = self.ended.set(ended);
    }
}

impl Complete for Completion {
    fn complete(&self, code: i64, error: Option<String>) -> BoxFuture<'_, ()> {
        Box::pin(self.run(code, error))
    }
}

#[cfg(test)]
mod tests;
