//! Local, bounded Android log capture and evidence queries.
mod capture;
mod query;
mod query_filter;
mod session_management;
mod text_output;

use ciallogcat::{
    adb,
    capture_facts::unix_ms,
    capture_scope::{CaptureScope, parse_buffers},
    document,
    model::LogBuffer,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Error>;
#[derive(Debug)]
struct Error {
    code: &'static str,
    message: String,
    exit: i32,
}
fn error(code: &'static str, message: impl ToString, exit: i32) -> Error {
    Error {
        code,
        message: message.to_string(),
        exit,
    }
}
fn usage(message: impl ToString) -> Error {
    error("invalid_arguments", message, 2)
}
fn invalid(message: impl ToString) -> Error {
    error("invalid_source", message, 3)
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        error("io_error", e, 5)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        invalid(e)
    }
}

fn now() -> u64 {
    unix_ms().unwrap_or_default()
}
fn signal() -> Result<Arc<AtomicBool>> {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::Release))
        .map_err(|e| error("signal_error", e, 5))?;
    Ok(cancel)
}
fn new_file(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.write(true).create_new(true).open(path)
}
fn emit(value: &impl Serialize) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    Ok(())
}

const HELP: &str = "ciallogcat-cli COMMAND [OPTIONS]
  devices      List ADB devices
  diagnose     Report read-only device and buffer diagnostics
  capture      Write a bounded native JSONL document
  start        Start a private session and return session_dir and mark
  status       Read published progress
  stop         Request cooperative shutdown
  index        Build a private offline index
  query        Page through records or stream all matches
  crashes      Group Java, native and ANR evidence
  get          Retrieve one complete record by sequence
  context      Inspect neighbors around a sequence
  skill        Print the matching agent guide
Use COMMAND --help for flags. Both --key=value and --key value work.
Agent loop: start, reproduce, query --cursor MARK, crashes, context --seq N, stop.";
fn help(cmd: &str) -> Result<()> {
    let detail=match cmd{
        "help"|"--help"|"-h"=>return writeln!(io::stdout(),"{HELP}").map_err(Into::into),
        "devices"=>"[--adb PATH]",
        "diagnose"=>"--serial S [--adb PATH] [--buffers LIST] [--timeout-ms 10000] [--probe-timeout-ms 2000] [--max-output-bytes 16384]",
        "start"|"capture"=>"--serial S [--adb PATH] [--transport text] [--buffers main,system,crash] [--dump] [--tail N | --since DEVICE_TIME]
  [--duration-secs 600] [--max-bytes 1073741824] [--max-entries 10000000]
  capture [--output NEW_FILE|-]     start [--session-dir NEW_DIR]",
        "status"=>"--session-dir DIR",
        "stop"=>"--session-dir DIR [--wait-secs 10] [--force] (administrative closure only, no PID signals)",
        "index"=>"--file FILE",
        "get"=>"--seq N [--view decoded|stored] [--text-offset 0]",
        "context"=>"--seq N [--before 10] [--after 10] [--same-pid] [--fields LIST]",
        "query"|"crashes"=>"[--cursor TOKEN] [--mode snapshot|tail] [--start-at end] [--wait-ms N] [--all] [--index]
  [--limit N] [--query STR] [--regex] [--ignore-case] [--min-level V|D|I|W|E|F]
  [--tag STR] [--tag-exclude STR] [--pid N] [--tid N] [--package PKG]
  [--since TIME] [--until TIME] [--time-basis received|device] (RFC3339 or age, e.g. 5m)",
        "skill"=>"",
        _=>return Err(usage("unknown command")),
    };
    let mut out = io::stdout().lock();
    writeln!(out, "ciallogcat-cli {cmd} {detail}")?;
    if matches!(cmd, "query" | "context" | "crashes" | "get") {
        writeln!(
            out,
            "  (--file FILE | --session-dir DIR) [--max-response-bytes 65536]"
        )?;
        if cmd != "get" {
            writeln!(
                out,
                "  [--max-scan-records 100000] [--max-scan-bytes 16777216] [--preview-bytes 512]"
            )?;
        }
    }
    if cmd == "query" {
        writeln!(out,"  [--format json|jsonl|text] [--fields seq,level,tag,message] (default limit 100)
  text: [--display-time received|device|both] [--timezone local|utc] [--time-format readable|epoch|rfc3339] [--process-width 32]")?;
    }
    Ok(())
}

#[derive(Default)]
struct Args(BTreeMap<String, String>);
impl Args {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut flags = Self::default();
        while let Some(arg) = args.next() {
            let (name, v) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
            let name = if name == "-h" { "--help" } else { name };
            let Some(key) = name.strip_prefix("--") else {
                return Err(usage(format!("expected option, found {arg}")));
            };
            let value = if matches!(
                key,
                "help" | "force" | "all" | "ignore-case" | "regex" | "same-pid" | "dump" | "index"
            ) {
                if v.is_some() {
                    return Err(usage(format!("{name} takes no value")));
                }
                String::new()
            } else {
                v.map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| usage(format!("missing value for {name}")))?
            };
            if flags.0.insert(key.into(), value).is_some() {
                return Err(usage(format!("duplicate {name}")));
            }
        }
        Ok(flags)
    }
    fn take(&mut self, key: &str) -> Option<String> {
        self.0.remove(key)
    }
    fn has(&mut self, key: &str) -> bool {
        self.take(key).is_some()
    }
    fn required(&mut self, key: &str) -> Result<String> {
        self.take(key)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| usage(format!("provide --{key}")))
    }
    fn number(&mut self, key: &str, default: u64, min: u64, max: u64) -> Result<u64> {
        let Some(s) = self.take(key) else {
            return Ok(default);
        };
        s.parse::<u64>()
            .ok()
            .filter(|n| !s.starts_with('+') && (min..=max).contains(n))
            .ok_or_else(|| usage(format!("--{key} expects {min}..={max}")))
    }
    fn choice(&mut self, key: &str, options: &str) -> Result<String> {
        let value = self
            .take(key)
            .unwrap_or_else(|| options.split('|').next().unwrap().into());
        if !options.split('|').any(|v| v == value) {
            return Err(usage(format!("--{key} expects {options}")));
        }
        Ok(value)
    }
    fn done(&self) -> Result<()> {
        if let Some(k) = self.0.keys().next() {
            return Err(usage(format!("unexpected option --{k}")));
        }
        Ok(())
    }
}

fn execute() -> Result<()> {
    let mut args = std::env::args();
    let cmd = args.nth(1).unwrap_or_else(|| "help".into());
    let mut a = Args::parse(args)?;
    if a.has("help") || matches!(&*cmd, "help" | "-h" | "--help") {
        return help(&cmd);
    }
    match cmd.as_str() {
        "skill" => {
            a.done()?;
            io::stdout().write_all(include_bytes!("../../skills/ciallogcat-cli/SKILL.md"))?;
            Ok(())
        }
        "version" | "--version" => {
            a.done()?;
            emit(&json!({"type":"version","version":env!("CARGO_PKG_VERSION")}))
        }
        "get" | "context" | "query" | "crashes" | "index" => query::run(&cmd, a),
        "stop" | "status" => session_management::manage(&cmd, a),
        "devices" | "diagnose" | "capture" | "start" | "__worker" => {
            let path = a.take("adb").map(PathBuf::from);
            if cmd != "devices" && cmd != "diagnose" {
                a.choice("transport", "text")?;
            }
            let find = || {
                path.or_else(adb::find_adb)
                    .ok_or_else(|| error("adb_unavailable", "provide --adb PATH", 4))
            };
            if cmd == "devices" {
                a.done()?;
                let devices = adb::devices(&find()?).map_err(|e| error("adb_error", e, 4))?;
                return emit(&json!({"type":"devices","devices":devices}));
            }
            let serial = a.required("serial")?;
            if serial.len() > 1024
                || serial.starts_with('-')
                || serial.chars().any(char::is_control)
            {
                return Err(usage("invalid device serial"));
            }
            let buffers = parse_buffers(
                &a.take("buffers")
                    .unwrap_or_else(|| "main,system,crash".into()),
            )
            .map_err(usage)?;
            if cmd == "diagnose" {
                let timeout = Duration::from_millis(a.number("timeout-ms", 10000, 1, 60000)?);
                let per_probe =
                    Duration::from_millis(a.number("probe-timeout-ms", 2000, 1, 60000)?);
                let cap = a.number("max-output-bytes", 16384, 1, 65536)?;
                a.done()?;
                let cancel = signal()?;
                emit(&ciallogcat::diagnostics::collect(
                    &find()?,
                    &serial,
                    &buffers,
                    timeout,
                    per_probe,
                    cap as usize,
                    &cancel,
                ))?;
                if cancel.load(Ordering::Acquire) {
                    return Err(error("interrupted", "diagnostics cancelled", 130));
                }
                return Ok(());
            }
            let scope = CaptureScope::from_inputs(
                a.has("dump"),
                a.take("tail").as_deref(),
                a.take("since").as_deref(),
            )
            .map_err(usage)?;
            let config = capture::Config {
                serial,
                buffers,
                scope,
                duration_secs: a.number("duration-secs", 600, 1, 86400)?,
                max_entries: a.number("max-entries", 10_000_000, 1, 10_000_000)?,
                max_bytes: a.number("max-bytes", 1 << 30, 8192, 1 << 30)?,
                adb: find()?,
            };
            capture::execute(&cmd, a, config)
        }
        _ => Err(usage(format!("unknown command: {cmd}"))),
    }
}
pub fn run() -> i32 {
    if let Err(e) = execute() {
        let hint = match e.code {
            "cursor_mismatch" | "stale_cursor" | "invalid_cursor" => {
                "Reuse the original filters and source, restart without --cursor or reuse a fresh mark."
            }
            "session_exists" => "Omit --session-dir or choose a new directory.",
            "invalid_source" => {
                "Check the native capture and its footer. For live data use --session-dir."
            }
            "adb_error" | "adb_unavailable" => {
                "Run devices --adb PATH and check USB authorization."
            }
            _ => "Run ciallogcat-cli COMMAND --help for valid options.",
        };
        let _ = writeln!(
            io::stderr(),
            "{}",
            json!({"type":"error","error":{"code":e.code,"message":e.message,"hint":hint}})
        );
        return e.exit;
    }
    0
}
