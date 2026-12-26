#[cfg(test)]
use ciallogcat::log_store::LogStore;
use std::collections::BTreeSet;

/// Indices are absolute within the current view; ranges follow only filtered rows.
#[derive(Default)]
pub struct RowSelection {
    rows: BTreeSet<usize>,
    anchor: Option<usize>,
}

impl RowSelection {
    pub fn contains(&self, index: usize) -> bool {
        self.rows.contains(&index)
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub fn clear(&mut self) {
        self.rows.clear();
        self.anchor = None;
    }
    pub fn indices(&self) -> impl DoubleEndedIterator<Item = usize> + Clone + '_ {
        self.rows.iter().copied()
    }
    pub fn last(&self) -> Option<usize> {
        self.rows.last().copied()
    }
    pub fn discard_before(&mut self, base: usize) {
        self.rows = self.rows.split_off(&base);
        self.anchor = self.anchor.filter(|&i| i >= base);
    }
    pub fn retain_classified(&mut self, matches: &[usize], range: std::ops::Range<usize>) {
        // A suffix not yet classified by this generation is still selected.
        // Only visit selected rows in this slice, not the entire set per frame.
        // Both sequences are sorted. Dense selections can consume matches in
        // order, while a sparse selection can skip a long gap in one search.
        let sparse = self.rows.len() < matches.len() / 2;
        let mut pending = matches;
        self.rows
            .extract_if(range.clone(), |i| {
                if sparse {
                    return matches.binary_search(i).is_err();
                }
                if pending.first().is_some_and(|row| row < i) {
                    pending = &pending[pending.partition_point(|row| row < i)..];
                }
                if pending.first() == Some(i) {
                    pending = &pending[1..];
                    return false;
                }
                true
            })
            .for_each(drop);
        if self
            .anchor
            .is_some_and(|i| range.contains(&i) && matches.binary_search(&i).is_err())
        {
            self.anchor = None;
        }
    }
    #[cfg(test)]
    pub fn retain(&mut self, matches: &[usize]) {
        self.retain_classified(matches, 0..usize::MAX);
    }
    pub fn select_all(&mut self, matches: &[usize]) {
        self.rows = matches.iter().copied().collect();
        self.anchor = matches.first().copied();
    }
    pub fn select(&mut self, matches: &[usize], index: usize, extend: bool, toggle: bool) -> bool {
        let Ok(end) = matches.binary_search(&index) else {
            return false;
        };
        if extend {
            // Pending membership is not a new anchor. Wait for this range
            // to be classified instead of silently changing Shift behavior.
            let Ok(start) = matches.binary_search(&self.anchor.unwrap_or(index)) else {
                return false;
            };
            let range = matches[start.min(end)..=start.max(end)].iter().copied();
            if toggle {
                self.rows.extend(range);
            } else {
                // Sorted bulk construction avoids one tree insertion per row.
                self.rows = range.collect();
            }
            self.anchor.get_or_insert(index);
        } else {
            if !toggle {
                self.rows.clear();
            }
            if !toggle || !self.rows.remove(&index) {
                self.rows.insert(index);
            }
            self.anchor = Some(index);
        }
        true
    }
    #[cfg(test)]
    pub fn copy_text(&self, entries: &LogStore) -> String {
        let mut text = String::new();
        for &index in &self.rows {
            if !text.is_empty() {
                text.push('\n');
            }
            use std::fmt::Write;
            write!(text, "{}", entries[index]).unwrap();
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LogEntry;
    #[test]
    fn range_uses_filtered_order_and_keeps_anchor_when_reversed() {
        let mut selection = RowSelection::default();
        let matches = [1, 4, 8, 12];
        selection.select(&matches, 8, false, false);
        selection.select(&matches, 1, true, false);
        assert_eq!(selection.rows, BTreeSet::from([1, 4, 8]));
        selection.select(&matches, 12, true, false);
        assert_eq!(selection.rows, BTreeSet::from([8, 12]));
    }
    #[test]
    fn toggles_and_filter_changes_never_copy_hidden_rows() {
        let mut entries = LogStore::default();
        for message in ["first\ncontinuation", "hidden", "third", "last"] {
            entries.push(LogEntry::marker(message));
        }
        let mut selection = RowSelection::default();
        selection.select(&[0, 2, 3], 3, false, false);
        selection.select(&[0, 2, 3], 0, false, true);
        assert_eq!(
            selection.copy_text(&entries),
            format!("{}\n{}", entries[0], entries[3])
        );
        selection.select(&[0, 2, 3], 3, false, true);
        assert_eq!(selection.copy_text(&entries), entries[0].to_string());
        selection.select_all(&[0, 2, 3]);
        selection.retain(&[2]);
        assert_eq!(selection.copy_text(&entries), entries[2].to_string());
        assert_eq!(selection.anchor, None);
        selection.clear();
        assert!(selection.is_empty());
        assert!(selection.copy_text(&entries).is_empty());
    }
    #[test]
    fn direct_copy_format_preserves_original_fields_and_multiline_text() {
        let mut entries = LogStore::default();
        let mut expected = Vec::new();
        for (pid, process, message) in [
            (7, None, "first\ncontinuation"),
            (u32::MAX, Some("请求🦀worker"), "a\r\nb\n"),
            (0, Some("a very long process identity beyond padding"), ""),
        ] {
            let mut entry = crate::model::LogEntry::new(
                "12:34",
                pid,
                pid,
                "标签",
                crate::model::Level::Info,
                message,
            );
            entry.process = process.map(std::sync::Arc::from);
            let original = format!(
                "{} {:>5} {:>5} {} {:<24} {}: {}",
                entry.time,
                entry.pid,
                entry.tid,
                entry.level.short(),
                entry.process_name(),
                entry.tag,
                entry.message
            );
            assert_eq!(entry.to_string(), original);
            expected.push(original);
            entries.push(entry);
        }
        let mut selection = RowSelection::default();
        selection.select_all(&[0, 1, 2]);
        assert_eq!(selection.copy_text(&entries), expected.join("\n"));
    }
    #[test]
    fn pruning_a_classified_slice_keeps_the_unchecked_prefix_and_suffix() {
        let all = (100..1100).collect::<Vec<_>>();
        for step in [1, 3, 64] {
            let selected = all.iter().copied().step_by(step).collect::<Vec<_>>();
            for hits in [1, 2, 17, 1001] {
                let mut selection = RowSelection::default();
                selection.select_all(&selected);
                let visible = all.iter().copied().step_by(hits).collect::<Vec<_>>();
                let range = 134..1011;
                selection.retain_classified(&visible, range.clone());
                let expected = selected
                    .iter()
                    .copied()
                    .filter(|i| !range.contains(i) || visible.contains(i));
                assert!(selection.indices().eq(expected));
                assert_eq!(selection.anchor, Some(100));
            }
        }
    }
    #[test]
    fn independent_pending_anchor_survives_trim_and_blocks_range_reinterpretation() {
        let mut selection = RowSelection::default();
        selection.select(&[0, 2, 4, 6, 8], 6, false, false);
        selection.select(&[0, 2, 4, 6, 8], 6, false, true); // toggled out, still anchor
        selection.select(&[0, 2, 4, 6, 8], 8, true, true);
        selection.discard_before(3);
        assert_eq!(selection.anchor, Some(6));
        selection.retain_classified(&[4], 3..5);
        assert_eq!(selection.anchor, Some(6));
        let before = selection.rows.clone();
        assert!(!selection.select(&[4], 4, true, false));
        assert_eq!(selection.rows, before);
        selection.retain_classified(&[4, 8], 5..8);
        assert_eq!(selection.anchor, None);
        assert_eq!(selection.rows, BTreeSet::from([8]));
    }
}
