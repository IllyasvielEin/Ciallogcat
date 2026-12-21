//! Public CLI contracts only. The CLI itself creates every artifact from threadtime input.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const FILE: &str = "capture.jsonl";
const SERIAL: &str = "TEST-USB";

// Use the repository fixture for discovery, ps and diagnostics. For logcat, a
// finite dump reads our threadtime input. Live data waits for the test action,
// so it cannot race the initial mark even on a slow runner.
const ADB: &str = r#"#!/usr/bin/env python3
from pathlib import Path
import os, runpy, sys, time

root = Path(__file__).parent
if sys.argv[1:4] == ['-s', 'TEST-USB', 'logcat']:
    if '-d' in sys.argv:
        sys.stdout.buffer.write((root / 'threadtime').read_bytes())
    else:
        (root / 'adb.pid').write_text(str(os.getpid()))
        deadline = time.monotonic() + 35
        while not (root / 'release').exists() and time.monotonic() < deadline:
            time.sleep(.01)
        print('10-23 12:00:00.001 4343 4344 I Shop: opening cart', flush=True)
        print('10-23 12:00:00.002 4343 4344 E OkHttp: checkout timeout', flush=True)
        if os.name == 'nt':
            # The CLI stops the .cmd launcher. Release its pipes when it exits.
            import _winapi
            parent = _winapi.OpenProcess(0x00100000, False, os.getppid())
            _winapi.WaitForSingleObject(parent, 35000)
        else:
            time.sleep(max(0, deadline - time.monotonic()))
else:
    runpy.run_path(str(root / 'fake_adb.py'), run_name='__main__')
"#;

struct Sandbox {
    root: PathBuf,
    adb: PathBuf,
    home: PathBuf,
    session: Option<String>,
}

impl Sandbox {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("ciallogcat-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("fake_adb.py"),
            include_bytes!("fixtures/fake_adb.py"),
        )
        .unwrap();
        let adb = root.join("adb.py");
        fs::write(&adb, ADB).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&adb, fs::Permissions::from_mode(0o700)).unwrap();
        }
        #[cfg(windows)]
        let adb = {
            let cmd = root.join("adb.cmd");
            fs::write(&cmd, "@python \"%~dp0adb.py\" %*\r\n").unwrap();
            cmd
        };
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        Self {
            root,
            adb,
            home,
            session: None,
        }
    }

    fn adb(&self) -> &str {
        self.adb.to_str().unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        // File-backed streams keep detached workers from holding an output pipe open.
        let stdout = self.root.join("stdout");
        let stderr = self.root.join("stderr");
        let mut child = Command::new(env!("CARGO_BIN_EXE_ciallogcat-cli"))
            .args(args)
            .current_dir(&self.root)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.home)
            .env("APPDATA", &self.home)
            .env("LOCALAPPDATA", &self.home)
            .env("TMPDIR", &self.root)
            .env("TEMP", &self.root)
            .env("TMP", &self.root)
            .env_remove("CIALLOGCAT_CONFIG_DIR")
            .env_remove("CIALLOGCAT_FAKE_TRACE")
            .env("CIALLOGCAT_FAKE_SCENARIO", "normal")
            .env("CIALLOGCAT_ADB", &self.adb)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("CLI timeout: {args:?}");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        Output {
            status,
            stdout: fs::read(stdout).unwrap(),
            stderr: fs::read(stderr).unwrap(),
        }
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?}: {} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    #[track_caller]
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }

    fn capture_to(&self, logs: &str, path: &str) {
        fs::write(self.root.join("threadtime"), logs).unwrap();
        self.ok(&[
            "capture",
            "--serial",
            SERIAL,
            "--adb",
            self.adb(),
            "--dump",
            "--output",
            path,
        ]);
        assert!(self.root.join(path).is_file());
    }

    fn capture(&self, logs: &str) {
        self.capture_to(logs, FILE);
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Some(dir) = self.session.take() {
            self.run(&["stop", "--session-dir", &dir]);
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn logs(n: usize) -> String {
    (1..=n)
        .map(|i| {
            format!("10-23 12:00:00.{i:03}  4343  4344 I OkHttp: GET /api/cart/{i} -> 200 OK\n")
        })
        .collect()
}

fn records(page: &Value) -> &[Value] {
    page["records"].as_array().expect("records array")
}

fn seqs(page: &Value) -> Vec<u64> {
    records(page)
        .iter()
        .map(|r| r["seq"].as_u64().unwrap())
        .collect()
}

#[track_caller]
fn nonempty(value: &Value) -> &str {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .expect("nonempty string")
}

fn no_keys(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        assert_ne!(
            entry.file_name(),
            "query.key",
            "unexpected key under {dir:?}"
        );
        if entry.file_type().unwrap().is_dir() {
            no_keys(&entry.path());
        }
    }
}

fn without_config(command: &str, extra: &[&str]) {
    let mut s = Sandbox::new();
    // A missing path beneath a regular file cannot be created, even by root.
    fs::write(s.root.join("blocked"), "").unwrap();
    s.home = s.root.join("blocked/home");
    s.capture(&logs(3));
    let mut args = vec![command, "--file", FILE];
    args.extend(extra);
    let result = s.json(&args);
    assert!(result.is_object());
    no_keys(&s.root);
}

#[test]
fn query_without_writable_config() {
    without_config("query", &[]);
}

#[test]
fn crashes_without_writable_config() {
    without_config("crashes", &[]);
}

#[test]
fn get_without_writable_config() {
    without_config("get", &["--seq", "2"]);
}

#[test]
fn context_without_writable_config() {
    without_config("context", &["--seq", "2"]);
}

#[test]
fn writable_config_stays_keyless() {
    let s = Sandbox::new();
    s.capture(&logs(2));
    for command in ["query", "crashes"] {
        s.json(&[command, "--file", FILE]);
    }
    for command in ["get", "context"] {
        s.json(&[command, "--file", FILE, "--seq", "1"]);
    }
    no_keys(&s.root);
}

#[test]
fn short_cursors_resume_in_order_until_complete() {
    let s = Sandbox::new();
    s.capture(&logs(13));
    let mut page = s.json(&["query", "--file", FILE, "--limit", "5"]);
    let mut seen = Vec::new();
    let mut cursors = Vec::new();
    for _ in 0..=13 {
        let rows = seqs(&page);
        assert!(rows.len() <= 5);
        seen.extend(rows);
        if page["complete"] == true {
            assert_eq!(page["has_more"], false);
            break;
        }
        assert_eq!(page["has_more"], true);
        let cursor = nonempty(&page["next_cursor"]);
        cursors.push(cursor.to_owned());
        page = s.json(&["query", "--file", FILE, "--limit", "5", "--cursor", cursor]);
    }
    assert_eq!(page["complete"], true);
    assert_eq!(seen, (1..=13).collect::<Vec<_>>());
    for cursor in cursors {
        assert!(
            !cursor.starts_with("c5.") && cursor.len() <= 160,
            "legacy or oversized cursor: {} bytes",
            cursor.len()
        );
    }
}

#[test]
fn query_uses_integer_sequences_without_reference_tokens() {
    let s = Sandbox::new();
    s.capture(&logs(5));
    let raw = s.ok(&["query", "--file", FILE]);
    let page = serde_json::from_str(&raw).unwrap();
    assert_eq!(seqs(&page), [1, 2, 3, 4, 5]);
    for row in records(&page) {
        assert!(row.get("ref").is_none() && row.get("record_ref").is_none());
    }
    assert!(!raw.contains("r3."));
}

#[test]
fn default_query_envelope() {
    let s = Sandbox::new();
    s.capture(&logs(120));
    let page = s.json(&["query", "--file", FILE, "--limit", "100"]);
    assert_eq!(seqs(&page), (1..=100).collect::<Vec<_>>());
    assert_eq!(page["complete"], false);
    assert_eq!(page["has_more"], true);
    assert!(page["artifact_id"].is_string(), "missing artifact_id");
    nonempty(&page["artifact_id"]);
    assert!(page["warnings"].is_array());
    assert!(!page["evidence"].is_null());
}

#[test]
fn hundred_default_records_fit_in_18000_bytes() {
    let s = Sandbox::new();
    s.capture(&logs(120));
    let raw = s.ok(&["query", "--file", FILE, "--limit", "100"]);
    assert_eq!(records(&serde_json::from_str(&raw).unwrap()).len(), 100);
    assert!(raw.len() <= 18_000, "100 records used {} bytes", raw.len());
}

#[test]
fn fields_project_exactly_the_requested_columns() {
    let s = Sandbox::new();
    s.capture(&logs(120));
    let page = s.json(&[
        "query",
        "--file",
        FILE,
        "--limit",
        "10",
        "--fields",
        "seq,level,tag,message",
    ]);
    let expected: Vec<_> = (1..=10).map(|i| json!({
        "seq": i, "level":"I", "tag":"OkHttp", "message":format!("GET /api/cart/{i} -> 200 OK")
    })).collect();
    assert_eq!(records(&page), expected);
}

#[test]
fn equals_arguments_preserve_a_literal_leading_double_dash() {
    let s = Sandbox::new();
    s.capture("10-23 12:00:00.001 4343 4344 I Shop: use timeout\n10-23 12:00:00.002 4343 4344 E Shop: use --timeout\n");
    let page = s.json(&[
        "query",
        &format!("--file={FILE}"),
        "--limit=5",
        "--query=--timeout",
    ]);
    assert_eq!(seqs(&page), [2]);
    assert_eq!(records(&page)[0]["message"], "use --timeout");
}

#[test]
fn proto_transport_is_an_argument_error() {
    let s = Sandbox::new();
    let out = s.run(&[
        "capture",
        "--serial",
        SERIAL,
        "--adb",
        s.adb(),
        "--transport",
        "proto",
        "--dump",
    ]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let error: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(error["error"]["code"], "invalid_arguments");
}

fn has_hint(value: &Value) -> bool {
    value["hint"].as_str().is_some_and(|s| !s.trim().is_empty())
        || value["next_actions"].as_array().is_some_and(|actions| {
            actions.iter().any(|a| {
                a.as_str().is_some_and(|s| !s.trim().is_empty())
                    || a.as_object().is_some_and(|o| !o.is_empty())
            })
        })
}

fn actionable_error(out: Output, expected: Option<&str>) {
    assert!(!out.status.success());
    let response: Value = serde_json::from_slice(&out.stderr).unwrap();
    let error = &response["error"];
    let code = nonempty(&error["code"]);
    if let Some(expected) = expected {
        assert_eq!(code, expected);
    }
    assert!(
        has_hint(error) || has_hint(&response),
        "missing recovery advice: {response}"
    );
}

fn private(path: &Path, mode: u32) {
    let metadata = fs::metadata(path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    if mode == 0o700 {
        assert!(metadata.is_dir());
    } else {
        assert!(metadata.is_file() && metadata.len() > 0);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(metadata.permissions().mode() & 0o777, mode, "{path:?}");
    }
}

#[test]
fn start_refuses_an_existing_directory_with_recovery_advice() {
    let mut s = Sandbox::new();
    let dir = s.root.join("taken");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("keep"), "untouched").unwrap();
    let path = dir.to_str().unwrap();
    let out = s.run(&[
        "start",
        "--serial",
        SERIAL,
        "--adb",
        s.adb(),
        "--session-dir",
        path,
        "--duration-secs",
        "30",
    ]);
    if out.status.success() {
        s.session = Some(path.to_owned());
    }
    assert_eq!(fs::read_to_string(dir.join("keep")).unwrap(), "untouched");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    actionable_error(out, None);
}

#[test]
fn scanned_cursor_rejects_changed_filter_with_recovery_advice() {
    let s = Sandbox::new();
    s.capture(&logs(5));
    let page = s.json(&["query", "--file", FILE, "--limit", "2", "--tag", "OkHttp"]);
    assert_eq!(seqs(&page), [1, 2]);
    let out = s.run(&[
        "query",
        "--file",
        FILE,
        "--cursor",
        nonempty(&page["next_cursor"]),
        "--tag",
        "Shop",
    ]);
    actionable_error(out, Some("cursor_mismatch"));
}

#[test]
fn start_creates_private_session_and_reusable_mark_for_new_records() {
    let mut s = Sandbox::new();
    let start = s.json(&[
        "start",
        "--serial",
        SERIAL,
        "--adb",
        s.adb(),
        "--duration-secs",
        "30",
    ]);
    let dir = nonempty(&start["session_dir"]);
    s.session = Some(dir.to_owned());
    assert!(Path::new(dir).is_absolute());
    private(Path::new(dir), 0o700);
    let mark = nonempty(&start["mark"]);
    fs::write(s.root.join("release"), "").unwrap();
    let page = s.json(&[
        "query",
        "--session-dir",
        dir,
        "--cursor",
        mark,
        "--min-level",
        "E",
        "--wait-ms",
        "5000",
    ]);
    assert_eq!(records(&page).len(), 1);
    assert_eq!(records(&page)[0]["message"], "checkout timeout");
    let other = s.json(&[
        "query",
        "--session-dir",
        dir,
        "--cursor",
        mark,
        "--tag",
        "Shop",
    ]);
    assert_eq!(records(&other).len(), 1);
    assert_eq!(records(&other)[0]["message"], "opening cart");
    private(&Path::new(dir).join("capture.idx"), 0o600);
    let mismatch = s.run(&[
        "query",
        "--session-dir",
        dir,
        "--cursor",
        nonempty(&page["next_cursor"]),
        "--tag",
        "Shop",
    ]);
    actionable_error(mismatch, Some("cursor_mismatch"));
    stop(&mut s, dir);
}

fn stop(s: &mut Sandbox, dir: &str) {
    let stopped = s.json(&["stop", "--session-dir", dir]);
    assert_eq!(stopped["state"], "completed");
    assert_eq!(stopped["reason"], "stopped");
    s.session = None;
    #[cfg(target_os = "linux")]
    {
        let adb: u64 = fs::read_to_string(s.root.join("adb.pid"))
            .unwrap()
            .parse()
            .unwrap();
        let worker = stopped["worker_pid"].as_u64().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        for pid in [adb, worker] {
            let proc = PathBuf::from(format!("/proc/{pid}"));
            while proc.exists() {
                assert!(Instant::now() < deadline, "process {pid} not reaped");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[test]
fn explicit_session_indexes_published_records_before_any_query() {
    let mut s = Sandbox::new();
    let dir = s.root.join("explicit");
    let path = dir.to_str().unwrap();
    s.json(&[
        "start",
        "--serial",
        SERIAL,
        "--adb",
        s.adb(),
        "--session-dir",
        path,
        "--duration-secs",
        "30",
    ]);
    s.session = Some(path.to_owned());
    fs::write(s.root.join("release"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = s.json(&["status", "--session-dir", path]);
        if status["entries"].as_u64().unwrap() >= 2 {
            break;
        }
        assert!(Instant::now() < deadline, "records not published: {status}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let index = dir.join("capture.idx");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !index.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let published = index.is_file();
    if published {
        private(&index, 0o600);
    }
    stop(&mut s, path);
    assert!(published, "no capture.idx during live capture");
}

const JAVA: &str = "\
10-23 12:00:01.000 4343 4344 E AndroidRuntime: FATAL EXCEPTION: main
10-23 12:00:01.001 4343 4344 E AndroidRuntime: Process: com.shop, PID: 4343
10-23 12:00:01.002 4343 4344 E AndroidRuntime: java.lang.IllegalStateException: empty cart
10-23 12:00:01.003 4343 4344 E AndroidRuntime:     at com.shop.Cart.pay(Cart.java:42)
";

const NATIVE: &str = "\
10-23 12:00:03.001 4343 4344 F libc: Fatal signal 11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0 in tid 4344 (Pay), pid 4343 (com.shop)
10-23 12:00:03.002 5588 5588 F DEBUG: *** *** *** *** *** *** *** *** *** *** *** *** *** *** *** ***
10-23 12:00:03.003 5588 5588 F DEBUG: pid: 4343, tid: 4344, name: Pay  >>> com.shop <<<
10-23 12:00:03.004 5588 5588 F DEBUG: signal 11 (SIGSEGV), code 1 (SEGV_MAPERR)
10-23 12:00:03.005 5588 5588 F DEBUG:     #00 pc 000123ac  /data/app/com.shop/lib/arm64/libpay.so (Pay::charge+44)
";

fn incidents() -> String {
    format!(
        "\
10-23 12:00:00.001 1000 1001 I ActivityManager: Start proc 1000:system_server/1000 for service
10-23 12:00:00.002 1000 1001 I ActivityManager: Start proc 4343:com.shop/u0a12 for activity
10-23 12:00:00.003 1000 1001 I ActivityManager: Start proc 5588:crash_dump64/1000 for service
10-23 12:00:00.004 1000 1001 I ActivityManager: Start proc 8888:com.other/u0a13 for activity
{JAVA}10-23 12:00:02.001 1000 1001 E ActivityManager: ANR in com.shop (com.shop/.Cart)
10-23 12:00:02.002 1000 1001 E ActivityManager: PID: 4343
10-23 12:00:02.003 1000 1001 E ActivityManager: Reason: Input dispatching timed out
{NATIVE}10-23 12:00:04.001 8888 8889 E AndroidRuntime: FATAL EXCEPTION: main
10-23 12:00:04.002 8888 8889 E AndroidRuntime: Process: com.other, PID: 8888
10-23 12:00:04.003 8888 8889 E AndroidRuntime: java.lang.NullPointerException: other
10-23 12:00:04.004 8888 8889 E AndroidRuntime:     at com.other.Home.onCreate(Home.java:9)
"
    )
}

fn groups(page: &Value) -> &[Value] {
    page["groups"].as_array().expect("crash groups")
}

#[test]
fn crashes_all_preserves_java_stack_and_occurrences_across_pages() {
    let s = Sandbox::new();
    // First header is record 10, exception and frame are records 12 and 13.
    s.capture(&format!("{}{JAVA}{JAVA}", logs(9)));
    let full = s.json(&["crashes", "--file", FILE]);
    check_java_stack(&full);
    let paged = s.json(&[
        "crashes",
        "--file",
        FILE,
        "--all",
        "--max-scan-records",
        "10",
    ]);
    check_java_stack(&paged);
    assert_eq!(
        groups(&full)[0]["signature"],
        groups(&paged)[0]["signature"]
    );
}

fn check_java_stack(page: &Value) {
    assert_eq!(groups(page).len(), 1);
    let group = &groups(page)[0];
    assert_eq!(group["kind"], "java_crash");
    let signature = nonempty(&group["signature"]);
    assert!(!signature.contains("unknown exception"), "{signature}");
    assert!(
        signature.contains("java.lang.IllegalStateException")
            && signature.contains("com.shop.Cart.pay"),
        "{signature}"
    );
    assert_eq!(group["occurrences"], 2);
    assert_eq!(group["first_seq"], 10);
}

fn shop_crashes(extra: &[&str]) -> Value {
    let s = Sandbox::new();
    s.capture(&incidents());
    let full = s.json(&["crashes", "--file", FILE]);
    assert_eq!(
        groups(&full).len(),
        4,
        "fixture should include both apps, ANR and native crash"
    );
    let mut args = vec!["crashes", "--file", FILE, "--package", "com.shop"];
    args.extend(extra);
    s.json(&args)
}

fn group<'a>(page: &'a Value, kind: &str) -> &'a Value {
    groups(page)
        .iter()
        .find(|g| g["kind"] == kind)
        .unwrap_or_else(|| panic!("missing {kind}"))
}

fn check_native(page: &Value) {
    let native = group(page, "native_crash");
    let signature = nonempty(&native["signature"]);
    assert!(
        signature.contains("libpay.so") || signature.contains("Pay::charge"),
        "{signature}"
    );
}

#[test]
fn package_attributes_system_server_anr_to_its_subject() {
    let page = shop_crashes(&[]);
    assert_eq!(group(&page, "anr")["process"], "com.shop");
}

#[test]
fn package_keeps_the_tombstone_from_a_different_writer() {
    check_native(&shop_crashes(&[]));
}

#[test]
fn crashes_all_selects_only_the_three_shop_incidents() {
    let page = shop_crashes(&["--all"]);
    assert_eq!(groups(&page).len(), 3);
    assert!(!page["groups"].to_string().contains("com.other"));
    assert!(nonempty(&group(&page, "java_crash")["signature"]).contains("com.shop.Cart.pay"));
    assert_eq!(group(&page, "anr")["process"], "com.shop");
    check_native(&page);
}

#[test]
fn unresolved_process_warns_on_package_query() {
    let s = Sandbox::new();
    s.capture(&logs(3));
    let page = s.json(&["query", "--file", FILE, "--package", "com.shop"]);
    assert!(records(&page).is_empty());
    assert!(
        page["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "package_unresolved")
    );
}

const NEEDLE: &str = "SocketTimeoutException";

fn index_logs() -> String {
    // Widely separated hits with non-matching blocks in between. The "Noisy"
    // tag also contains the included tag, so exclusion changes the result.
    format!(
        "{}\
10-23 12:00:05.000 4343 4344 E OkHttp: SocketTimeoutException: Read timed out after 1250ms
10-23 12:00:05.001 8888 8889 W OkHttpNoisy: err: Read timed out after 250ms
10-23 12:00:05.002 4343 4344 I Shop: retry after timeout
{}10-23 12:00:07.000 4343 4344 E OkHttp: SocketTimeoutException: Read timed out after 800ms
10-23 12:00:07.001 8888 8889 W Shop: err: request timed out
",
        incidents(),
        "10-23 12:00:06.000 7777 7778 D Noisy: rendered frame in 16ms\n".repeat(2048)
    )
}

fn assert_no_index(s: &Sandbox) {
    for entry in fs::read_dir(&s.root).unwrap() {
        let path = entry.unwrap().path();
        assert!(
            !path.to_string_lossy().ends_with(".idx"),
            "unexpected {path:?}"
        );
    }
}

#[test]
fn offline_query_does_not_create_an_index() {
    let s = Sandbox::new();
    s.capture(&index_logs());
    let page = s.json(&["query", "--file", FILE, "--query", "timeout"]);
    assert_eq!(seqs(&page), [23]);
    assert_no_index(&s);
}

#[test]
fn offline_crashes_does_not_create_an_index() {
    let s = Sandbox::new();
    s.capture(&incidents());
    let page = s.json(&["crashes", "--file", FILE, "--all"]);
    assert_eq!(groups(&page).len(), 4);
    assert_no_index(&s);
}

fn build_index(s: &Sandbox) -> PathBuf {
    let result = s.json(&["index", "--file", FILE]);
    let path = s.root.join(nonempty(&result["index_path"]));
    let resolved = path.canonicalize().unwrap();
    assert!(resolved.starts_with(s.root.canonicalize().unwrap()));
    assert_ne!(resolved, s.root.join(FILE).canonicalize().unwrap());
    private(&path, 0o600);
    path
}

#[test]
fn index_reports_private_path_and_record_count() {
    let s = Sandbox::new();
    let input = index_logs();
    s.capture(&input);
    let result = s.json(&["index", "--file", FILE]);
    assert_eq!(result["records"], input.lines().count());
    private(&s.root.join(nonempty(&result["index_path"])), 0o600);
}

fn stream(s: &Sandbox, filters: &[&str], indexed: bool) -> Vec<Value> {
    let mut args = vec!["query", "--file", FILE, "--all", "--format", "jsonl"];
    args.extend(filters);
    if indexed {
        args.push("--index");
    }
    s.ok(&args)
        .lines()
        .map(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            json!({
                "seq":row["seq"].as_u64().unwrap(),
                "level":nonempty(&row["level"]),
                "tag":nonempty(&row["tag"]),
                "message":nonempty(&row["message"])
            })
        })
        .collect()
}

fn assert_index_equivalent(filters: &[&str], expected: &[u64]) {
    let s = Sandbox::new();
    s.capture(&index_logs());
    let plain = stream(&s, filters, false);
    let seqs: Vec<_> = plain.iter().map(|r| r["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, expected, "unindexed fixture: {filters:?}");
    assert_no_index(&s);
    build_index(&s);
    assert_eq!(stream(&s, filters, true), plain, "{filters:?}");
}

#[test]
fn indexed_sparse_literal() {
    assert_index_equivalent(&["--query", NEEDLE], &[21, 2072]);
}

#[test]
fn indexed_prefixed_regex() {
    assert_index_equivalent(
        &["--regex", "--query", "Read timed out after [0-9]+ms"],
        &[21, 22, 2072],
    );
}

#[test]
fn indexed_unanchored_regex_without_literal_prefix() {
    assert_index_equivalent(
        &["--regex", "--query", ".*timed out.*"],
        &[11, 21, 22, 2072, 2073],
    );
}

#[test]
fn indexed_literal_shorter_than_four_bytes() {
    assert_index_equivalent(&["--query", "err"], &[22, 2073]);
}

#[test]
fn indexed_min_level_includes_fatal() {
    assert_index_equivalent(
        &["--min-level", "E"],
        &[
            5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 2072,
        ],
    );
}

#[test]
fn indexed_tag_with_exclusion() {
    assert_index_equivalent(&["--tag", "OkHttp", "--tag-exclude", "Noisy"], &[21, 2072]);
}

#[test]
fn indexed_pid_and_package() {
    assert_index_equivalent(
        &["--pid", "4343", "--package", "com.shop"],
        &[5, 6, 7, 8, 12, 21, 23, 2072],
    );
}

#[test]
fn indexed_pid_alone() {
    assert_index_equivalent(&["--pid", "5588"], &[13, 14, 15, 16]);
}

#[test]
fn indexed_package_alone() {
    assert_index_equivalent(&["--package", "com.other"], &[17, 18, 19, 20, 22, 2073]);
}

#[test]
fn indexed_crash_groups_match_full_scan() {
    let s = Sandbox::new();
    s.capture(&index_logs());
    let plain = s.json(&["crashes", "--file", FILE, "--all"]);
    assert_eq!(groups(&plain).len(), 4);
    assert_no_index(&s);
    build_index(&s);
    let indexed = s.json(&["crashes", "--file", FILE, "--all", "--index"]);
    assert_eq!(groups(&indexed), groups(&plain));
}

fn matches(s: &Sandbox, indexed: bool) -> Value {
    let mut args = vec!["query", "--file", FILE, "--query", NEEDLE];
    if indexed {
        args.push("--index");
    }
    let page = s.json(&args);
    assert_eq!(page["complete"], true);
    page
}

#[test]
fn truncated_index_falls_back_without_losing_matches() {
    let s = Sandbox::new();
    s.capture(&index_logs());
    let plain = matches(&s, false);
    assert_eq!(seqs(&plain), [21, 2072]);
    let index = build_index(&s);
    let file = fs::OpenOptions::new().write(true).open(index).unwrap();
    file.set_len(file.metadata().unwrap().len() / 2).unwrap();
    drop(file);
    assert_eq!(records(&matches(&s, true)), records(&plain));
}

#[test]
fn stale_index_cannot_hide_new_matches_or_return_old_ones() {
    let s = Sandbox::new();
    s.capture(&index_logs());
    let index = build_index(&s);
    // Replace the contents at the same path, preserving a valid capture footer.
    let new_logs = format!(
        "{}10-23 12:00:08.000 4343 4344 E OkHttp: SocketTimeoutException: new request\n",
        logs(7)
    );
    s.capture_to(&new_logs, "new.jsonl");
    fs::copy(s.root.join("new.jsonl"), s.root.join(FILE)).unwrap();
    assert!(index.is_file());
    let plain = matches(&s, false);
    assert_eq!(seqs(&plain), [8]);
    assert_eq!(records(&matches(&s, true)), records(&plain));
}

// The public contract is the reconstructed message, independent of whether
// get chunks a JSON record or the message itself.
fn read_message(s: &Sandbox, seq: &str, bounded: bool) -> String {
    let mut text = String::new();
    for part in 0..32 {
        let offset = text.len().to_string();
        let mut args = vec!["get", "--file", FILE, "--seq", seq];
        if bounded {
            args.extend(["--max-response-bytes", "8192", "--text-offset", &offset]);
        }
        let raw = s.ok(&args);
        if bounded {
            assert!(raw.len() <= 8192);
        }
        let response: Value = serde_json::from_str(&raw).unwrap();
        assert!(response.get("proto").is_none());
        let json_chunk = response.get("record_json_chunk");
        let record = response.get("record").unwrap_or(&response);
        assert!(record.get("proto").is_none());
        let chunk = json_chunk
            .or_else(|| response.get("message_chunk"))
            .or_else(|| response.get("text_chunk"))
            .unwrap_or(&record["message"]);
        text.push_str(nonempty(chunk));
        if response["complete"] == true {
            assert_eq!(part > 0, bounded);
            if json_chunk.is_some() {
                let decoded: Value = serde_json::from_str(&text).unwrap();
                assert!(decoded.get("proto").is_none());
                return nonempty(&decoded["message"]).to_owned();
            }
            return text;
        }
        assert!(bounded);
        assert_eq!(response["complete"], false);
        assert_eq!(response["next_text_offset"], text.len());
    }
    panic!("message never completed")
}

#[test]
fn get_by_seq_returns_full_4k_message_without_proto() {
    let s = Sandbox::new();
    let expected = "a".repeat(4096);
    s.capture(&format!(
        "{}10-23 12:00:00.002 4343 4344 W Shop: {expected}\n",
        logs(1)
    ));
    assert_eq!(read_message(&s, "2", false), expected);
}

#[test]
fn get_by_seq_reassembles_20k_utf8_message_under_8192_byte_budget() {
    let s = Sandbox::new();
    let expected = "雪a\"".repeat(4096);
    s.capture(&format!(
        "10-23 12:00:00.001 4343 4344 W Shop: {expected}\n"
    ));
    assert_eq!(read_message(&s, "1", true).as_bytes(), expected.as_bytes());
}

#[test]
fn context_by_seq_returns_exactly_three_records_on_each_side() {
    let s = Sandbox::new();
    s.capture(&logs(12));
    let page = s.json(&[
        "context", "--file", FILE, "--seq", "6", "--before", "3", "--after", "3",
    ]);
    assert_eq!(seqs(&page), [3, 4, 5, 6, 7, 8, 9]);
    for (i, row) in records(&page).iter().enumerate() {
        assert_eq!(row["message"], format!("GET /api/cart/{} -> 200 OK", i + 3));
    }
}

#[test]
fn same_pid_context_warns_or_preserves_tombstone_evidence() {
    let s = Sandbox::new();
    s.capture(NATIVE);
    let page = s.json(&[
        "context",
        "--file",
        FILE,
        "--seq",
        "1",
        "--same-pid",
        "--after",
        "4",
    ]);
    assert_eq!(records(&page)[0]["seq"], 1);
    let warned = page["warnings"].as_array().is_some_and(|warnings| {
        warnings
            .iter()
            .any(|w| w["code"].as_str().is_some_and(|c| !c.is_empty()))
    });
    assert!(
        warned || has_hint(&page) || page.to_string().contains("libpay.so"),
        "missing cross-PID tombstone warning or evidence"
    );
}

#[test]
fn devices_lists_the_fake_device() {
    let s = Sandbox::new();
    let page = s.json(&["devices", "--adb", s.adb()]);
    assert_eq!(page["devices"].as_array().unwrap().len(), 1);
    assert_eq!(page["devices"][0]["serial"], SERIAL);
    assert_eq!(page["devices"][0]["state"], "device");
}

#[test]
fn diagnose_returns_complete_device_report() {
    let s = Sandbox::new();
    let report = s.json(&["diagnose", "--serial", SERIAL, "--adb", s.adb()]);
    assert_eq!(report["type"], "device_diagnostics");
    assert_eq!(report["complete"], true);
    assert!(!report["observations"].as_array().unwrap().is_empty());
}

#[test]
fn skill_is_markdown_with_front_matter() {
    let s = Sandbox::new();
    let skill = s.ok(&["skill"]);
    assert!(skill.starts_with("---") && skill.contains("name: ciallogcat-cli"));
    assert!(skill.contains("query") && skill.contains("capture"));
}

#[test]
fn help_lists_core_commands() {
    let s = Sandbox::new();
    let help = s.ok(&["--help"]);
    for name in [
        "ciallogcat-cli",
        "devices",
        "diagnose",
        "capture",
        "start",
        "query",
        "crashes",
        "get",
        "context",
        "stop",
        "skill",
    ] {
        assert!(help.contains(name), "missing {name} in help");
    }
}

#[test]
fn version_reports_cli_package_version_as_json() {
    let s = Sandbox::new();
    let version = s.json(&["--version"]);
    assert_eq!(version["version"], env!("CARGO_PKG_VERSION"));
}
