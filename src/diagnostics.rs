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
    // Wait for both pipes even if the direct child has already exited.
    // A descendant can keep either descriptor open until the probe deadline.
    let mut collect = || -> io::Result<_> {
        let mut child = adb_command(adb).args(args).spawn()?;
        let mut out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        loop {
            let progress = result.stdout.read(&mut out, cap) | result.stderr.read(&mut err, cap);
            if result.stdout.eof && result.stderr.eof {
                match child.try_wait() {
                    Ok(Some(status)) => return Ok(status),
                    Err(e) => result.error = Some(e.to_string()),
                    Ok(None) => (),
                }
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
                return child.wait();
            }
            if !progress {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    match collect() {
        Ok(status) => {
            result.exit = Some(Exit {
                code: status.code(),
                success: status.success(),
                description: status.to_string(),
            })
        }
        Err(e) => result.error = Some(e.to_string()),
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
    // Anchor complete statements. A quoted example or arbitrary device serial
    // must not turn a transport error into a permission or capability claim.
    static CAUSES: std::sync::LazyLock<regex::RegexSet> = std::sync::LazyLock::new(|| {
        regex::RegexSet::new([
            concat!(
                r"^(?:failed to get feature set: )?(?:device '.*' not found|device offline|",
                r"device still connecting|device unauthorized\.|no devices/emulators found|",
                r"more than one device/emulator|transport disconnected)$"
            ),
            concat!(
                r"^(?:failed to .*: )?(?:permission denied|operation not permitted|",
                r"not authorized|unauthorized|insufficient permissions)$"
            ),
            r"^(?:failed to .*: )?(?:not supported|inaccessible or not found|command not found)$",
            r"^(?:(?:unknown|unrecognized|invalid|unsupported) option|unknown command)(?:[ :]|$)",
        ])
        .unwrap()
    });
    let mut status = "unknown";
    for output in [&result.stderr, &result.stdout] {
        for line in complete_error_lines(output).lines() {
            let line = line.trim().to_ascii_lowercase();
            let msg = ["adb: ", "logcat: ", "getprop: "]
                .iter()
                .find_map(|prefix| line.strip_prefix(prefix))
                .unwrap_or(&line);
            let msg = msg.strip_prefix("error: ").unwrap_or(msg);
            match CAUSES.matches(msg).iter().next() {
                Some(0) => return "unknown",
                Some(1) => status = "permission_denied",
                Some(_) if status == "unknown" => status = "unsupported",
                _ => (),
            }
        }
    }
    status
}
