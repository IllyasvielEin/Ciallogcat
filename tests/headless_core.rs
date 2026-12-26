//! Public consumer coverage: these tests compile and run without the GUI feature.
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use ciallogcat::WakeSignal;
use ciallogcat::adb::{devices, parse_logcat_line};
use ciallogcat::filter::{FilterSpec, compile_matcher, entry_matches, scan};
use ciallogcat::log_store::LogStore;
use ciallogcat::model::{Level, Level::*, LogEntry, LogEntryKind::*};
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
    for (time, pid, tid, priority, level, tag, message) in [
        (
            "10-16 09:00:01.1",
            123,
            456,
            'I',
            Info,
            "标签",
            "café 雪 🚀",
        ),
        ("2026-10-16 09:00:01.123456", 7, 8, 'A', Fatal, "Fatal", ""),
        (
            "10-16 09:00:01.123",
            0,
            0,
            'I',
            Info,
            "Kernel",
            "parsed pid zero",
        ),
    ] {
        let line = format!("{time} {pid} {tid} {priority} {tag}: {message}");
        let entry = parse_logcat_line(&line).unwrap();
        assert_eq!(entry.kind, Log);
        assert_eq!(entry.time.as_ref(), time);
        assert_eq!((entry.pid, entry.tid, entry.level), (pid, tid, level));
        assert_eq!(entry.tag.as_ref(), tag);
        assert_eq!(entry.message.as_ref(), message);
        assert!(entry.process.is_none());
    }
    assert!(parse_logcat_line(" \t").is_none());
    for (line, kind) in [
        ("--------- beginning of main", Marker),
        (" unexpected text ", Unparsed),
        ("10-16 09:00:01.123 1 2 S Tag: silent", Unparsed),
        (
            "10-16 09:00:01.123 4294967296 2 I Tag: overflowing pid",
            Unparsed,
        ),
        (
            "10-16 09:00:01.123 1 4294967296 I Tag: overflowing tid",
            Unparsed,
        ),
    ] {
        let entry = parse_logcat_line(line).unwrap();
        assert_eq!(entry.kind, kind, "{line:?}");
        assert_eq!(entry.message.as_ref(), line);
        assert_eq!((entry.pid, entry.tid, entry.level), (0, 0, Info));
        assert_eq!(entry.time.as_ref(), "");
        assert_eq!(entry.tag.as_ref(), "logcat");
        assert!(entry.process.is_none());
    }
}

#[test]
fn structural_rows_have_no_log_metadata_but_keep_message_and_default_level_filters() {
    let marker = LogEntry::marker("--------- beginning of crash");
    let unparsed = LogEntry::unparsed("unrecognized device output");
    let log = LogEntry::new("", 42, 42, "Tag", Info, "unknown process");
    for (package, level, query, expected) in [
        ("", Verbose, "", [true, true, true]),
        ("", Verbose, "crash", [true, false, false]),
        ("", Verbose, "device", [false, true, false]),
        ("", Verbose, "missing", [false, false, false]),
        ("com.example.app", Verbose, "", [false, false, false]),
        ("", Info, "", [false, false, true]),
        ("", Warn, "", [false, false, false]),
    ] {
        let filter = spec(package, level, query, false, false);
        let matcher = compile_matcher(&filter).unwrap();
        assert_eq!(
            [&marker, &unparsed, &log].map(|entry| entry_matches(entry, &filter, matcher.as_ref())),
            expected
        );
    }
    for (include, exclude) in [("logcat", ""), ("", "Absent")] {
        let mut filter = spec("", Verbose, "", false, false);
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
    let app = "com.example.app";
    let failure = "request failed";
    for (level, process, tag, message) in [
        (Info, Some(app), "Tag", "literal .* café"),
        (
            Warn,
            Some("com.example.app:worker"),
            "Tag",
            "Request FAILED",
        ),
        (Error, Some("com.example.app2"), "Tag", failure),
        (Debug, None, "Tag", "Request failed"),
        (Fatal, Some(app), "needle", "complete"),
        (Warn, Some(app), "Tag", failure),
    ] {
        let mut entry = LogEntry::new("", 1, 2, tag, level, message);
        entry.process = process.map(Arc::from);
        store.push(entry);
    }
    let entries = store.clone();
    store.drain_front(1);
    let mut next = LogEntry::new("", 1, 2, "Tag", Warn, "request failed");
    next.process = Some(Arc::from("unrelated.app"));
    store.push(next);
    assert_eq!(store[5].process_name(), "unrelated.app");
    assert_eq!(entries[0].process_name(), "com.example.app");
    assert_eq!(entries.len(), 6, "filter snapshot stays immutable");
    let mut worker = Worker::default();
    let cases = [
        ("  ", Verbose, "", false, false, vec![0, 1, 2, 3, 4, 5]),
        ("", Error, "", false, false, vec![2, 4]),
        (app, Verbose, "", false, false, vec![0, 1, 4, 5]),
        ("", Verbose, ".*", false, false, vec![0]),
        ("", Verbose, ".*", true, false, vec![0, 1, 2, 3, 4, 5]),
        (" com.example.app ", Warn, failure, true, false, vec![1, 5]),
        (app, Warn, failure, false, true, vec![5]),
        (app, Error, "", false, false, vec![4]),
        (
            "",
            Verbose,
            "Request failed",
            false,
            false,
            vec![1, 2, 3, 5],
        ),
        ("", Verbose, "needle|com.example.app", true, false, vec![]),
    ];
    for (generation, (package, level, query, regex, case, expected)) in
        cases.into_iter().enumerate()
    {
        let spec = spec(package, level, query, regex, case);
        let matcher = compile_matcher(&spec).unwrap();
        let synchronous: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry_matches(entry, &spec, matcher.as_ref()))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(synchronous, expected, "case {generation}");
        worker.submit(WakeSignal::default(), (entries.clone(), spec, 17), scan);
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
        let filter = spec("", Verbose, query, true, false);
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
    let worker = Arc::new(Mutex::new(Worker::default()));
    let listener = Arc::clone(&worker);
    let (observed_tx, observed_rx) = mpsc::channel();
    let wake = WakeSignal::new(move || {
        let published_error = matches!(listener.lock().unwrap().take(), Some(Err(_)));
        observed_tx.send(published_error).unwrap();
    });
    // A nonexistent child path is deterministic on every platform and exercises
    // the production error event without ADB, fixture processes, or environment changes.
    let missing = std::env::current_exe()
        .unwrap()
        .join("not-an-adb-executable");
    assert!(!missing.exists());
    worker.lock().unwrap().submit(wake, missing, devices);
    assert!(
        observed_rx.recv_timeout(WAIT).unwrap(),
        "event must precede wake"
    );
}
