//! Bounded host observations that survive view clearing and artifact selection.
//! These are capture facts, not device events or proof of loss-free recording.
use std::collections::{BTreeMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::document::CaptureStatus;
use crate::model::LogBuffer;

const RECENT_OBSERVATIONS: usize = 64;
const DIAGNOSTIC_BYTES: usize = 1024;

pub fn unix_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| u64::try_from(time.as_millis()).ok())
}

#[derive(Default)]
pub struct CaptureFacts {
    attempt: u64,
    segment: Option<u64>,
    intentional_stop: bool,
    gaps: BTreeMap<&'static str, u64>,
    retention_removed: u64,
    cleared_records: u64,
    omitted_observations: u64,
    recent: VecDeque<Value>,
}

impl CaptureFacts {
    fn gap(&mut self, kind: &'static str) {
        let n = self.gaps.entry(kind).or_default();
        *n = n.saturating_add(1);
    }

    pub fn begin_attempt(
        &mut self,
        attempt: u64,
        buffers: &[LogBuffer],
        scope: &crate::capture_scope::CaptureScope,
        after_seq: u64,
    ) {
        // A graceful stop only introduces a gap if the same session resumes.
        if self.intentional_stop && self.segment.is_some() {
            self.gap("resumed_host_pauses");
        }
        self.attempt = attempt;
        self.segment = None;
        self.intentional_stop = false;
        self.observe(
            "attempt_started",
            after_seq,
            json!({"requested_buffers":buffers,"transport":"threadtime","capture_scope":scope,"logcat_scope_args":scope.logcat_args()}),
        );
    }

    pub fn stream_started(&mut self, segment: u64, after_seq: u64) {
        self.segment = Some(segment);
        self.observe("stream_started", after_seq, json!({}));
    }

    pub fn stop_requested(&mut self, reason: &str, after_seq: u64) {
        if self.intentional_stop {
            return;
        }
        self.intentional_stop = true;
        self.observe("stop_requested", after_seq, json!({"reason":reason}));
    }

    pub fn exited(&mut self, code: Option<i32>, diagnostic: &str, after_seq: u64) {
        let kind = if self.segment.is_none() {
            self.gap("capture_start_failures");
            "start_failed"
        } else if !self.intentional_stop {
            self.gap("stream_interruptions");
            "stream_interrupted"
        } else {
            "stream_stopped"
        };
        let end = diagnostic.floor_char_boundary(DIAGNOSTIC_BYTES);
        self.observe(
            kind,
            after_seq,
            json!({"exit_code":code,"diagnostic":&diagnostic[..end],"diagnostic_truncated":end<diagnostic.len()}),
        );
    }

    pub fn fault(&mut self, after_seq: u64) {
        self.gap("host_capture_faults");
        self.observe("host_capture_fault", after_seq, json!({}));
    }

    pub fn process_observation(&mut self, observation: Value, after_seq: u64) {
        self.observe("process_snapshot_change", after_seq, observation);
    }

    pub fn snapshot_completed(&mut self, after_seq: u64) {
        self.intentional_stop = true;
        self.observe("snapshot_completed", after_seq, json!({}));
    }

    pub fn record_discarded(&mut self) {
        self.gap("host_discarded_records");
    }

    pub fn retention_removed(&mut self, count: usize) {
        self.retention_removed = self.retention_removed.saturating_add(count as u64);
    }

    pub fn view_cleared(&mut self, count: usize, after_seq: u64) {
        if count == 0 {
            return;
        }
        self.cleared_records = self.cleared_records.saturating_add(count as u64);
        self.observe("local_view_cleared", after_seq, json!({"records":count}));
    }

    pub fn omitted(&self) -> u64 {
        self.retention_removed + self.cleared_records
    }

    pub fn snapshot(&self, state: &str) -> CaptureStatus {
        let gaps = self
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
            completeness: if self.gaps.is_empty() {
                "unknown"
            } else {
                "partial"
            }
            .into(),
            observed_unix_ms: unix_ms(),
            known_gaps: gaps,
            attempts: self.attempt,
            recent_observations: self.recent.iter().cloned().collect(),
            omitted_observations: self.omitted_observations,
            stop_reason: None,
        }
    }
    fn observe(&mut self, kind: &str, after_seq: u64, details: Value) {
        if self.recent.len() == RECENT_OBSERVATIONS {
            self.recent.pop_front();
            self.omitted_observations = self.omitted_observations.saturating_add(1);
        }
        self.recent.push_back(json!({
            "kind":kind,"attempt":self.attempt,"segment":self.segment,
            "after_seq":after_seq,"observed_unix_ms":unix_ms(),"details":details,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interruption_survives_bounded_history_and_view_changes() {
        let mut facts = CaptureFacts::default();
        for attempt in 1..=100 {
            facts.begin_attempt(
                attempt,
                &LogBuffer::defaults(),
                &Default::default(),
                attempt - 1,
            );
            facts.stream_started(attempt, attempt - 1);
            facts.exited(Some(17), &"失".repeat(1000), attempt);
        }
        facts.retention_removed(40);
        facts.view_cleared(60, 100);
        let snapshot = facts.snapshot("reconnecting");
        assert_eq!(snapshot.completeness, "partial");
        assert_eq!(snapshot.known_gaps[0]["count"], 100);
        assert_eq!(snapshot.recent_observations.len(), 64);
        assert_eq!(snapshot.omitted_observations, 237);
        assert!(serde_json::to_vec(&snapshot).unwrap().len() < 64 * 2048);
        assert_eq!(facts.retention_removed, 40);
        assert_eq!(facts.cleared_records, 60);
    }

    #[test]
    fn final_stop_is_not_an_interruption_but_resume_has_unknown_gap() {
        let mut facts = CaptureFacts::default();
        facts.begin_attempt(1, &LogBuffer::defaults(), &Default::default(), 0);
        facts.stream_started(1, 0);
        facts.stop_requested("user_pause", 10);
        facts.stop_requested("user_pause", 10);
        facts.exited(None, "host stopped", 11);
        assert!(facts.snapshot("paused").known_gaps.is_empty());
        facts.begin_attempt(2, &[LogBuffer::Crash], &Default::default(), 11);
        facts.exited(Some(1), "permission denied", 11);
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
        let mut facts = CaptureFacts::default();
        facts.begin_attempt(1, &LogBuffer::defaults(), &Default::default(), 0);
        facts.stop_requested("user_pause", 0);
        facts.stream_started(1, 0);
        facts.exited(None, "stopped after draining", 2);
        assert!(facts.snapshot("paused").known_gaps.is_empty());
        facts.begin_attempt(2, &LogBuffer::defaults(), &Default::default(), 2);
        assert!(
            facts
                .snapshot("starting")
                .known_gaps
                .iter()
                .any(|gap| gap["kind"] == "resumed_host_pauses" && gap["count"] == 1)
        );
    }
}
