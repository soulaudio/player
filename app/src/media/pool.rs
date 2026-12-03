use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

type DecodeJob = Box<dyn FnOnce() + Send + 'static>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    Visible,
    /// Background upkeep, served only after every `Visible` job. Retained for the pool's generic
    /// two-priority design and its priority-ordering tests; the sole current production consumer
    /// (`warm.rs`) submits only `Visible`, so in a non-test build this variant is unconstructed.
    #[allow(dead_code)]
    Idle,
}

struct Queue {
    visible: VecDeque<(u64, DecodeJob)>,
    idle: VecDeque<(u64, DecodeJob)>,
    cancelled: HashSet<u64>,
    shutdown: bool,
}

impl Queue {
    fn pop(&mut self) -> Option<(u64, DecodeJob)> {
        for q in [&mut self.visible, &mut self.idle] {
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

/// Bounded priority worker pool: Visible jobs ahead of Idle (background upkeep). Size =
/// clamp(available_parallelism - 2, 2..=12), leaving several cores for UI + audio (rune runs
/// its own pool for its built-in formats). A generic utility, no longer media-specific: core's
/// `soul-audio-media::MediaStore` schedules its own decodes now, so the one remaining consumer
/// is `warm.rs`'s off-thread browse-model builder (`Warmer`).
pub(crate) struct PoolHandle {
    shared: Arc<(Mutex<Queue>, Condvar)>,
}

impl PoolHandle {
    pub(crate) fn new(workers: usize) -> Self {
        let shared = Arc::new((
            Mutex::new(Queue {
                visible: VecDeque::new(),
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
            Priority::Idle => q.idle.push_back((token, job)),
        }
        cv.notify_one();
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
    fn visible_runs_before_idle() {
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
        let v = tx.clone();
        pool.submit(
            3,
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
}
