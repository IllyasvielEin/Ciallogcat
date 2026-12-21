use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

/// A single queued notification coalesces bursts. A disconnected producer
/// flushes its last wake so a reader never strands a trailing entry.
#[derive(Clone, Default)]
pub struct WakeSignal(Option<Arc<dyn Fn() + Send + Sync>>);

impl WakeSignal {
    pub fn new(f: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(f)))
    }
    pub fn notify(&self) {
        if let Some(f) = &self.0 {
            f();
        }
    }
    pub fn coalesced(&self, interval: Duration) -> Self {
        let Some(f) = self.0.clone() else {
            return Self::default();
        };
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                let deadline = Instant::now() + interval;
                while let Some(delay) = deadline.checked_duration_since(Instant::now()) {
                    if rx.recv_timeout(delay).is_err() {
                        break;
                    }
                }
                f();
            }
        });
        Self::new(move || {
            let _ = tx.try_send(());
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    #[test]
    fn single_entry_after_prior_wake_is_delivered_without_further_production() {
        let (tx, rx) = mpsc::channel();
        let wake = WakeSignal::new(move || {
            let _ = tx.send(());
        });
        let merged = wake.coalesced(Duration::from_millis(10));
        merged.notify();
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        merged.notify();
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn burst_preserves_final_state_and_coalesces_callbacks() {
        let produced = Arc::new(AtomicUsize::new(0));
        let observed = produced.clone();
        let (tx, rx) = mpsc::channel();
        let merged = WakeSignal::new(move || {
            let _ = tx.send(observed.load(Ordering::Acquire));
        })
        .coalesced(Duration::from_millis(10));
        for index in 1..=50_000 {
            produced.store(index, Ordering::Release);
            merged.notify();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut callbacks = 0;
        loop {
            let observed = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            callbacks += 1;
            if observed == 50_000 {
                break;
            }
        }
        assert!(callbacks < 50_000, "notifications must merge");
    }

    #[test]
    fn dropping_final_clone_flushes_pending_wake_without_waiting_for_interval() {
        let (tx, rx) = mpsc::channel();
        let merged = WakeSignal::new(move || {
            let _ = tx.send(());
        })
        .coalesced(Duration::from_secs(60));
        let clone = merged.clone();
        merged.notify();
        drop(merged);
        assert!(rx.try_recv().is_err());
        drop(clone);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }
}
