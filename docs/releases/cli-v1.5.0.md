# Ciallogcat CLI v1.5.0

This release redesigns `ciallogcat-cli` for low-token, high-throughput agent workflows and adds a rebuildable sidecar index for fast filtered queries and crash analysis. It contains **CLI downloads only**; the GUI is released separately as [gui-v1.5.0](https://github.com/IllyasvielEin/ciallogcat/releases/tag/gui-v1.5.0).

## Breaking changes

- Remove the experimental `--transport proto` transport, bundled AOSP protobuf bindings, and arbitrary unknown-extension round-tripping; native captures and offline files now use the streamlined text-based JSONL document format.
- Replace HMAC-signed `c5` cursors, per-record `r3` reference tokens, and local `query.key` files with compact stateless cursors and direct integer `--seq` references (`get --seq N`, `context --seq N`). Earlier cursor/reference tokens and legacy protobuf archives are no longer accepted; re-query or re-capture with v1.5.0.

## New features

- Add explicit offline indexing via `ciallogcat-cli index --file FILE` and `query`/`crashes --index`, while keeping offline queries side-effect-free by default.
- Live sessions (`start`) now incrementally maintain a private `0600` `capture.idx` sidecar inside the `0700` session directory so the first query is immediately accelerated; missing, stale, or corrupted indexes fall back safely to sequential scanning.
- `start` now creates a private temporary session directory automatically when `--session-dir` is omitted and returns an initial reusable `mark` cursor directly in its JSON response.
- Add `--fields` column projection on JSON `query` responses and `crashes --all` for full-boundary crash aggregation.

## Improvements

- Support `--flag=value` syntax across CLI options, including values starting with `--` (such as `--query=--timeout`).
- Slim default JSON query responses by omitting redundant per-record reference tokens and empty fields; in a 100-record benchmark, JSON output shrank by ~81% in bytes (~90% fewer `o200k_base` tokens).
- Include actionable recovery hints on structured stderr errors (such as `cursor_mismatch` and existing `--session-dir` collisions).
- Update the embedded `ciallogcat-cli skill` guide (`skills/ciallogcat-cli/SKILL.md`) to match the v1.5.0 workflow.

## Performance improvements

- Speed up sparse filtered queries (`--query`, prefixed `--regex`, `--min-level`, `--tag`, `--pid`, `--package`, time windows) and `crashes --all` by **157×–236×** on a 200,000-line (59 MiB) Android logcat archive with a warm sidecar index (paired 7-round median: 309–316 ms down to 1.3–2.0 ms).
- Speed up unindexed sequential scans by **3.5×–3.6×** and 200,000-line capture throughput by **22.6×** on the same host benchmark. Dense full-archive exports remain bounded by output volume and pipe bandwidth.

## Bug fixes

- `crashes --all` now shares one collector across page boundaries so Java stack traces crossing scan-page limits no longer degrade to `unknown exception`.
- `crashes --package PKG` now attributes cross-process `ActivityManager` ANRs and `DEBUG` native tombstones after collecting incidents, instead of dropping them during pre-filtering.
- `context --seq N --same-pid` now warns or preserves tombstone attribution context when targeting cross-PID native crashes.
- Indexed `crashes` with time windows now preserve `time_unavailable` semantics, and indexed paginated `--package` queries count `package_unresolved` warnings strictly within each returned page.

## Validation and downloads

Automated checks cover Linux/Windows CLI and core tests (including 45 black-box v2 CLI contract tests), strict Clippy, headless release builds, and Linux/Windows packaging. The Ubuntu 24.04 CLI DEB is verified for installation, linkage, and removal in a clean container. Validation uses mock ADB fixtures and recorded Android log corpora; real-device USB testing across OEM builds remains separate.

Downloads: Linux x86_64 tar.gz, Windows x86_64 ZIP, Ubuntu 24.04 amd64 DEB, and three SHA-256 files (six assets). Install ADB separately. This CLI release does not change the repository Latest marker.
