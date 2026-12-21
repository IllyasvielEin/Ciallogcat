//! Bounded, read-only device queries. Both streams are drained independently.
//! Never wait for EOF on a pipe inherited by a descendant after cancellation.
use crate::{adb::adb_command, capture_facts::unix_ms, model::LogBuffer};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(Serialize, Default)]
pub(crate) struct Output {
    #[serde(skip)]
    bytes: Vec<u8>,
    pub text: String,
    retained_bytes: usize,
    observed_bytes: u64,
    pub truncated: bool,
    lossy_utf8: bool,
    eof: bool,
    read_error: Option<String>,
}
impl Output {
    fn read(&mut self, pipe: &mut impl PollPipe, cap: usize) -> bool {
        if self.eof || self.read_error.is_some() {
            return false;
        }
        let mut buf = [0; 8192];
        let result = pipe.available().and_then(|n| match n {
            Some(0) => Ok(Some(0)),
            Some(n) => pipe.read(&mut buf[..n.min(8192)]).map(Some),
            None => Ok(None),
        });
        match result {
            Ok(Some(0)) => self.eof = true,
            Ok(Some(n)) => {
                self.observed_bytes += n as u64;
                self.bytes
                    .extend_from_slice(&buf[..n.min(cap - self.bytes.len())]);
                return true;
            }
            Ok(None) => (),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(e) => self.read_error = Some(e.to_string()),
        }
        false
    }
    fn finish(&mut self) {
        self.retained_bytes = self.bytes.len();
        self.truncated = self.observed_bytes > self.bytes.len() as u64;
        self.text = String::from_utf8(std::mem::take(&mut self.bytes)).unwrap_or_else(|e| {
            self.lossy_utf8 = true;
            String::from_utf8_lossy(e.as_bytes()).into_owned()
        });
    }
}
trait PollPipe: Read {
    fn available(&self) -> io::Result<Option<usize>>;
}
#[cfg(unix)]
impl<T: Read + std::os::fd::AsFd> PollPipe for T {
    fn available(&self) -> io::Result<Option<usize>> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let n = poll(
            &mut [PollFd::new(self, PollFlags::IN)],
            Some(&Timespec::default()),
        )?;
        Ok((n != 0).then_some(8192))
    }
}
#[cfg(windows)]
impl<T: Read + std::os::windows::io::AsRawHandle> PollPipe for T {
    fn available(&self) -> io::Result<Option<usize>> {
        use std::ptr::null_mut;
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;
        let mut n = 0;
        // SAFETY: the owned child pipe and the output pointer are live for the call.
        if unsafe {
            PeekNamedPipe(
                self.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut n,
                null_mut(),
            )
        } != 0
        {
            return Ok((n > 0).then_some(n as usize));
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(109) {
            Ok(Some(0))
        } else {
            Err(e)
        }
    }
}
#[derive(Serialize)]
struct Exit {
    code: Option<i32>,
    success: bool,
    description: String,
}
#[derive(Default, Serialize)]
pub(crate) struct Probe {
    probe: &'static str,
    pub status: &'static str,
    arguments: Vec<String>,
    attempted: bool,
    exit: Option<Exit>,
    pub stdout: Output,
    pub stderr: Output,
    pub error: Option<String>,
    started_unix_ms: Option<u64>,
    finished_unix_ms: Option<u64>,
    elapsed_ms: u128,
}
pub(crate) fn run(
    adb: &Path,
    probe: &'static str,
    args: &[&str],
    deadline: Instant,
    cap: usize,
    cancel: &AtomicBool,
) -> Probe {
    let start = Instant::now();
    let mut result = Probe {
        probe,
        arguments: args.iter().map(|s| s.to_string()).collect(),
        started_unix_ms: unix_ms(),
        ..Default::default()
    };
    let stop = || {
        if cancel.load(Ordering::Relaxed) {
            Some("cancelled")
        } else if Instant::now() >= deadline {
            Some("timed_out")
        } else {
            None
        }
    };
    if let Some(reason) = stop() {
        result.status = reason;
        return result;
    }
    result.attempted = true;
    match adb_command(adb).args(args).spawn() {
        Err(e) => result.error = Some(e.to_string()),
        Ok(mut child) => {
            let mut out = child.stdout.take().unwrap();
            let mut err = child.stderr.take().unwrap();
            loop {
                let progress =
                    result.stdout.read(&mut out, cap) | result.stderr.read(&mut err, cap);
                match child.try_wait() {
                    Ok(Some(exit)) if result.stdout.eof && result.stderr.eof => {
                        result.exit = Some(Exit {
                            code: exit.code(),
                            success: exit.success(),
                            description: exit.to_string(),
                        });
                        break;
                    }
                    Err(e) => result.error = Some(e.to_string()),
                    _ => (),
                }
                if let Some(reason) = stop() {
                    result.status = reason;
                }
                if !result.status.is_empty()
                    || result.error.is_some()
                    || result.stdout.read_error.is_some()
                    || result.stderr.read_error.is_some()
                {
                    let _ = child.kill();
                    if let Ok(exit) = child.wait() {
                        result.exit = Some(Exit {
                            code: exit.code(),
                            success: exit.success(),
                            description: exit.to_string(),
                        });
                    }
                    break;
                }
                if !progress {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
    result.stdout.finish();
    result.stderr.finish();
    if result.status.is_empty() {
        result.status = classify(&result);
    }
    result.finished_unix_ms = unix_ms();
    result.elapsed_ms = start.elapsed().as_millis();
    result
}

pub fn collect(
    adb: &Path,
    serial: &str,
    buffers: &[LogBuffer],
    timeout: Duration,
    probe_timeout: Duration,
    cap: usize,
    cancel: &AtomicBool,
) -> Value {
    let start = Instant::now();
    let started = unix_ms();
    let deadline = start + timeout;
    let flags = buffers
        .iter()
        .map(|b| format!(" -b {}", b.name()))
        .collect::<String>();
    // Only typed buffer names enter shell text. The serial remains a separate argv word.
    let probes = [
        ("adb_features", "features"),
        ("logcat_help", "exec logcat --help"),
        ("buffer_sizes", &format!("exec logcat{flags} -g")),
        ("statistics", &format!("exec logcat{flags} -S")),
        ("prune_rules", &format!("exec logcat{flags} -p")),
        ("android_sdk", "getprop ro.build.version.sdk"),
        ("android_release", "getprop ro.build.version.release"),
        ("build_fingerprint", "getprop ro.build.fingerprint"),
    ];
    let records = probes.map(|(name, cmd)| {
        let features = ["-s", serial, cmd];
        let args = &["-s", serial, "shell", "-T", "-n", cmd];
        run(
            adb,
            name,
            if cmd == "features" { &features } else { args },
            deadline.min(Instant::now() + probe_timeout),
            cap,
            cancel,
        )
    });
    let success = |s: &Output| s.eof && !s.truncated && !s.lossy_utf8;
    let f = &records[0];
    let shell = if f.status != "success" || !success(&f.stdout) || f.stdout.text.trim().is_empty() {
        "unknown"
    } else if f
        .stdout
        .text
        .split(|c: char| c == ',' || c.is_whitespace())
        .any(|t| t == "shell_v2")
    {
        "advertised"
    } else {
        "not_advertised"
    };
    let complete = records
        .iter()
        .all(|p| p.status == "success" && success(&p.stdout) && success(&p.stderr));
    json!({"type":"device_diagnostics","schema_version":1,"serial":serial,"requested_buffers":buffers,
        "started_unix_ms":started,"finished_unix_ms":unix_ms(),"elapsed_ms":start.elapsed().as_millis(),
        "timeout_ms":timeout.as_millis(),"probe_timeout_ms":probe_timeout.as_millis(),
        "max_output_bytes_per_stream":cap,"max_json_bytes":probes.len()*2*cap*6+262144,
        "shell_v2":shell,"complete":complete,"cancelled":cancel.load(Ordering::Relaxed),
        "deadline_exceeded":Instant::now()>=deadline,"observations":records})
}

fn complete_error_lines(output: &Output) -> &str {
    if output.eof && !output.truncated {
        return &output.text;
    }
    // A retained prefix can end halfway through a statement. Only LF-terminated
    // lines establish a cause unless the entire stream reached EOF unchanged.
    output
        .text
        .rfind('\n')
        .map_or("", |end| &output.text[..=end])
}

fn classify(result: &Probe) -> &'static str {
    if result.error.is_some()
        || result.stdout.read_error.is_some()
        || result.stderr.read_error.is_some()
    {
        return "unknown";
    }
    let Some(exit) = &result.exit else {
        return "unknown";
    };
    if exit.success {
        return "success";
    }
    let stderr = complete_error_lines(&result.stderr).to_ascii_lowercase();
    let stdout = complete_error_lines(&result.stdout).to_ascii_lowercase();
    let messages = stderr.lines().chain(stdout.lines()).map(|line| {
        let line = line.trim();
        let message = ["adb: ", "logcat: ", "getprop: "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix))
            .unwrap_or(line);
        message.strip_prefix("error: ").unwrap_or(message)
    });
    // Host transport failures say nothing about the remote probe's permission
    // or options. Match the outer structure: a serial may itself contain quotes
    // and error phrases. `features` can wrap the same error in another prefix.
    if messages.clone().any(|message| {
        let message = message
            .strip_prefix("failed to get feature set: ")
            .unwrap_or(message);
        (message.starts_with("device '") && message.ends_with("' not found"))
            || matches!(
                message,
                "device offline"
                    | "device still connecting"
                    | "device unauthorized."
                    | "no devices/emulators found"
                    | "more than one device/emulator"
                    | "transport disconnected"
            )
    }) {
        return "unknown";
    }
    let mut status = "unknown";
    for message in messages {
        // Accept a whole reason or the final reason of a failure statement,
        // e.g. `logcat: failed to read statistics: Permission denied`.
        let cause = message
            .strip_prefix("failed to ")
            .and_then(|failure| failure.rsplit_once(": ").map(|(_, cause)| cause))
            .unwrap_or(message);
        if matches!(
            cause,
            "permission denied"
                | "operation not permitted"
                | "not authorized"
                | "unauthorized"
                | "insufficient permissions"
        ) {
            return "permission_denied";
        }
        if matches!(
            cause,
            "not supported" | "inaccessible or not found" | "command not found"
        ) || [
            "unknown option",
            "unrecognized option",
            "invalid option",
            "unsupported option",
            "unknown command",
        ]
        .iter()
        .any(|reason| {
            message
                .strip_prefix(reason)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with([' ', ':']))
        }) {
            status = "unsupported";
        }
    }
    status
}
