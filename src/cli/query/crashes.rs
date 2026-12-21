//! Collect across page boundaries. AndroidRuntime, system_server and a
//! tombstone writer may all report evidence for a different subject PID.
use super::*;
use ciallogcat::model::package_owns_process;

pub(super) fn candidate(tag: &str) -> bool {
    matches!(tag, "AndroidRuntime" | "libc" | "DEBUG" | "ActivityManager")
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
    pub incidents: u64,
    pub truncated: bool,
    pub package: String,
}
fn text(s: &str) -> String {
    preview(s.trim(), 240).into()
}
fn between(s: &str, left: &str, right: &str) -> Option<String> {
    let (_, s) = s.split_once(left)?;
    Some(text(s.split_once(right).map_or(s, |(part, _)| part)))
}
fn frame_key(frame: &str) -> String {
    let file = frame
        .split(" (")
        .next()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();
    let Some((_, symbol)) = frame.split_once(" (") else {
        return file.to_owned();
    };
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
                    self.process = name.split(',').next().map(text);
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
                    self.process = between(s, ">>> ", " <<<").or(self.process.take());
                    self.thread = between(s, "name: ", "  ").or(self.thread.take());
                } else if s.starts_with("signal ") {
                    self.signature = between(s, "(", ")").unwrap_or_default();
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
    pub fn has_candidate(&self) -> bool {
        self.incidents > 0
            || self.open.iter().any(|g| {
                self.package.is_empty()
                    || g.process
                        .as_deref()
                        .is_some_and(|p| package_owns_process(&self.package, p))
            })
    }
    fn close(&mut self, i: usize) {
        let mut e = self.open.remove(i);
        if !self.package.is_empty()
            && !e
                .process
                .as_deref()
                .is_some_and(|p| package_owns_process(&self.package, p))
        {
            return;
        }
        self.incidents += 1;
        e.key();
        if let Some(g) = self
            .groups
            .iter_mut()
            .find(|g| g.kind == e.kind && g.signature == e.signature)
        {
            g.occurrences += 1;
            g.first_seq = g.first_seq.min(e.first_seq);
            g.last_seq = g.last_seq.max(e.last_seq);
            for pid in e.pids {
                if !g.pids.contains(&pid) && g.pids.len() < 4 {
                    g.pids.push(pid);
                }
            }
        } else if self.groups.len() < 500 {
            self.groups.push(e);
        } else {
            self.truncated = true;
        }
    }
    pub fn feed(&mut self, e: &LogEntry, ordinal: u64) {
        let Some(log) = e.log_fields().filter(|f| candidate(&f.tag)) else {
            return;
        };
        let p = e.provenance.unwrap();
        for i in (0..self.open.len()).rev() {
            if ordinal - self.open[i].active > 400 {
                self.close(i);
            }
        }
        let tag = log.tag.as_ref();
        for s in e.message.lines().take(256).map(str::trim) {
            let kind = match tag {
                "AndroidRuntime" if s.starts_with("FATAL EXCEPTION:") => "java_crash",
                "libc" if s.starts_with("Fatal signal ") => "native_crash",
                "DEBUG" if s.starts_with("*** *** ***") => "native_crash",
                "ActivityManager" if s.starts_with("ANR in ") => "anr",
                _ => "",
            };
            let previous = self
                .open
                .iter()
                .rposition(|i| i.writer == log.pid && i.tag == tag);
            if !kind.is_empty() {
                if let Some(i) = previous {
                    self.close(i);
                }
                if self.open.len() >= 16 {
                    self.close(0);
                }
                let mut group = Incident {
                    kind,
                    writer: log.pid,
                    tag: tag.into(),
                    active: ordinal,
                    occurrences: 1,
                    first_seq: p.seq,
                    last_seq: p.seq,
                    first_observed_unix_ms: p.observed_unix_ms,
                    ..Default::default()
                };
                match tag {
                    "AndroidRuntime" => {
                        group.thread = Some(text(&s["FATAL EXCEPTION:".len()..]));
                        group.process = log.process.as_deref().map(text);
                        group.pids.push(log.pid);
                    }
                    "ActivityManager" => group.process = s[7..].split([' ', '(']).next().map(text),
                    "libc" => {
                        let pid = s.rsplit_once(", pid ").map_or("", |(_, p)| p);
                        group.pids.push(
                            pid.split(' ')
                                .next()
                                .and_then(|n| n.parse().ok())
                                .unwrap_or(log.pid),
                        );
                        group.process = log
                            .process
                            .as_deref()
                            .map(text)
                            .or_else(|| between(pid, "(", ")"));
                        group.thread = s
                            .split_once(" in tid ")
                            .and_then(|(_, t)| between(t, "(", ")"));
                        group.signature = between(s, "(", ")").unwrap_or_default();
                        group.headline = Some(text(s));
                    }
                    _ => (),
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
                        let tomb = &mut self.open[i];
                        tomb.first_seq = signal.first_seq;
                        tomb.first_observed_unix_ms = signal.first_observed_unix_ms;
                        tomb.process = signal.process;
                        tomb.headline = signal.headline;
                        tomb.signature = signal.signature;
                        tomb.thread = signal.thread;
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
    pub fn finish(mut self, limit: usize) -> (Vec<Value>, u64, bool) {
        while !self.open.is_empty() {
            self.close(0);
        }
        self.groups.sort_by_key(|g| g.first_seq);
        let truncated = self.truncated || self.groups.len() > limit;
        let groups = self
            .groups
            .into_iter()
            .take(limit)
            .map(|g| {
                let mut row = json!(g);
                row.as_object_mut().unwrap().retain(|_, v| !v.is_null());
                row
            })
            .collect();
        (groups, self.incidents, truncated)
    }
}
