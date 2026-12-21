//! Public consumer coverage: these tests compile and run without the GUI feature.
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use ciallogcat::WakeSignal;
use ciallogcat::adb::{BackendEvent, parse_logcat_line, spawn_device_query};
use ciallogcat::filter::{FilterSpec, compile_matcher, entry_matches, scan};
use ciallogcat::log_store::LogStore;
use ciallogcat::model::{Level, LogEntry, LogEntryKind};
use ciallogcat::worker::Worker;

const WAIT: Duration = Duration::from_secs(5);

fn spec(package: &str, level: Level, query: &str, regex: bool, case: bool) -> FilterSpec {
    FilterSpec {
        tag_include: String::new(),
        tag_exclude: String::new(),
        package: package.into(),
        min_level: level,
        query: query.into(),
        regex,
        case_sensitive: case,
    }
}

#[test]
fn public_parser_preserves_threadtime_and_fallback_contract() {
    for (line, time, pid, tid, level, tag, message, kind) in [
        (
            "10-16 09:00:01.1 123 456 I 标签: café 雪 🚀",
            "10-16 09:00:01.1",
            123,
            456,
            Level::Info,
            "标签",
            "café 雪 🚀",
            LogEntryKind::Log,
        ),
        (
            "2026-10-16 09:00:01.123456 7 8 A Fatal: ",
            "2026-10-16 09:00:01.123456",
            7,
            8,
            Level::Fatal,
            "Fatal",
            "",
            LogEntryKind::Log,
        ),
        (
            "--------- beginning of main",
            "",
            0,
            0,
            Level::Info,
            "logcat",
            "--------- beginning of main",
            LogEntryKind::Marker,
        ),
        (
            " unexpected text ",
            "",
            0,
            0,
            Level::Info,
            "logcat",
            " unexpected text ",
            LogEntryKind::Unparsed,
        ),
    ] {
        let entry = parse_logcat_line(line).unwrap();
        assert_eq!(entry.time.as_ref(), time);
        assert_eq!((entry.pid, entry.tid, entry.level), (pid, tid, level));
        assert_eq!(entry.tag.as_ref(), tag);
        assert_eq!(entry.message.as_ref(), message);
        assert!(entry.process.is_none());
        assert_eq!(entry.kind, kind);
    }
    assert!(parse_logcat_line(" \t").is_none());
    assert_eq!(
        parse_logcat_line("10-16 09:00:01.123 0 0 I Kernel: parsed pid zero")
            .unwrap()
            .kind,
        LogEntryKind::Log
    );
    for line in [
        "10-16 09:00:01.123 1 2 S Tag: silent",
        "10-16 09:00:01.123 4294967296 2 I Tag: overflowing pid",
        "10-16 09:00:01.123 1 4294967296 I Tag: overflowing tid",
    ] {
        let entry = parse_logcat_line(line).unwrap();
        assert_eq!(entry.kind, LogEntryKind::Unparsed, "{line:?}");
        assert_eq!(entry.message.as_ref(), line);
    }
}

#[test]
fn structural_rows_have_no_log_metadata_but_keep_message_and_default_level_filters() {
    let marker = LogEntry::marker("--------- beginning of crash");
    let unparsed = LogEntry::unparsed("unrecognized device output");
    let log = LogEntry::new("", 42, 42, "Tag", Level::Info, "unknown process");
    for (filter, expected) in [
        (
            spec("", Level::Verbose, "", false, false),
            [true, true, true],
        ),
        (
            spec("", Level::Verbose, "crash", false, false),
            [true, false, false],
        ),
        (
            spec("", Level::Verbose, "device", false, false),
            [false, true, false],
        ),
        (
            spec("", Level::Verbose, "missing", false, false),
            [false, false, false],
        ),
        (
            spec("com.example.app", Level::Verbose, "", false, false),
            [false, false, false],
        ),
        (
            spec("", Level::Info, "", false, false),
            [false, false, true],
        ),
        (
            spec("", Level::Warn, "", false, false),
            [false, false, false],
        ),
    ] {
        let matcher = compile_matcher(&filter).unwrap();
        assert_eq!(
            [&marker, &unparsed, &log].map(|entry| entry_matches(entry, &filter, matcher.as_ref())),
            expected
        );
    }
    for (include, exclude) in [("logcat", ""), ("", "Absent")] {
        let mut filter = spec("", Level::Verbose, "", false, false);
        filter.tag_include = include.into();
        filter.tag_exclude = exclude.into();
        assert!(!entry_matches(&marker, &filter, None));
        assert!(!entry_matches(&unparsed, &filter, None));
        assert_eq!(entry_matches(&log, &filter, None), include.is_empty());
    }
    let mut store = LogStore::default();
    store.push(marker);
    store.push(unparsed);
    store.push(log);
    assert_eq!(store.unresolved_count(), 1);
}

#[test]
fn public_filter_matches_expected_corpus_with_noop_wake() {
    let mut store = LogStore::default();
    for (level, process, tag, message) in [
        (
            Level::Info,
            Some("com.example.app"),
            "Tag",
            "literal .* café",
        ),
        (
            Level::Warn,
            Some("com.example.app:worker"),
            "Tag",
            "Request FAILED",
        ),
        (
            Level::Error,
            Some("com.example.app2"),
            "Tag",
            "request failed",
        ),
        (Level::Debug, None, "Tag", "Request failed"),
        (Level::Fatal, Some("com.example.app"), "needle", "complete"),
        (
            Level::Warn,
            Some("com.example.app"),
            "Tag",
            "request failed",
        ),
    ] {
        let mut entry = LogEntry::new("", 1, 2, tag, level, message);
        entry.process = process.map(Arc::from);
        store.push(entry);
    }
    let entries = Arc::new(store.clone());
    store.drain_front(1);
    let mut next = LogEntry::new("", 1, 2, "Tag", Level::Warn, "request failed");
    next.process = Some(Arc::from("unrelated.app"));
    store.push(next);
    assert_eq!(store[5].process_name(), "unrelated.app");
    assert_eq!(entries[0].process_name(), "com.example.app");
    assert_eq!(entries.len(), 6, "filter snapshot stays immutable");
    let mut worker = Worker::default();
    let cases = [
        (spec("", Level::Verbose, ".*", false, false), vec![0]),
        (
            spec("", Level::Verbose, ".*", true, false),
            vec![0, 1, 2, 3, 4, 5],
        ),
        (
            spec(
                " com.example.app ",
                Level::Warn,
                "request failed",
                true,
                false,
            ),
            vec![1, 5],
        ),
        (
            spec(
                "com.example.app",
                Level::Warn,
                "request failed",
                false,
                true,
            ),
            vec![5],
        ),
        (
            spec("com.example.app", Level::Error, "", false, false),
            vec![4],
        ),
        (
            spec("", Level::Verbose, "Request failed", false, false),
            vec![1, 2, 3, 5],
        ),
        (
            spec("", Level::Verbose, "needle|com.example.app", true, false),
            vec![],
        ),
    ];
    for (generation, (spec, expected)) in cases.into_iter().enumerate() {
        let matcher = compile_matcher(&spec).unwrap();
        let synchronous: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry_matches(entry, &spec, matcher.as_ref()))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(synchronous, expected, "case {generation}");
        worker.submit(
            WakeSignal::default(),
            (entries.as_ref().clone(), spec, 17),
            scan,
        );
        let deadline = Instant::now() + WAIT;
        let result = loop {
            if let Some(result) = worker.take() {
                break result;
            }
            assert!(Instant::now() < deadline, "filter completion missing");
            std::thread::yield_now();
        };
        let result = result.unwrap();
        assert_eq!((result.base, result.scanned), (17, 6));
        assert_eq!(
            result.matches,
            expected.iter().map(|i| i + 17).collect::<Vec<_>>()
        );
    }
}

#[test]
fn filter_wakes_after_publication_and_recovers_after_bad_regex() {
    let (tx, rx) = mpsc::channel();
    let mut worker = Worker::default();
    let wake = WakeSignal::new(move || tx.send(()).unwrap());
    let mut store = LogStore::default();
    store.push(LogEntry::marker("needle"));
    for (query, valid) in [("[", false), ("needle", true)] {
        let filter = spec("", Level::Verbose, query, true, false);
        worker.submit(wake.clone(), (store.clone(), filter, 0), scan);
        rx.recv_timeout(WAIT).unwrap();
        let result = worker.take().unwrap();
        if valid {
            let r = result.unwrap();
            assert_eq!(r.matches, [0]);
            assert!(r.matcher.unwrap().is_match("NEEDLE"));
        } else {
            assert!(result.err().unwrap().starts_with("Invalid regex:"));
        }
    }
}

#[test]
fn backend_callback_can_receive_already_published_event() {
    let (event_tx, event_rx) = mpsc::sync_channel(1);
    let event_rx = Mutex::new(event_rx);
    let (observed_tx, observed_rx) = mpsc::channel();
    let wake = WakeSignal::new(move || {
        let published_error = matches!(
            event_rx.lock().unwrap().try_recv(),
            Ok(BackendEvent::Devices(Err(_)))
        );
        observed_tx.send(published_error).unwrap();
    });
    // A nonexistent child path is deterministic on every platform and exercises
    // the production error event without ADB, fixture processes, or environment changes.
    let missing = std::env::current_exe()
        .unwrap()
        .join("not-an-adb-executable");
    assert!(!missing.exists());
    spawn_device_query(missing, event_tx, wake.clone());
    assert!(
        observed_rx.recv_timeout(WAIT).unwrap(),
        "event must precede wake"
    );
}
