use std::{collections::VecDeque, ops::Index, sync::Arc};

use crate::model::LogEntry;

const CHUNK_SIZE: usize = 1024;
// Reserve room for the worst case of one incident position per entry.
const CHUNK_BYTES: usize =
    CHUNK_SIZE * (std::mem::size_of::<LogEntry>() + 2) + std::mem::size_of::<Chunk>();

struct Chunk {
    entries: VecDeque<LogEntry>,
    payload_bytes: usize,
    unresolved: usize,
    incidents: VecDeque<u16>,
}

#[cfg(test)]
thread_local! {
    static CHUNK_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Clone for Chunk {
    fn clone(&self) -> Self {
        let mut entries = VecDeque::with_capacity(CHUNK_SIZE);
        entries.extend(self.entries.iter().cloned());
        #[cfg(test)]
        CHUNK_CLONES.with(|count| count.set(count.get() + 1));
        Self {
            entries,
            payload_bytes: self.payload_bytes,
            unresolved: self.unresolved,
            incidents: self.incidents.clone(),
        }
    }
}

/// Filter snapshots share immutable chunks. Capture only copies a changed chunk,
/// rather than all retained entries, when a snapshot is still in use.
#[derive(Clone, Default)]
pub struct LogStore {
    chunks: VecDeque<Arc<Chunk>>,
    offset: usize,
    len: usize,
    bytes: usize,
    unresolved: usize,
}

impl LogStore {
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn memory_bytes(&self) -> usize {
        self.bytes
    }

    pub fn unresolved_count(&self) -> usize {
        self.unresolved
    }

    pub fn incident_count(&self) -> usize {
        self.chunks.iter().map(|c| c.incidents.len()).sum()
    }

    /// Chunk-relative positions stay stable across prefix eviction. Wrap once,
    /// including retained rows hidden by the current UI filter.
    pub fn next_incident(&self, after: Option<usize>) -> Option<usize> {
        // Look up the first strictly later position in the current chunk.
        // All subsequent chunks can use their first incident directly.
        let first = |(i, chunk): (usize, &Arc<Chunk>)| {
            let &p = chunk.incidents.front()?;
            Some(i * CHUNK_SIZE + usize::from(p) - self.offset)
        };
        let mut chunks = self.chunks.iter().enumerate();
        if let Some(i) = after.filter(|&i| i < self.len) {
            let absolute = self.offset + i;
            let (index, chunk) = chunks.nth(absolute / CHUNK_SIZE)?;
            let slot = absolute % CHUNK_SIZE;
            let n = chunk.incidents.partition_point(|&p| usize::from(p) <= slot);
            if let Some(&p) = chunk.incidents.get(n) {
                return Some(index * CHUNK_SIZE + usize::from(p) - self.offset);
            }
            // Wrap through the starting chunk if it has earlier positions.
            return chunks
                .chain(self.chunks.iter().enumerate().take(index + 1))
                .find_map(first);
        }
        chunks.find_map(first)
    }

    fn needs_chunk(&self) -> bool {
        (self.offset + self.len).is_multiple_of(CHUNK_SIZE)
    }

    /// Includes new record storage capacity, in the same units as memory_bytes.
    /// Shared snapshots and allocator overhead remain outside this estimate.
    pub fn next_push_memory_bytes(&self, entry: &LogEntry) -> usize {
        entry
            .payload_bytes()
            .saturating_add(if self.needs_chunk() { CHUNK_BYTES } else { 0 })
    }

    pub fn push(&mut self, entry: LogEntry) {
        if self.needs_chunk() {
            self.chunks.push_back(Arc::new(Chunk {
                entries: VecDeque::with_capacity(CHUNK_SIZE),
                payload_bytes: 0,
                unresolved: 0,
                incidents: VecDeque::new(),
            }));
            self.bytes += CHUNK_BYTES;
        }
        let payload = entry.payload_bytes();
        let unresolved = usize::from(entry.is_unresolved_process());
        self.bytes += payload;
        self.unresolved += unresolved;
        let chunk = Arc::make_mut(self.chunks.back_mut().unwrap());
        chunk.payload_bytes += payload;
        chunk.unresolved += unresolved;
        if crate::incident::classify(&entry).is_some() {
            chunk
                .incidents
                .push_back(((self.offset + self.len) % CHUNK_SIZE) as u16);
        }
        chunk.entries.push_back(entry);
        self.len += 1;
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &LogEntry> {
        self.chunks.iter().flat_map(|chunk| chunk.entries.iter())
    }

    pub fn drain_front(&mut self, count: usize) {
        assert!(count <= self.len);
        self.trim(self.len - count, usize::MAX);
    }

    pub fn trim_to_bytes(&mut self, target: usize) -> usize {
        self.trim(usize::MAX, target)
    }

    fn trim(&mut self, rows: usize, bytes: usize) -> usize {
        let before = self.len;
        while self.len > rows || self.bytes > bytes {
            let front = self.chunks.front_mut().unwrap();
            let n = front.entries.len();
            // Drop a whole shared chunk if even its newest row wouldn't fit.
            let last = front.entries.back().unwrap().payload_bytes();
            if self.len - n >= rows || self.bytes - front.payload_bytes + last > bytes {
                self.bytes -= CHUNK_BYTES + front.payload_bytes;
                self.unresolved -= front.unresolved;
                self.len -= n;
                self.offset = 0;
                self.chunks.pop_front();
                continue;
            }

            // Only the final boundary chunk can require copy-on-write.
            let chunk = Arc::make_mut(front);
            while self.len > rows || self.bytes > bytes {
                let entry = chunk.entries.pop_front().unwrap();
                let payload = entry.payload_bytes();
                let unresolved = usize::from(entry.is_unresolved_process());
                chunk.payload_bytes -= payload;
                chunk.unresolved -= unresolved;
                self.bytes -= payload;
                self.unresolved -= unresolved;
                self.len -= 1;
                self.offset += 1;
            }
            let old = chunk
                .incidents
                .partition_point(|&i| usize::from(i) < self.offset);
            chunk.incidents.drain(..old);
        }
        before - self.len
    }
}

impl Index<usize> for LogStore {
    type Output = LogEntry;
    fn index(&self, index: usize) -> &Self::Output {
        assert!(index < self.len);
        let absolute = self.offset + index;
        let chunk = absolute / CHUNK_SIZE;
        let slot = if chunk == 0 {
            index
        } else {
            absolute % CHUNK_SIZE
        };
        &self.chunks[chunk].entries[slot]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incident_navigation_wraps_and_survives_partial_and_whole_chunk_eviction() {
        let mut store = LogStore::default();
        for index in 0..2500 {
            store.push(if [5, 1050, 2300].contains(&index) {
                LogEntry::new(
                    "",
                    1,
                    1,
                    "AndroidRuntime",
                    crate::model::Level::Error,
                    "FATAL EXCEPTION: main",
                )
            } else {
                LogEntry::marker("ordinary")
            });
        }
        let snapshot = store.clone();
        assert_eq!(store.incident_count(), 3);
        assert_eq!(store.next_incident(None), Some(5));
        assert_eq!(store.next_incident(Some(1050)), Some(2300));
        assert_eq!(store.next_incident(Some(2300)), Some(5));
        store.drain_front(1040);
        assert_eq!(store.incident_count(), 2);
        assert_eq!(store.next_incident(None), Some(10));
        assert_eq!(store.next_incident(Some(10)), Some(1260));
        store.drain_front(11);
        assert_eq!(store.incident_count(), 1);
        store.drain_front(store.len());
        assert_eq!(store.incident_count(), 0);
        assert_eq!(store.next_incident(None), None);
        assert_eq!(snapshot.incident_count(), 3);
        assert_eq!(snapshot.next_incident(Some(1050)), Some(2300));
    }

    #[test]
    fn incident_index_matches_the_retained_stream_with_repeated_wrap_and_trim() {
        let mut store = LogStore::default();
        for cycle in 0..40 {
            for i in 0..509 {
                let mut e = LogEntry::marker("ordinary");
                if (i + cycle) % 31 == 0 || cycle == 7 {
                    e = LogEntry::new(
                        "",
                        1,
                        1,
                        "ActivityManager",
                        crate::model::Level::Error,
                        "ANR in com.app",
                    );
                }
                store.push(e);
            }
            let old = store.clone();
            store.drain_front(417);
            for snapshot in [&old, &store] {
                let indices: Vec<_> = snapshot
                    .iter()
                    .enumerate()
                    .filter_map(|(i, row)| crate::incident::classify(row).map(|_| i))
                    .collect();
                assert_eq!(snapshot.incident_count(), indices.len());
                assert_eq!(snapshot.next_incident(None), indices.first().copied());
                let boundary = CHUNK_SIZE - snapshot.offset;
                for i in [
                    0,
                    511,
                    boundary - 1,
                    boundary,
                    1024,
                    snapshot.len(),
                    usize::MAX,
                ]
                .into_iter()
                .chain(indices.iter().copied())
                {
                    let expected = indices.iter().find(|&&n| n > i).or_else(|| indices.first());
                    assert_eq!(snapshot.next_incident(Some(i)), expected.copied());
                }
            }
        }
    }

    #[test]
    fn byte_budget_evicts_large_logs_before_small_logs() {
        let mut small = LogStore::default();
        let mut large = LogStore::default();
        // The budget accounts for each row even when its text is shared.
        let big = LogEntry::marker("x".repeat(32 * 1024));
        for _ in 0..100 {
            small.push(LogEntry::marker("tiny"));
            large.push(big.clone());
        }
        let budget = 512 * 1024;
        assert_eq!(small.trim_to_bytes(budget), 0);
        assert!(large.trim_to_bytes(budget) > 0);
        assert!(large.memory_bytes() <= budget);
        assert!(!large.is_empty());
        let snapshot = large.clone();
        large.drain_front(large.len());
        assert_eq!(large.memory_bytes(), 0);
        assert!(!snapshot.is_empty());
    }

    #[test]
    fn partial_chunk_eviction_and_append_keep_order_and_accounting() {
        let mut store = LogStore::default();
        let mut expected = VecDeque::new();
        for index in 0..10_000 {
            store.push(LogEntry::marker(index.to_string()));
            expected.push_back(index.to_string());
            if index % 11 == 0 && !expected.is_empty() {
                store.drain_front(1);
                expected.pop_front();
            }
            if store.memory_bytes() > 400_000 {
                let removed = store.trim_to_bytes(300_000);
                expected.drain(..removed);
            }
            assert_eq!(store.len(), expected.len());
            if let Some(first) = expected.front() {
                assert_eq!(store[0].message.as_ref(), first);
            }
            if let Some(last) = expected.back() {
                assert_eq!(store[store.len() - 1].message.as_ref(), last);
            }
        }
        let payload: usize = store.iter().map(LogEntry::payload_bytes).sum();
        assert_eq!(
            store.memory_bytes(),
            payload + store.chunks.len() * CHUNK_BYTES
        );
    }

    #[test]
    fn snapshots_survive_append_and_repeated_trimming() {
        let mut store = LogStore::default();
        for index in 0..2500 {
            store.push(LogEntry::new(
                "",
                1,
                1,
                "Tag",
                crate::model::Level::Info,
                index.to_string(),
            ));
        }
        let snapshot = store.clone();
        store.drain_front(1500);
        assert!(store[0].process.is_none());
        for index in 2500..4000 {
            store.push(LogEntry::marker(index.to_string()));
        }
        assert_eq!(store.len(), 2500);
        assert_eq!(store[0].message.as_ref(), "1500");
        assert_eq!(store[2499].message.as_ref(), "3999");
        assert!(snapshot[1500].process.is_none());
        assert_eq!(snapshot.len(), 2500);
        assert_eq!(store.iter().count(), store.len());
        store.drain_front(700);
        assert_eq!(store[0].message.as_ref(), "2200");
        store.drain_front(store.len());
        assert!(store.is_empty());
        store.push(LogEntry::marker("new"));
        assert_eq!(store[0].message.as_ref(), "new");
        assert_eq!(store.len(), 1);
    }
    #[test]
    fn a_single_surviving_row_still_needs_the_chunk_allocation() {
        let mut store = LogStore::default();
        store.push(LogEntry::marker("old"));
        store.push(LogEntry::marker("last"));
        let minimum = CHUNK_BYTES + store[1].payload_bytes();
        let mut smaller = store.clone();
        assert_eq!(smaller.trim_to_bytes(minimum - 1), 2);
        assert_eq!(smaller.memory_bytes(), 0);
        assert_eq!(store.trim_to_bytes(minimum), 1);
        assert_eq!(store.memory_bytes(), minimum);
        assert_eq!(store[0].message.as_ref(), "last");
    }

    #[test]
    fn trimming_shared_whole_chunks_never_clones_discarded_rows() {
        let mut store = LogStore::default();
        for index in 0..4096 {
            store.push(LogEntry::marker(index.to_string()));
        }
        let snapshot = store.clone();
        let first_two_bytes: usize = store
            .chunks
            .iter()
            .take(2)
            .map(|chunk| CHUNK_BYTES + chunk.payload_bytes)
            .sum();
        let before = CHUNK_CLONES.with(|count| count.get());
        assert_eq!(
            store.trim_to_bytes(store.memory_bytes() - first_two_bytes),
            2048
        );
        assert_eq!(CHUNK_CLONES.with(|count| count.get()), before);
        assert_eq!(store[0].message.as_ref(), "2048");
        assert_eq!(snapshot[0].message.as_ref(), "0");
        let before = CHUNK_CLONES.with(|count| count.get());
        store.trim_to_bytes(store.memory_bytes() - 1000);
        assert_eq!(CHUNK_CLONES.with(|count| count.get()), before + 1);
    }

    #[test]
    fn cached_chunk_counts_match_full_recount_after_resolution_and_trim() {
        let mut store = LogStore::default();
        for index in 0..2500 {
            let mut row = LogEntry::new("", 1, 1, "Tag", crate::model::Level::Info, "x");
            if index % 3 == 0 {
                row.process = Some("resolved".into());
            }
            store.push(row);
        }
        let snapshot = store.clone();
        store.drain_front(1041);
        store.trim_to_bytes(store.memory_bytes() - 15000);
        assert_eq!(
            store.unresolved_count(),
            store
                .iter()
                .filter(|entry| entry.is_unresolved_process())
                .count()
        );
        assert_eq!(
            store.memory_bytes(),
            store.iter().map(LogEntry::payload_bytes).sum::<usize>()
                + store.chunks.len() * CHUNK_BYTES
        );
        assert_eq!(snapshot.unresolved_count(), 1666);
    }

    #[test]
    fn structural_and_unparsed_records_never_affect_unknown_process_counts() {
        let mut store = LogStore::default();
        store.push(LogEntry::marker("--------- beginning of main"));
        store.push(LogEntry::unparsed("broken record"));
        store.push(LogEntry::new(
            "",
            42,
            42,
            "Tag",
            crate::model::Level::Error,
            "crash",
        ));
        assert_eq!(store.unresolved_count(), 1);
        assert!(store[0].log_fields().is_none() && store[1].log_fields().is_none());
        assert!(store[0].process.is_none() && store[1].process.is_none());
        assert_eq!(store.unresolved_count(), 1);
        store.drain_front(2);
        assert_eq!(store.unresolved_count(), 1);
        assert!(store[0].is_unresolved_process());
        store.drain_front(1);
        assert_eq!(store.unresolved_count(), 0);
    }
}
