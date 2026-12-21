//! Single producer and a bounded batch writer. The published fence advances
//! only after complete JSONL rows and their live index have been flushed.
use super::session_management::{Position, Status, read};
use super::*;
use ciallogcat::{
    WakeSignal,
    adb::{BackendEvent, LogcatEvent},
    capture_controller::{Command as Action, Controller, Intent, Status as Phase, Target},
    document::{CaptureStatus, DocumentHeader, Summary},
    model::LogEntry,
    process_names::ProcessNames,
    session::Session,
};
use std::{
    process::{Command, Stdio},
    sync::{Mutex, mpsc},
    thread,
};

pub(super) struct Config {
    pub adb: PathBuf,
    pub serial: String,
    pub buffers: Vec<LogBuffer>,
    pub scope: CaptureScope,
    pub duration_secs: u64,
    pub max_entries: u64,
    pub max_bytes: u64,
}

pub(super) fn execute(cmd: &str, mut a: Args, config: Config) -> Result<()> {
    let mut dir = PathBuf::new();
    let sink: Box<dyn Write + Send> = match cmd {
        "start" => return start(a),
        "__worker" => {
            dir = PathBuf::from(a.required("session-dir")?);
            a.done()?;
            if !dir.symlink_metadata()?.is_dir() {
                return Err(invalid("invalid directory"));
            }
            Box::new(new_file(&dir.join("logs.jsonl"))?)
        }
        _ => {
            let path = a.take("output").unwrap_or_else(|| "-".into());
            a.done()?;
            if path == "-" {
                Box::new(io::stdout())
            } else {
                Box::new(new_file(Path::new(&path))?)
            }
        }
    };
    let mut status = Status {
        session_dir: dir,
        kind: "status".into(),
        state: "starting".into(),
        record_schema_version: document::SCHEMA_VERSION,
        capture_completeness: "unknown".into(),
        worker_pid: std::process::id(),
        ..Default::default()
    };
    let result = run(config, &mut status, sink);
    if let Err(e) = &result {
        status.error = Some(e.message.clone());
        if e.exit != 130 {
            status.state = "failed".into();
        }
    }
    status.publish()?;
    if cmd == "capture" {
        writeln!(io::stderr(), "{}", serde_json::to_string(&status)?)?;
    }
    result
}

fn start(mut a: Args) -> Result<()> {
    let specified = a.take("session-dir");
    a.done()?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("__worker").args(std::env::args_os().skip(2));
    let dir = if let Some(path) = specified {
        #[cfg(unix)]
        let result = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&path)
        };
        #[cfg(not(unix))]
        let result = fs::create_dir(&path);
        result.map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                error("session_exists", e, 3)
            } else {
                e.into()
            }
        })?;
        std::path::absolute(path)?
    } else {
        let mut builder = tempfile::Builder::new();
        builder.prefix("ciallogcat-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = std::path::absolute(builder.tempdir()?.keep())?;
        cmd.arg("--session-dir").arg(&dir);
        dir
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut worker = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if dir.join("status.json").is_file() {
            let status = read(&dir)?;
            if status.state == "failed" {
                return Err(error("adb_error", status.error.unwrap_or_default(), 4));
            }
            if status.readiness.is_some() && status.bytes > 0 {
                let mut response = serde_json::to_value(status)?;
                response["session_dir"] = json!(dir);
                response["mark"] = query::mark(&dir)?.into();
                return emit(&response);
            }
        }
        if worker.try_wait()?.is_some() {
            return Err(error("session_failed", "worker ended before readiness", 3));
        }
        if Instant::now() >= deadline {
            let _ = new_file(&dir.join("stop"));
            return Err(error(
                "timeout",
                "worker readiness timed out, stop requested",
                6,
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[derive(Default)]
struct Batch {
    data: Vec<u8>,
    rows: Vec<(u64, LogEntry)>,
    summary: Summary,
    publish: bool,
}
#[derive(Default)]
struct Progress {
    summary: Summary,
    bytes: u64,
}
impl Progress {
    fn apply(&self, s: &mut Status) {
        s.visible_end = Position {
            seq: self.summary.last.unwrap_or(0),
            offset: self.bytes,
        };
        s.entries = self.summary.count;
        s.bytes = self.bytes;
    }
}

fn write_batches(
    mut sink: Box<dyn Write + Send>,
    dir: PathBuf,
    rx: mpsc::Receiver<Batch>,
    progress: Arc<Mutex<Progress>>,
) -> io::Result<()> {
    let mut bytes = 0;
    let mut index = if dir.as_os_str().is_empty() {
        None
    } else {
        Some(query::index::Writer::live(&dir)?)
    };
    for batch in rx {
        sink.write_all(&batch.data)?;
        bytes += batch.data.len() as u64;
        if let Some(i) = &mut index {
            for (offset, row) in batch.rows {
                i.push(offset, &row)?;
            }
        }
        if batch.publish || index.is_none() {
            sink.flush()?;
            if let Some(i) = &mut index {
                i.publish(bytes)?;
            }
            *progress.lock().unwrap() = Progress {
                summary: batch.summary,
                bytes,
            };
        }
    }
    // Windows can defer the modification time until the last writer closes.
    #[cfg(windows)]
    if let Some(i) = &mut index {
        drop(sink);
        i.publish(bytes)?;
    }
    Ok(())
}
fn confirmation(ok: bool) -> &'static str {
    if ok { "confirmed" } else { "unconfirmed" }
}

fn run(config: Config, status: &mut Status, sink: Box<dyn Write + Send>) -> Result<()> {
    let cancel = signal()?;
    let mut session = Session::new();
    let mut header =
        DocumentHeader::live(session.id(), config.serial.clone(), config.buffers.clone());
    header.source.capture_scope = config.scope.clone();
    header.source.host_budgets = Some(
        json!({"max_entries":config.max_entries,"max_bytes":config.max_bytes,"duration_secs":config.duration_secs}),
    );
    status.artifact_id = Some(header.artifact_id);
    status.session_id = Some(session.id());
    let dir = status.session_dir.clone();
    let live = !dir.as_os_str().is_empty();
    let mut batch = Batch {
        publish: true,
        ..Default::default()
    };
    document::encode(&mut batch.data, &header)?;
    let mut bytes = batch.data.len() as u64;
    let mut summary = Summary::default();
    let mut line = Vec::new();
    let progress = Arc::new(Mutex::new(Progress::default()));
    let (tx, rx) = mpsc::sync_channel(3);
    let (done, writer) = mpsc::channel();
    let visible = progress.clone();
    let path = dir.clone();
    thread::spawn(move || {
        let _ = done.send(write_batches(sink, path, rx, visible));
    });
    let (events, rx) = mpsc::sync_channel(2048);
    let mut ctrl = Controller::default();
    let mut handle: Option<adb::LogcatHandle> = None;
    let mut names = ProcessNames::default();
    let start = Instant::now();
    let mut sample = start;
    let mut sampling: Option<Arc<AtomicBool>> = None;
    let deadline = start + Duration::from_secs(config.duration_secs);
    let mut pulse = start;
    let mut attempts = 0;
    let mut failure = None;
    let mut stopping = None;
    let mut drain = "completed";
    ctrl.request(
        Intent::Capture(Target {
            serial: config.serial.clone(),
            buffers: config.buffers.clone(),
        }),
        false,
        start,
    );

    loop {
        let t = Instant::now();
        let heartbeat = t >= pulse;
        if heartbeat {
            pulse = t + Duration::from_millis(if live { 100 } else { 25 });
            batch.publish = true;
            if live {
                progress.lock().unwrap().apply(status);
                if let Err(e) = status.publish() {
                    failure = Some(e);
                }
            }
        }
        if let Phase::Failed(e) = ctrl.status() {
            failure.get_or_insert_with(|| error("adb_error", e, 4));
        }
        if stopping.is_none()
            && t >= deadline
            && let Phase::Backoff { error: message, .. } = ctrl.status()
        {
            failure = Some(error("adb_error", message, 4));
        }
        if stopping.is_none() {
            let reason = if failure.is_some() {
                Some("failed")
            } else if cancel.load(Ordering::Acquire) {
                Some("interrupted")
            } else if heartbeat && live && dir.join("stop").exists() {
                Some("stopped")
            } else if t >= deadline {
                Some("duration_limit")
            } else {
                status.reason.as_deref()
            };
            if let Some(trigger) = reason {
                stopping = Some(t);
                status.reason = Some(trigger.into());
                status.state = "stopping".into();
                ctrl.request(Intent::Closed, false, t);
                if let Some(flag) = &sampling {
                    flag.store(true, Ordering::Release);
                }
                if let Some(h) = &mut handle {
                    h.stop();
                }
            }
        }
        let elapsed = stopping.map(|s| t.duration_since(s)).unwrap_or_default();
        if stopping.is_some() && handle.is_none() && sampling.is_none() {
            break;
        }
        if elapsed >= Duration::from_secs(5) {
            failure = Some(error("timeout", "ADB cleanup unconfirmed", 6));
            break;
        }
        if batch.data.len() >= 65536 || batch.publish {
            batch.summary = summary;
            match tx.try_send(std::mem::take(&mut batch)) {
                Ok(()) => (),
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    failure = Some(error("output_error", "writer disconnected", 5))
                }
                Err(mpsc::TrySendError::Full(b)) => {
                    batch = b;
                    if elapsed < Duration::from_secs(1) {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                }
            }
        }
        if let Some(Action::Start { id, target }) = ctrl.poll(t, true) {
            attempts += 1;
            session.begin_attempt().unwrap();
            names = ProcessNames::default();
            match adb::start_logcat_with_scope(
                &config.adb,
                &target.serial,
                &target.buffers,
                id,
                events.clone(),
                WakeSignal::default(),
                &config.scope,
            ) {
                Ok(h) => handle = Some(h),
                Err(e) => {
                    ctrl.exited(id, e.clone(), t);
                    failure = Some(error("adb_error", e, 4));
                    continue;
                }
            }
        }
        if t >= sample
            && sampling.is_none()
            && !config.scope.is_dump()
            && stopping.is_none()
            && let Some(id) = ctrl.active_id()
        {
            sampling = Some(adb::spawn_process_query(
                config.adb.clone(),
                config.serial.clone(),
                id,
                events.clone(),
                WakeSignal::default(),
            ));
            sample = t + Duration::from_secs(1);
        }
        let (id, event) = match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(BackendEvent::Processes {
                session_id,
                result,
                observed_from,
                observed_until,
                ..
            }) => {
                sampling = None;
                if Some(session_id) == ctrl.active_id() {
                    names.update_ps(result.ok(), observed_from, observed_until);
                }
                continue;
            }
            Ok(BackendEvent::Logcat { session_id, event }) => (session_id, event),
            _ => continue,
        };
        match event {
            LogcatEvent::Started => {
                ctrl.started(id, t);
                session.stream_started().unwrap();
                status.readiness = Some("adb_process_started".into());
                status.state = "running".into();
                pulse = t;
            }
            LogcatEvent::Stderr(s) => {
                status.diagnostic_lines += 1;
                status.last_diagnostic = Some(s);
            }
            LogcatEvent::Entry(queued) => {
                if failure.is_some() || status.omitted_by_limit || elapsed >= Duration::from_secs(1)
                {
                    if elapsed >= Duration::from_secs(1) {
                        drain = "deadline";
                    }
                    status.discarded_entries += 1;
                    continue;
                }
                let (at, ms) = (queued.received_at(), queued.received_unix_ms());
                let mut e = queued.into_inner();
                names.observe(&e);
                names.attribute(&mut e, at, !config.scope.is_dump());
                e.provenance = session.next_record(ms);
                let seq = match document::encode_record(&mut line, &header, &e) {
                    Ok(seq) => seq,
                    Err(e) => {
                        failure = Some(error("record_error", e, 5));
                        continue;
                    }
                };
                if bytes + line.len() as u64 + 4096 > config.max_bytes {
                    status.omitted_by_limit = true;
                    status.reason.get_or_insert("max_bytes".into());
                    status.discarded_entries += 1;
                } else {
                    if live {
                        batch.rows.push((bytes, e));
                    }
                    bytes += line.len() as u64;
                    batch.data.extend_from_slice(&line);
                    summary.push(seq)?;
                    if summary.count == config.max_entries {
                        status.omitted_by_limit = true;
                        status.reason.get_or_insert("max_entries".into());
                    }
                }
            }
            LogcatEvent::Exited {
                code,
                error: reader_error,
            } => {
                handle = None;
                let t = Instant::now();
                if stopping.is_none()
                    && config.scope.is_dump()
                    && code == Some(0)
                    && reader_error.is_none()
                {
                    ctrl.completed(id, t);
                    status.reason = Some("snapshot_complete".into());
                } else {
                    let message = reader_error
                        .clone()
                        .or_else(|| status.last_diagnostic.clone())
                        .unwrap_or_else(|| format!("adb logcat exited {code:?}"));
                    ctrl.exited(id, message.clone(), t);
                    if stopping.is_none() {
                        status.stream_interruptions += 1;
                        if config.scope.is_dump() {
                            failure = Some(error("adb_error", &message, 4));
                        }
                        status.last_stream_error = Some(message);
                        status.state = "reconnecting".into();
                    } else if let Some(e) = reader_error {
                        failure = Some(error("adb_error", e, 4));
                    }
                }
            }
        }
    }
    status.diagnostics_complete = handle.is_none();
    let mut gaps = Vec::new();
    for (kind, n) in [
        ("stream_interruptions", status.stream_interruptions),
        ("host_discarded_records", status.discarded_entries),
    ] {
        if n != 0 {
            gaps.push(json!({"kind":kind,"count":n}));
        }
    }
    if !gaps.is_empty() || failure.is_some() || status.omitted_by_limit {
        status.capture_completeness = "partial".into();
    }
    let capture = CaptureStatus {
        state: if failure.is_some() {
            "failed"
        } else {
            "stopped"
        }
        .into(),
        completeness: status.capture_completeness.clone(),
        observed_unix_ms: unix_ms(),
        known_gaps: gaps,
        attempts,
        stop_reason: status.reason.clone(),
        ..Default::default()
    };
    document::encode(&mut line, &summary.finish(&header, capture))?;
    if line.len() > 4096 {
        return Err(error("record_error", "footer reserve exceeded", 5));
    }
    batch.data.extend_from_slice(&line);
    batch.summary = summary;
    batch.publish = true;
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match tx.try_send(batch) {
            Ok(()) => break,
            Err(mpsc::TrySendError::Full(b)) if Instant::now() < until => {
                batch = b;
                thread::sleep(Duration::from_millis(5));
            }
            _ => break,
        }
    }
    drop(tx);
    let written = match writer.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(())) => progress.lock().unwrap().bytes == bytes + line.len() as u64,
        Ok(Err(e)) => {
            failure = Some(error("output_error", e, 5));
            false
        }
        Err(_) => false,
    };
    if !written {
        failure.get_or_insert_with(|| error("output_backpressure", "footer write unconfirmed", 5));
    }
    progress.lock().unwrap().apply(status);
    status.discarded_entries += summary.count - status.entries;
    if failure.is_some() {
        drain = "failed";
    } else if status.omitted_by_limit {
        drain = "budget";
    }
    status.shutdown = Some(
        json!({"trigger":status.reason,"cleanup":confirmation(status.diagnostics_complete),"drain":drain,"footer_write":confirmation(written)}),
    );
    status.state = "completed".into();
    if let Some(e) = failure {
        return Err(e);
    }
    if status.reason.as_deref() == Some("interrupted") {
        return Err(error("interrupted", "capture interrupted", 130));
    }
    Ok(())
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;
