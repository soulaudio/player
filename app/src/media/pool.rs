use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

type DecodeJob = Box<dyn FnOnce() + Send + 'static>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    Visible,
    Prefetch,
    Idle,
}

struct Queue {
    visible: VecDeque<(u64, DecodeJob)>,
    prefetch: VecDeque<(u64, DecodeJob)>,
    idle: VecDeque<(u64, DecodeJob)>,
    cancelled: HashSet<u64>,
    shutdown: bool,
}

impl Queue {
    fn pop(&mut self) -> Option<(u64, DecodeJob)> {
        for q in [&mut self.visible, &mut self.prefetch, &mut self.idle] {
            while let Some((token, job)) = q.pop_front() {
                if self.cancelled.remove(&token) {
                    continue; // scrolled away before it ran
                }
                return Some((token, job));
            }
        }
        None
    }
}

/// Bounded priority decode pool: Visible > Prefetch > Idle, with cancellation of
/// scrolled-away work. Size = clamp(available_parallelism - 1, 2..=6), leaving a core
/// for UI + audio (rune runs its own pool for its built-in formats).
pub(crate) struct PoolHandle {
    shared: Arc<(Mutex<Queue>, Condvar)>,
}

pub(crate) fn pool_size() -> usize {
    let n = std::thread::available_parallelism()
        .map(|p| p.get())
        .unwrap_or(4);
    n.saturating_sub(1).clamp(2, 6)
}

impl PoolHandle {
    pub(crate) fn new(workers: usize) -> Self {
        let shared = Arc::new((
            Mutex::new(Queue {
                visible: VecDeque::new(),
                prefetch: VecDeque::new(),
                idle: VecDeque::new(),
                cancelled: HashSet::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        for _ in 0..workers.max(1) {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("media-decode".into())
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, cv) = &*shared;
                            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                            loop {
                                if q.shutdown {
                                    return;
                                }
                                if let Some(job) = q.pop() {
                                    break job;
                                }
                                q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
                            }
                        };
                        // A panicking decode must not unwind (and so terminate) this worker:
                        // that would permanently shrink the pool with no respawn, and a job's
                        // own `catch_unwind` could still miss a panic outside the decode. Swallow
                        // the unwind here and take the next job.
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.1()));
                    }
                })
                .expect("media decode worker");
        }
        Self { shared }
    }

    pub(crate) fn submit(&self, token: u64, prio: Priority, job: DecodeJob) {
        let (lock, cv) = &*self.shared;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.cancelled.remove(&token);
        match prio {
            Priority::Visible => q.visible.push_back((token, job)),
            Priority::Prefetch => q.prefetch.push_back((token, job)),
            Priority::Idle => q.idle.push_back((token, job)),
        }
        cv.notify_one();
    }

    pub(crate) fn cancel(&self, token: u64) {
        let (lock, _cv) = &*self.shared;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        // Only remember a cancellation for a token that is actually still queued. A `cancelled`
        // entry is cleared only when its exact token is later dequeued (`Queue::pop`), so
        // recording a token that already ran, finished, or was never queued would leak forever,
        // and scroll-cancellation (Task 4) would grow the set without bound.
        let still_queued = q
            .visible
            .iter()
            .chain(q.prefetch.iter())
            .chain(q.idle.iter())
            .any(|(t, _)| *t == token);
        if still_queued {
            q.cancelled.insert(token);
        }
    }

    #[cfg(test)]
    pub(crate) fn cancelled_len(&self) -> usize {
        let (lock, _cv) = &*self.shared;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancelled
            .len()
    }
}

impl Drop for PoolHandle {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.shutdown = true;
        cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn pool_size_is_clamped() {
        assert!((2..=6).contains(&pool_size()));
    }

    #[test]
    fn visible_runs_before_idle_and_cancel_skips() {
        let pool = PoolHandle::new(1); // single worker => deterministic order
        let (tx, rx) = mpsc::channel::<&'static str>();
        // Block the one worker on a gate so we can enqueue out of priority order first.
        // `started` confirms the worker has actually dequeued the gate job and is parked on
        // it BEFORE we enqueue the rest; without that handshake the worker could pop the
        // later higher-priority job first and the ordering asserted below would be a race.
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let g = tx.clone();
        pool.submit(
            1,
            Priority::Idle,
            Box::new(move || {
                started_tx.send(()).ok();
                gate_rx.recv().ok();
                g.send("gate").ok();
            }),
        );
        started_rx.recv().unwrap(); // the worker is now parked on the gate
        let a = tx.clone();
        pool.submit(
            2,
            Priority::Idle,
            Box::new(move || {
                a.send("idle").ok();
            }),
        );
        pool.submit(3, Priority::Idle, Box::new(|| {})); // will be cancelled
        pool.cancel(3);
        let v = tx.clone();
        pool.submit(
            4,
            Priority::Visible,
            Box::new(move || {
                v.send("visible").ok();
            }),
        );
        gate_tx.send(()).ok(); // release the worker
        assert_eq!(rx.recv().unwrap(), "gate");
        assert_eq!(
            rx.recv().unwrap(),
            "visible",
            "visible jumps ahead of queued idle"
        );
        assert_eq!(rx.recv().unwrap(), "idle");
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "cancelled never ran"
        );
    }

    #[test]
    fn a_panicking_job_does_not_kill_the_worker() {
        // A decode job that panics must not unwind (and so terminate) its worker thread, which
        // would permanently shrink the pool with no respawn. The worker swallows the unwind and
        // takes the next job.
        let pool = PoolHandle::new(1); // a single worker: if it dies, nothing else runs
        let (tx, rx) = mpsc::channel::<&'static str>();
        pool.submit(1, Priority::Visible, Box::new(|| panic!("decode boom")));
        let t = tx.clone();
        pool.submit(
            2,
            Priority::Visible,
            Box::new(move || {
                t.send("alive").ok();
            }),
        );
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
            "alive",
            "the worker survived the panic and ran the next job"
        );
    }

    #[test]
    fn cancel_of_unqueued_tokens_does_not_grow_the_cancelled_set() {
        // Cancelling a token that already ran, finished, or was never queued must not leak into
        // the `cancelled` set (it is otherwise only cleared when its exact token is dequeued), or
        // scroll-cancellation (Task 4) would grow it without bound.
        let pool = PoolHandle::new(2);
        for t in 0..10_000u64 {
            pool.cancel(t); // none of these tokens are queued
        }
        assert_eq!(
            pool.cancelled_len(),
            0,
            "cancelling never-queued tokens must not accumulate"
        );
    }
}
