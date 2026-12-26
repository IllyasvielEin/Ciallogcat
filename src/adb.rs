use std::collections::HashMap;
use std::env;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc, Condvar, LazyLock, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::SyncSender,
};
use std::thread;
use std::time::{Duration, Instant};

use crate::WakeSignal;
use crate::capture_scope::CaptureScope;
use crate::model::{Level, LogBuffer, LogEntry, TextLoss};
use crate::process_names::{ProcessNames, Sample};

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct DeviceInfo {
    pub serial: String,
    pub state: String,
    pub model: Option<String>,
    pub transport: &'static str,
}

impl DeviceInfo {
    pub fn available(&self) -> bool {
        self.state == "device"
    }

    pub fn display_name(&self) -> String {
        let name = self
            .model
            .as_deref()
            .unwrap_or(&self.serial)
            .replace('_', " ");
        if self.available() {
            format!("{name} · {}", self.transport)
        } else {
            format!("{name} · {}", self.state)
        }
    }
}

/// A monotonic stream ID scopes every event, including process observations.
pub type BackendEvent = (u64, LogcatEvent);

pub enum LogcatEvent {
    Started,
    Entry(QueuedLogEntry),
    Stderr(String),
    Processes(Sample),
    /// Final event for this attempt: the child has been reaped and both pipe
    /// readers have finished sending. No more events for it follow this one.
    Exited {
        code: Option<i32>,
        error: Option<String>,
    },
}
const QUEUE_BYTES: usize = 16 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 1024 * 1024;
// Diagnostics need a bounded excerpt, not a full log payload. Together with the
// bounded event channel, this caps queued stderr payload independently of the
// entry-byte permits. The suffix is included in MAX_STDERR_EVENT_BYTES.
const MAX_STDERR_LINE_BYTES: usize = 4096;
const STDERR_TRUNCATION_NOTICE: &str = " [truncated: diagnostic exceeded 4 KiB]";
const MAX_STDERR_EVENT_BYTES: usize = MAX_STDERR_LINE_BYTES + STDERR_TRUNCATION_NOTICE.len();

#[derive(Default)]
struct QueueBudget {
    state: Mutex<Usage>,
    available: Condvar,
}
#[derive(Default)]
struct Usage {
    bytes: usize,
    waiters: usize,
}
impl QueueBudget {
    fn reserve(&'static self, bytes: usize) -> QueuePermit {
        let mut used = self.state.lock().unwrap();
        while used.bytes + bytes > QUEUE_BYTES {
            used.waiters += 1;
            used = self.available.wait(used).unwrap();
            used.waiters -= 1;
        }
        used.bytes += bytes;
        QueuePermit(self, bytes)
    }
}

struct QueuePermit(&'static QueueBudget, usize);
impl Drop for QueuePermit {
    fn drop(&mut self) {
        let Self(budget, bytes) = *self;
        let mut used = budget.state.lock().unwrap();
        used.bytes -= bytes;
        if used.waiters > 0 {
            budget.available.notify_all();
        }
    }
}

pub struct QueuedLogEntry {
    entry: LogEntry,
    received_at: Instant,
    received_unix_ms: Option<u64>,
    _permit: QueuePermit,
}
impl QueuedLogEntry {
    /// Both clocks were sampled before any queue wait. Apply only process
    /// observations that were available by that host receipt time.
    pub fn attributed(
        mut self,
        names: &mut ProcessNames,
        scope: &CaptureScope,
    ) -> (LogEntry, Option<u64>) {
        names.observe(&self.entry);
        names.attribute(
            &mut self.entry,
            self.received_at,
            scope == &CaptureScope::default(),
        );
        (self.entry, self.received_unix_ms)
    }
    pub fn into_inner(self) -> LogEntry {
        self.entry
    }
}
impl From<LogEntry> for QueuedLogEntry {
    fn from(entry: LogEntry) -> Self {
        let received_at = Instant::now();
        static BUDGET: LazyLock<QueueBudget> = LazyLock::new(QueueBudget::default);
        let received_unix_ms = crate::capture_facts::unix_ms();
        // The stream parser bounds lines before allocating queued entries.
        let bytes = (entry.payload_bytes() + std::mem::size_of::<LogEntry>()).min(QUEUE_BYTES);
        Self {
            entry,
            received_at,
            received_unix_ms,
            _permit: BUDGET.reserve(bytes),
        }
    }
}

pub struct LogcatHandle(Arc<AtomicBool>);

impl LogcatHandle {
    pub fn stop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Drop for LogcatHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn find_adb() -> Option<PathBuf> {
    let var = |key| env::var_os(key).map(PathBuf::from);
    let executable = if cfg!(windows) { "adb.exe" } else { "adb" };
    let sdk = |root: PathBuf| root.join("platform-tools").join(executable);
    ["CIALLOGCAT_ADB", "ADB"]
        .into_iter()
        .filter_map(var)
        .chain(
            ["ANDROID_SDK_ROOT", "ANDROID_HOME"]
                .into_iter()
                .filter_map(var)
                .map(sdk),
        )
        .chain(
            env::split_paths(&env::var_os("PATH").unwrap_or_default()).map(|p| p.join(executable)),
        )
        .chain(
            ["HOME", "LOCALAPPDATA"]
                .into_iter()
                .filter_map(var)
                .map(|p| sdk(p.join("Android/Sdk"))),
        )
        .find_map(usable_adb_path)
}
fn usable_adb_path(path: PathBuf) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }

    #[cfg(target_os = "windows")]
    if let Ok(config) = std::fs::read_to_string(path.with_extension("shim"))
        && let Some(target) = parse_scoop_shim_target(&config)
        && target.is_file()
    {
        return Some(target);
    }

    Some(path)
}

#[cfg(target_os = "windows")]
fn parse_scoop_shim_target(config: &str) -> Option<PathBuf> {
    config.lines().find_map(|line| {
        line.trim()
            .strip_prefix("path = \"")
            .and_then(|path| path.strip_suffix('"'))
            .map(PathBuf::from)
    })
}

pub fn devices(adb: PathBuf, cancel: &AtomicBool) -> Result<Vec<DeviceInfo>, String> {
    run_adb(&adb, &["devices", "-l"], cancel).map(|text| parse_devices(&text))
}

pub fn packages(
    (adb, serial): (PathBuf, String),
    cancel: &AtomicBool,
) -> Result<Vec<String>, String> {
    let args = ["-s", &serial, "shell", "pm", "list", "packages", "-3"];
    run_adb(&adb, &args, cancel).map(|s| parse_packages(&s))
}

fn processes(adb: &Path, serial: &str, stop: &AtomicBool) -> Sample {
    let observed_from = Instant::now();
    let ps = |args: &[&str]| run_adb(adb, args, stop).map(|s| parse_processes(&s));
    let result = match ps(&["-s", serial, "shell", "ps", "-A", "-o", "PID,NAME"]) {
        Ok(m) if !m.is_empty() => Ok(m),
        _ => ps(&["-s", serial, "shell", "ps", "-A"]),
    };
    Sample {
        observed_from,
        observed_until: Instant::now(),
        result,
    }
}

#[cfg(all(test, target_os = "linux"))]
fn start_logcat(
    adb: &Path,
    serial: &str,
    buffers: &[LogBuffer],
    id: u64,
    tx: SyncSender<BackendEvent>,
    wake: WakeSignal,
) -> Result<LogcatHandle, String> {
    let child = adb_command(adb)
        .args(logcat_args(serial, buffers))
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(stream(child, id, tx, wake, None))
}

/// Reap independently of blocked readers. Only publish Exited after both
/// readers have sent their final entries, including any pending stderr tail.
pub fn start_logcat_with_scope(
    adb: &Path,
    serial: &str,
    buffers: &[LogBuffer],
    session_id: u64,
    tx: SyncSender<BackendEvent>,
    wake: WakeSignal,
    scope: &CaptureScope,
) -> Result<LogcatHandle, String> {
    let child = adb_command(adb)
        .args(scoped_logcat_args(serial, buffers, scope))
        .spawn()
        .map_err(|e| format!("failed to start adb logcat: {e}"))?;
    let sampler = (!scope.is_dump()).then(|| (adb.to_owned(), serial.to_owned()));
    Ok(stream(child, session_id, tx, wake, sampler))
}

fn stream(
    mut child: Child,
    session_id: u64,
    tx: SyncSender<BackendEvent>,
    wake: WakeSignal,
    sampler: Option<(PathBuf, String)>,
) -> LogcatHandle {
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let handle = LogcatHandle(stopped.clone());
    let entry_wake = wake.coalesced(Duration::from_millis(16));
    let send = move |event| {
        let signal = match &event {
            LogcatEvent::Entry(_) => &entry_wake,
            _ => &wake,
        };
        tx.send((session_id, event))
            .map(|_| signal.notify())
            .is_ok()
    };
    let observer = sampler.map(|(adb, serial)| {
        let (emit, stop) = (send.clone(), stopped.clone());
        thread::spawn(move || {
            while !stop.load(Ordering::Acquire)
                && emit(LogcatEvent::Processes(processes(&adb, &serial, &stop)))
            {
                thread::park_timeout(Duration::from_millis(750));
            }
        })
    });
    let output = send.clone();
    let errors = send.clone();
    let out = thread::spawn(move || {
        output(LogcatEvent::Started);
        read_logcat_stream(BufReader::with_capacity(65536, stdout), |row| {
            output(LogcatEvent::Entry(row.into()));
        })
    });
    let err = thread::spawn(move || {
        read_logcat_stderr(BufReader::new(stderr), |s| {
            errors(LogcatEvent::Stderr(s));
        })
    });
    thread::spawn(move || {
        let mut closed = None;
        let mut error = None;
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Err(e) => error = Some(e.to_string()),
                _ => (),
            }
            if out.is_finished()
                && closed.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(250)
            {
                error = Some("Logcat output ended unexpectedly".into());
            }
            if error.is_some() || stopped.load(Ordering::Acquire) {
                let _ = child.kill();
                break child.wait().ok().and_then(|s| s.code());
            }
            thread::sleep(Duration::from_millis(10));
        };
        stopped.store(true, Ordering::Release);
        if let Some(ps) = observer {
            ps.thread().unpark();
            let _ = ps.join();
        }
        for reader in [out, err] {
            if let Err(e) = reader
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("ADB reader failed")))
            {
                error = Some(e.to_string());
            }
        }
        send(LogcatEvent::Exited { code, error });
    });
    handle
}
#[cfg(test)]
fn logcat_args(serial: &str, buffers: &[LogBuffer]) -> Vec<String> {
    scoped_logcat_args(serial, buffers, &CaptureScope::default())
}

fn scoped_logcat_args(serial: &str, buffers: &[LogBuffer], scope: &CaptureScope) -> Vec<String> {
    let mut buffers = buffers.to_vec();
    LogBuffer::normalize(&mut buffers);
    let mut args: Vec<String> = ["-s", serial, "logcat", "-v", "threadtime"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    args.extend(scope.logcat_args());
    for buffer in buffers {
        args.extend(["-b".to_owned(), buffer.name().to_owned()]);
    }
    args
}
fn read_logcat_stream(reader: impl BufRead, mut on_entry: impl FnMut(LogEntry)) -> io::Result<()> {
    read_bounded_lines(reader, MAX_LINE_BYTES, |line, truncated| {
        let mut line = String::from_utf8_lossy(line);
        // Capture decoding loss before appending the truncation notice turns a
        // borrowed, valid UTF-8 line into an owned string too.
        let invalid_utf8_replaced = matches!(&line, std::borrow::Cow::Owned(_));
        if truncated {
            line.to_mut()
                .push_str(" [truncated: log line exceeded 1 MiB]");
        }
        if let Some(mut entry) = parse_logcat_line(&line) {
            entry.text_loss = Some(TextLoss {
                truncated,
                invalid_utf8_replaced,
            });
            on_entry(entry);
        }
    })
}

fn read_logcat_stderr(reader: impl BufRead, mut on_line: impl FnMut(String)) -> io::Result<()> {
    read_bounded_lines(reader, MAX_STDERR_LINE_BYTES, |line, mut truncated| {
        let decoded = String::from_utf8_lossy(line);
        // Replacement characters can expand invalid UTF-8. Bound decoded bytes
        // too, and pre-size the final string so the suffix cannot double capacity.
        let end = decoded.floor_char_boundary(MAX_STDERR_LINE_BYTES);
        truncated |= end < decoded.len();
        let suffix = if truncated {
            STDERR_TRUNCATION_NOTICE
        } else {
            ""
        };
        let mut text = String::with_capacity(end + suffix.len());
        text.push_str(&decoded[..end]);
        text.push_str(suffix);
        debug_assert!(text.len() <= MAX_STDERR_EVENT_BYTES);
        if !text.trim().is_empty() {
            on_line(text);
        }
    })
}

// Drain an oversized line through its newline before yielding the bounded prefix.

fn read_bounded_lines(
    mut reader: impl BufRead,
    limit: usize,
    mut emit: impl FnMut(&[u8], bool),
) -> io::Result<()> {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = reader
            .by_ref()
            .take(limit as u64 + 1)
            .read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Ok(());
        }
        let truncated = n > limit && !buf.ends_with(b"\n");
        if truncated {
            reader.skip_until(b'\n')?;
        }
        buf.truncate(limit);
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        emit(&buf, truncated);
    }
}
fn run_adb(adb: &Path, args: &[&str], cancel: &AtomicBool) -> Result<String, String> {
    let report = crate::diagnostics::run(
        adb,
        "query",
        args,
        Instant::now() + Duration::from_secs(5),
        16 * 1024 * 1024,
        cancel,
    );
    match report.status {
        "success" if !report.stdout.truncated => Ok(report.stdout.text),
        "success" => Err("ADB response exceeds 16 MiB".into()),
        "timed_out" => Err("ADB timed out after 5 seconds".into()),
        _ => Err(report.error.unwrap_or_else(|| {
            let text = report.stderr.text.trim();
            format!(
                "ADB query failed: {}",
                &text[..text.floor_char_boundary(4096)]
            )
        })),
    }
}
pub(crate) fn adb_command(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}
fn parse_devices(output: &str) -> Vec<DeviceInfo> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with("List of devices") || line.starts_with('*') {
                return None;
            }
            // The serial can contain spaces and overflow adb's 22-byte column.
            // Read the trailing key:value fields backwards up to the state.
            let mut head = line;
            let mut model = None;
            let (serial, state) = if let Some((serial, _)) = line.rsplit_once("no permissions")
                && serial.ends_with(char::is_whitespace)
            {
                (serial.trim_end(), "no permissions")
            } else {
                loop {
                    let (rest, field) = head.rsplit_once(char::is_whitespace)?;
                    let rest = rest.trim_end();
                    if let Some(name) = field.strip_prefix("model:") {
                        model = Some(name.to_owned());
                    } else if !field.contains(':') {
                        break (rest, field);
                    }
                    head = rest;
                }
            };

            let transport = if serial.starts_with("emulator-") {
                "Emulator"
            } else if serial.contains(':') || serial.ends_with("._adb-tls-connect._tcp") {
                "Wi-Fi"
            } else {
                "USB"
            };
            Some(DeviceInfo {
                serial: serial.to_owned(),
                state: state.to_owned(),
                model,
                transport,
            })
        })
        .collect()
}

fn parse_packages(output: &str) -> Vec<String> {
    let mut packages: Vec<_> = output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("package:"))
        .filter_map(|line| line.split_whitespace().next())
        .map(ToOwned::to_owned)
        .collect();
    packages.sort_unstable();
    packages.dedup();
    packages
}

fn parse_processes(output: &str) -> HashMap<u32, Arc<str>> {
    let mut lines = output.lines().filter(|line| !line.trim().is_empty());
    let columns = lines.next().unwrap_or_default().split_whitespace();
    let Some(pid) = columns.clone().position(|s| s == "PID") else {
        return HashMap::new();
    };
    let name = columns
        .clone()
        .position(|s| matches!(s, "NAME" | "CMDLINE" | "ARGS"))
        .unwrap_or_else(|| columns.count() - 1);
    lines
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((
                fields.clone().nth(pid)?.parse().ok()?,
                fields.nth(name)?.into(),
            ))
        })
        .collect()
}

pub fn parse_logcat_line(line: &str) -> Option<LogEntry> {
    if line.trim().is_empty() {
        return None;
    }
    if line.starts_with("---------") {
        return Some(LogEntry::marker(line.trim()));
    }
    Some(threadtime(line.trim_start()).unwrap_or_else(|| LogEntry::unparsed(line)))
}
fn threadtime(line: &str) -> Option<LogEntry> {
    fn word<'a>(s: &mut &'a str) -> Option<&'a str> {
        let (word, rest) = s.split_once(char::is_whitespace)?;
        *s = rest.trim_start();
        Some(word)
    }
    fn digits(s: &str, shape: &[usize], sep: char) -> bool {
        let mut fields = s.split(sep);
        shape.iter().all(|&n| {
            fields
                .next()
                .is_some_and(|s| s.len() == n && s.bytes().all(|b| b.is_ascii_digit()))
        }) && fields.next().is_none()
    }
    let mut rest = line;
    let date = word(&mut rest)?;
    let clock = word(&mut rest)?;
    let (whole, frac) = clock.split_once('.')?;
    if !digits(
        date,
        if date.len() == 10 {
            &[4, 2, 2]
        } else {
            &[2, 2]
        },
        '-',
    ) || !digits(whole, &[2, 2, 2], ':')
        || frac.is_empty()
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let time = line[..line.len() - rest.len()].trim_end();
    let pid = word(&mut rest)?.parse().ok()?;
    let tid = word(&mut rest)?.parse().ok()?;
    let (priority, rest) = rest.split_once(char::is_whitespace)?;
    let level = Level::from_letter(priority.parse().ok()?)?;
    // Preserve threadtime's nonempty tag match. A leading colon can be part
    // of a tag; a lone separator after padding denotes a blank tag.
    let trimmed = rest.trim_start();
    let (tag, msg) = match trimmed.strip_prefix(':').and_then(|s| s.find(':')) {
        Some(i) => (&trimmed[..=i], &trimmed[i + 2..]),
        None => rest.split_once(':')?,
    };
    (!tag.is_empty()).then(|| {
        LogEntry::new(
            time,
            pid,
            tid,
            tag.trim(),
            level,
            msg.strip_prefix(char::is_whitespace).unwrap_or(msg),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_buffers_are_explicit_logcat_arguments() {
        assert_eq!(
            logcat_args("device", &[LogBuffer::System, LogBuffer::Crash]),
            [
                "-s",
                "device",
                "logcat",
                "-v",
                "threadtime",
                "-T",
                "1",
                "-b",
                "system",
                "-b",
                "crash"
            ]
        );
        let args = logcat_args("device", &[LogBuffer::All, LogBuffer::Main]);
        assert_eq!(&args[7..], ["-b", "all"]);
        assert!(!args.iter().any(|arg| arg == "-c"));
        assert_eq!(
            &logcat_args("device", &[])[7..],
            ["-b", "main", "-b", "system", "-b", "crash"]
        );
    }

    #[test]
    fn oversized_stream_line_is_bounded_and_next_line_is_read() {
        let mut input = b"09-06 12:34:56.789 1234 1235 I Tag: ".to_vec();
        input.extend(std::iter::repeat_n(b'x', MAX_LINE_BYTES * 2));
        input.extend_from_slice(b"\n09-06 12:34:56.790 1234 1235 I Tag: next\n");
        let mut entries = Vec::new();
        read_logcat_stream(input.as_slice(), |entry| entries.push(entry)).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[0].message.len() < MAX_LINE_BYTES + 100);
        assert!(entries[0].message.contains("truncated:"));
        assert_eq!(
            entries[0].text_loss,
            Some(TextLoss {
                truncated: true,
                invalid_utf8_replaced: false,
            })
        );
        assert_eq!(entries[1].message.as_ref(), "next");
        assert_eq!(entries[1].text_loss, Some(TextLoss::default()));
    }

    #[test]
    fn consuming_queue_entry_releases_byte_reservation() {
        static BUDGET: LazyLock<QueueBudget> = LazyLock::new(QueueBudget::default);
        let entry = QueuedLogEntry {
            entry: LogEntry::marker("data"),
            received_at: Instant::now(),
            received_unix_ms: Some(1234),
            _permit: BUDGET.reserve(123),
        };
        assert_eq!(entry.received_unix_ms, Some(1234));
        let log = entry.into_inner();
        assert_eq!(BUDGET.state.lock().unwrap().bytes, 0);
        assert_eq!(log.message.as_ref(), "data");
    }

    #[test]
    fn queue_byte_budget_blocks_producer_until_space_is_released() {
        static BUDGET: LazyLock<QueueBudget> = LazyLock::new(QueueBudget::default);
        let full = BUDGET.reserve(QUEUE_BYTES);
        let (tx, rx) = std::sync::mpsc::channel();
        let producer = thread::spawn(move || {
            let permit = BUDGET.reserve(1);
            tx.send(permit).unwrap();
        });
        assert!(matches!(
            rx.recv_timeout(std::time::Duration::from_millis(20)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        drop(full);
        let permit = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert_eq!(BUDGET.state.lock().unwrap().bytes, 1);
        drop(permit);
        producer.join().unwrap();
        assert_eq!(BUDGET.state.lock().unwrap().bytes, 0);
    }

    #[test]
    fn devices_include_transport_and_state() {
        let devices = parse_devices(
            "List of devices attached\nABC123 device product:foo model:Pixel_9 device:foo transport_id:1\n192.168.1.4:5555 unauthorized\n",
        );
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].display_name(), "Pixel 9 · USB");
        assert!(!devices[1].available());
        assert_eq!(devices[1].transport, "Wi-Fi");
    }

    #[test]
    fn mdns_tls_serial_is_wireless_without_a_port() {
        let devices = parse_devices(
            "adb-ABC123-xyz._adb-tls-connect._tcp device product:foo model:Pixel_9 transport_id:2",
        );
        assert_eq!(devices[0].transport, "Wi-Fi");
    }

    #[test]
    fn permission_denial_keeps_the_full_state() {
        let devices = parse_devices(
            "ABC123                 no permissions (user in plugdev group; are your udev rules wrong?); see [http://developer.android.com/tools/device.html]",
        );
        assert_eq!(devices[0].state, "no permissions");
        assert!(!devices[0].available());
    }

    #[test]
    fn padded_device_listing_preserves_spaces_in_serial() {
        let devices =
            parse_devices("Test Phone 1           device usb:1-1 model:Pixel_9 transport_id:3");
        assert_eq!(devices[0].serial, "Test Phone 1");
        assert!(devices[0].available());
        assert_eq!(devices[0].model.as_deref(), Some("Pixel_9"));
    }

    #[test]
    fn package_list_is_sorted_and_deduplicated() {
        assert_eq!(
            parse_packages("package:z.app\npackage:a.app\npackage:z.app\n"),
            ["a.app", "z.app"]
        );
    }

    #[test]
    fn process_table_supports_compact_and_android_ps_headers() {
        let compact = parse_processes("PID NAME\n123 com.example.app\n");
        assert_eq!(
            compact.get(&123).map(AsRef::as_ref),
            Some("com.example.app")
        );

        let full = parse_processes(
            "USER PID PPID VSZ RSS WCHAN ADDR S NAME\nu0_a1 456 1 0 0 0 0 S com.example.app:sync\n",
        );
        assert_eq!(
            full.get(&456).map(AsRef::as_ref),
            Some("com.example.app:sync")
        );
    }

    #[test]
    fn a_current_pid_sample_cannot_name_device_history() {
        let mut names = ProcessNames::default();
        let t = Instant::now();
        names.update_ps(Sample {
            result: Ok(parse_processes("PID NAME\n42 new.owner")),
            observed_from: t,
            observed_until: t,
        });
        for (dump, tail, since, expected) in [
            (false, None, None, Some("new.owner")),
            (true, None, None, None),
            (false, Some("2"), None, None),
            (false, None, Some("123.45"), None),
        ] {
            let scope = CaptureScope::from_inputs(dump, tail, since).unwrap();
            let row = LogEntry::new("", 42, 42, "App", Level::Info, "old row");
            let (log, _) = QueuedLogEntry::from(row).attributed(&mut names, &scope);
            assert_eq!(log.process.as_deref(), expected);
        }
    }

    #[test]
    fn padded_blank_tag_is_still_a_structured_record() {
        for (input, tag, message) in [
            (": retry", "", "retry"),
            (": Lib: error: retry", ": Lib", "error: retry"),
        ] {
            let line = format!("12-17 23:48:33.308  1795  1795 E         {input}");
            let entry = parse_logcat_line(&line).unwrap();
            assert_eq!(entry.pid, 1795);
            assert_eq!(entry.level, Level::Error);
            assert_eq!(entry.tag.as_ref(), tag);
            assert_eq!(entry.message.as_ref(), message);
        }
    }

    #[test]
    fn threadtime_log_is_structured() {
        let entry =
            parse_logcat_line("08-29 15:42:10.123  1234  1260 W MainActivity: request timeout")
                .unwrap();
        assert_eq!(entry.time.as_ref(), "08-29 15:42:10.123");
        assert_eq!(entry.pid, 1234);
        assert_eq!(entry.tid, 1260);
        assert_eq!(entry.level, Level::Warn);
        assert_eq!(entry.tag.as_ref(), "MainActivity");
        assert_eq!(entry.message.as_ref(), "request timeout");
        assert_eq!(entry.text_loss, None);
    }

    #[test]
    fn logcat_stream_replaces_invalid_utf8_and_keeps_reading() {
        let mut input = b"08-29 15:42:10.123  1234  1260 I MainActivity: before\n".to_vec();
        input.extend_from_slice(b"08-29 15:42:10.124  1234  1260 W MainActivity: damaged byte ");
        input.push(0xD5);
        input.extend_from_slice(b"\n08-29 15:42:10.125  1234  1260 I MainActivity: after\n");

        let mut entries = Vec::new();
        read_logcat_stream(input.as_slice(), |entry| entries.push(entry)).unwrap();

        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].message.as_ref(), "before");
        assert!(entries[1].message.contains('\u{FFFD}'));
        assert_eq!(entries[2].message.as_ref(), "after");
        assert_eq!(entries[0].text_loss, Some(TextLoss::default()));
        assert_eq!(
            entries[1].text_loss,
            Some(TextLoss {
                truncated: false,
                invalid_utf8_replaced: true,
            })
        );
        assert_eq!(entries[2].text_loss, Some(TextLoss::default()));
    }

    #[test]
    fn stream_text_loss_is_observed_in_bytes_not_in_message_text() {
        let input = concat!(
            "08-29 15:42:10.123 1234 1260 I Tag: literal ",
            "[truncated: log line exceeded 1 MiB] \u{FFFD}\n",
            "--------- beginning of main\n",
            "unparsed but valid UTF-8 雪\n",
        );
        let mut entries = Vec::new();
        read_logcat_stream(input.as_bytes(), |entry| entries.push(entry)).unwrap();

        assert_eq!(entries.len(), 3);
        assert!(entries[0].message.contains("truncated:"));
        assert!(entries[0].message.contains('\u{FFFD}'));
        assert_eq!(entries[1].kind, crate::model::LogEntryKind::Marker);
        assert_eq!(entries[2].kind, crate::model::LogEntryKind::Unparsed);
        assert!(
            entries
                .iter()
                .all(|entry| entry.text_loss == Some(TextLoss::default()))
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn scoop_shim_points_to_real_adb() {
        assert_eq!(
            parse_scoop_shim_target(
                "path = \"C:\\Users\\me\\scoop\\apps\\adb\\current\\adb.exe\"\n"
            ),
            Some(PathBuf::from(r"C:\Users\me\scoop\apps\adb\current\adb.exe"))
        );
    }

    #[test]
    fn stopping_logcat_process_is_fast_and_idempotent() {
        #[cfg(windows)]
        let child = adb_command(Path::new("ping.exe"))
            .args(["-t", "127.0.0.1"])
            .spawn()
            .unwrap();
        #[cfg(not(windows))]
        let child = adb_command(Path::new("sleep")).arg("30").spawn().unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        let mut handle = stream(child, 1, tx, WakeSignal::default(), None);
        let started = Instant::now();
        handle.stop();
        handle.stop();
        loop {
            let event = rx.recv_timeout(Duration::from_secs(1)).unwrap();
            if matches!(event, (_, LogcatEvent::Exited { .. })) {
                break;
            }
        }
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn logcat_subprocess_streams_entries() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fake_adb = env::temp_dir().join(format!(
            "ciallogcat-fake-adb-{}-{unique}",
            std::process::id()
        ));
        fs::write(
            &fake_adb,
            "#!/bin/sh\nprintf '%s\\n' '08-29 15:42:10.123  1234  1260 I MainActivity: ready'\n",
        )
        .unwrap();
        fs::set_permissions(&fake_adb, fs::Permissions::from_mode(0o700)).unwrap();

        let (event_tx, event_rx) = mpsc::sync_channel(4096);
        let mut handle = start_logcat(
            &fake_adb,
            "test-device",
            &LogBuffer::defaults(),
            7,
            event_tx,
            WakeSignal::default(),
        )
        .unwrap();

        let mut entry = None;
        let mut exited = false;
        while !exited {
            match event_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
                (7, LogcatEvent::Entry(log)) => entry = Some(log.into_inner()),
                (7, LogcatEvent::Exited { .. }) => exited = true,
                _ => {}
            }
        }

        handle.stop();
        fs::remove_file(fake_adb).unwrap();
        assert_eq!(entry.unwrap().message.as_ref(), "ready");
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../tests/support/adb_integration.rs"]
mod integration_tests;
