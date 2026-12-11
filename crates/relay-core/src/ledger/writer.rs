//! The ledger's one writer (RELAY-01): a task that owns the [`Ledger`] and
//! the collector's `PUT /v1/ledger`, and appends each record in the order
//! the [`Writer`] handles ask for them.
//!
//! A failure of the ledger's request, seen whenever it happens (a write that
//! fails, a reset, a reply before the body has ended), sets the
//! [`FailClosed`] state the relay shares: from then on nothing more is
//! recorded, and everything recordable is refused (design, Decision 12).
//! [`Writer::finish`] ends the body and waits for the collector's reply
//! (COLLOUT-29); dropping the ledger then zeroizes its key.

use std::future::poll_fn;
use std::sync::{Arc, OnceLock};
use std::task::Poll;

use tokio::sync::{Notify, mpsc, oneshot};

use super::{Channel, Kind, Ledger, Metadata, Payload};
use crate::claim::Environment;
use crate::collector::Upload;
use crate::log::{Level, Log};

/// How many requests wait for the writer.
const QUEUE: usize = 64;

/// The relay's fail-closed state: set once, by the first failure of the
/// ledger's stream, with its cause; what is in flight awaits it
/// ([`FailClosed::failed`]) to be aborted.
#[derive(Debug, Default)]
pub struct FailClosed {
    cause: OnceLock<String>,
    set: Notify,
}

impl FailClosed {
    /// Sets the state, keeping the first cause, and wakes every waiter.
    pub fn fail(&self, cause: String) {
        // A later failure keeps the first one's cause.
        let _ = self.cause.set(cause);
        self.set.notify_waiters();
    }

    /// The cause, once the ledger's stream has failed.
    #[must_use]
    pub fn cause(&self) -> Option<&str> {
        self.cause.get().map(String::as_str)
    }

    /// Resolves once the ledger's stream has failed: at once when it
    /// already has.
    pub async fn failed(&self) {
        loop {
            let notified = self.set.notified();
            let mut notified = std::pin::pin!(notified);
            // Registered before the state is read, so a failure in between
            // is not missed.
            notified.as_mut().enable();
            if self.cause().is_some() {
                return;
            }
            notified.await;
        }
    }
}

enum Op {
    Open(Option<Metadata>, oneshot::Sender<Channel>),
    Record(
        Kind,
        Channel,
        Payload,
        Option<Metadata>,
        oneshot::Sender<()>,
    ),
    Environment(Environment, oneshot::Sender<()>),
    Finish(oneshot::Sender<Result<(), String>>),
}

/// A handle on the ledger's writer.
#[derive(Clone)]
pub struct Writer {
    ops: mpsc::Sender<Op>,
    failed: Arc<FailClosed>,
}

impl Writer {
    /// Starts the writer: it sends `header`, then each record asked for,
    /// through `upload`, and sets `failed` when the upload fails, which it
    /// logs to `log`.
    #[must_use]
    pub fn start(
        ledger: Ledger,
        header: Vec<u8>,
        upload: Upload,
        failed: Arc<FailClosed>,
        log: Arc<dyn Log>,
    ) -> Self {
        let (ops, queue) = mpsc::channel(QUEUE);
        let failing = Arc::clone(&failed);
        tokio::spawn(run(ledger, header, upload, queue, failing, log));
        Self { ops, failed }
    }

    /// Why nothing more can be recorded: the stream's failure, or the
    /// ledger's end.
    fn refused(&self) -> String {
        self.failed.cause().map_or_else(
            || "the ledger has been finished".to_owned(),
            |cause| format!("ledger stream failed: {cause}"),
        )
    }

    async fn ask<T>(&self, op: Op, reply: oneshot::Receiver<T>) -> Result<T, String> {
        if self.failed.cause().is_some() {
            return Err(self.refused());
        }
        if self.ops.send(op).await.is_err() {
            return Err(self.refused());
        }
        reply.await.map_err(|_| self.refused())
    }

    /// Opens a channel, once its open record has been sent.
    ///
    /// # Errors
    ///
    /// The stream has failed or the ledger has been finished.
    pub async fn open(&self, meta: Option<Metadata>) -> Result<Channel, String> {
        let (tx, rx) = oneshot::channel();
        self.ask(Op::Open(meta, tx), rx).await
    }

    /// Records a checkpoint, close or artifact on `channel`, once sent.
    ///
    /// # Errors
    ///
    /// As [`Writer::open`].
    pub async fn record(
        &self,
        kind: Kind,
        channel: &Channel,
        payload: Payload,
        meta: Option<Metadata>,
    ) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        let op = Op::Record(kind, channel.clone(), payload, meta, tx);
        self.ask(op, rx).await
    }

    /// Records the environment (build-ledger v1), once sent.
    ///
    /// # Errors
    ///
    /// As [`Writer::open`].
    pub async fn environment(&self, environment: Environment) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.ask(Op::Environment(environment, tx), rx).await
    }

    /// Ends the ledger's body and waits for the collector's reply.
    ///
    /// # Errors
    ///
    /// Why the ledger was not stored, which has also set the fail-closed
    /// state.
    pub async fn finish(&self) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.ask(Op::Finish(tx), rx).await?
    }
}

enum Event {
    Failed(String),
    Op(Option<Op>),
}

async fn run(
    mut ledger: Ledger,
    header: Vec<u8>,
    mut upload: Upload,
    mut queue: mpsc::Receiver<Op>,
    failed: Arc<FailClosed>,
    log: Arc<dyn Log>,
) {
    let mut result = upload.send(header).await;
    while result.is_ok() {
        let event = poll_fn(|cx| {
            if let Poll::Ready(why) = upload.poll_failure(cx) {
                return Poll::Ready(Event::Failed(why));
            }
            queue.poll_recv(cx).map(Event::Op)
        })
        .await;
        result = match event {
            Event::Failed(why) => Err(why),
            Event::Op(None) => return,
            Event::Op(Some(Op::Open(meta, reply))) => {
                let (channel, bytes) = ledger.open(meta.as_ref());
                let sent = upload.send(bytes).await;
                if sent.is_ok() {
                    // The asker may be gone; the record stands.
                    let _ = reply.send(channel);
                }
                sent
            }
            Event::Op(Some(Op::Record(kind, channel, payload, meta, reply))) => {
                let bytes = ledger.record(kind, &channel, &payload, meta.as_ref());
                let sent = upload.send(bytes).await;
                if sent.is_ok() {
                    let _ = reply.send(());
                }
                sent
            }
            Event::Op(Some(Op::Environment(environment, reply))) => {
                let bytes = ledger.environment(&environment);
                let sent = upload.send(bytes).await;
                if sent.is_ok() {
                    let _ = reply.send(());
                }
                sent
            }
            Event::Op(Some(Op::Finish(reply))) => {
                drop(ledger);
                let stored = upload.finish().await;
                if let Err(why) = &stored {
                    failed.fail(why.clone());
                }
                let _ = reply.send(stored.map_err(|why| format!("ledger stream failed: {why}")));
                return;
            }
        };
    }
    if let Err(why) = result {
        log.event(
            Level::Error,
            &format!("ledger stream failed: {why}: everything recordable is refused"),
        );
        failed.fail(why);
    }
    // Every later request is refused: dropping the queue answers each.
}
