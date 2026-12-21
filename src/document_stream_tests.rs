use super::*;
use crate::session::Session;
use serde_json::json;
use std::io::Cursor;

const BUDGET: usize = 16 * 1024 * 1024;

fn sample() -> Document {
    let mut session = Session::default();
    let header = DocumentHeader::live(session.id(), "TEST-USB".into(), LogBuffer::defaults());
    let mut entries = LogStore::default();
    let mut summary = Summary::default();
    for mut entry in [
        LogEntry::marker("--------- beginning of main"),
        LogEntry::new("10-11 10:20:30.123", 42, 43, "Tag", Level::Warn, "雪\0\n "),
        LogEntry::unparsed("invalid \u{fffd}"),
    ] {
        session
            .begin_attempt(
                &header.source.requested_buffers,
                &header.source.capture_scope,
            )
            .unwrap();
        session.stream_started().unwrap();
        session.next_record(None);
        entry.provenance = session.next_record(Some(123));
        summary.push(entry.provenance.unwrap().seq).unwrap();
        entry.text_loss = Some(TextLoss {
            truncated: entry.kind == LogEntryKind::Log,
            invalid_utf8_replaced: entry.kind == LogEntryKind::Unparsed,
        });
        if entry.kind == LogEntryKind::Log {
            entry.process = Some("com.shop".into());
            entry.process_source = Some(ProcessSource::LogLifecycle);
        }
        entries.push(entry);
    }
    let end = summary.finish(
        &header,
        CaptureStatus {
            state: "paused".into(),
            completeness: "partial".into(),
            known_gaps: vec![json!({"kind":"disconnect"})],
            ..Default::default()
        },
    );
    Document {
        header,
        entries,
        end,
    }
}
fn save(doc: Document, pattern: Option<&str>) -> Vec<u8> {
    let mut bytes = Vec::new();
    let filter = pattern.map(|q| FilterSpec {
        query: q.into(),
        regex: true,
        ..Default::default()
    });
    let n = write_snapshot(&mut bytes, doc, filter.as_ref(), &AtomicBool::new(false)).unwrap();
    assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count() as u64, n + 2);
    bytes
}
fn open(bytes: &[u8]) -> io::Result<Document> {
    load(Cursor::new(bytes), BUDGET, &AtomicBool::new(false))
}
#[test]
fn filtered_exports_compose_and_keep_original_identity_range_and_loss() {
    let doc = sample();
    let bytes = save(doc.clone(), None);
    let all = open(&bytes[..bytes.len() - 1]).unwrap();
    assert_eq!(all.end.scope.kind, "retained");
    assert_eq!(
        all.header.derived_from_artifact,
        Some(doc.header.artifact_id)
    );
    for (i, (e, orig)) in all.entries.iter().zip(doc.entries.iter()).enumerate() {
        assert_eq!(e.message, orig.message);
        assert_eq!(e.process, orig.process);
        assert_eq!(e.process_source, orig.process_source);
        assert_eq!(e.kind, orig.kind);
        assert_eq!(e.text_loss, orig.text_loss);
        assert_eq!(e.provenance, orig.provenance);
        let p = e.provenance.unwrap();
        assert_eq!(p.seq, (i + 1) as u64 * 2);
        assert_eq!(p.segment, p.attempt);
    }
    let first = open(&save(all, Some("beginning|invalid"))).unwrap();
    let second = open(&save(first, Some("invalid"))).unwrap();
    assert_eq!(second.end.records.count, 1);
    assert_eq!(second.end.records.first, Some(6));
    assert_eq!(second.end.scope.source_record_count, 3);
    assert_eq!(
        second.end.scope.filter.as_ref().unwrap()["and"][0]["query"],
        "beginning|invalid"
    );
    assert_eq!(second.end.capture.known_gaps, doc.end.capture.known_gaps);
    assert!(
        open(&save(doc, Some("no match")))
            .unwrap()
            .entries
            .is_empty()
    );
}
#[test]
fn invalid_structure_and_fabricated_metadata_fail_the_entire_load() {
    let bytes = save(sample(), None);
    let rows: Vec<Value> = serde_json::Deserializer::from_slice(&bytes)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    for (row, key, value) in [
        (0, "schema_version", json!(1)),
        (0, "session_id", json!(SessionId::new_v4())),
        (0, "type", json!("entry")),
        (1, "pid", json!(0)),
        (1, "event_kind", Value::Null),
        (2, "level", json!("S")),
        (2, "seq", json!(1)),
        (2, "provenance", rows[3]["provenance"].clone()),
        (2, "schema_version", json!(2)),
        (2, "tag", Value::Null),
        (3, "process", json!({"name":"unexpected"})),
        (4, "record_count", json!(2)),
        (4, "first_seq", json!(1)),
        (4, "artifact_id", json!(SessionId::new_v4())),
        (4, "finalized", json!(false)),
        (4, "scope", json!({})),
    ] {
        let mut corrupt = rows.clone();
        corrupt[row][key] = value;
        let bad = corrupt.iter().map(|v| format!("{v}\n")).collect::<String>();
        assert!(open(bad.as_bytes()).is_err(), "{row} {key}");
    }
    for bad in [
        vec![],
        bytes[..bytes.len() / 2].to_vec(),
        [bytes.clone(), bytes].concat(),
    ] {
        assert!(open(&bad).is_err());
    }
}
#[test]
fn cancellation_size_budget_and_short_writes_cannot_publish_success() {
    let doc = sample();
    let bytes = save(doc.clone(), None);
    assert!(load(bytes.as_slice(), 1024, &AtomicBool::new(false)).is_err());
    let stopped = AtomicBool::new(true);
    assert!(load(bytes.as_slice(), BUDGET, &stopped).is_err());
    let mut output = Vec::new();
    assert!(write_snapshot(&mut output, doc.clone(), None, &stopped).is_err());
    let invalid = FilterSpec {
        query: "[".into(),
        regex: true,
        ..Default::default()
    };
    assert!(
        write_snapshot(
            &mut output,
            doc.clone(),
            Some(&invalid),
            &AtomicBool::new(false)
        )
        .is_err()
    );
    assert!(output.is_empty());
    assert!(write_snapshot(&mut [0u8; 12][..], doc, None, &AtomicBool::new(false)).is_err());
    let mut buf = vec![b' '; MAX_RECORD_BYTES as usize];
    assert_eq!(
        read_line(&mut buf.as_slice(), &mut Vec::new()).unwrap(),
        buf.len()
    );
    buf.push(b'\n');
    assert!(read_line(&mut buf.as_slice(), &mut Vec::new()).is_err());
    let mut batch = Vec::new();
    encode(&mut batch, &1).unwrap();
    encode(&mut batch, &2).unwrap();
    assert!(encode(&mut batch, &"x".repeat(buf.len())).is_err());
    assert_eq!(batch, b"1\n2\n");
}
#[test]
fn summary_commit_is_separate_from_row_encoding() {
    let doc = sample();
    let mut summary = Summary::default();
    let row = &doc.entries[0];
    summary
        .push(encode_record(&mut Vec::new(), &doc.header, row).unwrap())
        .unwrap();
    let committed = summary;
    assert!(summary.push(row.provenance.unwrap().seq).is_err());
    let mut invalid = doc.entries[1].clone();
    invalid.provenance.as_mut().unwrap().attempt = 0;
    assert!(encode_record(&mut Vec::new(), &doc.header, &invalid).is_err());
    assert_eq!(summary, committed);
}
