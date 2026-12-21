//! One active job and at most one replacement. Superseding a job cancels its
//! work and discards any unread result before the new snapshot is installed.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

type Job = Box<dyn FnOnce() + Send>;

/// Create the thread lazily. A reply channel belongs to one request, so
/// replacing it also discards a completed but unread reply from the old job.
pub struct Worker<T> {
    pending: Arc<Mutex<Option<Job>>>,
    signal: Option<mpsc::SyncSender<()>>,
    active: Option<(Arc<AtomicBool>, mpsc::Receiver<T>)>,
}

impl<T> Default for Worker<T> {
    fn default() -> Self {
        Self {
            pending: Arc::default(),
            signal: None,
            active: None,
        }
    }
}
impl<T> Worker<T> {
    pub fn busy(&self) -> bool {
        self.active.is_some()
    }
    pub fn cancel(&mut self) {
        if let Some((flag, _)) = self.active.take() {
            flag.store(true, Ordering::Release);
            *self.pending.lock().unwrap() = None;
        }
    }
    pub fn take(&mut self) -> Option<T> {
        let value = self.active.as_ref()?.1.try_recv().ok()?;
        self.active = None;
        Some(value)
    }
    pub fn submit<I: Send + 'static>(
        &mut self,
        wake: crate::WakeSignal,
        input: I,
        work: impl FnOnce(I, &AtomicBool) -> T + Send + 'static,
    ) where
        T: Send + 'static,
    {
        self.cancel();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.active = Some((cancel.clone(), rx));
        *self.pending.lock().unwrap() = Some(Box::new(move || {
            if tx.send(work(input, &cancel)).is_ok() {
                wake.notify();
            }
        }));
        let signal = self.signal.get_or_insert_with(|| {
            let (signal, rx) = mpsc::sync_channel(1);
            let pending = self.pending.clone();
            std::thread::spawn(move || {
                while rx.recv().is_ok() {
                    let job = pending.lock().unwrap().take();
                    if let Some(job) = job {
                        job();
                    }
                }
            });
            signal
        });
        let _ = signal.try_send(());
    }
}
impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn supersede_discards_stale_work_and_close_cancels_active_job() {
        let (start, started) = mpsc::channel();
        let (finish, finished) = mpsc::channel();
        let mut worker = Worker::default();
        let mut submit = |value: u64| {
            let (tx, rx) = mpsc::channel();
            let start = start.clone();
            let finish = finish.clone();
            worker.submit(crate::WakeSignal::default(), value, move |value, cancel| {
                start.send(value).unwrap();
                rx.recv().unwrap();
                finish.send(cancel.load(Ordering::Acquire)).unwrap();
                value
            });
            tx
        };
        let wait = Duration::from_secs(3);
        let first = submit(1);
        assert_eq!(started.recv_timeout(wait).unwrap(), 1);
        let _superseded = submit(2);
        let last = submit(3);
        first.send(()).unwrap();
        assert!(finished.recv_timeout(wait).unwrap());
        assert_eq!(started.recv_timeout(wait).unwrap(), 3);
        assert!(worker.busy());
        assert_eq!(worker.take(), None);
        drop(worker);
        last.send(()).unwrap();
        assert!(finished.recv_timeout(wait).unwrap());
    }

    #[test]
    fn replacement_discards_unread_results_and_signals_only_on_publication() {
        let (tx, rx) = mpsc::channel();
        let wake = crate::WakeSignal::new(move || tx.send(()).unwrap());
        let mut worker = Worker::default();
        for value in [42, 43] {
            worker.submit(wake.clone(), value, |n, _| n + 1);
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        assert_eq!(worker.take(), Some(44));
        assert!(!worker.busy());
        assert_eq!(worker.take(), None);
    }
}
