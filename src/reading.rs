//! Positions stay absolute for the lifetime of a view. Trimming a retained
//! prefix never changes the identity of an old result, selection or context.
use super::*;
use ciallogcat::filter::{FilterResult, entry_matches};
use std::ops::Range;

pub struct Context {
    pub rows: Vec<usize>,
    pub origin: usize,
    pub top: Option<usize>,
    pub fraction: f32,
}
#[derive(Default)]
pub struct Hits {
    pub ranges: Vec<Range<usize>>,
    pub capped: bool,
    pub current: Option<usize>,
    pub jump: bool,
}
impl Hits {
    pub fn advance(&mut self, back: bool) {
        let n = self.ranges.len();
        if n > 0 {
            self.current = Some(if back {
                (self.current.unwrap_or(0) + n - 1) % n
            } else {
                self.current.map_or(0, |i| (i + 1) % n)
            });
            self.jump = true;
        }
    }
}
fn search((matcher, text): (Regex, Arc<str>), cancel: &AtomicBool) -> Hits {
    let mut hits = Hits::default();
    for m in matcher.find_iter(&text) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if hits.ranges.len() == 4096 {
            hits.capped = true;
            break;
        }
        hits.ranges.push(m.range());
    }
    hits
}
type Scan = Worker<(LogStore, FilterSpec, usize), Result<FilterResult, String>>;
pub struct View {
    pub entries: LogStore,
    pub base: usize,
    pub epoch: SessionId,
    pub matches: Vec<usize>,
    pub selection: selection::RowSelection,
    pub selected: Option<usize>,
    pub context: Option<Context>,
    pub follow: bool,
    pub reveal: bool,
    pub scroll: f32,
    pub restore: Option<f32>,
    pub matcher: Option<Regex>,
    pub error: Option<String>,
    pub hits: Hits,
    pub segments: Vec<Range<usize>>,
    pub copy: copy::Clipboard,
    scan: Scan,
    search: Worker<(Regex, Arc<str>), Hits>,
    due: Option<Instant>,
    scanning: bool,
    next: usize,
    pub searching: Option<usize>,
}
impl View {
    pub fn new(wake: WakeSignal) -> Self {
        Self {
            entries: LogStore::default(),
            base: 0,
            epoch: SessionId::new_v4(),
            matches: vec![],
            selection: Default::default(),
            selected: None,
            context: None,
            follow: true,
            reveal: false,
            scroll: 0.0,
            restore: None,
            matcher: None,
            error: None,
            hits: Hits::default(),
            segments: vec![],
            copy: copy::Clipboard::new(wake.clone()),
            scan: Worker::new(wake.clone(), filter::scan),
            search: Worker::new(wake, search),
            due: None,
            scanning: false,
            next: 0,
            searching: None,
        }
    }
    pub fn rows(&self) -> &[usize] {
        self.context.as_ref().map_or(&self.matches, |c| &c.rows)
    }
    pub fn end(&self) -> usize {
        self.base + self.entries.len()
    }
    pub fn filtering(&self) -> bool {
        self.due.is_some() || self.scanning
    }
    pub fn busy(&self) -> bool {
        self.filtering() || self.next < self.end()
    }
    pub fn reset(&mut self, entries: LogStore, live: bool) {
        self.entries = entries;
        self.epoch = SessionId::new_v4();
        self.base = 0;
        self.next = 0;
        self.matches.clear();
        self.context = None;
        self.clear_selection();
        self.follow = live;
        self.restore = Some(0.0);
        self.reveal = live;
        self.schedule(Duration::ZERO);
    }
    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.selected = None;
        self.copy.cancel();
    }
    pub fn select(&mut self, i: usize, shift: bool, toggle: bool) {
        let rows = self.context.as_ref().map_or(&self.matches, |c| &c.rows);
        if self.selection.select(rows, i, shift, toggle) {
            self.selected = if self.selection.contains(i) {
                Some(i)
            } else {
                self.selection.last()
            };
            self.reveal = true;
            self.follow = false;
            self.copy.cancel();
        }
    }
    pub fn select_all(&mut self) {
        self.selection
            .select_all(self.context.as_ref().map_or(&self.matches, |c| &c.rows));
        self.selected = self.selection.last();
        self.follow = false;
        self.copy.cancel();
    }
    pub fn schedule(&mut self, delay: Duration) {
        self.scan.replace(None);
        self.due = Some(Instant::now() + delay);
        self.scanning = false;
        self.copy.cancel();
        self.search.replace(None);
        self.searching = None;
        self.hits = Hits::default();
    }
    pub fn trim(&mut self, limit: usize, stride: f32) -> usize {
        if self.entries.memory_bytes() <= limit {
            return 0;
        }
        let n = self.entries.trim_to_bytes(limit * 9 / 10);
        self.base += n;
        self.next = self.next.max(self.base);
        let remove = |rows: &mut Vec<usize>| {
            rows.drain(..rows.partition_point(|&i| i < self.base))
                .count()
        };
        let mut removed = remove(&mut self.matches);
        if let Some(c) = &mut self.context {
            removed = remove(&mut c.rows);
        }
        if !self.follow {
            self.restore = Some((self.scroll - stride * removed as f32).max(0.0));
        }
        self.selection.discard_before(self.base);
        self.selected = self.selected.filter(|&i| i >= self.base);
        self.copy.cancel();
        n
    }
    pub fn poll(&mut self, ctx: &egui::Context, filter: &FilterSpec) {
        if let Some(due) = self.due {
            if Instant::now() < due {
                ctx.request_repaint_after(due.saturating_duration_since(Instant::now()));
                return;
            }
            self.due = None;
            self.scanning = true;
            self.scan
                .replace(Some((self.entries.clone(), filter.clone(), self.base)));
        }
        if let Some(result) = self.scan.take() {
            self.scanning = false;
            self.error = None;
            match result {
                Ok(r) => {
                    self.next = self.base.max(r.base + r.scanned);
                    self.matcher = r.matcher;
                    self.matches = r.matches;
                    self.matches
                        .drain(..self.matches.partition_point(|&i| i < self.base));
                    self.prune(self.base..self.next);
                }
                Err(e) => {
                    self.matcher = None;
                    self.error = Some(e);
                    self.matches.clear();
                    self.clear_selection();
                }
            }
        }
        if self.scanning {
            return;
        }
        if self.error.is_some() {
            self.next = self.end();
            return;
        }
        if self.next < self.end() {
            let start = self.next;
            let deadline = Instant::now() + Duration::from_millis(2);
            let mut bytes = 0;
            while self.next < self.end() {
                let row = &self.entries[self.next - self.base];
                if entry_matches(row, filter, self.matcher.as_ref()) {
                    self.matches.push(self.next);
                }
                self.next += 1;
                bytes += row.payload_bytes();
                if self.next - start >= 2048 || bytes >= 2 * MIB || Instant::now() >= deadline {
                    break;
                }
            }
            if self.context.is_none() {
                self.prune(start..self.next);
            }
            if self.next < self.end() {
                ctx.request_repaint();
            }
        }
        if self.searching != self.selected {
            self.searching = self.selected;
            self.segments = self
                .selected
                .map(|i| reading_ui::segments(&self.entries[i - self.base].message))
                .unwrap_or_default();
            self.hits = Hits::default();
            self.search.replace(
                self.selected
                    .zip(self.matcher.clone())
                    .map(|(i, m)| (m, self.entries[i - self.base].message.clone())),
            );
        }
        if let Some(result) = self.search.take() {
            self.hits = result;
        }
    }
    fn prune(&mut self, range: Range<usize>) {
        self.selection.retain_classified(&self.matches, range);
        self.selected = self.selected.filter(|&i| self.selection.contains(i));
    }
}
