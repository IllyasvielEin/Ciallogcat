//! A first-writer-wins administrative closure freezes a published prefix.
//! A recorded PID is never treated as authority to signal a process.
use super::*;
use ciallogcat::session::SessionId;

#[derive(Clone, Copy, Default, Serialize, Deserialize, Debug)]
pub(super) struct Position {
    pub offset: u64,
    pub seq: u64,
}
#[derive(Serialize, Deserialize, Default)]
pub(super) struct Status {
    #[serde(rename = "type")]
    pub kind: String,
    pub session_dir: PathBuf,
    pub worker_pid: u32,
    pub artifact_id: Option<SessionId>,
    pub session_id: Option<SessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_id: Option<SessionId>,
    pub record_schema_version: u8,
    pub state: String,
    pub reason: Option<String>,
    pub readiness: Option<String>,
    pub error: Option<String>,
    pub updated_unix_ms: u64,
    pub stale: bool,
    pub entries: u64,
    pub bytes: u64,
    pub visible_end: Position,
    pub capture_completeness: String,
    pub stream_interruptions: u64,
    pub last_stream_error: Option<String>,
    pub discarded_entries: u64,
    pub omitted_by_limit: bool,
    pub diagnostic_lines: u64,
    pub last_diagnostic: Option<String>,
    pub diagnostics_complete: bool,
    pub shutdown: Option<Value>,
    pub worker_exit_confirmed: Option<bool>,
    pub management_closed_unix_ms: Option<u64>,
}
const CLOSED: &str = "management-closure.json";
impl Status {
    pub fn terminal(&self) -> bool {
        matches!(&*self.state, "completed" | "failed" | "abandoned")
    }
    pub fn publish(&mut self) -> Result<()> {
        self.updated_unix_ms = now();
        if !self.session_dir.as_os_str().is_empty() {
            let mut file = tempfile::NamedTempFile::new_in(&self.session_dir)?;
            // Serialize the small status once instead of issuing a file
            // write for each JSON fragment on every live heartbeat.
            file.write_all(&serde_json::to_vec(self)?)?;
            let path = self.session_dir.join("status.json");
            // MoveFileEx cannot replace a status file held without delete
            // sharing. Retry just the rename, for at most 127 ms of sleeps.
            let mut delay = 1;
            while let Err(e) = file.persist(&path) {
                if !cfg!(windows)
                    || delay > 64
                    || !matches!(e.error.raw_os_error(), Some(5 | 32 | 33))
                {
                    return Err(e.error.into());
                }
                file = e.file;
                std::thread::sleep(Duration::from_millis(delay));
                delay *= 2;
            }
        }
        Ok(())
    }
}

fn bad(e: impl ToString) -> Error {
    error("invalid_session", e, 3)
}
pub(super) fn read(dir: &Path) -> Result<Status> {
    if !fs::symlink_metadata(dir).map_err(bad)?.is_dir() {
        return Err(bad("invalid session directory"));
    }
    let closed = dir.join(CLOSED);
    let load = |path: &Path| -> Result<Status> {
        let meta = fs::symlink_metadata(path).map_err(bad)?;
        if !meta.is_file() || meta.len() > 131072 {
            return Err(bad("invalid status file"));
        }
        let mut bytes = Vec::new();
        File::open(path)?.take(131073).read_to_end(&mut bytes)?;
        let s: Status = serde_json::from_slice(&bytes).map_err(bad)?;
        if s.kind != "status"
            || s.bytes != s.visible_end.offset
            || s.entries > s.visible_end.seq
            || (s.entries == 0) != (s.visible_end.seq == 0)
            || s.record_schema_version != document::SCHEMA_VERSION
        {
            return Err(bad("invalid published boundary"));
        }
        Ok(s)
    };
    let mut s = if closed.symlink_metadata().is_ok() {
        load(&closed)?
    } else {
        let current = load(&dir.join("status.json"))?;
        if closed.symlink_metadata().is_ok() {
            load(&closed)?
        } else {
            current
        }
    };
    if !s.terminal() && now().saturating_sub(s.updated_unix_ms) > 5000 {
        s.stale = true;
        s.state = "unknown".into();
    }
    Ok(s)
}
// A directory can be replaced between reading status and creating the marker.
// Binding the ID in the filename makes the request atomic even in that race.
pub(super) fn stop_path(dir: &Path, id: SessionId) -> PathBuf {
    dir.join(format!("stop-{id}"))
}

pub(super) fn manage(cmd: &str, mut a: Args) -> Result<()> {
    let dir = PathBuf::from(a.required("session-dir")?);
    if cmd == "status" {
        a.done()?;
        return emit(&read(&dir)?);
    }
    let deadline = Instant::now() + Duration::from_secs(a.number("wait-secs", 10, 1, 30)?);
    let expected = a.uuid("if-session-id")?;
    let start_id = a.uuid("if-start-id")?;
    let force = a.has("force");
    a.done()?;
    let read_session = || {
        let status = read(&dir)?;
        if (expected.is_some() && status.session_id != expected)
            || (start_id.is_some() && status.start_id != start_id)
        {
            return Err(bad("session identity changed"));
        }
        Ok(status)
    };
    let mut status = read_session()?;
    if status.terminal() {
        return emit(&status);
    }
    let stop = if expected.is_some() || start_id.is_some() {
        stop_path(
            &dir,
            status
                .session_id
                .ok_or_else(|| bad("missing session identity"))?,
        )
    } else {
        dir.join("stop")
    };
    if let Err(e) = new_file(&stop)
        && !stop.symlink_metadata()?.is_file()
    {
        return Err(e.into());
    }
    loop {
        std::thread::sleep(Duration::from_millis(25));
        status = read_session()?;
        if status.terminal() {
            return emit(&status);
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    if !force {
        return Err(error(
            "timeout",
            "stop pending, check status or use stop --force to freeze the published prefix",
            6,
        ));
    }
    status.state = "abandoned".into();
    status.reason = Some("administratively_closed".into());
    status.stale = false;
    status.worker_exit_confirmed = Some(false);
    status.management_closed_unix_ms = Some(now());
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    temp.write_all(&serde_json::to_vec(&status)?)?;
    temp.as_file().sync_all()?;
    let current = read_session()?;
    if current.terminal() {
        return emit(&current);
    }
    if let Err(e) = temp.persist_noclobber(dir.join(CLOSED))
        && e.error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e.error.into());
    }
    emit(&read_session()?)
}
