//! Exercise real command processes with isolated output and a strict fake ADB.
#[path = "support/native_fixture.rs"]
mod fixture;
use fixture::*;

#[test]
fn help_version_and_argument_errors_never_need_adb() {
    let s = Sandbox::new();
    for cmd in [
        "devices", "diagnose", "capture", "start", "stop", "status", "query", "crashes", "get",
        "context", "index", "skill",
    ] {
        let o = s.run(&[cmd, "--help"]);
        o.success();
        assert!(o.stdout.contains(cmd));
        if matches!(cmd, "query" | "crashes" | "context") {
            for flag in [
                "--max-scan-records",
                "--max-scan-bytes",
                "--max-response-bytes",
            ] {
                assert!(o.stdout.contains(flag));
            }
        }
    }
    assert_eq!(s.ok(&["--version"])["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(s.fail(&["unknown"]), "invalid_arguments");
    for name in ["start", "capture"] {
        let mut cmd = s.command();
        cmd.current_dir(s.dir())
            .args([name, "--serial=TEST", "--typo=1"]);
        for key in [
            "ADB",
            "ANDROID_SDK_ROOT",
            "ANDROID_HOME",
            "HOME",
            "LOCALAPPDATA",
            "PATH",
        ] {
            cmd.env_remove(key);
        }
        let output = s.exec(&mut cmd);
        assert_eq!(output.code, 2, "{}", output.stderr);
    }
    for args in [
        &["--max-bytes=8191"][..],
        &["--duration-secs=0"],
        &["--tail=0"],
        &["--tail=2147483648"],
        &["--tail=2", "--since=12.34"],
        &["--since=12"],
        &["--since=10-23 12:00:00.123;cmd"],
        &["--buffers=bad"],
        &["--buffers=main,,system"],
        &["--max-entries=0"],
        &["--max-entries=10000001"],
        &["--serial=other"],
    ] {
        let file = s.path("forbidden");
        let cmd = [
            &[
                "capture",
                "--serial=TEST-USB",
                "--output",
                file.to_str().unwrap(),
            ][..],
            args,
        ]
        .concat();
        assert_eq!(s.fail(&cmd), "invalid_arguments", "{args:?}");
        assert!(!file.exists());
    }
    assert!(!s.path("trace").exists());
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use ciallogcat::document::{Document, load};
    use serde_json::{Value, json};
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        process::{Command, Stdio},
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };
    const BASE: &[&str] = &["capture", "--serial=TEST-USB"];
    const DIAG: &[&str] = &["diagnose", "--serial=TEST-USB"];
    fn fixture() -> Sandbox {
        let s = Sandbox::new();
        // A sibling process can inherit an open writer until exec, causing
        // ETXTBSY if we create a fresh executable in every sandbox.
        std::os::unix::fs::symlink(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/fake_adb.py"
            ),
            s.path("fake adb"),
        )
        .unwrap();
        s
    }
    fn trace(s: &Sandbox) -> Vec<Value> {
        fs::read_to_string(s.path("trace"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    fn assert_reaped(s: &Sandbox) {
        for invocation in trace(s) {
            let pid = invocation["pid"].as_u64().unwrap();
            assert!(
                !std::path::Path::new(&format!("/proc/{pid}")).exists(),
                "lingering child {invocation}"
            );
        }
    }
    fn run(s: &Sandbox, scenario: &str, args: &[&str]) -> Output {
        let out = s.exec(
            s.command()
                .env("CIALLOGCAT_FAKE_SCENARIO", scenario)
                .args(args),
        );
        assert_reaped(s);
        out
    }
    fn doc(out: &Output) -> Document {
        let summary = out.summary();
        assert_eq!(summary["bytes"], out.stdout.len());
        assert_eq!(summary["visible_end"]["offset"], out.stdout.len());
        assert_eq!(summary["shutdown"]["footer_write"], "confirmed");
        let d = load(out.stdout.as_bytes(), 64 << 20, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            d.entries.len(),
            summary["entries"].as_u64().unwrap() as usize
        );
        assert_eq!(d.end.capture.completeness, summary["capture_completeness"]);
        d
    }
    #[test]
    fn devices_errors_empty_results_and_hostile_serial_are_distinct() {
        let s = fixture();
        assert_eq!(
            run(&s, "no_devices", &["devices"]).page()["devices"],
            json!([])
        );
        let devices = run(&s, "device_states", &["devices"]).page();
        assert_eq!(devices["devices"][1]["state"], "unauthorized");
        assert_eq!(run(&s, "query_error", &["devices"]).code, 4);
        let path = s.path("owned");
        let serial = format!("TEST-USB;touch {}", path.display());
        let result = run(&s, "normal", &["capture", "--dump", "--serial", &serial]);
        assert_eq!(result.code, 4);
        assert!(!path.exists());
        assert_eq!(trace(&s).last().unwrap()["args"][1], serial);
        let missing = s.run(&[
            "capture",
            "--serial=TEST-USB",
            "--adb",
            s.path("missing").to_str().unwrap(),
        ]);
        assert_eq!(missing.error()["error"]["code"], "adb_error");
        assert_eq!(missing.summary()["state"], "failed");
    }
    #[test]
    fn dump_and_follow_use_the_exact_history_arguments_and_host_limits() {
        for (args, expected) in [
            (&["--dump"][..], vec!["history-1", "history-2", "history-3"]),
            (&["--dump", "--tail=1"], vec!["history-3"]),
            (
                &["--dump", "--since=10-23 12:00:02.000"],
                vec!["history-2", "history-3"],
            ),
            (&["--dump", "--since=10-23 12:00:09.000"], vec![]),
            (
                &["--tail=1", "--max-entries=2"],
                vec!["history-3", "live-after-history"],
            ),
        ] {
            let s = fixture();
            let out = run(
                &s,
                "history",
                &[BASE, &["--buffers=radio,events"], args].concat(),
            );
            out.success();
            let d = doc(&out);
            assert_eq!(
                d.entries.iter().map(|e| &*e.message).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(d.end.capture.attempts, 1);
            let scope = &d.header.source.capture_scope;
            assert_eq!(scope.is_dump(), args.contains(&"--dump"));
            assert_eq!(d.header.source.host_budgets.unwrap()["max_bytes"], 1 << 30);
            let log = trace(&s)
                .into_iter()
                .find(|r| r["args"][2] == "logcat")
                .unwrap();
            let mut adb: Vec<String> = ["-s", "TEST-USB", "logcat", "-v", "threadtime"]
                .map(String::from)
                .into();
            adb.extend(scope.logcat_args());
            adb.extend(["-b", "events", "-b", "radio"].map(String::from));
            assert_eq!(log["args"], json!(adb));
            if scope.is_dump() {
                assert_eq!(out.summary()["last_diagnostic"], "snapshot drained");
                assert_eq!(out.summary()["reason"], "snapshot_complete");
                assert!(d.end.capture.known_gaps.is_empty());
                assert_eq!(trace(&s).len(), 1);
            } else {
                assert_eq!(out.summary()["reason"], "max_entries");
            }
        }
    }
    #[test]
    fn failed_dump_retains_diagnostics_without_reconnecting() {
        for scenario in ["stderr_exit", "stderr_tail", "eof_open"] {
            let s = fixture();
            let out = run(
                &s,
                scenario,
                &[BASE, &["--dump", "--duration-secs=2"]].concat(),
            );
            assert_eq!(out.code, 4);
            let d = doc(&out);
            assert_eq!(d.end.capture.attempts, 1);
            assert_eq!(d.end.capture.completeness, "partial");
            assert_eq!(out.summary()["stream_interruptions"], 1);
            if scenario == "stderr_tail" {
                assert_eq!(out.summary()["last_diagnostic"], "tail-127");
                assert_eq!(out.summary()["diagnostic_lines"], 128);
            }
        }
    }
    #[test]
    fn reconnect_preserves_identity_and_sequence_while_starting_a_new_segment() {
        let s = fixture();
        let out = run(
            &s,
            "normal",
            &[BASE, &["--max-entries=3", "--duration-secs=5"]].concat(),
        );
        out.success();
        let entries = doc(&out).entries;
        let ids: Vec<_> = entries.iter().map(|e| e.provenance.unwrap()).collect();
        assert_eq!(
            ids.iter()
                .map(|p| (p.seq, p.segment, p.attempt))
                .collect::<Vec<_>>(),
            [(1, 1, 1), (2, 1, 1), (3, 2, 2)]
        );
        assert!(ids.iter().all(|p| p.session_id == ids[0].session_id));
        assert_eq!(out.summary()["stream_interruptions"], 1);
        assert_eq!(out.summary()["capture_completeness"], "partial");
    }
    #[test]
    fn byte_limits_no_clobber_and_loss_flags_survive_output_roundtrip() {
        let s = fixture();
        let out = run(
            &s,
            "stream_edges",
            &[BASE, &["--dump", "--max-bytes=8192"]].concat(),
        );
        out.success();
        assert!(out.stdout.len() <= 8192);
        assert_eq!(out.summary()["reason"], "max_bytes");
        let d = doc(&out);
        assert_eq!(d.entries.len(), 3);
        assert!(
            d.entries
                .iter()
                .last()
                .unwrap()
                .text_loss
                .unwrap()
                .invalid_utf8_replaced
        );
        let file = s.path("new archive");
        let args = [BASE, &["--output", file.to_str().unwrap(), "--dump"]].concat();
        let out = run(&s, "stream_edges", &args);
        out.success();
        assert!(out.stdout.is_empty());
        let before = fs::read(&file).unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let d = load(before.as_slice(), 16 << 20, &AtomicBool::new(false)).unwrap();
        assert!(
            d.entries
                .iter()
                .nth(3)
                .unwrap()
                .text_loss
                .unwrap()
                .truncated
        );
        assert_eq!(&*d.entries.iter().last().unwrap().message, "final partial");
        assert_eq!(run(&s, "normal", &args).code, 5);
        assert_eq!(fs::read(&file).unwrap(), before);
    }
    #[test]
    fn duration_cancels_a_hung_process_sample_and_reaps_its_child() {
        let s = fixture();
        let then = Instant::now();
        let out = run(
            &s,
            "query_hang",
            &[BASE, &["--max-entries=2", "--duration-secs=3"]].concat(),
        );
        out.success();
        assert_eq!(out.summary()["reason"], "max_entries");
        assert!(then.elapsed() < Duration::from_secs(3));
        let out = run(
            &s,
            "once_then_idle",
            &[BASE, &["--duration-secs=1"]].concat(),
        );
        out.success();
        assert_eq!(out.summary()["reason"], "duration_limit");
        assert_eq!(doc(&out).entries.len(), 1);
    }
    #[test]
    fn output_error_or_slow_consumer_is_bounded_even_with_no_more_adb_events() {
        for scenario in ["once_then_idle", "burst"] {
            let s = fixture();
            let err = s.path("stderr");
            let mut cmd = s.command();
            cmd.args(BASE)
                .env("CIALLOGCAT_FAKE_SCENARIO", scenario)
                .arg("--duration-secs=1")
                .stderr(fs::File::create(&err).unwrap());
            if scenario == "burst" {
                cmd.stdout(Stdio::piped());
            } else {
                cmd.stdout(
                    fs::OpenOptions::new()
                        .write(true)
                        .open("/dev/full")
                        .unwrap(),
                );
            }
            let mut child = cmd.spawn().unwrap();
            let until = Instant::now() + Duration::from_secs(9);
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if Instant::now() >= until {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("writer deadlock");
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(status.code(), Some(5));
            let stderr = fs::read_to_string(err).unwrap();
            let status: Value = serde_json::from_str(stderr.lines().next().unwrap()).unwrap();
            assert_eq!(status["shutdown"]["footer_write"], "unconfirmed");
            assert_eq!(status["state"], "failed");
            assert_reaped(&s);
        }
    }
    #[test]
    fn sigint_drains_ordered_logcat_rows_and_cancels_both_diagnostic_streams() {
        for (scenario, args, event) in [
            ("continuous", BASE, "logcat"),
            ("diagnostic_silent", DIAG, "diagnostic_idle"),
            ("diagnostic_stderr_forever", DIAG, "diagnostic_flood"),
        ] {
            let s = fixture();
            let stdout = s.path("out");
            let stderr = s.path("err");
            let mut child = s
                .command()
                .args(args)
                .env("CIALLOGCAT_FAKE_SCENARIO", scenario)
                .stdout(fs::File::create(&stdout).unwrap())
                .stderr(fs::File::create(&stderr).unwrap())
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !fs::read_to_string(s.path("trace"))
                .unwrap_or_default()
                .contains(event)
            {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(Duration::from_millis(120));
            assert!(
                Command::new("kill")
                    .args(["-INT", &child.id().to_string()])
                    .status()
                    .unwrap()
                    .success()
            );
            while child.try_wait().unwrap().is_none() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            let o = Output {
                stdout: fs::read_to_string(stdout).unwrap(),
                stderr: fs::read_to_string(stderr).unwrap(),
                code: child.wait().unwrap().code().unwrap(),
            };
            assert_eq!(o.code, 130);
            if args == BASE {
                let d = doc(&o);
                assert!(!d.entries.is_empty());
                for (n, e) in d.entries.iter().enumerate() {
                    assert_eq!(&*e.message, format!("continuous-{n:06}"));
                }
                assert_eq!(o.summary()["reason"], "interrupted");
                assert_eq!(o.summary()["discarded_entries"], 0);
            } else {
                let report: Value = serde_json::from_str(&o.stdout).unwrap();
                assert_eq!(report["cancelled"], true);
                assert_eq!(report["complete"], false);
            }
            assert_reaped(&s);
        }
    }
    #[test]
    fn diagnostics_classification_preserves_exit_streams_and_ignores_quoted_examples() {
        for (scenario, max_bytes, expected) in [
            ("normal", 16384, ["success"; 7]),
            (
                "diagnostic_partial",
                16384,
                [
                    "success",
                    "success",
                    "permission_denied",
                    "unsupported",
                    "success",
                    "unknown",
                    "success",
                ],
            ),
            (
                "diagnostic_error_statements",
                16384,
                [
                    "unknown",
                    "unsupported",
                    "permission_denied",
                    "unsupported",
                    "unknown",
                    "unknown",
                    "unknown",
                ],
            ),
            (
                "diagnostic_truncated_statements",
                24,
                [
                    "unknown",
                    "unknown",
                    "permission_denied",
                    "unsupported",
                    "permission_denied",
                    "unsupported",
                    "unknown",
                ],
            ),
            ("diagnostic_missing_device", 16384, ["unknown"; 7]),
        ] {
            let s = fixture();
            let serial = if scenario == "diagnostic_missing_device" {
                "--serial=bad' not found: Permission denied"
            } else {
                "--serial=TEST-USB"
            };
            let report = run(
                &s,
                scenario,
                &[
                    "diagnose",
                    serial,
                    "--buffers=events,radio",
                    "--max-output-bytes",
                    &max_bytes.to_string(),
                ],
            )
            .page();
            let probes = report["observations"].as_array().unwrap();
            assert_eq!(probes.len(), 8);
            assert_eq!(
                probes[1..]
                    .iter()
                    .map(|p| p["status"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                expected,
                "{scenario}"
            );
            assert_eq!(report["complete"], scenario == "normal");
            assert_eq!(
                probes[2]["arguments"][5],
                "exec logcat -b events -b radio -g"
            );
            assert_eq!(trace(&s).len(), 8);
            if scenario == "diagnostic_partial" {
                assert_eq!(probes[3]["exit"]["code"], 13);
                assert!(
                    probes[3]["stderr"]["text"]
                        .as_str()
                        .unwrap()
                        .contains("Permission denied")
                );
                assert!(
                    probes[3]["stdout"]["text"]
                        .as_str()
                        .unwrap()
                        .contains("header")
                );
            }
        }
    }
    #[test]
    fn diagnostics_apply_separate_stream_caps_and_probe_and_overall_deadlines() {
        let s = fixture();
        let o = run(
            &s,
            "diagnostic_large",
            &[DIAG, &["--max-output-bytes=4096"]].concat(),
        );
        let report = o.page();
        assert!(o.stdout.len() <= report["max_json_bytes"].as_u64().unwrap() as usize);
        for key in ["stdout", "stderr"] {
            let stream = &report["observations"][1][key];
            assert_eq!(stream["retained_bytes"], 4096);
            assert_eq!(stream["truncated"], true);
            assert_eq!(stream["lossy_utf8"], key == "stderr");
        }
        assert_eq!(report["complete"], false);
        let report = run(
            &s,
            "diagnostic_silent",
            &[DIAG, &["--probe-timeout-ms=300"]].concat(),
        )
        .page();
        assert_eq!(report["observations"][1]["status"], "timed_out");
        assert_eq!(report["observations"][7]["status"], "success");
        let report = run(
            &s,
            "diagnostic_slow",
            &[DIAG, &["--timeout-ms=300"]].concat(),
        )
        .page();
        assert_eq!(report["deadline_exceeded"], true);
        assert_eq!(report["observations"][7]["attempted"], false);
        assert!(report["elapsed_ms"].as_u64().unwrap() < 1000);
    }
}
