//! Collect across page boundaries. AndroidRuntime, system_server and a
//! tombstone writer may all report evidence for a different subject PID.
use super::*;
use ciallogcat::model::package_owns_process;

use ciallogcat::incident::{Hint::*, rule};

pub(super) fn lines(e: &LogEntry) -> impl Iterator<Item = &str> {
    e.message.lines().take(256).map(str::trim)
}

#[derive(Default, Serialize)]
struct Incident {
    kind: &'static str,
    first_seq: u64,
    last_seq: u64,
    first_observed_unix_ms: Option<u64>,
    occurrences: u64,
    signature: String,
    process: Option<String>,
    thread: Option<String>,
    headline: Option<String>,
    cause: Option<String>,
    frames: Vec<String>,
    pids: Vec<u32>,
    #[serde(skip)]
    writer: u32,
    #[serde(skip)]
    tag: String,
    #[serde(skip)]
    active: u64,
}
#[derive(Default)]
pub(super) struct Collector {
    open: Vec<Incident>,
    groups: Vec<Incident>,
    // Keep groups in discovery order for same-sequence ties. Only the
    // indices are sorted, so the lookup never duplicates long signatures.
    by_signature: Vec<usize>,
    incidents: u64,
    truncated: bool,
    package: String,
}
fn text(s: &str) -> String {
    preview(s.trim(), 240).into()
}
fn process(s: &str) -> String {
    // Process identity needs the full supported filter length before clipping.
    preview(s.trim(), 4096).into()
}
fn between<'a>(s: &'a str, left: &str, right: &str) -> Option<&'a str> {
    let (_, s) = s.split_once(left)?;
    Some(s.split_once(right).map_or(s, |(part, _)| part))
}
fn frame_key(frame: &str) -> String {
    let (path, symbol) = frame.split_once(" (").unwrap_or((frame, ""));
    let file = path.rsplit('/').next().unwrap();
    if symbol.is_empty() {
        return file.to_owned();
    }
    let symbol = symbol.strip_suffix(')').unwrap_or(symbol);
    let clean = symbol
        .rsplit_once('+')
        .filter(|(_, offset)| offset.bytes().all(|b| b.is_ascii_digit()))
        .map_or(symbol, |(name, _)| name);
    format!("{file} ({clean})")
}

impl Incident {
    fn line(&mut self, s: &str) {
        let mut frame = None;
        match self.kind {
            "java_crash" => {
                if let Some(name) = s.strip_prefix("Process: ") {
                    self.process = name.split(',').next().map(process);
                } else if let Some(cause) = s.strip_prefix("Caused by: ") {
                    self.cause = Some(text(cause));
                    self.frames.clear();
                } else if let Some(at) = s.strip_prefix("at ") {
                    frame = Some(at);
                } else if !s.is_empty() && !s.starts_with("...") && self.headline.is_none() {
                    self.headline = Some(text(s));
                }
            }
            "anr" => {
                if let Some(pid) = s.strip_prefix("PID: ") {
                    self.pids = pid.trim().parse().into_iter().collect();
                }
                if let Some(reason) = s.strip_prefix("Reason: ") {
                    self.headline = Some(text(reason));
                }
            }
            _ => {
                if s.starts_with("pid: ") {
                    self.process = between(s, ">>> ", " <<<")
                        .map(process)
                        .or(self.process.take());
                    self.thread = between(s, "name: ", "  ").map(text).or(self.thread.take());
                } else if s.starts_with("signal ") {
                    self.signature = between(s, "(", ")").map(text).unwrap_or_default();
                } else if let Some(abort) = s.strip_prefix("Abort message: ") {
                    self.headline = Some(text(abort.trim_matches('\'')));
                } else if s.starts_with('#')
                    && let Some((_, f)) = s.split_once(" pc ")
                    && let Some((_, f)) = f.trim_start().split_once(char::is_whitespace)
                {
                    frame = f.split(" (BuildId:").next();
                }
            }
        }
        if let Some(f) = frame
            && self.frames.len() < 8
        {
            self.frames.push(text(f));
        }
    }

    fn key(&mut self) {
        let frame = match self.kind {
            "java_crash" => {
                let root = self.cause.as_ref().or(self.headline.as_ref());
                self.signature = root
                    .and_then(|s| s.split(':').next())
                    .unwrap_or("unknown exception")
                    .into();
                self.frames.first().cloned()
            }
            "anr" => {
                self.signature = format!("ANR in {}", self.process.as_deref().unwrap_or_default());
                if let Some(s) = &self.headline {
                    self.signature.push_str(": ");
                    for c in s.chars() {
                        if !c.is_ascii_digit() {
                            self.signature.push(c);
                        } else if !self.signature.ends_with('#') {
                            self.signature.push('#');
                        }
                    }
                }
                None
            }
            _ => {
                if self.signature.is_empty() {
                    self.signature = "native crash".into();
                }
                self.frames
                    .iter()
                    .map(|f| frame_key(f))
                    .find(|name| {
                        !["libc.so", "libbase.so", "liblog.so", "libc++.so"]
                            .iter()
                            .any(|s| name.starts_with(s))
                    })
                    .or_else(|| self.frames.first().map(|f| frame_key(f)))
            }
        };
        if let Some(f) = frame {
            self.signature.push_str(" @ ");
            self.signature.push_str(&f);
        }
        self.frames.truncate(5);
    }
}
impl Collector {
    pub fn new(package: String) -> Self {
        Self {
            package,
            ..Default::default()
        }
    }
    fn accepts(&self, e: &Incident) -> bool {
        self.package.is_empty()
            || e.process
                .as_deref()
                .is_some_and(|p| package_owns_process(&self.package, p))
    }
    pub fn has_candidate(&self) -> bool {
        self.incidents > 0 || self.open.iter().any(|g| self.accepts(g))
    }
    fn close(&mut self, i: usize) {
        let mut e = self.open.remove(i);
        if !self.accepts(&e) {
            return;
        }
        self.incidents += 1;
        e.key();
        // A short linear search is faster for the usual handful of signatures.
        let found = if self.groups.len() < 16 {
            self.groups
                .iter()
                .position(|g| g.kind == e.kind && g.signature == e.signature)
        } else {
            self.by_signature
                .binary_search_by(|&index| {
                    let g = &self.groups[index];
                    (g.kind, &g.signature).cmp(&(e.kind, &e.signature))
                })
                .ok()
                .map(|i| self.by_signature[i])
        };
        if let Some(i) = found {
            let g = &mut self.groups[i];
            g.occurrences += 1;
            if e.first_seq < g.first_seq {
                g.first_seq = e.first_seq;
                g.first_observed_unix_ms = e.first_observed_unix_ms;
            }
            g.last_seq = g.last_seq.max(e.last_seq);
            for pid in e.pids {
                if !g.pids.contains(&pid) && g.pids.len() < 4 {
                    g.pids.push(pid);
                }
            }
        } else if self.groups.len() < 500 {
            let slot = self.by_signature.partition_point(|&index| {
                let g = &self.groups[index];
                (g.kind, &g.signature) < (e.kind, &e.signature)
            });
            self.by_signature.insert(slot, self.groups.len());
            self.groups.push(e);
        } else {
            self.truncated = true;
        }
    }
    pub fn feed(&mut self, e: &LogEntry, ordinal: u64) {
        let Some((hint, prefix, _)) = e.log_fields().and_then(|f| rule(&f.tag)) else {
            return;
        };
        let p = e.provenance.unwrap();
        for i in (0..self.open.len()).rev() {
            if ordinal - self.open[i].active > 400 {
                self.close(i);
            }
        }
        let tag = e.tag.as_ref();
        for s in lines(e) {
            let previous = self
                .open
                .iter()
                .rposition(|i| i.writer == e.pid && i.tag == tag);
            if let Some(detail) = s.strip_prefix(prefix) {
                if let Some(i) = previous {
                    self.close(i);
                }
                if self.open.len() >= 16 {
                    self.close(0);
                }
                let mut group = Incident {
                    kind: match hint {
                        JavaFatal => "java_crash",
                        Anr => "anr",
                        _ => "native_crash",
                    },
                    writer: e.pid,
                    tag: tag.into(),
                    active: ordinal,
                    occurrences: 1,
                    first_seq: p.seq,
                    last_seq: p.seq,
                    first_observed_unix_ms: p.observed_unix_ms,
                    ..Default::default()
                };
                match hint {
                    JavaFatal => {
                        group.thread = Some(text(detail));
                        group.process = e.process.as_deref().map(process);
                        group.pids.push(e.pid);
                    }
                    Anr => group.process = detail.split([' ', '(']).next().map(process),
                    NativeSignal => {
                        let pid = s.rsplit_once(", pid ").map_or("", |(_, p)| p);
                        group.pids.push(
                            pid.split(' ')
                                .next()
                                .and_then(|n| n.parse().ok())
                                .unwrap_or(e.pid),
                        );
                        group.process = e
                            .process
                            .as_deref()
                            .map(process)
                            .or_else(|| between(pid, "(", ")").map(process));
                        group.thread = s
                            .split_once(" in tid ")
                            .and_then(|(_, t)| between(t, "(", ")"))
                            .map(text);
                        group.signature = between(s, "(", ")").map(text).unwrap_or_default();
                        group.headline = Some(text(s));
                    }
                    NativeTombstone => (),
                }
                self.open.push(group);
            } else if let Some(mut i) = previous {
                if tag == "DEBUG"
                    && let Some(pid) = s
                        .strip_prefix("pid: ")
                        .and_then(|v| v.split(',').next()?.parse::<u32>().ok())
                {
                    if let Some(k) = self
                        .open
                        .iter()
                        .rposition(|v| v.tag == "libc" && v.pids.contains(&pid))
                    {
                        let signal = self.open.remove(k);
                        i -= usize::from(k < i);
                        self.open[i] = Incident {
                            writer: e.pid,
                            tag: tag.into(),
                            frames: std::mem::take(&mut self.open[i].frames),
                            ..signal
                        };
                    }
                    self.open[i].pids = vec![pid];
                }
                let group = &mut self.open[i];
                group.active = ordinal;
                group.last_seq = p.seq;
                group.line(s);
                if tag == "ActivityManager" && s.starts_with("Reason: ") {
                    self.close(i);
                }
            }
        }
    }
    pub fn finish(mut self, limit: usize, max_preview: usize) -> (Vec<Value>, u64, bool) {
        while !self.open.is_empty() {
            self.close(0);
        }
        self.groups.sort_by_key(|g| g.first_seq);
        let truncated = self.truncated || self.groups.len() > limit;
        let groups = self
            .groups
            .into_iter()
            .take(limit)
            .map(|mut g| {
                let mut clipped = false;
                for field in g
                    .headline
                    .iter_mut()
                    .chain(&mut g.cause)
                    .chain(&mut g.frames)
                {
                    clipped |= field.len() > max_preview;
                    field.truncate(field.floor_char_boundary(max_preview));
                }
                let mut row = json!(g);
                if clipped {
                    row["preview_truncated"] = true.into();
                }
                row.as_object_mut().unwrap().retain(|_, v| !v.is_null());
                row
            })
            .collect();
        (groups, self.incidents, truncated)
    }
}
