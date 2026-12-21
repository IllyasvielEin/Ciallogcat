//! Real archive fixtures and deadline-bounded CLI runs shared by integration suites.
#![allow(dead_code)]
use ciallogcat::{
    document::{self, CaptureStatus, DocumentHeader, Summary},
    model::{Level, LogBuffer, LogEntry},
    session::RecordIdentity,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub fn header() -> DocumentHeader {
    let mut h = DocumentHeader::live(
        "12345678-1234-4234-8234-123456789abc".parse().unwrap(),
        "TEST".into(),
        vec![LogBuffer::Main],
    );
    h.artifact_id = "abcdefab-1234-4234-8234-123456789abc".parse().unwrap();
    h
}
pub fn row(seq: u64, message: &str, received: Option<u64>) -> Value {
    entry_row(
        seq,
        LogEntry::new("10-28 00:00:00.000", 42, 43, "AppTag", Level::Info, message),
        received,
    )
}
pub fn entry_row(seq: u64, mut e: LogEntry, received: Option<u64>) -> Value {
    let h = header();
    e.provenance = Some(RecordIdentity {
        session_id: h.session_id,
        seq,
        segment: 1,
        attempt: 1,
        observed_unix_ms: received,
    });
    let mut buf = Vec::new();
    document::encode_record(&mut buf, &h, &e).unwrap();
    serde_json::from_slice(&buf).unwrap()
}
pub fn line(value: &Value) -> Vec<u8> {
    let mut buf = serde_json::to_vec(value).unwrap();
    buf.push(b'\n');
    buf
}
pub fn archive(rows: &[Value], finalized: bool) -> Vec<u8> {
    let h = header();
    let mut bytes = line(&json!(h));
    for r in rows {
        bytes.extend(line(r));
    }
    if finalized {
        let summary = Summary {
            count: rows.len() as u64,
            first: rows.first().and_then(|r| r["seq"].as_u64()),
            last: rows.last().and_then(|r| r["seq"].as_u64()),
        };
        let end = summary.finish(
            &h,
            CaptureStatus {
                state: "stopped".into(),
                completeness: "unknown".into(),
                ..Default::default()
            },
        );
        bytes.extend(line(&json!(end)));
    }
    bytes
}
pub fn seqs(page: &Value) -> Vec<u64> {
    page["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["seq"].as_u64().unwrap())
        .collect()
}
pub fn cursor(page: &Value) -> &str {
    page["next_cursor"].as_str().unwrap()
}

pub struct Sandbox(pub tempfile::TempDir);
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}
impl Output {
    pub fn success(&self) {
        assert_eq!(self.code, 0, "{}", self.stderr);
    }
    pub fn page(&self) -> Value {
        self.success();
        serde_json::from_str(&self.stdout).unwrap()
    }
    pub fn summary(&self) -> Value {
        serde_json::from_str(self.stderr.lines().next().unwrap()).unwrap()
    }
    pub fn error(&self) -> Value {
        assert_ne!(self.code, 0, "unexpected success");
        serde_json::from_str(self.stderr.lines().last().unwrap()).unwrap()
    }
    pub fn rows(&self) -> Vec<Value> {
        self.success();
        self.stdout
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect()
    }
}
impl Sandbox {
    pub fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    pub fn dir(&self) -> &str {
        self.0.path().to_str().unwrap()
    }
    pub fn file(&self, rows: &[Value]) -> String {
        let file = self.path("input file.jsonl");
        fs::write(&file, archive(rows, true)).unwrap();
        file.to_str().unwrap().to_owned()
    }
    pub fn publish(&self, rows: &[Value], terminal: bool) -> Value {
        let h = header();
        let buf = archive(rows, terminal);
        fs::write(self.path("logs.jsonl"), &buf).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let status = json!({
            "type":"status","state":if terminal{"completed"}else{"running"},
            "updated_unix_ms":now,"worker_pid":std::process::id(),"session_dir":self.dir(),
            "record_schema_version":h.schema_version,"session_id":h.session_id,
            "artifact_id":h.artifact_id,"stale":false,"entries":rows.len(),"bytes":buf.len(),
            "visible_end":{"seq":rows.last().map_or(0, |r|r["seq"].as_u64().unwrap()),"offset":buf.len()},
            "capture_completeness":"unknown","diagnostic_lines":0,"stream_interruptions":0,
            "discarded_entries":0,"omitted_by_limit":false,"diagnostics_complete":terminal,
            "shutdown":terminal.then(||json!({"footer_write":"confirmed"}))
        });
        self.status(&status);
        status
    }
    pub fn status(&self, status: &Value) {
        let mut f = tempfile::NamedTempFile::new_in(self.dir()).unwrap();
        serde_json::to_writer(&mut f, status).unwrap();
        f.persist(self.path("status.json")).unwrap();
    }
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ciallogcat-cli"));
        cmd.env("CIALLOGCAT_ADB", self.path("fake adb"))
            .env("CIALLOGCAT_CONFIG_DIR", self.path("config"))
            .env("CIALLOGCAT_FAKE_TRACE", self.path("trace"))
            .env("TZ", "UTC")
            .stdin(Stdio::null());
        cmd
    }
    pub fn run(&self, args: &[&str]) -> Output {
        self.exec(self.command().args(args))
    }
    pub fn exec(&self, cmd: &mut Command) -> Output {
        let stdout = tempfile::NamedTempFile::new_in(self.dir()).unwrap();
        let stderr = tempfile::NamedTempFile::new_in(self.dir()).unwrap();
        let mut child = cmd
            .stdout(stdout.reopen().unwrap())
            .stderr(stderr.reopen().unwrap())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let code = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status.code().unwrap_or(-1);
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("CLI timed out {cmd:?}");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let read = |f: tempfile::NamedTempFile| {
            let mut data = String::new();
            f.reopen().unwrap().read_to_string(&mut data).unwrap();
            data
        };
        Output {
            code,
            stdout: read(stdout),
            stderr: read(stderr),
        }
    }
    pub fn ok(&self, args: &[&str]) -> Value {
        self.run(args).page()
    }
    pub fn fail(&self, args: &[&str]) -> String {
        let out = self.run(args);
        let error = out.error();
        assert!(out.stdout.is_empty());
        assert!(error["error"]["hint"].is_string());
        error["error"]["code"].as_str().unwrap().into()
    }
}
