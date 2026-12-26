//! Stateless pagination over a fixed offline document or a live published prefix.
mod crashes;
pub(super) mod index;
mod source;
mod tokens;
use tokens::Cursor;

use super::*;
use super::{query_filter::Filter, session_management::Position, text_output::Text};
use ciallogcat::model::LogEntry;
use source::{Source, stale};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::BufWriter;

fn hash(value: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}
fn preview(s: &str, n: usize) -> &str {
    &s[..s.floor_char_boundary(n)]
}

pub(super) fn mark(dir: &Path, status: &session_management::Status) -> Result<String> {
    // The writer may publish another batch between readiness and this read.
    let src = Source::load(dir, Some(status))?;
    Ok(Cursor::mark(&src).token())
}

struct Budget {
    response: usize,
    records: u64,
    bytes: u64,
    preview: usize,
    fields: Vec<&'static str>,
}
impl Budget {
    fn parse(a: &mut Args, cmd: &str) -> Result<Self> {
        const FIELDS: &str = "seq,level,tag,message,pid,tid,time,observed_unix_ms,kind,process,\
            process_source,text_loss,message_bytes,preview_truncated,segment,attempt";
        let mut fields = Vec::new();
        if matches!(cmd, "query" | "context")
            && let Some(list) = a.take("fields")
        {
            for key in list.split(',').map(str::trim) {
                let name = FIELDS
                    .split(',')
                    .find(|k| *k == key)
                    .ok_or_else(|| usage(format!("unknown field {key}")))?;
                if fields.contains(&name) {
                    return Err(usage(format!("duplicate field {key}")));
                }
                fields.push(name);
            }
            // Match the key order of the buffered JSON object on the wire.
            fields.sort_unstable();
        }
        Ok(Self {
            response: a.number("max-response-bytes", 65536, 8192, 1048576)? as usize,
            records: a.number("max-scan-records", 100000, 1, 1000000)?,
            bytes: a.number("max-scan-bytes", 1 << 24, (1 << 23) + 1, 1 << 26)?,
            preview: a.number("preview-bytes", 512, 0, 16384)? as usize,
            fields,
        })
    }
}

// Project the same fields into a buffered preview or directly into the JSONL
// writer without allocating an object and copying its strings for every hit.
struct Projection<'a>(&'a [&'static str], &'a LogEntry, usize);

impl Serialize for Projection<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let Self(keys, e, n) = *self;
        let p = e.provenance.unwrap();
        let msg = preview(&e.message, n);
        let clipped = msg.len() < e.message.len();
        let size = if n == usize::MAX { n } else { 256 };
        let log = e.log_fields();
        let fields: &[&str] = match keys {
            [] if log.is_some() => &["seq", "level", "tag", "message"],
            [] => &["seq", "kind", "message"],
            selected => selected,
        };
        let mut row = serializer.serialize_map(None)?;
        for &key in fields {
            match key {
                "seq" => row.serialize_entry(key, &p.seq)?,
                "message" => row.serialize_entry(key, msg)?,
                "level" => row.serialize_entry(key, &log.map(|f| f.level.short()))?,
                "tag" => row.serialize_entry(key, &log.map(|f| preview(&f.tag, size)))?,
                "kind" => row.serialize_entry(key, &e.kind)?,
                "pid" => row.serialize_entry(key, &log.map(|f| f.pid))?,
                "tid" => row.serialize_entry(key, &log.map(|f| f.tid))?,
                "time" => row.serialize_entry(key, &log.map(|f| preview(&f.time, size)))?,
                "observed_unix_ms" => row.serialize_entry(key, &p.observed_unix_ms)?,
                "segment" => row.serialize_entry(key, &p.segment)?,
                "attempt" => row.serialize_entry(key, &p.attempt)?,
                "process" => {
                    row.serialize_entry(key, &e.process.as_deref().map(|s| preview(s, size)))?
                }
                "process_source" => row.serialize_entry(key, &e.process_source)?,
                "text_loss" => row.serialize_entry(key, &json!(e.text_loss))?,
                "preview_truncated" => row.serialize_entry(key, &clipped)?,
                "message_bytes" => row.serialize_entry(key, &e.message.len())?,
                _ => unreachable!("validated field"),
            }
        }
        if keys.is_empty() {
            if e.tag.len() > size {
                row.serialize_entry("metadata_preview_truncated", &true)?;
            }
            if clipped {
                row.serialize_entry("message_bytes", &e.message.len())?;
                row.serialize_entry("preview_truncated", &true)?;
            }
            if let Some(loss) = e.text_loss
                && (loss.invalid_utf8_replaced || loss.truncated)
            {
                row.serialize_entry("text_loss", &json!(loss))?;
            }
        }
        row.end()
    }
}

impl Budget {
    fn append(&self, rows: &mut Vec<Value>, left: &mut usize, e: &LogEntry) -> bool {
        let mut n = self.preview;
        loop {
            let row = serde_json::to_value(Projection(&self.fields, e, n)).unwrap();
            let len = serde_json::to_vec(&row).unwrap().len() + 1;
            if len <= *left {
                *left -= len;
                rows.push(row);
                return true;
            }
            if !rows.is_empty() || n == 0 {
                return false;
            }
            n /= 2;
        }
    }
}

fn get(mut src: Source, seq: u64, mut a: Args) -> Result<()> {
    let view = a.choice("view", "decoded|stored")?;
    let offset = a.number("text-offset", 0, 0, document::MAX_RECORD_BYTES)? as usize;
    let cap = a.number("max-response-bytes", 65536, 8192, 1048576)? as usize;
    a.done()?;
    let (_, _, entry) = src.find(seq)?;
    if view == "decoded" {
        src.line.clear();
        document::encode_record(&mut src.line, &src.header, &entry)?;
    }
    let raw = std::str::from_utf8(&src.line)
        .map_err(invalid)?
        .trim_end_matches('\n');
    let rest = raw
        .get(offset..)
        .ok_or_else(|| usage("--text-offset must be a valid UTF-8 boundary"))?;
    let mut end = rest.floor_char_boundary(cap);
    loop {
        let next = offset + end;
        let response = json!({"type":"record","artifact_id":src.header.artifact_id,"seq":seq,"view":view,"record_json_chunk":&rest[..end],
            "record_bytes":raw.len(),"complete":next==raw.len(),"next_text_offset":next,"text_offset":offset});
        let encoded = serde_json::to_vec(&response)?;
        if encoded.len() < cap {
            return emit_bytes(encoded);
        }
        end = rest.floor_char_boundary(end * 3 / 4);
    }
}
fn context(mut src: Source, seq: u64, mut a: Args, b: Budget) -> Result<()> {
    let before = a.number("before", 10, 0, 100)?;
    let after = a.number("after", 10, 0, 100)?;
    let same = a.has("same-pid");
    a.done()?;
    let (mut start, mut end, target) = src.find(seq)?;
    if same && target.log_fields().is_none() {
        return Err(usage("--same-pid requires a log entry"));
    }
    let mut records = Vec::new();
    let mut left = b.response - 1536;
    if !b.append(&mut records, &mut left, &target) {
        return Err(usage("increase --max-response-bytes"));
    }
    let mut skipped = 0;
    let mut scanned = 1;
    let mut partial = [false; 2];
    let mut window = Vec::new();
    for (side, mut wanted) in [before, after].into_iter().enumerate() {
        if side == 1 && wanted > 0 {
            src.seek(end)?;
        }
        while wanted > 0
            && (if side == 0 {
                start > src.begin
            } else {
                end < src.end.offset
            })
        {
            if scanned >= b.records || end - start >= b.bytes {
                partial[side] = true;
                break;
            }
            if side == 0 {
                start = src.read_previous(start, &mut window)?;
            } else {
                end = src.next(end)?;
            }
            if end - start > b.bytes {
                partial[side] = true;
                break;
            }
            let row = src.row()?;
            scanned += 1;
            if same && row.log_fields().is_none_or(|f| f.pid != target.pid) {
                skipped += 1;
                continue;
            }
            if !b.append(&mut records, &mut left, &row) {
                partial[side] = true;
                break;
            }
            wanted -= 1;
        }
        if side == 0 {
            records.reverse();
        }
    }
    let mut warnings = Vec::new();
    if same && matches!(&*target.tag, "libc" | "DEBUG") {
        warnings.push(json!({"code":"cross_pid_tombstone","message":"Repeat without --same-pid to include the crash dump writer."}));
    }
    emit(
        &json!({"type":"context","artifact_id":src.header.artifact_id,"seq":seq,"records":records,"warnings":warnings,
        "partial_before":partial[0],"partial_after":partial[1],"skipped_other_pid":skipped,"complete":!partial.contains(&true),
        "scan":{"records":scanned,"file_bytes_read":src.reads}}),
    )
}

pub(super) fn run(cmd: &str, mut a: Args) -> Result<()> {
    let session = a.0.contains_key("session-dir");
    let path = PathBuf::from(a.required(if session { "session-dir" } else { "file" })?);
    if session && (a.0.contains_key("file") || cmd == "index") {
        return Err(usage("provide exactly one valid source"));
    }
    if cmd == "index" {
        a.done()?;
        let mut src = Source::open(&path, false)?;
        return emit(
            &json!({"type":"index","index_path":index::build(&mut src)?,"records":src.count,"artifact_id":src.header.artifact_id}),
        );
    }
    if matches!(cmd, "context" | "get") {
        let seq = a.number("seq", 0, 1, u64::MAX)?;
        if seq == 0 {
            return Err(usage("provide --seq N"));
        }
        let src = Source::open(&path, session)?;
        if cmd == "get" {
            return get(src, seq, a);
        }
        let b = Budget::parse(&mut a, cmd)?;
        return context(src, seq, a, b);
    }
    let crash = cmd == "crashes";
    let budget = Budget::parse(&mut a, cmd)?;
    let all = a.has("all");
    let limit = if crash {
        a.number("limit", 20, 1, 200)?
    } else {
        a.number("limit", 100, 1, 1000)?
    };
    let indexed = a.has("index") || session;
    let format = if crash {
        "json".into()
    } else {
        a.choice("format", if all { "jsonl|text" } else { "json|jsonl|text" })?
    };
    let wait = a.number("wait-ms", 0, 0, 60000)?;
    let start_at = a.take("start-at");
    let token = a.take("cursor");
    if start_at.is_some() && (start_at.as_deref() != Some("end") || token.is_some()) {
        return Err(usage("use --start-at end without --cursor"));
    }
    let mut cursor = match &token {
        Some(s) => Cursor::parse(s)?,
        None => Cursor::default(),
    };
    let mode = a.choice(
        "mode",
        if cursor.tail || start_at.is_some() {
            "tail|snapshot"
        } else {
            "snapshot|tail"
        },
    )?;
    if (token.is_some() && cursor.tail != (mode == "tail"))
        || (mode == "tail" && !session)
        || (mode != "tail" && (start_at.is_some() || wait > 0))
    {
        return Err(usage(
            "tail, marks and waiting require a session and compatible mode",
        ));
    }
    cursor.tail = mode == "tail";
    if cursor.filter == 0 {
        cursor.anchor = now();
    }
    let f = Filter::parse(&mut a, cursor.anchor, crash)?;
    let fingerprint = hash((cmd, serde_json::to_vec(&f)?)) | 1;
    if cursor.filter != 0 && cursor.filter != fingerprint {
        return Err(error("cursor_mismatch", "filters or command changed", 3));
    }
    let mut text = if format == "text" {
        if !budget.fields.is_empty() {
            return Err(usage("--fields requires JSON output"));
        }
        Some(Text::parse(&mut a, &f.basis)?)
    } else {
        None
    };
    a.done()?;
    let mut src = Source::open(&path, session)?;
    if start_at.is_some() {
        cursor = Cursor::mark(&src);
        cursor.anchor = f.anchor;
    } else {
        cursor.bind(&mut src)?;
    }
    let mut collector = crashes::Collector::new(f.package.clone());
    let mut out = BufWriter::with_capacity(65536, io::stdout().lock());
    let mut rows = Vec::new();
    let mut left = budget.response - 2560;
    let mut returned = 0;
    let mut unresolved = 0;
    let mut reads = 0;
    let mut scanned = 0;
    let mut bytes = 0;
    let (mut page_start, mut byte_start, mut pages) = (0, 0, 0u64);
    let start = Instant::now();
    let first = cursor.at;
    let mut stop = "upper_bound";
    let mut used_index = false;
    let matched = loop {
        // Idle tail polls have no candidates. Offline --index still builds
        // a requested sidecar even for an empty document.
        let plan = (indexed && (!src.session || cursor.at.offset < src.end.offset))
            .then(|| index::plan(&mut src, &f, crash, cursor.seen))
            .flatten();
        if plan.is_some() {
            used_index = true;
        }
        let mut hits = plan.iter().flat_map(|p| &p.hits);
        src.seek(cursor.at.offset)?;
        while cursor.at.offset < src.end.offset {
            if !all && (scanned >= budget.records || bytes >= budget.bytes) {
                stop = "scan_limit";
                break;
            }
            let (ordinal, offset, expected) = if plan.is_some() {
                let Some(&hit) = hits.next() else {
                    cursor.at = src.end;
                    cursor.seen = src.count;
                    cursor.filter = fingerprint;
                    break;
                };
                hit
            } else {
                (cursor.seen, cursor.at.offset, 0)
            };
            if offset != cursor.at.offset {
                let gap = offset.checked_sub(cursor.at.offset).ok_or_else(stale)?;
                src.reader.seek_relative(gap as i64)?;
            }
            let next = src.next(offset)?;
            let len = next - offset;
            if scanned - page_start >= budget.records || bytes - byte_start + len > budget.bytes {
                if !all {
                    stop = "scan_bytes";
                    break;
                }
                // Drain each output page, preserving candidate order and open incidents.
                out.flush()?;
                (page_start, byte_start) = (scanned, bytes);
                pages += 1;
            }
            let row = src.row()?;
            let seq = row.provenance.unwrap().seq;
            if seq <= cursor.at.seq
                || seq > src.end.seq
                || (expected != 0 && expected != seq)
                || (ordinal == 0
                    && src
                        .footer
                        .as_ref()
                        .is_some_and(|end| end.records.first != Some(seq)))
            {
                return Err(invalid("out-of-order sequence or incorrect boundary"));
            }
            if f.matches(&row)? {
                if crash {
                    collector.feed(&row, ordinal);
                } else if let Some(t) = &mut text {
                    t.write(&mut out, &row)?;
                } else if format == "jsonl" {
                    if budget.fields.is_empty() {
                        out.write_all(&src.line)?;
                    } else {
                        serde_json::to_writer(
                            &mut out,
                            &Projection(&budget.fields, &row, usize::MAX),
                        )?;
                        out.write_all(b"\n")?;
                    }
                } else if !budget.append(&mut rows, &mut left, &row) {
                    if rows.is_empty() {
                        return Err(usage("increase --max-response-bytes"));
                    }
                    stop = "response_bytes";
                    break;
                }
                if !crash {
                    returned += 1;
                }
            }
            if plan.is_none() && row.is_unresolved_process() {
                unresolved += 1;
            }
            cursor.at = Position { offset: next, seq };
            cursor.seen = ordinal + 1;
            cursor.filter = fingerprint;
            scanned += 1;
            bytes += len;
            if !all && returned >= limit && next < src.end.offset {
                stop = "limit";
                break;
            }
        }
        if let Some(p) = &plan {
            unresolved += p.unresolved.before(cursor.seen);
        }
        reads += src.reads;
        if cursor.at.offset == src.end.offset
            && (cursor.at.seq != src.end.seq || cursor.seen != src.count)
        {
            return Err(invalid("footer or status disagrees with scanned records"));
        }
        // A later Process: line in this batch can change an open incident's owner.
        let matched = returned > 0 || collector.has_candidate();
        if wait == 0
            || matched
            || stop != "upper_bound"
            || !src.active
            || start.elapsed().as_millis() >= wait as u128
        {
            break matched;
        }
        std::thread::sleep(Duration::from_millis(wait.min(100)));
        src = Source::open(&path, session)?;
        cursor.bind(&mut src)?;
    };
    out.flush()?;
    drop(out);
    let complete = cursor.at.offset == src.end.offset;
    let mut warnings = Vec::new();
    if unresolved > 0 && !f.package.is_empty() {
        warnings.push(json!({"code":"package_unresolved","records":unresolved,"message":"Unknown process names. Try --pid or --tag."}));
    }
    let finalized = complete && src.footer.is_some() && !cursor.suffix;
    let mut response = json!({"type":cmd,"schema_version":3,"source_schema_version":src.header.schema_version,
        "artifact_id":src.header.artifact_id,"mode":mode,"next_cursor":cursor.token(),"complete":complete,"has_more":!complete,
        "artifact_finalized":finalized,"source_status":src.status,"snapshot":src.end,"warnings":warnings,
        "validation":{"scope":if cursor.suffix{"tail_suffix"}else{"full_prefix"},"footer_seen":src.footer.is_some()},
        "scan":{"records":scanned,"pages":pages+u64::from(scanned>0),"bytes":bytes,"file_bytes_read":reads,"start_offset":first.offset,"next_offset":cursor.at.offset,
            "last_seq":cursor.at.seq,"stop_reason":stop,"indexed":used_index},
        "evidence":{"summary":"Complete covers this query boundary only. Capture gaps may be unknown."}});
    if f.timed() || format != "json" {
        response["time_window"] = f.window();
    }
    if wait > 0 {
        let reason = if matched {
            "matched"
        } else if !complete {
            "has_more"
        } else if !src.active {
            "source_ended"
        } else {
            "deadline"
        };
        response["wait"] = json!({"requested_ms":wait,"waited_ms":start.elapsed().as_millis(),"stop_reason":reason});
    }
    if format != "json" {
        response["type"] = "query_summary".into();
        response["format"] = format.into();
        response["records_returned"] = returned.into();
        if let Some(t) = text {
            response["text_presentation"] = t.summary();
        }
        writeln!(io::stderr(), "{response}")?;
        return Ok(());
    }
    if crash {
        let (mut groups, count, mut truncated) = collector.finish(limit as usize, budget.preview);
        let mut size = serde_json::to_vec(&response)?.len() + 128;
        groups.retain(|g| {
            size += serde_json::to_vec(g).unwrap().len() + 1;
            truncated |= size > budget.response;
            size <= budget.response
        });
        response["groups"] = groups.into();
        response["incidents"] = count.into();
        response["groups_truncated"] = truncated.into();
    } else {
        response["records"] = rows.into();
    }
    let encoded = serde_json::to_vec(&response)?;
    if encoded.len() >= budget.response {
        return Err(usage("increase --max-response-bytes"));
    }
    emit_bytes(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ciallogcat::{document::DocumentHeader, model::Level, session::Session};

    #[test]
    fn readiness_mark_uses_the_returned_status_even_if_another_batch_is_visible() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::default();
        session
            .begin_attempt(&[LogBuffer::Main], &CaptureScope::default())
            .unwrap();
        session.stream_started().unwrap();
        let header = DocumentHeader::live(session.id(), "TEST".into(), vec![LogBuffer::Main]);
        let mut file = File::create(dir.path().join("logs.jsonl")).unwrap();
        writeln!(file, "{}", json!(header)).unwrap();
        let bytes = file.metadata().unwrap().len();
        let mut start = session_management::Status {
            bytes,
            visible_end: Position {
                offset: bytes,
                seq: 0,
            },
            session_id: Some(header.session_id),
            artifact_id: Some(header.artifact_id),
            ..Default::default()
        };
        let mut e = LogEntry::new("10-23 10:00:00.000", 1, 2, "tag", Level::Info, "after");
        e.provenance = session.next_record(Some(10));
        let mut line = Vec::new();
        document::encode_record(&mut line, &header, &e).unwrap();
        file.write_all(&line).unwrap();
        let token = mark(dir.path(), &start).unwrap();
        let mut cursor = Cursor::parse(&token).unwrap();
        assert_eq!(cursor.at.offset, start.bytes);
        start.entries = 1;
        start.bytes += line.len() as u64;
        start.visible_end = Position {
            seq: 1,
            offset: start.bytes,
        };
        let mut src = Source::load(dir.path(), Some(&start)).unwrap();
        cursor.bind(&mut src).unwrap();
        assert_eq!(src.read(cursor.at.offset).unwrap(), cursor.end.offset);
        assert_eq!(&*src.row().unwrap().message, "after");
    }
}
