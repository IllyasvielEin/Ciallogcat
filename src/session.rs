//! Stable evidence references, independent of view indices and capture epochs.
use serde::{Deserialize, Serialize};
pub use uuid::Uuid as SessionId;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RecordIdentity {
    pub session_id: SessionId,
    pub seq: u64,
    /// Successfully started stream, incremented after each confirmed start.
    pub segment: u64,
    /// Spawn attempt, including failed attempts; never a device process ID.
    pub attempt: u64,
    /// Host wall-clock observation in milliseconds, not device log time.
    pub observed_unix_ms: Option<u64>,
}

/// Owned by a live document, not by the rolling store or the UI selection.
/// Clear, retention, pause and reconnect must keep this same allocator.
pub struct Session {
    position: RecordIdentity,
    started: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            position: RecordIdentity {
                session_id: SessionId::new_v4(),
                seq: 0,
                segment: 0,
                attempt: 0,
                observed_unix_ms: None,
            },
            started: false,
        }
    }
}

impl Session {
    pub fn id(&self) -> SessionId {
        self.position.session_id
    }

    pub fn last_seq(&self) -> u64 {
        self.position.seq
    }

    pub fn begin_attempt(&mut self) -> Option<u64> {
        self.started = false;
        self.position.attempt = self.position.attempt.checked_add(1)?;
        Some(self.position.attempt)
    }

    pub fn stream_started(&mut self) -> Option<u64> {
        if self.position.attempt == 0 || self.started {
            return None;
        }
        self.position.segment = self.position.segment.checked_add(1)?;
        self.started = true;
        Some(self.position.segment)
    }

    /// Refuses unstarted streams and counter exhaustion instead of reusing IDs.
    pub fn next_record(&mut self, observed_unix_ms: Option<u64>) -> Option<RecordIdentity> {
        if !self.started {
            return None;
        }
        self.position.seq = self.position.seq.checked_add(1)?;
        self.position.observed_unix_ms = observed_unix_ms;
        Some(self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_survive_store_clear_retention_and_reconnect() {
        let mut session = Session::default();
        session.begin_attempt().unwrap();
        session.stream_started().unwrap();
        let first = session.next_record(Some(42)).unwrap();
        // Neither dropping rows nor starting a new ADB process resets seq.
        session.begin_attempt().unwrap();
        session.begin_attempt().unwrap(); // One failed start left no records.
        session.stream_started().unwrap();
        let second = session.next_record(None).unwrap();
        assert_eq!(first.session_id, second.session_id);
        assert_eq!((second.seq, second.segment, second.attempt), (2, 2, 3));
        assert_ne!(session.id(), Session::default().id());
        assert_eq!(second.observed_unix_ms, None);
        assert_eq!(
            serde_json::from_str::<RecordIdentity>(&serde_json::to_string(&second).unwrap())
                .unwrap(),
            second
        );
    }

    #[test]
    fn counters_never_wrap_or_stamp_before_start() {
        let mut session = Session::default();
        assert_eq!(session.stream_started(), None);
        assert_eq!(session.next_record(None), None);
        session.begin_attempt().unwrap();
        assert_eq!(session.next_record(None), None);
        session.stream_started().unwrap();
        assert_eq!(session.stream_started(), None);
        session.begin_attempt().unwrap();
        assert_eq!(session.next_record(None), None);
        session.stream_started().unwrap();
        session.position.seq = u64::MAX;
        assert_eq!(session.next_record(None), None);
        assert_eq!(session.last_seq(), u64::MAX);
        session.position.attempt = u64::MAX;
        assert_eq!(session.begin_attempt(), None);
        session.position.segment = u64::MAX;
        assert_eq!(session.stream_started(), None);
    }
}
