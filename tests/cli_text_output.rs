//! Terminal presentation never changes the archive, predicate or cursor.
#[path = "support/native_fixture.rs"]
mod fixture;
use ciallogcat::model::LogEntry;
use fixture::*;
use serde_json::json;

#[test]
fn clocks_and_formats_are_independent_of_record_filters() {
    let s = Sandbox::new();
    let file = s.file(&[
        row(1, "hello", Some(1_767_225_600_123)),
        row(2, "second", Some(1_767_225_600_124)),
    ]);
    let args = [
        "query",
        "--file",
        &file,
        "--format=text",
        "--timezone=utc",
        "--limit=1",
    ];
    for (kind, prefix) in [
        ("readable", "2026-01-01 00:00:00.123+00:00"),
        ("rfc3339", "2026-01-01T00:00:00.123Z"),
        ("epoch", "1767225600.123"),
    ] {
        let out = s.run(&[&args[..], &["--time-format", kind]].concat());
        out.success();
        assert!(out.stdout.starts_with(prefix), "{}", out.stdout);
        assert!(out.stdout.ends_with("AppTag: hello\n"));
        let meta = out.summary();
        assert_eq!(meta["time_window"]["basis"], "received");
        assert_eq!(meta["text_presentation"]["time_format"], kind);
        let next = s.run(
            &[
                &args[..],
                &["--cursor", cursor(&meta), "--display-time=both"],
            ]
            .concat(),
        );
        next.success();
        assert!(next.stdout.contains("[received; host-observation]"));
        assert!(
            next.stdout
                .contains("[device-text=\"10-28 00:00:00.000\"; no-absolute-time; unconverted]")
        );
        assert!(next.stdout.ends_with("AppTag: second\n"));
    }
    let out = s.run(
        &[
            &args[..],
            &["--display-time=device", "--since=2026-01-01T00:00:00Z"],
        ]
        .concat(),
    );
    out.success();
    assert!(out.stdout.starts_with("[device-text="));
    assert!(!out.stdout.contains("2026-"));
    assert_eq!(out.summary()["time_window"]["basis"], "received");
}

#[test]
fn repeated_milliseconds_never_reuse_device_text_or_a_different_host_time() {
    let s = Sandbox::new();
    let mut rows = [Some(42), Some(42), None, None, Some(41), Some(42)]
        .into_iter()
        .enumerate()
        .map(|(i, ms)| row(i as u64 + 1, "test", ms))
        .collect::<Vec<_>>();
    for (i, r) in rows.iter_mut().enumerate() {
        r["device_time"]["text"] = format!("d{i}").into();
    }
    let file = s.file(&rows);
    let args = [
        "query",
        "--file",
        &file,
        "--format=text",
        "--all",
        "--time-format=epoch",
    ];
    let plain = s.run(&args);
    let both = s.run(&[&args[..], &["--display-time=both"]].concat());
    for out in [&plain, &both] {
        out.success();
        assert_eq!(out.stdout.lines().count(), 6);
        for (line, prefix) in out.stdout.lines().zip([
            "0.042",
            "0.042",
            "[received-time-unavailable",
            "[received-time-unavailable",
            "0.041",
            "0.042",
        ]) {
            assert!(line.starts_with(prefix), "{line}");
        }
    }
    for (i, line) in both.stdout.lines().enumerate() {
        assert!(line.contains(&format!(" | [device-text=\"d{i}\"")));
    }
    assert!(plain.stdout.contains("device-text=\"d2\""));
    assert!(plain.stdout.contains("device-text=\"d3\""));
}

#[test]
fn unavailable_clocks_structural_rows_and_line_terminators_are_explicit() {
    let s = Sandbox::new();
    let file = s.file(&[
        row(1, "line\n", None),
        row(2, "raw", Some(u64::MAX)),
        entry_row(3, LogEntry::marker("event\n"), None),
        entry_row(4, LogEntry::unparsed("x\n\ny"), None),
    ]);
    let o = s.run(&["query", "--file", &file, "--format=text", "--all"]);
    o.success();
    let lines: Vec<_> = o.stdout.lines().collect();
    assert!(lines[0].contains("received-time-unavailable"));
    assert!(lines[1].contains("18446744073709551.615 [received; calendar-unavailable]"));
    assert_eq!(
        lines[2..],
        [
            "[received-time-unavailable] [event] event",
            "[received-time-unavailable] [unparsed] x",
            "",
            "y"
        ]
    );
}

#[cfg(unix)]
#[test]
fn system_zone_accounts_for_dst_and_explicit_utc_overrides_it() {
    let s = Sandbox::new();
    let file = s.file(&[
        row(1, "winter", Some(1_767_225_600_000)),
        row(2, "summer", Some(1_782_864_000_000)),
    ]);
    let call = |tz: &str| {
        s.exec(s.command().env("TZ", "America/New_York").args([
            "query",
            "--file",
            &file,
            "--format=text",
            "--timezone",
            tz,
        ]))
    };
    let local = call("local");
    local.success();
    assert!(local.stdout.contains("-05:00"));
    assert!(local.stdout.contains("-04:00"));
    assert_eq!(call("utc").stdout.matches("+00:00").count(), 2);
}

#[test]
fn process_width_keeps_whole_graphemes_and_jsonl_keeps_full_name() {
    let s = Sandbox::new();
    for (name, width, expected) in [
        ("org.chromium.renderer:123", "9", "org.…:123"),
        ("app:worker", "6", "ap…ker"),
        ("A B C", "4", "A… C"),
        ("雪山旅館", "5", "雪…館"),
        ("e\u{301}xyzt", "3", "e\u{301}…t"),
        ("🐕‍🦺hello👨‍👩‍👦", "5", "🐕‍🦺…👨‍👩‍👦"),
        ("ab", "1", "…"),
        ("verbose", "0", "verbose"),
    ] {
        let mut entry = row(1, "message", Some(1));
        entry["process"] = json!({"name":name,"source":"ps_snapshot"});
        let file = s.file(&[entry.clone()]);
        let out = s.run(&[
            "query",
            "--file",
            &file,
            "--format=text",
            "--process-width",
            width,
        ]);
        out.success();
        assert!(
            out.stdout.contains(&format!(" {expected} AppTag:")),
            "{}",
            out.stdout
        );
        assert_eq!(
            out.summary()["text_presentation"]["process_names_truncated"],
            u64::from(width != "0")
        );
        assert_eq!(s.run(&["query", "--file", &file, "--all"]).rows(), [entry]);
    }
}

#[test]
fn invalid_or_non_text_options_fail_without_data() {
    let s = Sandbox::new();
    let file = s.file(&[row(1, "x", Some(1))]);
    for arg in [
        "--time-format=bad",
        "--process-width=-1",
        "--process-width=4097",
        "--timezone=tokyo",
        "--display-time=all",
        "--fields=seq",
    ] {
        assert_eq!(
            s.fail(&["query", "--file", &file, "--format=text", arg]),
            "invalid_arguments"
        );
    }
    for arg in [
        "--time-format=epoch",
        "--timezone=utc",
        "--display-time=both",
        "--process-width=12",
    ] {
        assert_eq!(
            s.fail(&["query", "--file", &file, arg]),
            "invalid_arguments"
        );
    }
}
