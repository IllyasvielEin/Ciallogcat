# ciallogcat-cli

The standalone CLI captures Android logcat, reads native JSONL and locates
evidence by sequence number. It runs without a display. Only commands that
talk to a device need Android platform-tools and USB or network authorization.

```text
ciallogcat-cli COMMAND [OPTIONS]

  devices    List connected devices and their authorization state
  diagnose   Inspect device features and log buffers
  capture    Write a bounded JSONL recording
  start      Start a private session and return session_dir and mark
  status     Read published progress
  stop       Request shutdown and check finalization
  index      Build an offline search index
  query      Page through previews or stream matching rows
  crashes    Group Java crashes, native crashes and ANRs
  get        Retrieve a complete entry by sequence number
  context    Inspect nearby evidence
  skill      Print the agent guide

Run COMMAND --help for flags or --version for the package version.
Value options accept --key=value and --key value, including --query=--timeout.
```

## Install and build

Use the Linux x86_64 tarball, Debian package or Windows x86_64 zip from the CLI
release. To build from source, run `cargo build --locked --release -p ciallogcat-cli`
and put the release executable on your PATH. Get the bundled agent guide with
`ciallogcat-cli skill`. The command prints the same Markdown shipped in the archive.

## Inspect a device

```text
ciallogcat-cli devices [--adb PATH]
```

Pick the exact serial of a device in state `device`. Supply `--adb` explicitly
or let discovery try `CIALLOGCAT_ADB`, `ADB`, SDK roots, PATH and user SDK folders.

```text
ciallogcat-cli diagnose --serial SERIAL [--adb PATH] [--buffers LIST]
  [--timeout-ms 10000] [--probe-timeout-ms 2000] [--max-output-bytes 16384]
```

The eight read-only probes report stdout, stderr, exit status, truncation and
timing separately. Each timeout accepts 1–60,000 ms. The output cap applies
per stream per probe and accepts 1–65,536 bytes. Check `complete` and individual
observations even on a successful command.

## Capture

```text
ciallogcat-cli capture --serial SERIAL [--adb PATH] [--output NEW_FILE|-]
  [--buffers main,system,crash] [--dump] [--tail N | --since DEVICE_TIME]
  [--duration-secs 600] [--max-bytes 1073741824] [--max-entries 10000000]
  [--transport text]
```

```sh
ciallogcat-cli capture --serial "$SERIAL" --dump --tail 5000 --output run.jsonl
ciallogcat-cli query --file run.jsonl --min-level E --limit 10
```

The default destination is stdout. A named output must be new. Capture writes
its final status to stderr. Keep these streams separate. The only supported
transport is text threadtime. Select a comma-separated subset of `main`,
`system`, `crash`, `events` and `radio`, or choose `all` alone.

- Follow starts at the last line by default. `--tail N` starts from the last
  1–2,147,483,647 records. `--since` passes a device clock value such as
  `'10-23 12:34:56.123'`, `'2025-10-23 12:34:56.123'` or `1761220800.123`.
- `--dump` ends when the selected history is exhausted. A bare dump requests
  all available history. Device buffers can already have dropped older data.
- The first host limit stops capture. Duration accepts 1–86,400 seconds, size
  8,192–1,073,741,824 bytes including the footer, and entries 1–10,000,000.
  Interrupted captures drain briefly within the limits. Inspect `reason`,
  `discarded_entries`, `stream_interruptions` and `shutdown.footer_write`.

## Run a session

```text
ciallogcat-cli start --serial SERIAL [--adb PATH] [--session-dir NEW_DIR] [--start-id UUID]
  [--buffers main,system,crash] [--dump] [--tail N | --since DEVICE_TIME]
  [--duration-secs 600] [--max-bytes 1073741824] [--max-entries 10000000]
  [--transport text]
```

Save the absolute `session_dir` and `mark` returned by `start`. The default
is a new private temporary directory. A supplied path must not already exist.
The worker appends `logs.jsonl`, maintains `capture.idx` and publishes a
consistent boundary in `status.json`. Unix directory and file modes are 0700
and 0600. Keep the directory until you have finished inspecting the evidence.
Treat logs, process names, diagnostics and indexes as sensitive data.

```text
ciallogcat-cli status --session-dir DIR
```

```text
ciallogcat-cli stop --session-dir DIR [--if-session-id UUID] [--if-start-id UUID]
  [--wait-secs 10] [--force]
```

Pass the `session_id` from `start` to `--if-session-id` to prevent cleanup
from stopping a different session at the same path. If the caller may time out
before receiving that ID, supply a fresh UUID to `--start-id` and reuse it with
`--if-start-id` during cleanup. All supplied IDs must match the published status.
The wait range is 1–30 seconds. A stale
heartbeat leaves the worker state unknown. If normal shutdown times out,
`--force` freezes the last published prefix as `abandoned`. It never signals
a PID from disk. Check `worker_exit_confirmed` before assuming cleanup succeeded.

## Read and search

```text
ciallogcat-cli query (--file FILE | --session-dir DIR)
  [--query STR] [--regex] [--ignore-case] [--min-level V|D|I|W|E|F]
  [--tag STR] [--tag-exclude STR] [--pid N] [--tid N] [--package PKG]
  [--since TIME] [--until TIME] [--time-basis received|device]
  [--cursor TOKEN] [--mode snapshot|tail] [--start-at end] [--wait-ms N]
  [--limit 100] [--index] [--fields seq,level,tag,message] [--format json|jsonl|text] [--all]
  [--max-response-bytes 65536] [--max-scan-records 100000] [--max-scan-bytes 16777216]
  [--preview-bytes 512]
  Text options [--display-time received|device|both] [--timezone local|utc]
               [--time-format readable|epoch|rfc3339] [--process-width 32]
```

Choose a native file with a valid footer or a session directory. A snapshot
keeps its initial upper bound. A session tail can advance to newer published
records. `--start-at end` creates a filter-neutral mark for the next action.
A tail can wait up to 60,000 ms. Follow `next_cursor` while `has_more` is true,
including after an empty page. Keep the source, command and filters unchanged
after scanning. A filter mismatch returns `cursor_mismatch`. Restart from the
original mark or omit the cursor to begin again.

Search is a case-sensitive message substring by default. `--regex` accepts
Rust regex syntax. `--ignore-case` affects the message. Tag constraints are
case-sensitive substrings. Text filters accept up to 4,096 UTF-8 bytes each.
A package includes its main process, colon suffixes and Android app zygote.
Process names come from lifecycle messages or recent process samples. A
`package_unresolved` warning suggests checking PID or tag directly.

Query time bounds are inclusive at `--since` and exclusive at `--until`.
Use RFC 3339 with an explicit offset or an integer age ending in `s`, `m`,
`h` or `d`. The first page fixes the relative clock. The default received time
comes from the host. Threadtime device text has no absolute timezone or year.
A range requiring an unavailable clock returns `time_unavailable`.

### Output and limits

Default JSON returns up to 100 previews, with a configurable limit of 1–1,000.
The response includes `artifact_id`, `records`, `complete`, `has_more`,
`next_cursor`, `warnings`, `scan` and `evidence`. Completion covers the selected
boundary only. Check the source status for known gaps. A preview may be cut
short to fit the response. Use `get` for the complete record.

`--fields` projects exactly the requested comma-separated keys. Choose from
`seq`, `level`, `tag`, `message`, `pid`, `tid`, `time`, `observed_unix_ms`, `kind`,
`process`, `process_source`, `text_loss`, `message_bytes`, `preview_truncated`,
`segment` and `attempt`. Unavailable projected values are null.

| Budget | Range |
| --- | --- |
| Response bytes | 8,192–1,048,576 |
| Scan records | 1–1,000,000 |
| Scan bytes | 8,388,609–67,108,864 |
| Message preview bytes | 0–16,384 |

For a stream, select `--format jsonl` or `--format text`. Both emit a summary
on stderr. `--all` scans the entire boundary and defaults to JSONL. Record and
byte budgets split the scan into pages. Each page flushes streaming output
while crash grouping continues across pages. `scan.pages` counts nonempty
pages of decoded records. Unprojected JSONL contains full native rows.
Text output supports readable or absolute
received time and a process column of 0–4,096 cells. A width of 0 disables
truncation. The device clock is shown as the original text.

```text
ciallogcat-cli index --file FILE
```

Offline reads are side-effect free unless you request `index` or pass
`--index` to `query` or `crashes`. These use `FILE.idx` next to the input.
Session queries use `capture.idx` automatically. The index is disposable.
Unsupported filters and unusable indexes fall back to scanning the source.
The CLI checks source identity, length and modification time before trusting
the index. Rebuild with `index` after replacing the input.

## Investigate incidents

```text
ciallogcat-cli crashes (--file FILE | --session-dir DIR) [--all] [--index]
  [--package PKG] [--limit 20] [--query STR] [--regex] [--ignore-case]
  [--min-level V|D|I|W|E|F] [--tag STR] [--tag-exclude STR] [--pid N] [--tid N]
  [--since TIME] [--until TIME] [--time-basis received|device]
  [--cursor TOKEN] [--mode snapshot|tail] [--start-at end] [--wait-ms N]
  [--max-response-bytes 65536] [--max-scan-records 100000] [--max-scan-bytes 16777216]
  [--preview-bytes 512]
```

Use `crashes --all` for complete grouping across page boundaries. The group
limit is 1–200. Check `groups_truncated` before treating the list as exhaustive.
Package filtering happens after linking Java, ANR and native tombstone evidence.
Other row filters can remove related lines. Group signatures use evidence
before display clipping. The collector keeps up to 240 bytes per text excerpt.
`--preview-bytes` can further limit the headline, cause and stack frames.
Groups are diagnostic hints.

```text
ciallogcat-cli context (--file FILE | --session-dir DIR) --seq N
  [--before 10] [--after 10] [--same-pid] [--fields LIST]
  [--max-response-bytes 65536] [--max-scan-records 100000] [--max-scan-bytes 16777216]
  [--preview-bytes 512]
```

Request 0–100 neighbors on each side. The target is always included. Check
`partial_before` and `partial_after`. Remove `--same-pid` when a native crash
involves a separate tombstone writer.

```text
ciallogcat-cli get (--file FILE | --session-dir DIR) --seq N
  [--view decoded|stored] [--text-offset 0] [--max-response-bytes 65536]
```

Concatenate `record_json_chunk` and pass `next_text_offset` back to `--text-offset`
until `complete`. Offsets are UTF-8 bytes. Decode the assembled JSON once.
The default view normalizes the record. The stored view reads the source line.

```text
ciallogcat-cli skill
```

## Migrating query callers

Keep the artifact ID with the integer `seq`. Use `first_seq` from an incident
group to call `context` or `get` on the same source. Start pagination again
when changing versions. Cursors contain plain local progress and confer no
access rights. Queries do not need a writable config directory or signing key.
Only native schema 3 text recordings are supported.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Command succeeded. Check diagnostic and completeness fields. |
| 2 | Invalid command, option, filter or value |
| 3 | Invalid source, session, sequence, time basis or cursor |
| 4 | ADB discovery, launch or stream failure |
| 5 | File, record, signal setup or output failure |
| 6 | Deadline or cleanup timeout |
| 130 | Interrupted foreground command |

On failure inspect the final JSON error on stderr for `error.code`,
`error.message` and `error.hint`. Capture may also emit its final status.

## Validation and packaging

```sh
cargo test --locked -p ciallogcat-core -p ciallogcat-cli --all-targets
cargo clippy --locked -p ciallogcat-core -p ciallogcat-cli --all-targets -- -D warnings
python3 -B -m unittest discover -s examples -p 'test_*.py'
```

The CLI archive includes the executable, license, this manual, the agent
query guide and the skill. The source repository also contains a Python
example that invokes the command you supply after `--`.
