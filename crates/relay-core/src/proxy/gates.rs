//! What refuses a recordable request, and which exchanges the ledger is
//! still recording: the completion waits for those, and cuts off the ones
//! that are left (GUEST-61).

use std::future::{Future, pending, poll_fn};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::Poll;

use tokio::sync::watch;

use crate::ledger::writer::FailClosed;

/// The exchanges in progress, and what the completion did to them.
#[derive(Debug, Default)]
struct Exchanges {
    completed: bool,
    cut: bool,
    /// How many have their open record and not their closing one.
    open: usize,
    /// How many have their closing record, and have still to send the build
    /// the end of their response.
    closing: usize,
    /// How many the ledger's failure aborted since the completion.
    aborted: usize,
}

impl Exchanges {
    const fn in_progress(&self) -> usize {
        self.open + self.closing
    }
}

/// What refuses every recordable request: the build's completion (D18) and
/// the ledger stream's failure (Decision 12).
#[derive(Debug)]
pub struct Gates {
    /// The fail-closed state the ledger's writer sets.
    pub failed: Arc<FailClosed>,
    /// Its one lock orders the completion against each exchange's start and
    /// close, so that an exchange is either waited for or refused, and either
    /// closed in the ledger or cut off. It wakes its waiters only from the
    /// completion on: nothing waits before.
    exchanges: watch::Sender<Exchanges>,
}

impl Gates {
    /// Gates over the ledger writer's fail-closed state.
    #[must_use]
    pub fn new(failed: Arc<FailClosed>) -> Arc<Self> {
        Arc::new(Self {
            failed,
            exchanges: watch::Sender::new(Exchanges::default()),
        })
    }

    /// Marks the build complete, so that no exchange starts any more, and
    /// says how many are in progress.
    #[must_use]
    pub fn complete(&self) -> usize {
        let mut in_progress = 0;
        self.exchanges.send_modify(|e| {
            e.completed = true;
            in_progress = e.in_progress();
        });
        in_progress
    }

    /// Whether the build has completed.
    #[must_use]
    pub fn completed(&self) -> bool {
        self.exchanges.borrow().completed
    }

    /// The body of the `503` a recordable request gets now, if any.
    #[must_use]
    pub fn refusal(&self) -> Option<&'static str> {
        if self.completed() {
            Some("build complete")
        } else if self.failed.cause().is_some() {
            Some("ledger unavailable")
        } else {
            None
        }
    }

    /// Resolves once no exchange is in progress, or the ledger's stream has
    /// failed, after which none can end whole.
    pub async fn drained(&self) {
        let mut exchanges = self.exchanges.subscribe();
        let mut drained = pin!(exchanges.wait_for(|e| e.in_progress() == 0));
        let mut failed = pin!(self.failed.failed());
        poll_fn(|cx| {
            if drained.as_mut().poll(cx).is_ready() {
                return Poll::Ready(());
            }
            failed.as_mut().poll(cx)
        })
        .await;
    }

    /// Cuts off the exchanges the ledger holds no closing record of: from now
    /// on none is recorded, and each is dropped where it stands
    /// ([`Gates::recording`]). One already closed goes on to its last bytes.
    /// Says how many of those in progress at the completion did not end
    /// whole, the ones the ledger's failure aborted included.
    #[must_use]
    pub fn cut_off(&self) -> usize {
        let mut lost = 0;
        self.exchanges.send_modify(|e| {
            e.cut = true;
            lost = e.open + e.aborted;
        });
        lost
    }

    /// An exchange that has not started yet.
    #[must_use]
    pub const fn exchange(&self) -> InProgress<'_> {
        InProgress {
            gates: self,
            state: AtomicU8::new(IDLE),
        }
    }

    /// Resolves once `exchange` is to be aborted: the ledger's stream failed,
    /// or the completion cut it off.
    async fn aborted(&self, exchange: &InProgress<'_>) {
        let mut exchanges = self.exchanges.subscribe();
        let mut failed = pin!(self.failed.failed());
        let mut cut = pin!(async {
            let _ = exchanges.wait_for(|e| e.cut).await;
            // One that has not started is refused when it does, and one that
            // is closed in the ledger ends whole.
            if exchange.state() != OPEN {
                pending::<()>().await;
            }
        });
        poll_fn(|cx| {
            if failed.as_mut().poll(cx).is_ready() {
                return Poll::Ready(());
            }
            cut.as_mut().poll(cx)
        })
        .await;
    }

    /// Runs `work`, which records `exchange`, unless the ledger's stream
    /// fails or the completion cuts the exchange off first: `work` is then
    /// dropped where it stands, which aborts the exchange and leaves nothing
    /// more of it to reach the build (Decision 12, GUEST-61), and the answer
    /// is `None`.
    pub async fn recording<T>(
        &self,
        exchange: &InProgress<'_>,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        let mut work = pin!(work);
        let mut aborted = pin!(self.aborted(exchange));
        let done = poll_fn(|cx| {
            if let Poll::Ready(done) = work.as_mut().poll(cx) {
                return Poll::Ready(Some(done));
            }
            aborted.as_mut().poll(cx).map(|()| None)
        })
        .await;
        if done.is_none() {
            exchange.abort();
        }
        done
    }
}

/// Not started, or ended: the ledger holds nothing the completion waits for.
const IDLE: u8 = 0;
/// Its open record is in the ledger, or on its way there.
const OPEN: u8 = 1;
/// Its closing record is too.
const CLOSING: u8 = 2;

/// One exchange as the completion sees it: in progress from its open record
/// until this is dropped, which is when the build has been sent all of it.
#[derive(Debug)]
pub struct InProgress<'a> {
    gates: &'a Gates,
    /// Written under the lock of [`Gates::exchanges`] alone.
    state: AtomicU8,
}

impl InProgress<'_> {
    fn state(&self) -> u8 {
        self.state.load(Ordering::SeqCst)
    }

    /// Changes the counts and the state together, waking the completion if it
    /// waits.
    fn update(&self, change: impl FnOnce(&mut Exchanges, u8) -> u8) {
        self.gates.exchanges.send_if_modified(|e| {
            let state = change(e, self.state());
            self.state.store(state, Ordering::SeqCst);
            e.completed
        });
    }

    /// Starts the exchange, before its open record is asked for.
    ///
    /// # Errors
    ///
    /// The body of the `503` it gets instead, as [`Gates::refusal`].
    pub fn begin(&self) -> Result<(), &'static str> {
        if let Some(why) = self.gates.refusal() {
            return Err(why);
        }
        self.update(|e, state| {
            if e.completed {
                return state;
            }
            e.open += 1;
            OPEN
        });
        if self.state() == OPEN {
            Ok(())
        } else {
            // The build completed since the refusal was looked for.
            Err("build complete")
        }
    }

    /// Says that the closing record is about to be asked for, so that the
    /// completion no longer cuts the exchange off. Should the completion end
    /// the ledger on another thread before that record is queued, the record
    /// is refused and the build does not get the last bytes, as when it is cut
    /// off, though the completion's log counts the exchange as ended.
    ///
    /// # Errors
    ///
    /// The completion has cut the exchange off.
    pub fn close(&self) -> Result<(), String> {
        self.update(|e, state| {
            if e.cut || state != OPEN {
                return state;
            }
            e.open -= 1;
            e.closing += 1;
            CLOSING
        });
        if self.state() == CLOSING {
            Ok(())
        } else {
            Err("the exchange was cut off at the build's completion".to_owned())
        }
    }

    /// Ends an exchange that was aborted before its closing record.
    fn abort(&self) {
        self.update(|e, state| {
            if state != OPEN {
                return state;
            }
            e.open -= 1;
            if e.completed && !e.cut {
                e.aborted += 1;
            }
            IDLE
        });
    }
}

impl Drop for InProgress<'_> {
    fn drop(&mut self) {
        self.update(|e, state| {
            match state {
                OPEN => e.open -= 1,
                CLOSING => e.closing -= 1,
                _ => {}
            }
            IDLE
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn block_on(work: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(work);
    }

    /// Whether `gates` drain within a second.
    async fn drains(gates: &Gates) -> bool {
        tokio::time::timeout(Duration::from_secs(1), gates.drained())
            .await
            .is_ok()
    }

    #[test]
    fn an_exchange_is_in_progress_until_it_is_dropped() {
        block_on(async {
            let gates = Gates::new(Arc::default());
            let (first, second) = (gates.exchange(), gates.exchange());
            first.begin().unwrap();
            assert_eq!(gates.complete(), 1);
            assert_eq!(second.begin(), Err("build complete"));
            assert!(!drains(&gates).await);
            // Closed in the ledger, but the build has not got all of it.
            first.close().unwrap();
            assert!(!drains(&gates).await);
            drop(first);
            assert!(drains(&gates).await);
            assert_eq!(gates.cut_off(), 0);
        });
    }

    #[test]
    fn a_cut_off_aborts_what_is_open_and_lets_what_is_closed_and_unrecorded_go_on() {
        block_on(async {
            let gates = Gates::new(Arc::default());
            let (open, closed, idle) = (gates.exchange(), gates.exchange(), gates.exchange());
            open.begin().unwrap();
            closed.begin().unwrap();
            closed.close().unwrap();
            assert_eq!(gates.complete(), 2);
            assert_eq!(gates.cut_off(), 1);
            let second = || tokio::time::sleep(Duration::from_secs(1));
            assert_eq!(gates.recording(&open, second()).await, None);
            assert!(open.close().is_err());
            assert_eq!(gates.recording(&closed, second()).await, Some(()));
            assert_eq!(gates.recording(&idle, second()).await, Some(()));
        });
    }

    #[test]
    fn a_ledger_failure_ends_the_wait_and_counts_what_it_aborts_as_not_whole() {
        block_on(async {
            let failed = Arc::new(FailClosed::default());
            let gates = Gates::new(Arc::clone(&failed));
            let (seen, unseen) = (gates.exchange(), gates.exchange());
            seen.begin().unwrap();
            unseen.begin().unwrap();
            assert_eq!(gates.complete(), 2);
            failed.fail("reset".into());
            assert_eq!(gates.recording(&seen, pending::<()>()).await, None);
            drop(seen);
            assert!(drains(&gates).await);
            assert_eq!(gates.cut_off(), 2);
        });
    }
}
