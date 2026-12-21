//! The runtime, and the threads that wait in the kernel beside it.
//!
//! On Hermit no thread may wait for another with a deadline: when the
//! deadline and the wake-up fall together, the kernel wakes the thread
//! twice, and its second wake-up is a kernel panic. tokio waits just so, for
//! its next timer or a wake-up from another thread, whichever is first. So
//! the runtime never waits itself. Before it would, it waits here for the
//! [`Bell`], without a deadline, and looks at its timers and its tasks each
//! time the bell rings. The threads beside it ring it after everything they
//! give the runtime, and one of them only sleeps and rings, for the timers.

use std::io;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use tokio::runtime::{Builder, Runtime};
use tokio::sync::Notify;

/// How often the runtime looks at its timers, which is how late one may
/// fire. Hermit spins through a shorter sleep.
pub const TICK: Duration = Duration::from_millis(10);

/// The stack of a thread that makes a socket's calls: its buffers are not on
/// it.
const STACK: usize = 64 * 1024;

/// What the runtime waits for: how often it rang.
struct Bell {
    rings: Mutex<u64>,
    rang: Condvar,
}

/// One for the machine, as there is one runtime (in a test, one a test).
static BELL: Bell = Bell {
    rings: Mutex::new(0),
    rang: Condvar::new(),
};

/// Tells the runtime that there may be something for it to do. A thread
/// that forgets to costs up to a [`TICK`], and nothing else.
pub fn ring() {
    let mut rings = BELL.rings.lock().unwrap_or_else(PoisonError::into_inner);
    *rings = rings.wrapping_add(1);
    BELL.rang.notify_all();
}

/// Waits until the bell has rung since `heard`, and says how often it has.
fn wait(heard: u64) -> u64 {
    let rings = BELL.rings.lock().unwrap_or_else(PoisonError::into_inner);
    *BELL
        .rang
        .wait_while(rings, |rings| *rings == heard)
        .unwrap_or_else(PoisonError::into_inner)
}

/// Runs `calls`, which block, on a thread of their own, and rings once they
/// and what they held are gone.
///
/// # Errors
///
/// Why there is no thread; `calls` is then dropped.
pub fn aside(calls: impl FnOnce() + Send + 'static) -> io::Result<()> {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            calls();
            ring();
        })
        .map(drop)
}

/// The runtime: one thread, on the machine's one processor, with timers and
/// no I/O driver (net.rs).
///
/// # Errors
///
/// Why it, or the thread that rings for its timers, cannot start.
pub fn build() -> io::Result<Runtime> {
    // tokio looks at its timers and goes on, rather than wait, when what it
    // runs before a wait has woken a task. This is that task.
    let awake = Arc::new(Notify::new());
    let wake = Arc::clone(&awake);
    let heard = Mutex::new(0);
    let runtime = Builder::new_current_thread()
        .enable_time()
        .on_thread_park(move || {
            let mut heard = heard.lock().unwrap_or_else(PoisonError::into_inner);
            *heard = wait(*heard);
            wake.notify_one();
        })
        .build()?;
    runtime.spawn(async move {
        loop {
            awake.notified().await;
        }
    });
    aside(|| {
        loop {
            std::thread::sleep(TICK);
            ring();
        }
    })?;
    Ok(runtime)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// A thread's news arrives at once and not with the next tick, and a
    /// timer fires though nothing else happens.
    #[test]
    fn a_thread_and_a_timer_wake_the_runtime() {
        const NEWS: u32 = 200;
        build().unwrap().block_on(async {
            let started = Instant::now();
            for _ in 0..NEWS {
                let (give, take) = tokio::sync::oneshot::channel();
                aside(move || give.send(()).unwrap()).unwrap();
                take.await.unwrap();
            }
            assert!(started.elapsed() < TICK * NEWS / 2);
            let started = Instant::now();
            tokio::time::sleep(TICK * 3).await;
            assert!(started.elapsed() >= TICK * 3);
        });
    }
}
