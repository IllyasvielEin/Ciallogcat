//! Filtering, relative clock anchors and lossless stream output.
#[path = "support/native_fixture.rs"]
mod fixture;
use ciallogcat::model::LogEntry;
use fixture::*;
use serde_json::{Value, json};

#[test]
fn full_streams_cross_empty_pages_and_preserve_long_inputs() {
    let s = Sandbox::new();
    let huge = "弐\n🦊".repeat(9000);
    let rows: Vec<_> = (1..=101)
        .map(|i| row(i, if i % 25 == 0 { &huge } else { "noise" }, None))
        .collect();
    let file = s.file(&rows);
    let query = |args: &[&str]| s.run(&[&["query", "--file", &file][..], args].concat());
    let out = query(&[
        "--query=🦊",
        "--all",
        "--max-scan-records=2",
        "--preview-bytes=3",
        "--max-response-bytes=8192",
    ]);
    assert!(out.rows().iter().eq(rows.iter().skip(24).step_by(25)));
    assert!(out.stderr.len() <= 8192);
    assert_eq!(out.summary()["complete"], true);
    assert_eq!(out.summary()["scan"]["records"], 101);
    assert_eq!(out.summary()["records_returned"], 4);
    let out = query(&["--format=jsonl", "--fields", "seq,message", "--limit=1"]);
    assert_eq!(out.rows(), [json!({"seq":1,"message":"noise"})]);
    let page = query(&["--limit=2", "--cursor", cursor(&out.summary())]).page();
    assert_eq!(seqs(&page), [2, 3]);
}
#[test]
fn combined_filters_and_structural_rows() {
    let s = Sandbox::new();
    let mut app = row(1, "HTTP Timeout", Some(1));
    app["process"] = json!({"name":"com.shop:child"});
    let mut other = app.clone();
    other["seq"] = json!(2);
    other["provenance"]["seq"] = json!(2);
    other["process"]["name"] = "com.shopping".into();
    let file = s.file(&[
        app,
        other,
        entry_row(3, LogEntry::marker("Timeout"), None),
        entry_row(4, LogEntry::unparsed("Timeout"), None),
    ]);
    let query = |opts: &[&str]| s.ok(&[&["query", "--file", &file][..], opts].concat());
    let run = |opts: &[&str]| seqs(&query(opts));
    let filters = [
        "--query=timeout",
        "--ignore-case",
        "--package=com.shop",
        "--pid=42",
        "--tid=43",
        "--tag=App",
        "--tag-exclude=System",
        "--min-level=I",
    ];
    assert_eq!(run(&filters), [1]);
    assert_eq!(run(&["--query", "Timeout"]), [1, 2, 3, 4]);
    assert_eq!(run(&["--query", "^HTTP T.*out$", "--regex"]), [1, 2]);
    for arg in [
        "--tid=42",
        "--pid=43",
        "--tag-exclude=App",
        "--min-level=W",
        "--query=timeout",
    ] {
        assert!(run(&[arg, "--tag=App"]).is_empty());
    }
    let page = query(&["--fields=pid,kind,seq,level"]);
    assert_eq!(
        page["records"][2],
        json!({"seq":3,"kind":"event","pid":null,"level":null})
    );
    assert_eq!(page["records"][3]["kind"], "unparsed");
    let fields = "seq,level,tag,message,pid,tid,time,observed_unix_ms,kind,process,process_source,\
                  text_loss,message_bytes,preview_truncated,segment,attempt";
    let page = query(&["--fields", fields, "--preview-bytes=4"]);
    assert_eq!(
        page["records"][0],
        json!({
            "seq":1, "level":"I", "tag":"AppTag", "message":"HTTP", "pid":42, "tid":43,
            "time":"10-28 00:00:00.000", "observed_unix_ms":1, "kind":"entry", "process":"com.shop:child",
            "process_source":null, "text_loss":null, "message_bytes":12, "preview_truncated":true,
            "segment":1, "attempt":1
        })
    );
}
#[test]
fn host_time_bounds_are_half_open_and_relative_anchors_survive_paging() {
    let s = Sandbox::new();
    let rows: Vec<_> = (0..5)
        .map(|i| row(i + 1, "x", Some(1_767_225_600_000 + i)))
        .collect();
    let file = s.file(&rows);
    let page = s.ok(&[
        "query",
        "--file",
        &file,
        "--since=2026-01-01T08:00:00.000000001+08:00",
        "--until=2026-01-01T00:00:00.004Z",
    ]);
    assert_eq!(seqs(&page), [2, 3, 4]);
    assert_eq!(
        page["time_window"]["since_inclusive"]["unix_ns"],
        "1767225600000000001"
    );
    let opts = ["query", "--file", &file, "--since=1000d", "--limit=2"];
    let first = s.ok(&opts);
    let resume = [&opts[..], &["--cursor", cursor(&first)]].concat();
    for extra in [
        "--pid=42",
        "--tid=43",
        "--query=x",
        "--package=app",
        "--tag=App",
        "--tag-exclude=Diag",
        "--min-level=W",
        "--time-basis=device",
        "--ignore-case",
    ] {
        assert_eq!(s.fail(&[&resume[..], &[extra]].concat()), "cursor_mismatch");
    }
    let next = s.ok(&[&resume[..], &["--fields=seq", "--index"]].concat());
    assert_eq!(first["time_window"], next["time_window"]);
    assert_eq!(seqs(&next), [3, 4]);
    for bad in [
        "--since=now",
        "--until=2026-01-01",
        "--since=1w",
        "--since=2026-01-01T00:00:00-00:00",
    ] {
        assert_eq!(
            s.fail(&["query", "--file", &file, bad]),
            "invalid_arguments"
        );
    }
    assert_eq!(
        s.fail(&[
            "query",
            "--file",
            &file,
            "--time-basis=device",
            "--since=1d"
        ]),
        "time_unavailable"
    );
}
#[test]
fn missing_receipt_time_and_illegal_options_have_actionable_errors() {
    let s = Sandbox::new();
    let file = s.file(&[row(1, "x", None)]);
    for flags in [&["--index"][..], &[]] {
        let args = [&["query", "--file", &file, "--since=5s"][..], flags].concat();
        assert_eq!(s.fail(&args), "time_unavailable");
    }
    for options in [
        &["--regex", "--query=["][..],
        &["--all", "--format=json"],
        &["--limit=0"],
        &["--query=x", "--query=y"],
        &["--fields=unknown"],
        &["--fields=seq,seq"],
        &["--mode=tail"],
        &["--wait-ms=1"],
        &["--ignore-case=true"],
        &["--since=1h", "--until=2h"],
        &["--session-dir=unused"],
        &["--tag"],
        &["--max-response-bytes=8000"],
    ] {
        assert_eq!(
            s.fail(&[&["query", "--file", &file][..], options].concat()),
            "invalid_arguments",
            "{options:?}"
        );
    }
}
#[test]
fn failed_stream_never_issues_a_success_summary() {
    let s = Sandbox::new();
    let mut bad = row(301, "corrupt", None);
    bad["provenance"]["observed_unix_ms"] = Value::String("yesterday".into());
    let rows: Vec<_> = (1..=300)
        .map(|i| row(i, &"a".repeat(500), None))
        .chain([bad])
        .collect();
    let file = s.file(&rows);
    let out = s.run(&["query", "--file", &file, "--all"]);
    assert_eq!(out.error()["error"]["code"], "invalid_source");
    assert!(!out.stdout.is_empty());
    assert!(!out.stderr.contains("query_summary"));
}

#[test]
fn incident_matching_and_grouping_precede_utf8_preview_limits() {
    let s = Sandbox::new();
    let package = format!("com.{}.shop", "company.".repeat(30));
    let lines = [
        "FATAL EXCEPTION: main",
        &format!("Process: {package}, PID: 42"),
        "java.lang.IllegalArgumentException: 不可用",
        "    at com.example.Cart.pay(Cart.kt:88)",
    ];
    let rows: Vec<_> = lines
        .iter()
        .cycle()
        .take(8)
        .enumerate()
        .map(|(i, msg)| {
            let mut entry = row(i as u64 + 1, msg, None);
            entry["tag"] = "AndroidRuntime".into();
            entry["level"] = "E".into();
            entry
        })
        .collect();
    let file = s.file(&rows);
    for extra in [vec![], vec!["--index"]] {
        let args = [
            &[
                "crashes",
                "--all",
                "--file",
                &file,
                "--max-scan-records=1",
                "--package",
                &package,
                "--preview-bytes=4",
            ][..],
            &extra,
        ]
        .concat();
        let result = s.ok(&args);
        assert_eq!(result["scan"]["pages"], 8);
        assert_eq!(result["incidents"], 2);
        let g = &result["groups"][0];
        assert_eq!(g["occurrences"], 2);
        assert_eq!(g["headline"], "java");
        assert_eq!(g["frames"][0], "com.");
        assert_eq!(g["preview_truncated"], true);
        assert!(g["signature"].as_str().unwrap().contains("Cart.pay"));
        assert_eq!(
            (g["first_seq"].as_u64(), g["last_seq"].as_u64()),
            (Some(1), Some(8))
        );
    }
    let out = s.run(&["query", "--file", &file, "--all", "--max-scan-records=3"]);
    assert_eq!(out.rows(), rows);
    assert_eq!(out.summary()["scan"]["pages"], 3);
}

#[test]
fn projected_jsonl_preserves_nulls_escaping_and_full_text() {
    let s = Sandbox::new();
    let message = "日志\n\"\\👋".repeat(320);
    let mut app = row(7, &message, Some(12));
    let tag = "尾".repeat(100);
    app["tag"] = tag.clone().into();
    app["text_loss"] = json!({"invalid_utf8_replaced":true,"truncated":false});
    let file = s.file(&[app, entry_row(9, LogEntry::marker("event"), None)]);
    let stream = s.run(&[
        "query",
        "--file",
        &file,
        "--all",
        "--preview-bytes=1",
        "--fields=tag,seq,message_bytes,pid,preview_truncated,message,text_loss,observed_unix_ms",
    ]);
    let expected = [
        json!({"seq":7,"pid":42,"tag":tag,"message":message,"message_bytes":message.len(),
            "preview_truncated":false,"observed_unix_ms":12,
            "text_loss":{"truncated":false,"invalid_utf8_replaced":true}}),
        json!({"seq":9,"pid":null,"tag":null,"message":"event","message_bytes":5,
            "preview_truncated":false,"observed_unix_ms":null,"text_loss":null}),
    ];
    assert_eq!(stream.rows(), expected);
    assert_eq!(
        stream.stdout.as_bytes(),
        expected.iter().flat_map(line).collect::<Vec<_>>()
    );
    assert_eq!(stream.summary()["records_returned"], 2);
}
