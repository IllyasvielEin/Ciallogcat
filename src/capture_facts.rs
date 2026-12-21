//! Bounded host observations that survive view clearing and artifact selection.
//! These are capture facts, not device events or proof of loss-free recording.
use std::collections::{BTreeMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::{
    capture_scope::CaptureScope, document::CaptureStatus, model::LogBuffer, session::Session,
};

const RECENT_OBSERVATIONS: usize = 64;
const DIAGNOSTIC_BYTES: usize = 1024;

pub fn unix_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| u64::try_from(time.as_millis()).ok())
}

#[derive(Default)]
pub(crate) struct CaptureFacts {
    intentional_stop: bool,
    gaps: BTreeMap<&'static str, u64>,
    omitted: u64,
    omitted_observations: u64,
    recent: VecDeque<Value>,
}

impl Session {
    fn gap(&mut self, kind: &'static str) {
        let n = self.facts.gaps.entry(kind).or_default();
        *n = n.saturating_add(1);
    }

    pub fn begin_attempt(&mut self, buffers: &[LogBuffer], scope: &CaptureScope) -> Option<u64> {
        // A graceful stop only introduces a gap if the same session resumes.
        let resumed = self.started && self.facts.intentional_stop;
        self.started = false;
        self.position.attempt = self.position.attempt.checked_add(1)?;
        if resumed {
            self.gap("resumed_host_pauses");
        }
        self.facts.intentional_stop = false;
        self.observe(
            "attempt_started",
            json!({"requested_buffers":buffers,"transport":"threadtime","capture_scope":scope,"logcat_scope_args":scope.logcat_args()}),
        );
        Some(self.position.attempt)
    }

    pub fn stop_requested(&mut self, reason: &str) {
        if self.facts.intentional_stop {
            return;
        }
        self.facts.intentional_stop = true;
        self.observe("stop_requested", json!({"reason":reason}));
    }

    pub fn exited(&mut self, code: Option<i32>, diagnostic: &str) {
        let kind = if !self.started {
            self.gap("capture_start_failures");
            "start_failed"
        } else if !self.facts.intentional_stop {
            self.gap("stream_interruptions");
            "stream_interrupted"
        } else {
            "stream_stopped"
        };
        let end = diagnostic.floor_char_boundary(DIAGNOSTIC_BYTES);
        self.observe(
            kind,
            json!({"exit_code":code,"diagnostic":&diagnostic[..end],"diagnostic_truncated":end<diagnostic.len()}),
        );
    }

    pub fn fault(&mut self) {
        self.gap("host_capture_faults");
        self.observe("host_capture_fault", json!({}));
    }

    pub fn process_observation(&mut self, observation: Value) {
        self.observe("process_snapshot_change", observation);
    }

    pub fn snapshot_completed(&mut self) {
        self.facts.intentional_stop = true;
        self.observe("snapshot_completed", json!({}));
    }

    pub fn record_discarded(&mut self) {
        self.gap("host_discarded_records");
    }

    pub fn retention_removed(&mut self, count: usize) {
        self.facts.omitted = self.facts.omitted.saturating_add(count as u64);
    }

    pub fn view_cleared(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        self.retention_removed(count);
        self.observe("local_view_cleared", json!({"records":count}));
    }

    pub fn omitted(&self) -> u64 {
        self.facts.omitted
    }

    pub fn snapshot(&self, state: &str) -> CaptureStatus {
        let facts = &self.facts;
        let gaps = facts
            .gaps
            .iter()
            .map(|(&kind, count)| {
                let mut gap = json!({"kind":kind,"count":count});
                if kind != "host_discarded_records" {
                    gap["loss"] = "unknown".into();
                }
                gap
            })
            .collect();
        CaptureStatus {
            state: state.into(),
            completeness: if facts.gaps.is_empty() {
                "unknown"
            } else {
                "partial"
            }
            .into(),
            observed_unix_ms: unix_ms(),
            known_gaps: gaps,
            attempts: self.position.attempt,
            recent_observations: facts.recent.iter().cloned().collect(),
            omitted_observations: facts.omitted_observations,
            stop_reason: None,
        }
    }
    pub(crate) fn observe(&mut self, kind: &str, details: Value) {
        if self.facts.recent.len() == RECENT_OBSERVATIONS {
            self.facts.recent.pop_front();
            self.facts.omitted_observations = self.facts.omitted_observations.saturating_add(1);
        }
        self.facts.recent.push_back(json!({
            "kind":kind,"attempt":self.position.attempt,"segment":self.started.then_some(self.position.segment),
            "after_seq":self.last_seq(),"observed_unix_ms":unix_ms(),"details":details,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interruption_survives_bounded_history_and_view_changes() {
        let mut facts = Session::default();
        for attempt in 1..=100 {
            let scope = CaptureScope::default();
            assert_eq!(
                facts.begin_attempt(&LogBuffer::defaults(), &scope),
                Some(attempt)
            );
            assert_eq!(facts.stream_started(), Some(attempt));
            facts.next_record(None).unwrap();
            facts.exited(Some(17), &"失".repeat(1000));
        }
        facts.retention_removed(40);
        facts.view_cleared(60);
        let snapshot = facts.snapshot("reconnecting");
        assert_eq!(snapshot.completeness, "partial");
        assert_eq!(snapshot.known_gaps[0]["count"], 100);
        assert_eq!(snapshot.recent_observations.len(), 64);
        assert_eq!(snapshot.omitted_observations, 237);
        assert!(serde_json::to_vec(&snapshot).unwrap().len() < 64 * 2048);
        assert_eq!(facts.omitted(), 100);
        let last = snapshot.recent_observations.last().unwrap();
        for key in ["attempt", "segment", "after_seq"] {
            assert_eq!(last[key], 100);
        }
    }

    #[test]
    fn final_stop_is_not_an_interruption_but_resume_has_unknown_gap() {
        let mut facts = Session::default();
        facts
            .begin_attempt(&LogBuffer::defaults(), &Default::default())
            .unwrap();
        facts.stream_started().unwrap();
        facts.stop_requested("user_pause");
        facts.stop_requested("user_pause");
        facts.exited(None, "host stopped");
        assert!(facts.snapshot("paused").known_gaps.is_empty());
        facts
            .begin_attempt(&[LogBuffer::Crash], &Default::default())
            .unwrap();
        facts.exited(Some(1), "permission denied");
        let snapshot = facts.snapshot("failed");
        assert_eq!(snapshot.completeness, "partial");
        assert_eq!(snapshot.known_gaps.len(), 2);
        assert_eq!(snapshot.known_gaps[1]["kind"], "resumed_host_pauses");
        assert_eq!(snapshot.known_gaps[1]["count"], 1);
        assert!(
            !snapshot
                .known_gaps
                .iter()
                .any(|gap| gap["kind"] == "stream_interruptions")
        );
    }

    #[test]
    fn started_arriving_after_stop_request_still_records_resume_gap() {
        let mut facts = Session::default();
        facts
            .begin_attempt(&LogBuffer::defaults(), &Default::default())
            .unwrap();
        facts.stop_requested("user_pause");
        facts.stream_started().unwrap();
        facts.exited(None, "stopped after draining");
        assert!(facts.snapshot("paused").known_gaps.is_empty());
        facts
            .begin_attempt(&LogBuffer::defaults(), &Default::default())
            .unwrap();
        assert!(
            facts
                .snapshot("starting")
                .known_gaps
                .iter()
                .any(|gap| gap["kind"] == "resumed_host_pauses" && gap["count"] == 1)
        );
    }
}
