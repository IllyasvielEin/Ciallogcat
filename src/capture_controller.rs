//! Both front ends gate a replacement on the old reader's final exit.
//! The requested serial, scope and buffers stay with the front end so a
//! replacement always starts from the latest applied configuration.
use std::time::{Duration, Instant};

const TIMEOUT: &str = "等待旧采集退出超过 5 秒；新采集不会启动。仍在等待停止确认。";
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const STABLE_RUN: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Intent {
    Capture,
    Paused,
    #[default]
    Closed,
}

#[derive(Default)]
pub enum Status {
    #[default]
    Idle,
    Starting,
    Running(Instant),
    Stopping(Instant),
    Backoff(Instant, String),
    Failed(String),
}

#[derive(Default)]
pub struct Controller {
    pub intent: Intent,
    pub status: Status,
    pub active: Option<u64>,
    pub retry: u8,
    generation: u64,
}

impl Controller {
    /// Returns true once per child, when its owner needs to send Stop.
    pub fn request(&mut self, intent: Intent, now: Instant) -> bool {
        self.intent = intent;
        self.retry = 0;
        if self.active.is_none() {
            self.status = Status::Idle;
        } else if !self.is_stopping() {
            self.status = Status::Stopping(now + STOP_TIMEOUT);
            return true;
        }
        false
    }
    pub fn is_stopping(&self) -> bool {
        self.active.is_some() && matches!(self.status, Status::Stopping(_) | Status::Failed(_))
    }
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        match self.status {
            Status::Stopping(at) | Status::Backoff(at, _) if at > now => Some(at),
            _ => None,
        }
    }
    fn expire(&mut self, now: Instant) {
        if let Status::Stopping(deadline) = self.status
            && now >= deadline
        {
            self.status = Status::Failed(TIMEOUT.into());
        }
    }
    pub fn poll(&mut self, now: Instant, ready: bool) -> Option<u64> {
        self.expire(now);
        if !ready
            || self.intent != Intent::Capture
            || self.active.is_some()
            || matches!(self.status, Status::Failed(_))
            || self.next_deadline(now).is_some()
        {
            return None;
        }
        let Some(id) = self.generation.checked_add(1) else {
            self.status = Status::Failed("采集 attempt 计数已耗尽。".into());
            return None;
        };
        self.generation = id;
        self.active = Some(id);
        self.status = Status::Starting;
        Some(id)
    }
    pub fn started(&mut self, id: u64, now: Instant) {
        if self.active == Some(id) && matches!(self.status, Status::Starting) {
            self.status = Status::Running(now);
        }
    }
    pub fn completed(&mut self, id: u64, now: Instant) -> bool {
        if self.active == Some(id) && !self.is_stopping() {
            self.intent = Intent::Paused;
        }
        self.exited(id, String::new(), now)
    }
    pub fn exited(&mut self, id: u64, error: String, now: Instant) -> bool {
        if self.active != Some(id) {
            return false;
        }
        self.expire(now);
        self.active = None;
        if let Status::Running(since) = self.status
            && now.duration_since(since) >= STABLE_RUN
        {
            self.retry = 0;
        }
        self.status = match self.status {
            Status::Failed(ref e) if e == TIMEOUT => {
                Status::Failed("停止确认曾超时，旧采集现已退出；请手动重试。".into())
            }
            Status::Failed(_) => return true,
            Status::Stopping(_) => Status::Idle,
            _ if self.intent != Intent::Capture => Status::Idle,
            _ if self.retry == 3 => Status::Failed(format!("自动重连已尝试 3 次：{error}")),
            _ => {
                let delay = Duration::from_secs(1 << self.retry);
                self.retry += 1;
                Status::Backoff(now + delay, error)
            }
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn start(c: &mut Controller, now: Instant) -> u64 {
        c.poll(now, true).expect("expected start")
    }

    #[test]
    fn replacement_requests_coalesce_until_the_previous_stream_exits() {
        let now = Instant::now();
        let mut c = Controller::default();
        c.request(Intent::Capture, now);
        let old = start(&mut c, now);
        assert!(c.request(Intent::Paused, now));
        assert!(!c.request(Intent::Capture, now));
        assert!(c.poll(now, true).is_none());
        assert!(!c.exited(old + 1, "stale".into(), now));
        assert!(c.exited(old, "stopped".into(), now));
        assert!(start(&mut c, now) > old);
    }

    #[test]
    fn finite_completion_stops_intent_but_preserves_a_concurrent_replacement() {
        let now = Instant::now();
        let mut c = Controller::default();
        c.request(Intent::Capture, now);
        let id = start(&mut c, now);
        assert!(!c.completed(id + 1, now));
        assert_eq!(c.active, Some(id));
        assert!(c.completed(id, now));
        assert_eq!(c.intent, Intent::Paused);
        assert!(c.poll(now + Duration::from_secs(60), true).is_none());
        c.request(Intent::Capture, now);
        let old = start(&mut c, now);
        c.request(Intent::Capture, now);
        assert!(c.completed(old, now));
        assert!(start(&mut c, now) > old);
    }

    #[test]
    fn finite_completion_does_not_erase_stop_failures() {
        for halt in [false, true] {
            let now = Instant::now();
            let mut c = Controller::default();
            c.request(Intent::Capture, now);
            let id = start(&mut c, now);
            if halt {
                c.status = Status::Failed("output failed".into());
            } else {
                c.request(Intent::Capture, now);
            }
            assert!(c.completed(id, if halt { now } else { now + STOP_TIMEOUT }));
            assert!(matches!(c.status, Status::Failed(_)));
            assert!(c.poll(now + STOP_TIMEOUT, true).is_none());
        }
    }

    #[test]
    fn flapping_is_limited_to_three_retries_and_started_does_not_reset_budget() {
        let mut now = Instant::now();
        let mut c = Controller::default();
        c.request(Intent::Capture, now);
        let mut id = start(&mut c, now);
        for seconds in [1, 2, 4] {
            c.started(id, now);
            c.exited(id, "disconnected".into(), now);
            assert!(c.poll(now + Duration::from_millis(999), true).is_none());
            now += Duration::from_secs(seconds);
            id = start(&mut c, now);
        }
        c.started(id, now);
        c.exited(id, "disconnected".into(), now);
        assert!(matches!(c.status, Status::Failed(_)));
        assert!(c.poll(now + Duration::from_secs(600), true).is_none());
    }

    #[test]
    fn pause_and_close_cancel_backoff_and_stopping_timeout_never_starts_replacement() {
        for intent in [Intent::Paused, Intent::Closed] {
            let now = Instant::now();
            let mut c = Controller::default();
            c.request(Intent::Capture, now);
            let id = start(&mut c, now);
            c.exited(id, "disconnected".into(), now);
            c.request(intent, now);
            assert!(c.poll(now + Duration::from_secs(10), true).is_none());
        }
        let now = Instant::now();
        let mut c = Controller::default();
        c.request(Intent::Capture, now);
        let old = start(&mut c, now);
        c.request(Intent::Capture, now);
        c.poll(now + STOP_TIMEOUT, true);
        assert!(matches!(c.status, Status::Failed(_)));
        c.request(Intent::Capture, now + STOP_TIMEOUT);
        assert!(c.poll(now + STOP_TIMEOUT, true).is_none());
        c.exited(old, "late exit".into(), now + STOP_TIMEOUT);
        assert!(c.poll(now + STOP_TIMEOUT, true).is_none());
        c.request(Intent::Capture, now + STOP_TIMEOUT);
        assert!(c.poll(now + STOP_TIMEOUT, true).is_some());
    }

    #[test]
    fn stable_run_restores_retry_budget_and_missing_device_does_not_spend_it() {
        let now = Instant::now();
        let mut c = Controller::default();
        c.request(Intent::Capture, now);
        let old = start(&mut c, now);
        c.exited(old, "first failure".into(), now);
        assert!(c.poll(now + Duration::from_secs(10), false).is_none());
        let id = start(&mut c, now + Duration::from_secs(10));
        c.started(id, now + Duration::from_secs(10));
        let end = now + Duration::from_secs(10) + STABLE_RUN;
        c.exited(id, "later failure".into(), end);
        assert!(matches!(c.status, Status::Backoff(..)));
        assert_eq!(c.retry, 1);
        assert!(c.poll(end + Duration::from_secs(1), true).is_some());
    }

    #[test]
    fn late_exit_without_an_intermediate_timer_tick_does_not_restart() {
        let now = Instant::now();
        let mut c = Controller::default();
        c.request(Intent::Capture, now);
        let old = start(&mut c, now);
        c.request(Intent::Capture, now);
        c.exited(old, "late exit".into(), now + STOP_TIMEOUT);
        assert!(matches!(c.status, Status::Failed(_)));
        assert!(c.poll(now + STOP_TIMEOUT, true).is_none());
    }
}
