//! One active job and at most one replacement. Superseding a job cancels its
//! work and discards any unread result before the new snapshot is installed.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

struct Slot<I, O> {
    pending: Option<I>,
    result: Option<O>,
    cancel: Arc<AtomicBool>,
}

pub struct Worker<I, O> {
    slot: Arc<Mutex<Slot<I, O>>>,
    send: mpsc::SyncSender<()>,
}

impl<I: Send + 'static, O: Send + 'static> Worker<I, O> {
    pub fn new(
        wake: crate::WakeSignal,
        work: impl Fn(I, &AtomicBool) -> O + Send + 'static,
    ) -> Self {
        let slot = Arc::new(Mutex::new(Slot {
            pending: None,
            result: None,
            cancel: Arc::default(),
        }));
        let (send, rx) = mpsc::sync_channel(1);
        let state = slot.clone();
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                let (job, token) = {
                    let mut s = state.lock().unwrap();
                    let Some(job) = s.pending.take() else {
                        continue;
                    };
                    (job, s.cancel.clone())
                };
                let result = work(job, &token);
                let mut s = state.lock().unwrap();
                if !token.load(Ordering::Acquire) {
                    s.result = Some(result);
                    drop(s);
                    wake.notify();
                }
            }
        });
        Self { slot, send }
    }
    pub fn replace(&self, job: Option<I>) {
        let mut s = self.slot.lock().unwrap();
        s.cancel.store(true, Ordering::Release);
        s.cancel = Arc::default();
        s.result = None;
        s.pending = job;
        let _ = self.send.try_send(());
    }
    pub fn take(&self) -> Option<O> {
        self.slot.lock().unwrap().result.take()
    }
}
impl<I, O> Drop for Worker<I, O> {
    fn drop(&mut self) {
        let mut s = self.slot.lock().unwrap();
        s.pending = None;
        s.cancel.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn supersede_discards_stale_work_and_close_cancels_active_job() {
        let (start, started) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let (finish, finished) = mpsc::channel();
        let worker = Worker::new(crate::WakeSignal::default(), move |value: u64, cancel| {
            start.send(value).unwrap();
            rx.recv().unwrap();
            finish.send(cancel.load(Ordering::Acquire)).unwrap();
            value
        });
        let wait = Duration::from_secs(3);
        worker.replace(Some(1));
        assert_eq!(started.recv_timeout(wait).unwrap(), 1);
        worker.replace(Some(2));
        worker.replace(Some(3));
        tx.send(()).unwrap();
        assert!(finished.recv_timeout(wait).unwrap());
        assert_eq!(started.recv_timeout(wait).unwrap(), 3);
        assert_eq!(worker.take(), None);
        drop(worker);
        tx.send(()).unwrap();
        assert!(finished.recv_timeout(wait).unwrap());
    }
}
