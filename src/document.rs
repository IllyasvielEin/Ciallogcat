//! Native threadtime JSONL. A valid footer certifies the retained range only.
use std::io::{self, BufRead, Read, Write};
use std::sync::{Arc, atomic::AtomicBool};

use crate::{
    capture_scope::CaptureScope,
    file_io::check_cancel,
    filter::{self, FilterSpec},
    log_store::LogStore,
    model::{Level, LogBuffer, LogEntry, LogEntryKind, ProcessSource, TextLoss},
    session::{RecordIdentity, SessionId},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_RECORD_BYTES: u64 = 8 * 1024 * 1024;
pub const SCHEMA_VERSION: u8 = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub kind: String,
    pub device_serial: String,
    pub requested_buffers: Vec<LogBuffer>,
    pub transport_format: String,
    #[serde(default)]
    pub capture_scope: CaptureScope,
    pub host_budgets: Option<Value>,
    pub device_diagnostics: Option<Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DocumentHeader {
    #[serde(rename = "type")]
    pub kind: String,
    pub schema_version: u8,
    pub artifact_id: SessionId,
    pub session_id: SessionId,
    pub source: Source,
    pub derived_from_artifact: Option<SessionId>,
}
fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

impl DocumentHeader {
    pub fn live(
        session_id: SessionId,
        device_serial: String,
        requested_buffers: Vec<LogBuffer>,
    ) -> Self {
        Self {
            kind: "document".into(),
            schema_version: SCHEMA_VERSION,
            artifact_id: SessionId::new_v4(),
            session_id,
            derived_from_artifact: None,
            source: Source {
                kind: "adb".into(),
                device_serial,
                requested_buffers,
                transport_format: "threadtime".into(),
                capture_scope: CaptureScope::default(),
                host_budgets: None,
                device_diagnostics: None,
            },
        }
    }
    pub fn validate(&self) -> io::Result<()> {
        if self.kind != "document"
            || self.schema_version != SCHEMA_VERSION
            || self.artifact_id.is_nil()
            || self.session_id.is_nil()
            || self.derived_from_artifact.is_some_and(|id| id.is_nil())
            || self.source.kind != "adb"
            || self.source.device_serial.is_empty()
            || self.source.requested_buffers.is_empty()
            || self.source.transport_format != "threadtime"
        {
            return Err(invalid("invalid document header or unsupported source"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CaptureStatus {
    pub state: String,
    pub completeness: String,
    pub observed_unix_ms: Option<u64>,
    #[serde(default)]
    pub known_gaps: Vec<Value>,
    #[serde(default)]
    pub attempts: u64,
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub recent_observations: Vec<Value>,
    #[serde(default)]
    pub omitted_observations: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExportScope {
    pub kind: String,
    pub source_first_seq: Option<u64>,
    pub source_last_seq: Option<u64>,
    pub source_record_count: u64,
    pub omitted_before: Option<u64>,
    pub filter: Option<Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactEnd {
    #[serde(rename = "type")]
    pub kind: String,
    pub schema_version: u8,
    pub artifact_id: SessionId,
    pub finalized: bool,
    #[serde(flatten)]
    pub records: Summary,
    pub scope: ExportScope,
    pub capture: CaptureStatus,
}

#[derive(Default, PartialEq, Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Summary {
    #[serde(rename = "record_count")]
    pub count: u64,
    #[serde(rename = "first_seq")]
    pub first: Option<u64>,
    #[serde(rename = "last_seq")]
    pub last: Option<u64>,
}
impl Summary {
    pub fn push(&mut self, seq: u64) -> io::Result<()> {
        if seq <= self.last.unwrap_or(0) {
            return Err(invalid("sequence must increase"));
        }
        self.first.get_or_insert(seq);
        self.last = Some(seq);
        self.count += 1;
        Ok(())
    }
    pub fn finish(self, header: &DocumentHeader, capture: CaptureStatus) -> ArtifactEnd {
        ArtifactEnd {
            kind: "artifact_end".into(),
            schema_version: SCHEMA_VERSION,
            artifact_id: header.artifact_id,
            finalized: true,
            records: self,
            capture,
            scope: ExportScope {
                kind: "retained".into(),
                source_record_count: self.count,
                source_first_seq: self.first,
                source_last_seq: self.last,
                omitted_before: Some(0),
                filter: None,
            },
        }
    }
    fn valid(self) -> bool {
        match (self.first, self.last) {
            (None, None) => self.count == 0,
            (Some(a), Some(b)) => a > 0 && a <= b && (1..=b - a + 1).contains(&self.count),
            _ => false,
        }
    }
}
impl ArtifactEnd {
    pub fn validate(&self, h: &DocumentHeader) -> io::Result<()> {
        let s = &self.scope;
        let source = Summary {
            count: s.source_record_count,
            first: s.source_first_seq,
            last: s.source_last_seq,
        };
        let valid_scope = match (&*s.kind, &s.filter) {
            ("retained", None) => source == self.records,
            ("filtered", Some(_)) => {
                source.count >= self.records.count
                    && self.records.first.is_none_or(|n| Some(n) >= source.first)
                    && self.records.last <= source.last
            }
            _ => false,
        };
        if self.schema_version != h.schema_version
            || self.kind != "artifact_end"
            || !self.finalized
            || self.artifact_id != h.artifact_id
            || !self.records.valid()
            || !source.valid()
            || !valid_scope
            || !matches!(&*self.capture.completeness, "unknown" | "partial")
            || self.capture.state.is_empty()
        {
            return Err(invalid("invalid artifact footer, scope or identity"));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct DeviceTime<T> {
    text: T,
}
#[derive(Serialize, Deserialize)]
struct Process<T> {
    name: T,
    source: Option<ProcessSource>,
}

/// One typed decode, without a second envelope parse or an untyped JSON tree.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record<T> {
    schema_version: u8,
    #[serde(rename = "type")]
    kind: LogEntryKind,
    seq: u64,
    provenance: RecordIdentity,
    text_loss: Option<TextLoss>,
    device_time: Option<DeviceTime<T>>,
    pid: Option<u32>,
    tid: Option<u32>,
    level: Option<char>,
    tag: Option<T>,
    message: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    process: Option<Process<T>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    event_kind: Option<T>,
}

impl<T: AsRef<str>> Record<T> {
    fn validate(&self, h: &DocumentHeader) -> io::Result<()> {
        let p = self.provenance;
        let log = self.kind == LogEntryKind::Log;
        if self.schema_version != SCHEMA_VERSION
            || self.seq == 0
            || self.seq != p.seq
            || p.session_id != h.session_id
            || p.segment == 0
            || p.attempt < p.segment
            || self.event_kind.is_some() != (self.kind == LogEntryKind::Marker)
            || self
                .event_kind
                .as_ref()
                .is_some_and(|s| s.as_ref().is_empty())
            || [
                self.pid.is_some(),
                self.tid.is_some(),
                self.level.is_some(),
                self.tag.is_some(),
                self.device_time.is_some(),
            ]
            .iter()
            .any(|&present| present != log)
            || (!log && self.process.is_some())
        {
            return Err(invalid("record fields or identity disagree with document"));
        }
        Ok(())
    }
}

pub fn decode_record(line: &[u8], h: &DocumentHeader) -> io::Result<LogEntry> {
    let r: Record<Arc<str>> = serde_json::from_slice(line)?;
    r.validate(h)?;
    let mut e = match r.kind {
        LogEntryKind::Log => LogEntry::new(
            r.device_time.unwrap().text,
            r.pid.unwrap(),
            r.tid.unwrap(),
            r.tag.unwrap(),
            Level::from_letter(r.level.unwrap()).ok_or_else(|| invalid("invalid level"))?,
            r.message,
        ),
        LogEntryKind::Marker => LogEntry::marker(r.message),
        LogEntryKind::Unparsed => LogEntry::unparsed(r.message),
    };
    if let Some(process) = r.process {
        e.process = Some(process.name);
        e.process_source = process.source;
    }
    e.provenance = Some(r.provenance);
    e.text_loss = r.text_loss;
    Ok(e)
}

pub fn encode_record(line: &mut Vec<u8>, h: &DocumentHeader, e: &LogEntry) -> io::Result<u64> {
    let p = e.provenance.ok_or_else(|| invalid("missing provenance"))?;
    let log = e.kind == LogEntryKind::Log;
    let r = Record {
        schema_version: SCHEMA_VERSION,
        kind: e.kind,
        seq: p.seq,
        provenance: p,
        text_loss: e.text_loss,
        device_time: log.then(|| DeviceTime {
            text: e.time.as_ref(),
        }),
        pid: log.then_some(e.pid),
        tid: log.then_some(e.tid),
        level: log.then(|| e.level.short().as_bytes()[0] as char),
        tag: log.then_some(e.tag.as_ref()),
        message: e.message.as_ref(),
        process: e.process.as_deref().map(|name| Process {
            name,
            source: e.process_source,
        }),
        event_kind: (e.kind == LogEntryKind::Marker).then_some("logcat_marker"),
    };
    r.validate(h)?;
    encode(line, &r)?;
    Ok(p.seq)
}

/// Append one complete JSONL line. A failed record must leave the rest of
/// the batch intact and may never be included in the published byte count.
pub fn encode(buf: &mut Vec<u8>, value: &impl Serialize) -> io::Result<()> {
    let start = buf.len();
    if let Err(e) = serde_json::to_writer(&mut *buf, value) {
        buf.truncate(start);
        return Err(e.into());
    }
    buf.push(b'\n');
    if (buf.len() - start) as u64 > MAX_RECORD_BYTES {
        buf.truncate(start);
        return Err(invalid("line exceeds 8 MiB"));
    }
    Ok(())
}
pub fn read_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> io::Result<usize> {
    buf.clear();
    let n = reader.take(MAX_RECORD_BYTES + 1).read_until(b'\n', buf)?;
    if n as u64 > MAX_RECORD_BYTES {
        return Err(invalid("line exceeds 8 MiB"));
    }
    Ok(n)
}
pub fn read_header(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> io::Result<DocumentHeader> {
    read_line(reader, buf)?;
    let header: DocumentHeader = serde_json::from_slice(buf)?;
    header.validate()?;
    Ok(header)
}

#[derive(Clone)]
pub struct Document {
    pub header: DocumentHeader,
    pub entries: LogStore,
    pub end: ArtifactEnd,
}

pub fn load(mut reader: impl BufRead, budget: usize, cancel: &AtomicBool) -> io::Result<Document> {
    let mut buf = Vec::new();
    let header = read_header(&mut reader, &mut buf)?;
    let mut remaining = budget.saturating_sub(buf.len());
    let mut entries = LogStore::default();
    let mut summary = Summary::default();
    loop {
        check_cancel(cancel)?;
        if read_line(&mut reader, &mut buf)? == 0 {
            return Err(invalid("missing artifact_end"));
        }
        if reader.fill_buf()?.is_empty() {
            let end: ArtifactEnd = serde_json::from_slice(&buf)?;
            end.validate(&header)?;
            if end.records != summary {
                return Err(invalid("footer count or range mismatch"));
            }
            if buf.len() > remaining {
                return Err(invalid("memory budget exceeded"));
            }
            return Ok(Document {
                header,
                entries,
                end,
            });
        }
        let entry = decode_record(&buf, &header)?;
        summary.push(entry.provenance.unwrap().seq)?;
        remaining = remaining
            .checked_sub(entries.next_push_memory_bytes(&entry))
            .ok_or_else(|| invalid("memory budget exceeded"))?;
        entries.push(entry);
    }
}

/// Select in the writer so a filtered save does not duplicate the retained store.
pub fn write_snapshot(
    mut writer: impl Write,
    mut doc: Document,
    selection: Option<&FilterSpec>,
    cancel: &AtomicBool,
) -> io::Result<u64> {
    let mut summary = Summary::default();
    let mut line = Vec::new();
    check_cancel(cancel)?;
    doc.header.validate()?;
    let mut matcher = None;
    if let Some(spec) = selection {
        matcher = filter::compile_matcher(spec).map_err(io::Error::other)?;
        let scope = &mut doc.end.scope;
        scope.kind = "filtered".into();
        scope.filter = Some(match scope.filter.take() {
            Some(prev) => serde_json::json!({"and":[prev, spec]}),
            None => serde_json::to_value(spec)?,
        });
    }
    doc.header.derived_from_artifact = Some(doc.header.artifact_id);
    doc.header.artifact_id = SessionId::new_v4();
    encode(&mut line, &doc.header)?;
    writer.write_all(&line)?;
    for entry in doc.entries.iter() {
        check_cancel(cancel)?;
        if selection.is_some_and(|spec| !filter::entry_matches(entry, spec, matcher.as_ref())) {
            continue;
        }
        line.clear();
        summary.push(encode_record(&mut line, &doc.header, entry)?)?;
        writer.write_all(&line)?;
    }
    let mut end = summary.finish(&doc.header, doc.end.capture);
    end.scope = doc.end.scope;
    end.validate(&doc.header)?;
    line.clear();
    encode(&mut line, &end)?;
    check_cancel(cancel)?;
    writer.write_all(&line)?;
    Ok(summary.count)
}

#[cfg(test)]
#[path = "document_stream_tests.rs"]
mod tests;
