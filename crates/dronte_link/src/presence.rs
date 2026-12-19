//! Whether Dronte is present, derived only from the last hello / request outcome.
//!
//! No polling and no timers: a pipe thread updates the flag when Dronte says hello, when its
//! connection closes, and when an outgoing request succeeds or fails. Subscribers are woken
//! only when the value actually changes.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};

#[derive(Debug, Default)]
pub(crate) struct Presence {
    present: AtomicBool,
    /// Open connections that said `hello` as Dronte.
    connections: AtomicUsize,
    subscribers: Mutex<Vec<UnboundedSender<bool>>>,
}

impl Presence {
    pub(crate) fn is_present(&self) -> bool {
        self.present.load(Ordering::SeqCst)
    }

    /// Returns the current value immediately and then one item per change.
    pub(crate) fn subscribe(&self) -> UnboundedReceiver<bool> {
        let (tx, rx) = unbounded();
        let mut subs = lock(&self.subscribers);
        let _ = tx.unbounded_send(self.is_present());
        subs.push(tx);
        rx
    }

    fn publish(&self, value: bool) {
        if self.present.swap(value, Ordering::SeqCst) != value {
            lock(&self.subscribers).retain(|tx| tx.unbounded_send(value).is_ok());
        }
    }

    /// Dronte said `hello` on the server pipe.
    pub(crate) fn dronte_hello(&self) {
        self.connections.fetch_add(1, Ordering::SeqCst);
        self.publish(true);
    }

    /// A Dronte connection ended: absent once the last one is gone.
    pub(crate) fn dronte_closed(&self) {
        let previous = self.decrement_connections();
        if previous <= 1 {
            self.publish(false);
        }
    }

    fn decrement_connections(&self) -> usize {
        let mut current = self.connections.load(Ordering::SeqCst);
        loop {
            let next = current.saturating_sub(1);
            match self.connections.compare_exchange(
                current,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return current,
                Err(actual) => current = actual,
            }
        }
    }

    /// The service closed: absent regardless of the open connections.
    pub(crate) fn dronte_gone(&self) {
        self.connections.store(0, Ordering::SeqCst);
        self.publish(false);
    }

    /// Outcome of an outgoing request to Dronte.
    pub(crate) fn client_settled(&self, dronte_present: bool) {
        if dronte_present || self.connections.load(Ordering::SeqCst) == 0 {
            self.publish(dronte_present);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
