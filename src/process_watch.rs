//! Observed changes in one application's sampled process set; never lifecycle proof.
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use serde::Serialize;

const MAX_PROCESSES: usize = 128;
const MAX_CHANGES: usize = 32;

#[derive(Clone, Debug, Serialize)]
pub(super) struct Change {
    pub kind: &'static str,
    pub pid: u32,
    pub name: String,
    pub name_truncated: bool,
    pub observed_unix_ms: Option<u64>,
}

impl Change {
    pub fn label(&self) -> &'static str {
        match self.kind {
            "first_observed" => "首次观测到",
            "appeared" => "新出现",
            _ => "本次未观测到",
        }
    }
}

#[derive(Default)]
pub(super) struct Watcher {
    pub package: String,
    previous: Option<BTreeMap<u32, Arc<str>>>,
    pub recent: VecDeque<Change>,
    pub omitted_changes: u64,
    pub truncated_sample: bool,
    pub current_known: bool,
}

impl Watcher {
    pub fn invalidate(&mut self) {
        self.previous = None;
        self.current_known = false;
    }

    pub fn observe(&mut self, package: &str, processes: &HashMap<u32, Arc<str>>) -> Vec<Change> {
        let package = package.trim();
        if self.package != package {
            *self = Self {
                package: package.into(),
                ..Self::default()
            };
        }
        if package.is_empty() {
            return Vec::new();
        }
        let mut next = BTreeMap::new();
        self.truncated_sample = false;
        for (&pid, name) in processes
            .iter()
            .filter(|(_, name)| ciallogcat::model::package_owns_process(package, name))
        {
            next.insert(pid, Arc::clone(name));
            if next.len() > MAX_PROCESSES {
                next.pop_last();
                self.truncated_sample = true;
            }
        }
        let now = ciallogcat::capture_facts::unix_ms();
        let mut changes = Vec::new();
        let first = self.previous.is_none();
        let previous = self.previous.take().unwrap_or_default();
        let mut compare =
            |kind, sample: &BTreeMap<u32, Arc<str>>, other: &BTreeMap<u32, Arc<str>>| {
                for (&pid, name) in sample {
                    if other.get(&pid) == Some(name) {
                        continue;
                    }
                    let end = name.floor_char_boundary(256);
                    changes.push(Change {
                        kind,
                        pid,
                        name: name[..end].into(),
                        name_truncated: end < name.len(),
                        observed_unix_ms: now,
                    });
                }
            };
        if !self.truncated_sample {
            compare("no_longer_observed", &previous, &next);
        }
        let appeared = if first { "first_observed" } else { "appeared" };
        compare(appeared, &next, &previous);
        self.current_known = true;
        // A capped observation cannot establish disappearances in the next one.
        self.previous = (!self.truncated_sample).then_some(next);
        self.recent.extend(changes.iter().cloned());
        let omitted = self.recent.len().saturating_sub(MAX_CHANGES);
        self.recent.drain(..omitted);
        self.omitted_changes = self.omitted_changes.saturating_add(omitted as u64);
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(rows: &[(u32, &str)]) -> HashMap<u32, Arc<str>> {
        rows.iter()
            .map(|(pid, name)| (*pid, Arc::from(*name)))
            .collect()
    }

    #[test]
    fn tracks_restarts_and_children_without_treating_failed_samples_as_exits() {
        let mut watcher = Watcher::default();
        let first = watcher.observe(
            "com.app",
            &sample(&[
                (1, "com.app"),
                (2, "com.app:worker"),
                (3, "com.application"),
            ]),
        );
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|change| change.kind == "first_observed"));
        let restart = watcher.observe("com.app", &sample(&[(5, "com.app"), (6, "com.app:worker")]));
        assert_eq!(
            restart
                .iter()
                .filter(|change| change.kind == "no_longer_observed")
                .count(),
            2
        );
        assert_eq!(
            restart
                .iter()
                .filter(|change| change.kind == "appeared")
                .count(),
            2
        );
        watcher.invalidate();
        assert!(!watcher.current_known);
        let recovered = watcher.observe("com.app", &sample(&[(9, "com.app")]));
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].kind, "first_observed");
        let switched = watcher.observe("com.other", &sample(&[(9, "com.other")]));
        assert_eq!(switched.len(), 1);
        assert_eq!(watcher.recent.len(), 1);
    }

    #[test]
    fn pid_replacement_uses_one_sample_time_and_truncates_at_a_character_boundary() {
        let mut watcher = Watcher::default();
        watcher.observe("com.app", &sample(&[(9, "com.app")]));
        let name = format!("com.app:{}", "界".repeat(100));
        let changes = watcher.observe("com.app", &sample(&[(9, &name)]));
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].kind, "no_longer_observed");
        assert_eq!(changes[1].kind, "appeared");
        assert_eq!(changes[0].observed_unix_ms, changes[1].observed_unix_ms);
        assert!(changes[1].name_truncated);
        assert_eq!(changes[1].name, &name[..254]);
    }

    #[test]
    fn capped_sample_and_history_expose_their_limits() {
        let mut watcher = Watcher::default();
        let many: HashMap<_, _> = (0..200).map(|pid| (pid, Arc::from("com.app"))).collect();
        watcher.observe("com.app", &many);
        assert!(watcher.truncated_sample);
        assert_eq!(watcher.recent.len(), 32);
        assert_eq!(watcher.omitted_changes, 96);
        let next = watcher.observe("com.app", &sample(&[(299, "com.app")]));
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].kind, "first_observed");
    }
}
