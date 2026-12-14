//! Per-plugin call queue.
//!
//! A plugin's worker serves one request at a time. Callers wait their turn here
//! instead of being refused:
//!
//! - first come, first served within a class, with calls that can veto an
//!   action ([`Class::Guard`]) served before queued observers, because a
//!   person is waiting on them;
//! - the queue is bounded, so a plugin that falls behind sheds observer calls
//!   rather than growing without limit;
//! - a call that a newer call of the same kind makes pointless (navigation) is
//!   dropped from the queue;
//! - a caller that gives up (its future is dropped) leaves the queue, and never
//!   strands a turn it was handed.
//!
//! The gate is built on `Mutex` and `Condvar` plus wakers, so the same queue
//! serves async and blocking callers.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

/// How a call is queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Class {
    /// Can veto an action; served before queued observers.
    Guard,
    /// Told something happened.
    Observer,
}

/// Why a call did not get a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Skip {
    /// A newer call of the same kind replaced it in the queue.
    Superseded,
    /// The queue is full.
    Overflow,
    /// The plugin was unloaded.
    Closed,
    /// It waited too long.
    TimedOut,
}

enum State {
    Waiting(Option<Waker>),
    Granted,
    Superseded,
    Closed,
    /// Taken, timed out or abandoned.
    Done,
}

struct Waiter {
    state: Mutex<State>,
    wake: Condvar,
    key: Option<&'static str>,
}

impl Waiter {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Move a waiting waiter to `to` and wake it. False if it had moved on.
    fn settle(&self, to: State) -> bool {
        let mut state = self.lock();
        let State::Waiting(waker) = &mut *state else {
            return false;
        };
        let waker = waker.take();
        *state = to;
        drop(state);
        self.wake.notify_all();
        if let Some(waker) = waker {
            waker.wake();
        }
        true
    }

    fn waiting(&self) -> bool {
        matches!(*self.lock(), State::Waiting(_))
    }
}

#[derive(Default)]
struct Queues {
    busy: bool,
    closed: bool,
    /// Guards, then observers.
    waiting: [VecDeque<Arc<Waiter>>; 2],
}

pub(super) struct Gate {
    queues: Mutex<Queues>,
    max_waiting: usize,
}

/// The turn. Dropping it hands the gate to the next caller.
pub(super) struct Permit {
    gate: Arc<Gate>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.gate.release();
    }
}

enum Entry {
    Ready(Permit),
    Wait(Arc<Waiter>),
}

impl Gate {
    pub(super) fn new(max_waiting: usize) -> Arc<Self> {
        Arc::new(Self {
            queues: Mutex::default(),
            max_waiting,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Queues> {
        self.queues.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn release(&self) {
        let mut queues = self.lock();
        for queue in &mut queues.waiting {
            while let Some(waiter) = queue.pop_front() {
                if waiter.settle(State::Granted) {
                    return; // the gate stays busy, now for this waiter
                }
            }
        }
        queues.busy = false;
    }

    /// Stop admitting callers and fail those waiting. A turn already held runs on.
    pub(super) fn close(&self) {
        let mut queues = self.lock();
        queues.closed = true;
        for queue in &mut queues.waiting {
            for waiter in queue.drain(..) {
                waiter.settle(State::Closed);
            }
        }
    }

    fn enter(self: &Arc<Self>, class: Class, key: Option<&'static str>) -> Result<Entry, Skip> {
        let mut queues = self.lock();
        if queues.closed {
            return Err(Skip::Closed);
        }
        if !queues.busy {
            queues.busy = true;
            return Ok(Entry::Ready(Permit {
                gate: Arc::clone(self),
            }));
        }
        let index = usize::from(class == Class::Observer);
        if let Some(key) = key {
            queues.waiting[index].retain(|waiter| {
                let same = waiter.key == Some(key);
                !(same && waiter.settle(State::Superseded))
            });
        }
        queues.waiting[index].retain(|waiter| waiter.waiting());
        if queues.waiting[index].len() >= self.max_waiting {
            return Err(Skip::Overflow);
        }
        let waiter = Arc::new(Waiter {
            state: Mutex::new(State::Waiting(None)),
            wake: Condvar::new(),
            key,
        });
        queues.waiting[index].push_back(Arc::clone(&waiter));
        Ok(Entry::Wait(waiter))
    }

    /// Wait for a turn.
    pub(super) async fn acquire(
        self: &Arc<Self>,
        class: Class,
        key: Option<&'static str>,
    ) -> Result<Permit, Skip> {
        match self.enter(class, key)? {
            Entry::Ready(permit) => Ok(permit),
            Entry::Wait(waiter) => {
                Turn {
                    gate: Arc::clone(self),
                    waiter,
                    finished: false,
                }
                .await
            }
        }
    }

    /// Wait for a turn on this thread, for at most `max_wait`.
    pub(super) fn acquire_blocking(
        self: &Arc<Self>,
        class: Class,
        key: Option<&'static str>,
        max_wait: Duration,
    ) -> Result<Permit, Skip> {
        let waiter = match self.enter(class, key)? {
            Entry::Ready(permit) => return Ok(permit),
            Entry::Wait(waiter) => waiter,
        };
        let deadline = Instant::now() + max_wait;
        let mut state = waiter.lock();
        loop {
            match &*state {
                State::Granted => {
                    *state = State::Done;
                    return Ok(Permit {
                        gate: Arc::clone(self),
                    });
                }
                State::Superseded => return Err(Skip::Superseded),
                State::Closed => return Err(Skip::Closed),
                State::Done => return Err(Skip::Closed),
                State::Waiting(_) => {}
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                *state = State::Done;
                return Err(Skip::TimedOut);
            }
            state = waiter
                .wake
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// A queued async caller's wait.
struct Turn {
    gate: Arc<Gate>,
    waiter: Arc<Waiter>,
    finished: bool,
}

impl Future for Turn {
    type Output = Result<Permit, Skip>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.waiter.lock();
        let outcome = match &mut *state {
            State::Waiting(waker) => {
                *waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            State::Granted => Ok(Permit {
                gate: Arc::clone(&self.gate),
            }),
            State::Superseded => Err(Skip::Superseded),
            State::Closed | State::Done => Err(Skip::Closed),
        };
        *state = State::Done;
        drop(state);
        self.finished = true;
        Poll::Ready(outcome)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut state = self.waiter.lock();
        let granted = matches!(*state, State::Granted);
        *state = State::Done;
        drop(state);
        if granted {
            // The turn was handed over but never taken.
            self.gate.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callers_are_served_in_arrival_order_with_guards_first() {
        let gate = Gate::new(8);
        let held = gate
            .acquire_blocking(Class::Observer, None, Duration::ZERO)
            .unwrap();
        let served: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let mut threads = Vec::new();
        for (name, class) in [
            ("observer-1", Class::Observer),
            ("observer-2", Class::Observer),
            ("guard", Class::Guard),
        ] {
            let (waiting_gate, served) = (Arc::clone(&gate), Arc::clone(&served));
            threads.push(std::thread::spawn(move || {
                let permit = waiting_gate
                    .acquire_blocking(class, None, Duration::from_secs(10))
                    .unwrap();
                served.lock().unwrap().push(name);
                drop(permit);
            }));
            // Make arrival order deterministic.
            while gate.lock().waiting.iter().map(VecDeque::len).sum::<usize>() < threads.len() {
                std::thread::yield_now();
            }
        }
        drop(held);
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(
            *served.lock().unwrap(),
            ["guard", "observer-1", "observer-2"]
        );
    }

    #[test]
    fn a_full_queue_sheds_new_callers_and_a_newer_keyed_call_replaces_an_older() {
        let gate = Gate::new(2);
        let held = gate
            .acquire_blocking(Class::Observer, None, Duration::ZERO)
            .unwrap();
        let waiting: Vec<_> = (0..2)
            .map(|_| match gate.enter(Class::Observer, None).unwrap() {
                Entry::Wait(waiter) => waiter,
                Entry::Ready(_) => unreachable!(),
            })
            .collect();
        assert!(matches!(
            gate.enter(Class::Observer, None),
            Err(Skip::Overflow)
        ));
        // Guards have their own queue.
        assert!(matches!(gate.enter(Class::Guard, None), Ok(Entry::Wait(_))));
        drop(waiting);
        drop(held);

        let gate = Gate::new(8);
        let held = gate
            .acquire_blocking(Class::Observer, None, Duration::ZERO)
            .unwrap();
        let Ok(Entry::Wait(old)) = gate.enter(Class::Observer, Some("nav")) else {
            panic!("expected to queue");
        };
        let Ok(Entry::Wait(new)) = gate.enter(Class::Observer, Some("nav")) else {
            panic!("expected to queue");
        };
        assert!(matches!(*old.lock(), State::Superseded));
        assert!(new.waiting());
        assert_eq!(gate.lock().waiting[1].len(), 1);
        drop(held);
        assert!(matches!(*new.lock(), State::Granted));
    }

    #[tokio::test]
    async fn an_abandoned_wait_does_not_strand_the_turn() {
        use std::future::Future;
        let gate = Gate::new(8);
        let held = gate.acquire(Class::Observer, None).await.unwrap();
        let mut abandoned = Box::pin(gate.acquire(Class::Observer, None));
        std::future::poll_fn(|cx| {
            assert!(abandoned.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        let next = gate.acquire(Class::Observer, None);
        tokio::pin!(next);
        std::future::poll_fn(|cx| {
            assert!(next.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        // The turn is handed to the first waiter, which then gives up unseen.
        drop(held);
        drop(abandoned);
        let permit = tokio::time::timeout(Duration::from_secs(2), next)
            .await
            .expect("turn passed on to the next caller")
            .unwrap();
        drop(permit);
        assert!(!gate.lock().busy);
    }

    #[tokio::test]
    async fn closing_fails_waiters_and_refuses_newcomers() {
        let gate = Gate::new(8);
        let held = gate.acquire(Class::Observer, None).await.unwrap();
        let waiter = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move { gate.acquire(Class::Observer, None).await.err() }
        });
        while gate.lock().waiting[1].is_empty() {
            tokio::task::yield_now().await;
        }
        gate.close();
        assert_eq!(waiter.await.unwrap(), Some(Skip::Closed));
        assert_eq!(
            gate.acquire(Class::Guard, None).await.err(),
            Some(Skip::Closed)
        );
        drop(held);
    }

    #[test]
    fn a_blocking_wait_times_out_and_leaves_the_queue_usable() {
        let gate = Gate::new(8);
        let held = gate
            .acquire_blocking(Class::Observer, None, Duration::ZERO)
            .unwrap();
        assert_eq!(
            gate.acquire_blocking(Class::Observer, None, Duration::from_millis(30))
                .err(),
            Some(Skip::TimedOut)
        );
        drop(held);
        assert!(
            gate.acquire_blocking(Class::Observer, None, Duration::ZERO)
                .is_ok()
        );
    }
}
