//! Sequence seeks, bounded navigation, resumable queries and sidecar parity.
#[path = "support/native_fixture.rs"]
mod fixture;
use fixture::*;
use serde_json::{Value, json};
use std::{fs, io::Write};

#[test]
fn snapshots_keep_the_first_boundary_and_live_tail_never_sees_unpublished_data() {
    let s = Sandbox::new();
    let rows = [
        row(2, "first", None),
        row(7, "second", None),
        row(16, "last", None),
    ];
    s.publish(&rows[..2], false);
    let base = ["query", "--session-dir", s.dir()];
    let run = |opts: &[&str]| s.ok(&[&base[..], opts].concat());
    let initial = run(&["--limit=1"]);
    let mark = run(&["--start-at=end"]);
    fs::OpenOptions::new()
        .append(true)
        .open(s.path("logs.jsonl"))
        .unwrap()
        .write_all(&line(&rows[2]))
        .unwrap();
    assert_eq!(seqs(&run(&[])), [2, 7]);
    assert_eq!(
        s.fail(&["get", "--session-dir", s.dir(), "--seq=16"]),
        "record_not_found"
    );
    s.publish(&rows, true);
    let next = run(&["--cursor", cursor(&initial)]);
    assert_eq!(seqs(&next), [7]);
    assert_eq!(next["complete"], true);
    assert_eq!(next["artifact_finalized"], false);
    let live = run(&["--cursor", cursor(&mark)]);
    assert_eq!(seqs(&live), [16]);
    assert_eq!(live["validation"]["scope"], "tail_suffix");
    assert_eq!(live["artifact_finalized"], false);
    assert_eq!(run(&[])["artifact_finalized"], true);
    let stale = cursor(&live);
    s.publish(&rows[..2], false);
    assert_eq!(
        s.fail(&[&base[..], &["--cursor", stale]].concat()),
        "stale_cursor"
    );
}

#[test]
fn sparse_seeks_do_not_scan_history_or_confuse_ordinal_with_sequence() {
    let s = Sandbox::new();
    let rows: Vec<_> = (1..=4096)
        .map(|i| {
            let mut r = row(i * 10, "entry", Some(i));
            r["pid"] = (i % 2).into();
            r
        })
        .collect();
    let file = s.file(&rows);
    for seq in [10, 20000, 40960] {
        let got = s.ok(&["get", "--file", &file, "--seq", &seq.to_string()]);
        let r: Value = serde_json::from_str(got["record_json_chunk"].as_str().unwrap()).unwrap();
        assert_eq!(r["seq"], seq);
    }
    for n in ["1", "40959", "40961"] {
        assert_eq!(
            s.fail(&["get", "--file", &file, "--seq", n]),
            "record_not_found"
        );
    }
    let args = [
        "context",
        "--file",
        &file,
        "--seq=20000",
        "--before=2",
        "--after=3",
        "--same-pid",
    ];
    let around = s.ok(&args);
    assert_eq!(seqs(&around), [19960, 19980, 20000, 20020, 20040, 20060]);
    assert_eq!(around["skipped_other_pid"], 5);
    assert!(
        around["scan"]["file_bytes_read"].as_u64().unwrap()
            < fs::metadata(file.as_str()).unwrap().len() / 3
    );
    let partial = s.ok(&[&args[..], &["--max-scan-records=2"]].concat());
    assert_eq!(seqs(&partial), [20000]);
    assert_eq!(partial["partial_after"], true);
    assert_eq!(partial["partial_before"], true);
}

#[test]
fn same_pid_context_reuses_reads_and_handles_lines_larger_than_the_window() {
    let s = Sandbox::new();
    let long = "🐱".repeat(9000);
    let rows: Vec<_> = (1..=1601)
        .map(|seq| {
            let mut r = row(seq, if seq == 400 { &long } else { "other" }, None);
            if !matches!(seq, 1 | 400 | 801 | 1601) {
                r["pid"] = 9.into();
            }
            r
        })
        .collect();
    let file = s.file(&rows);
    let page = s.ok(&[
        "context",
        "--file",
        &file,
        "--seq=801",
        "--before=2",
        "--after=1",
        "--same-pid",
    ]);
    assert_eq!(seqs(&page), [1, 400, 801, 1601]);
    assert_eq!(page["skipped_other_pid"], 1597);
    assert_eq!(page["records"][1]["message_bytes"], long.len());
    assert_eq!(page["scan"]["records"], 1601);
    assert!(
        page["scan"]["file_bytes_read"].as_u64().unwrap() < 2 * fs::metadata(file).unwrap().len()
    );
}

#[test]
fn hostile_or_replaced_sources_cannot_reuse_old_positions() {
    let s = Sandbox::new();
    let rows = [row(1, "one", None), row(2, "two", None)];
    let file = s.file(&rows);
    let first = s.ok(&["query", "--file", &file, "--limit=1"]);
    let token = cursor(&first);
    let fail = |f: &str, token: &str| s.fail(&["query", "--file", f, "--cursor", token]);
    for invalid in ["", "s.0", "s.0.0.0.0.0.0.0.0.0", &"x".repeat(200)] {
        assert_eq!(fail(&file, invalid), "invalid_cursor");
    }
    let other = s.path("copy");
    let indexed = ["query", "--file", &file, "--index", "--pid=43"];
    let old = s.ok(&indexed);
    assert_eq!(old["scan"]["indexed"], true);
    assert!(seqs(&old).is_empty());
    let mut replacement = rows.clone();
    replacement[1]["pid"] = 43.into();
    // Keep length, timestamps, path, header and sequence range identical.
    // The new file handle is the only reliable indicator of replacement.
    fs::write(&other, archive(&replacement, true)).unwrap();
    let before = fs::metadata(&file).unwrap();
    let copy = fs::File::options().write(true).open(&other).unwrap();
    copy.set_modified(before.modified().unwrap()).unwrap();
    assert_eq!(copy.metadata().unwrap().len(), before.len());
    drop(copy);
    assert_eq!(fail(other.to_str().unwrap(), token), "stale_cursor");
    fs::remove_file(&file).unwrap();
    fs::rename(other, &file).unwrap();
    assert_eq!(fail(&file, token), "stale_cursor");
    let new = s.ok(&indexed);
    assert_eq!(new["scan"]["indexed"], false);
    assert_eq!(seqs(&new), [2]);
    assert_eq!(
        s.fail(&["query", "--file", &file, "--cursor", token, "--query=x"]),
        "cursor_mismatch"
    );
}
#[test]
fn escaped_rows_obey_byte_budgets_and_resume_at_first_unreturned_record() {
    let s = Sandbox::new();
    let big = "\0".repeat(9000);
    let rows: Vec<_> = (1..=5).map(|i| row(i, &big, None)).collect();
    let file = s.file(&rows);
    let mut token = None::<String>;
    let mut found = Vec::new();
    for _ in 0..rows.len() {
        let mut args = vec![
            "query",
            "--file",
            &file,
            "--preview-bytes=16000",
            "--max-response-bytes=8192",
        ];
        if let Some(t) = &token {
            args.extend(["--cursor", t]);
        }
        let out = s.run(&args);
        let page = out.page();
        assert!(out.stdout.len() <= 8192);
        assert_eq!(page["records"][0]["preview_truncated"], true);
        found.extend(seqs(&page));
        token = Some(cursor(&page).into());
        if page["complete"] == true {
            break;
        }
    }
    assert_eq!(found, [1, 2, 3, 4, 5]);
    let first = s.ok(&[
        "query",
        "--file",
        &file,
        "--query=absent",
        "--max-scan-records=2",
    ]);
    assert!(seqs(&first).is_empty());
    assert_eq!(first["scan"]["stop_reason"], "scan_limit");
    let next = s.ok(&[
        "query",
        "--file",
        &file,
        "--query=absent",
        "--cursor",
        cursor(&first),
    ]);
    assert_eq!(next["scan"]["records"], 3);
    assert_eq!(next["complete"], true);
}

fn indexed_rows() -> Vec<Value> {
    (1..=1031)
        .map(|i| {
            let app = i % 17 == 0;
            let mut r = row(
                i * 3,
                if app {
                    "ß 雪🐶 tail TEST 2345"
                } else {
                    "idle"
                },
                Some(10000 + 1031 - i),
            );
            r["pid"] = (i % 13).into();
            r["tag"] = if app { "App.Net雪" } else { "App.Disk" }.into();
            if app {
                r["process"] = json!({"name":"io.app:sub"});
                r["level"] = "W".into();
            }
            r
        })
        .collect()
}
#[test]
fn nonmonotonic_time_unicode_regex_and_partial_pages_have_index_scan_parity() {
    let s = Sandbox::new();
    let file = s.file(&indexed_rows());
    let path = format!("{file}.idx");
    let args = [
        "query",
        "--file",
        &file,
        "--all",
        "--fields=seq,message,pid,tag,observed_unix_ms",
    ];
    for criteria in [
        &["--query=雪🐶"][..],
        &["--query=tail TE(?:ST|AR)", "--regex"],
        &["--query=(?i)test", "--regex"],
        &["--query=test", "--ignore-case"],
        &["--query=idle|2345", "--regex"],
        &["--query=te", "--ignore-case"],
        &["--min-level=W", "--pid=1"],
        &["--tag-exclude=Disk"],
        &["--tag=雪"],
        &["--pid=10"],
        &["--tag=App", "--package=io.app"],
        &[
            "--since=1970-01-01T00:00:10.751Z",
            "--until=1970-01-01T00:00:10.905Z",
        ],
        &[
            "--query=TEST",
            "--since=1970-01-01T00:00:10.900Z",
            "--tag=App",
            "--pid=9",
        ],
    ] {
        let plain = [&args[..], criteria].concat();
        let full = s.run(&plain);
        let idx = s.run(&[&plain[..], &["--index"]].concat());
        full.success();
        idx.success();
        assert_eq!(full.stdout, idx.stdout, "{criteria:?}");
    }
    assert!(fs::metadata(path).unwrap().len() > 1024);
    let mut token = None::<String>;
    let mut found = vec![];
    for _ in 0..40 {
        let mut args = vec![
            "query",
            "--file",
            &file,
            "--index",
            "--tag=Net",
            "--max-scan-records=3",
            "--limit=2",
        ];
        if let Some(t) = &token {
            args.extend(["--cursor", t]);
        }
        let page = s.ok(&args);
        assert_eq!(page["scan"]["indexed"], true);
        found.extend(seqs(&page));
        token = Some(cursor(&page).into());
        if page["complete"] == true {
            break;
        }
    }
    assert_eq!(found, (1..=60).map(|n| n * 51).collect::<Vec<_>>());
}
#[test]
fn crash_groups_keep_first_seen_order_and_count_repeats_after_the_cap() {
    let s = Sandbox::new();
    let anr = |seq, message: &str| {
        let mut r = row(seq, message, Some(seq));
        r["tag"] = "ActivityManager".into();
        r
    };
    let mut rows = vec![anr(1, "ANR in z\nANR in a")];
    rows.extend((2..=500).map(|i| anr(i, &format!("ANR in service{i}"))));
    rows.push(anr(501, "ANR in z"));
    let file = s.file(&rows);
    let result = s.ok(&["crashes", "--file", &file, "--all", "--max-scan-records=23"]);
    let groups = result["groups"].as_array().unwrap();
    assert_eq!(result["incidents"], 502);
    assert_eq!(result["groups_truncated"], true);
    assert_eq!(groups.len(), 20);
    assert_eq!(groups[0]["process"], "z");
    assert_eq!(groups[0]["occurrences"], 2);
    assert_eq!(groups[0]["last_seq"], 501);
    assert_eq!(groups[1]["process"], "a");
    assert_eq!(groups[19]["process"], "service19");
}

#[test]
fn crash_index_skips_routine_writers_and_keeps_multiline_openers_and_frames() {
    let s = Sandbox::new();
    let mut rows = Vec::new();
    let mut add = |tag: &str, message: &str| {
        let mut entry = row(rows.len() as u64 + 1, message, None);
        entry["tag"] = tag.into();
        rows.push(entry);
    };
    for _ in 0..512 {
        add("ActivityManager", "Process com.example has died");
        add("DEBUG", "ordinary event");
    }
    add("ActivityManager", "slow event\n  ANR in com.example");
    add("ActivityManager", "Reason: input timed out");
    add("DEBUG", "*** *** *** *** ***");
    add(
        "DEBUG",
        "pid: 321, tid: 322, name: app  >>> com.example <<<",
    );
    add("DEBUG", "#00 pc 0000000001 /system/lib/libc.so");
    let file = s.file(&rows);
    let args = ["crashes", "--file", &file, "--all"];
    let scan = s.ok(&args);
    let indexed = s.ok(&[&args[..], &["--index"]].concat());
    assert_eq!(scan["groups"].as_array().unwrap().len(), 2);
    assert_eq!(indexed["groups"], scan["groups"]);
    assert_eq!(indexed["scan"]["records"], 5);
}

#[test]
fn damaged_sidecars_fall_back_and_foreign_files_are_never_overwritten() {
    let s = Sandbox::new();
    let file = s.file(&indexed_rows());
    let path = format!("{file}.idx");
    let args = ["query", "--file", &file, "--index", "--pid=1"];
    let first = s.ok(&args);
    assert_eq!(first["scan"]["indexed"], true);
    let bytes = fs::read(&path).unwrap();
    let mut previous = bytes.clone();
    previous[..8].copy_from_slice(b"CLIDX002");
    fs::write(&path, previous).unwrap();
    let cold = s.ok(&args);
    assert_eq!(cold["scan"]["indexed"], false);
    assert_eq!(seqs(&cold), seqs(&first));
    s.ok(&["index", "--file", &file]);
    assert_eq!(s.ok(&args)["scan"]["indexed"], true);
    for offset in [0, 8, 20, 40, 47, 57, bytes.len() / 2, bytes.len() - 1] {
        let mut damaged = bytes.clone();
        damaged[offset] ^= 1;
        fs::write(&path, damaged).unwrap();
        let page = s.ok(&args);
        assert_eq!(seqs(&page), seqs(&first));
        if offset < 60 {
            assert_eq!(page["scan"]["indexed"], false);
        }
    }
    fs::write(&path, "belongs to someone else").unwrap();
    assert_ne!(s.run(&["index", "--file", &file]).code, 0);
    assert_eq!(seqs(&s.ok(&args)), seqs(&first));
    assert_eq!(fs::read_to_string(path).unwrap(), "belongs to someone else");
}

#[test]
fn stored_chunks_preserve_original_bytes_and_decoded_chunks_follow_the_schema() {
    let s = Sandbox::new();
    let mut raw = row(1, &"雪\\\"\t".repeat(4000), Some(12));
    raw["event_kind"] = Value::Null;
    let file = s.file(&[raw.clone()]);
    for view in ["stored", "decoded"] {
        let mut data = String::new();
        loop {
            let page = s.run(&[
                "get",
                "--file",
                &file,
                "--seq=1",
                "--view",
                view,
                "--max-response-bytes=8192",
                "--text-offset",
                &data.len().to_string(),
            ]);
            assert!(page.stdout.len() <= 8192);
            let page = page.page();
            data.push_str(page["record_json_chunk"].as_str().unwrap());
            assert_eq!(page["next_text_offset"], data.len());
            if page["complete"] == true {
                break;
            }
        }
        let decoded: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(decoded["message"], raw["message"]);
        assert_eq!(decoded["provenance"], raw["provenance"]);
        if view == "stored" {
            assert_eq!(data, raw.to_string());
        } else {
            assert!(decoded.get("event_kind").is_none());
        }
    }
}

#[test]
fn unsupported_record_keys_are_rejected_in_both_views() {
    let s = Sandbox::new();
    let mut raw = row(1, "sample", None);
    raw["vendor_extra"] = json!([1, 2, 3]);
    let file = s.file(&[raw]);
    for view in ["stored", "decoded"] {
        assert_eq!(
            s.fail(&["get", "--file", &file, "--seq=1", "--view", view]),
            "invalid_source"
        );
    }
}

#[test]
fn a_newer_live_index_can_answer_only_the_published_prefix() {
    let s = Sandbox::new();
    let rows: Vec<_> = (1..=256)
        .map(|seq| row(seq, "continuous", Some(seq)))
        .collect();
    let first = s.publish(&rows[..64], false);
    let latest = s.publish(&rows, true);
    let file = s.path("logs.jsonl");
    s.ok(&["index", "--file", file.to_str().unwrap()]);
    fs::rename(s.path("logs.jsonl.idx"), s.path("capture.idx")).unwrap();
    // The writer flushed the next batch before the owner published status.
    s.status(&first);
    let query = |opts: &[&str]| {
        s.ok(&[&["query", "--session-dir", s.dir(), "--tag=App"][..], opts].concat())
    };
    let mark = query(&["--start-at=end"]);
    assert_eq!(mark["scan"]["indexed"], false);
    assert_eq!(mark["scan"]["records"], 0);
    assert_eq!(mark["snapshot"]["seq"], 64);
    let prefix = query(&[]);
    assert_eq!(seqs(&prefix), (1..=64).collect::<Vec<_>>());
    assert_eq!(prefix["scan"]["indexed"], true);
    let page = query(&["--limit=2"]);
    s.status(&latest);
    let tail = query(&["--cursor", cursor(&mark)]);
    assert_eq!(tail["scan"]["indexed"], true);
    assert_eq!(seqs(&tail), (65..=164).collect::<Vec<_>>());
    let resume = query(&["--cursor", cursor(&page)]);
    assert_eq!(seqs(&resume), (3..=64).collect::<Vec<_>>());
    assert_eq!(resume["scan"]["indexed"], true);
    assert_eq!(query(&[])["snapshot"]["seq"], 256);
    // An append without a corresponding index update is still a mismatch.
    fs::OpenOptions::new()
        .append(true)
        .open(file)
        .unwrap()
        .write_all(b"pending")
        .unwrap();
    let fallback = query(&["--limit=3"]);
    assert_eq!(seqs(&fallback), [1, 2, 3]);
    assert_eq!(fallback["scan"]["indexed"], false);
}

#[test]
fn indexed_crashes_with_time_window_still_report_time_unavailable() {
    let s = Sandbox::new();
    let plain = row(1, "plain", Some(1));
    let mut missing_obs = row(2, "missing observed", Some(2));
    missing_obs["provenance"]
        .as_object_mut()
        .unwrap()
        .remove("observed_unix_ms");
    let mut crash_row = row(3, "FATAL EXCEPTION: main", Some(3));
    crash_row["tag"] = json!("AndroidRuntime");
    crash_row["level"] = json!("E");
    let file = s.file(&[plain, missing_obs, crash_row]);
    s.ok(&["index", "--file", &file]);
    for args in [
        &[
            "crashes",
            "--file",
            &file,
            "--all",
            "--since",
            "1h",
            "--time-basis",
            "device",
        ][..],
        &[
            "crashes",
            "--file",
            &file,
            "--all",
            "--index",
            "--since",
            "1h",
            "--time-basis",
            "device",
        ][..],
        &[
            "crashes",
            "--file",
            &file,
            "--all",
            "--since",
            "1h",
            "--time-basis",
            "received",
        ][..],
        &[
            "crashes",
            "--file",
            &file,
            "--all",
            "--index",
            "--since",
            "1h",
            "--time-basis",
            "received",
        ][..],
    ] {
        assert_eq!(s.fail(args), "time_unavailable");
    }
}

#[test]
fn unresolved_counts_follow_page_boundaries_across_dense_and_sparse_runs() {
    let s = Sandbox::new();
    let rows: Vec<_> = (1..=325)
        .map(|i| {
            let mut r = row(i * 3, "event", None);
            if matches!(i, 63 | 64 | 65 | 130 | 260) {
                r["process"] = json!({"name":"com.app"});
            } else if (131..=259).contains(&i) {
                r["process"] = json!({"name":"other"});
            }
            r
        })
        .collect();
    let file = s.file(&rows);
    let mut token: Option<String> = None;
    for count in [62, 0, 0, 64, 0, 65] {
        let mut args = vec![
            "query",
            "--file",
            &file,
            "--index",
            "--package=com.app",
            "--limit=1",
        ];
        if let Some(cursor) = &token {
            args.extend(["--cursor", cursor]);
        }
        let page = s.ok(&args);
        assert_eq!(page["scan"]["indexed"], true);
        assert_eq!(page["warnings"][0]["records"].as_u64().unwrap_or(0), count);
        assert_eq!(page["complete"], count == 65);
        token = Some(cursor(&page).to_owned());
    }
}

#[test]
fn indexed_paginated_package_query_counts_unresolved_per_page() {
    let s = Sandbox::new();
    let named = |seq, msg| {
        let mut e = ciallogcat::model::LogEntry::new(
            "10-28 00:00:00.000",
            42,
            43,
            "AppTag",
            ciallogcat::model::Level::Info,
            msg,
        );
        e.process = Some("com.ex".into());
        entry_row(seq, e, Some(seq))
    };
    let (r1, r2, r3, r4) = (
        row(1, "boot", Some(1)),
        named(2, "hit one"),
        named(3, "hit two"),
        row(4, "tail unknown", Some(4)),
    );
    let file = s.file(&[r1, r2, r3, r4]);
    s.ok(&["index", "--file", &file]);
    let collect = |extra: &[&str]| {
        let mut counts = Vec::new();
        let mut cur: Option<String> = None;
        loop {
            let mut args = vec![
                "query",
                "--file",
                &file,
                "--package",
                "com.ex",
                "--limit",
                "1",
            ];
            args.extend_from_slice(extra);
            if let Some(c) = &cur {
                args.push("--cursor");
                args.push(c);
            }
            let page = s.ok(&args);
            let n = page["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .find(|w| w["code"] == "package_unresolved")
                .and_then(|w| w["records"].as_u64())
                .unwrap_or(0);
            counts.push(n);
            if !page["has_more"].as_bool().unwrap() {
                break;
            }
            cur = Some(cursor(&page).to_owned());
        }
        counts
    };
    let scan_counts = collect(&[]);
    let idx_counts = collect(&["--index"]);
    assert_eq!(scan_counts, vec![1, 0, 1]);
    assert_eq!(idx_counts, scan_counts);
}

#[test]
fn indexed_metadata_filters_narrow_each_other_before_scan_limits() {
    let s = Sandbox::new();
    let file = s.file(&indexed_rows());
    let args = [
        "query",
        "--file",
        &file,
        "--pid=1",
        "--tag=App",
        "--tag-exclude=Disk",
        "--min-level=W",
        "--package=io.app",
    ];
    let expected = s.ok(&args);
    let count = seqs(&expected).len();
    assert!(count > 1);
    let limited = s.ok(&[
        &args[..],
        &["--index", "--max-scan-records", &count.to_string()],
    ]
    .concat());
    assert_eq!(limited["scan"]["indexed"], true);
    assert_eq!(seqs(&limited), seqs(&expected));
    assert_eq!(limited["scan"]["records"], count);
    let rest = s.ok(&[&args[..], &["--index", "--cursor", cursor(&limited)]].concat());
    assert!(seqs(&rest).is_empty());
    assert_eq!(rest["complete"], true);
    let unresolved = |page: &Value| page["warnings"][0]["records"].as_u64().unwrap_or(0);
    assert_eq!(
        unresolved(&limited) + unresolved(&rest),
        unresolved(&expected)
    );
}

#[test]
fn crash_group_time_belongs_to_first_seq_even_when_it_closes_last() {
    let s = Sandbox::new();
    let fatal = |seq, pid, message: &str| {
        // A host clock adjustment makes the minimum time the wrong answer.
        let mut entry = row(seq, message, Some(1000 - seq * 100));
        entry["tag"] = "AndroidRuntime".into();
        entry["pid"] = json!(pid);
        entry
    };
    let file = s.file(&[
        fatal(1, 10, "FATAL EXCEPTION: main"),
        fatal(2, 10, "java.lang.IllegalStateException: first"),
        fatal(3, 20, "FATAL EXCEPTION: main"),
        fatal(4, 20, "java.lang.IllegalStateException: second"),
        // Reusing writer 20 closes its incident before writer 10 reaches EOF.
        fatal(
            5,
            20,
            "FATAL EXCEPTION: worker\njava.lang.RuntimeException: other",
        ),
    ]);
    let result = s.ok(&["crashes", "--file", &file, "--all"]);
    let group = &result["groups"][0];
    assert_eq!(group["occurrences"], 2);
    assert_eq!(group["first_seq"], 1);
    assert_eq!(group["first_observed_unix_ms"], 900);
}
