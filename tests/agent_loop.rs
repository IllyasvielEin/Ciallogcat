//! Full agent loop over a published live prefix and grouped crash evidence.
#[path = "support/native_fixture.rs"]
mod fixture;
use fixture::*;
use serde_json::Value;
use std::{
    fs,
    io::Write,
    time::{Duration, Instant},
};

#[test]
fn waits_continue_past_noise_and_marks_remain_filter_neutral() {
    let s = Sandbox::new();
    let mut rows = vec![row(1, "old", Some(0))];
    s.publish(&rows, false);
    let start = s.ok(&["query", "--session-dir", s.dir(), "--start-at=end"]);
    let mark = cursor(&start);
    let wait = |cmd: &str, filter: &str| {
        s.ok(&[
            cmd,
            "--session-dir",
            s.dir(),
            "--cursor",
            mark,
            "--wait-ms=2000",
            filter,
        ])
    };
    let publish = |rows: &[Value]| {
        let r = rows.last().unwrap();
        let bytes = line(r);
        let mut logs = fs::OpenOptions::new()
            .append(true)
            .open(s.path("logs.jsonl"))
            .unwrap();
        logs.write_all(&bytes).unwrap();
        let mut status = s.ok(&["status", "--session-dir", s.dir()]);
        let len = logs.metadata().unwrap().len();
        status["entries"] = rows.len().into();
        status["bytes"] = len.into();
        status["visible_end"]["offset"] = len.into();
        status["visible_end"]["seq"] = r["seq"].clone();
        s.status(&status);
    };
    let (page, crash) = std::thread::scope(|scope| {
        let q = scope.spawn(|| wait("query", "--query=wanted"));
        let c = scope.spawn(|| wait("crashes", "--package=com.target"));
        rows.push(row(2, "noise", None));
        publish(&rows);
        std::thread::sleep(Duration::from_millis(180));
        rows.push(row(4, "wanted", None));
        publish(&rows);
        let mut anr = row(7, "ANR in com.target\nPID: 42\nReason: slow", None);
        anr["tag"] = "ActivityManager".into();
        rows.push(anr);
        publish(&rows);
        (q.join().unwrap(), c.join().unwrap())
    });
    assert_eq!(seqs(&page), [4]);
    assert_eq!(page["wait"]["stop_reason"], "matched");
    assert_eq!(crash["incidents"], 1);
    assert_eq!(crash["groups"][0]["pids"][0], 42);
    let run = |t: &str| {
        s.ok(&[
            "query",
            "--session-dir",
            s.dir(),
            "--cursor",
            t,
            "--wait-ms=50",
            "--query=missing",
        ])
    };
    let idle = run(mark);
    assert_eq!(idle["wait"]["stop_reason"], "deadline");
    assert_eq!(
        s.fail(&[
            "query",
            "--session-dir",
            s.dir(),
            "--cursor",
            cursor(&idle),
            "--query=noise"
        ]),
        "cursor_mismatch"
    );
    s.publish(&rows, true);
    let started = Instant::now();
    let ended = run(cursor(&idle));
    assert_eq!(ended["wait"]["stop_reason"], "source_ended");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn crash_wait_uses_corrected_process_ownership() {
    let s = Sandbox::new();
    let mut fatal = row(1, "FATAL EXCEPTION: main", None);
    fatal["tag"] = "AndroidRuntime".into();
    fatal["level"] = "E".into();
    fatal["process"] = serde_json::json!({"name": "com.old"});
    let mut detail = row(2, "Process: com.actual, PID: 42", None);
    detail["tag"] = "AndroidRuntime".into();
    detail["level"] = "E".into();
    s.publish(&[fatal, detail], true);
    let wait = |package: &str| {
        s.ok(&[
            "crashes",
            "--session-dir",
            s.dir(),
            "--mode=tail",
            "--wait-ms=100",
            "--package",
            package,
        ])
    };
    let actual = wait("com.actual");
    assert_eq!(actual["incidents"], 1);
    assert_eq!(actual["wait"]["stop_reason"], "matched");
    let old = wait("com.old");
    assert_eq!(old["incidents"], 0);
    assert_eq!(old["groups"], serde_json::json!([]));
    assert_eq!(old["wait"]["stop_reason"], "source_ended");
}

#[test]
fn crash_signatures_keep_root_cause_and_native_symbol_and_fold_anr_ids() {
    let s = Sandbox::new();
    let mut rows = Vec::new();
    for i in [12, 34] {
        for (pid, tag, msg) in [
            (
                i,
                "AndroidRuntime",
                format!(
                    "FATAL EXCEPTION: main\nProcess: pkg, PID: {i}\nWrapper: {i}\nat ignored()\nCaused by: NPE: {i}\n at Real.call(F.java:1)"
                ),
            ),
            (
                i,
                "libc",
                format!("Fatal signal 6 (SIGABRT) in tid 1 (worker), pid {i} (pkg)"),
            ),
            (
                901,
                "DEBUG",
                format!(
                    "*** *** ***\npid: {i}, tid: 1, name: worker  >>> pkg <<<\nAbort message: 'abort'\n#00 pc 001 /lib/libc.so (raise+1)\n#01 pc 002 /data/libapp.so (Foo::copy(int, char*)+{i}) (BuildId: dead)"
                ),
            ),
            (
                55,
                "ActivityManager",
                format!("ANR in pkg\nPID: {i}\nReason: waiting {i}ms for focus"),
            ),
        ] {
            let mut r = row(rows.len() as u64 + 1, &msg, None);
            r["pid"] = pid.into();
            r["tag"] = tag.into();
            rows.push(r);
        }
    }
    let file = s.file(&rows);
    let options = [
        "crashes",
        "--file",
        &file,
        "--all",
        "--max-scan-records=1",
        "--package=pkg",
    ];
    let page = s.ok(&options);
    assert_eq!(page["incidents"], 6);
    let groups = page["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 3);
    for g in groups {
        assert_eq!(g["occurrences"], 2);
        assert_eq!(g["pids"], serde_json::json!([12, 34]));
        let n = g["first_seq"].as_u64().unwrap();
        let detail = s.ok(&["get", "--file", &file, "--seq", &n.to_string()]);
        let entry: Value =
            serde_json::from_str(detail["record_json_chunk"].as_str().unwrap()).unwrap();
        assert_eq!(entry, rows[n as usize - 1]);
    }
    assert_eq!(groups[0]["signature"], "NPE @ Real.call(F.java:1)");
    assert_eq!(
        groups[1]["signature"],
        "SIGABRT @ libapp.so (Foo::copy(int, char*))"
    );
    assert_eq!(groups[2]["signature"], "ANR in pkg: waiting #ms for focus");
    assert_eq!(
        s.ok(&[&options[..], &["--index"]].concat())["groups"],
        page["groups"]
    );
    let small = s.ok(&[&options[..], &["--limit=1"]].concat());
    assert_eq!(small["groups_truncated"], true);
    assert_eq!(small["incidents"], 6);
}
#[test]
fn skill_output_is_the_repository_guide() {
    let s = Sandbox::new();
    let out = s.run(&["skill"]);
    out.success();
    assert_eq!(
        out.stdout,
        include_str!("../skills/ciallogcat-cli/SKILL.md")
    );
}
