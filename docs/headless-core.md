# Headless shared core

The package `ciallogcat-core` exposes the Rust library `ciallogcat`. Both the
desktop binary and `ciallogcat-cli` use it. Package selection keeps windowing,
fonts, file dialogs and GPU dependencies out of headless builds.

```sh
cargo check --locked -p ciallogcat-core --lib
cargo test --locked -p ciallogcat-core -p ciallogcat-cli --all-targets
cargo tree --locked -p ciallogcat-cli -e normal
```

## Capture ownership

1. Discover the executable and authorized devices through `adb`. Choose typed
   buffers and build a validated `capture_scope::CaptureScope`. The history
   request and the host's memory or capture budgets are independent.
2. Maintain a `session::Session` for the lifetime of the document. Call
   `begin_attempt(&buffers, &scope)` before spawning, then `stream_started()`
   on confirmed start. Each observation uses that session’s current sequence,
   attempt and segment. Assign the
   next record identity as each row is admitted. Retain the allocator across
   retries, pauses, local clears and eviction.
3. Use `adb::start_logcat_with_scope` with a bounded event channel and a
   `WakeSignal`. The stream owns the child, text reader and process sampling.
   Drain messages on wake. If a consumer limits work per frame, schedule
   another drain when it reaches its limit. A wake can cover many records.
4. Request stop with the handle, then keep consuming until termination.
   `capture_controller` coordinates GUI retries. `capture_facts` tracks
   observations and gaps across attempts. The CLI additionally records
   shutdown outcomes, publishes watermarks and owns session index files.
5. Run `diagnostics` explicitly for [read-only probes](device-diagnostics.md).
   Device diagnostics can contain sensitive properties and statistics.

## Retention and files

`log_store::LogStore` shares retained chunks between snapshots, tracks the
estimated row memory cost and provides incident positions. The front end
chooses when to trim. Shared snapshots can keep old chunks alive. Use sequence
numbers for persistent references and table indices only within the current view.

`filter` compiles the shared text search and applies structured criteria.
`process_names` resolves sampled names and lifecycle observations. Missing
names remain unknown. `incident` recognizes candidate crash lines. Grouping,
paging, projection, text rendering and the optional sidecar belong to the CLI.

Use `document::load` for a bounded complete file or its line codec for
streaming. `document::write_snapshot` preserves sequence identities and
selection provenance. `file_io::write_new_file` publishes a completed sibling
temporary file without clobbering a destination that appeared during save.

See [the native schema](native-format.md), [CLI reference](cli.md) and
[headless tests](../tests/headless_core.rs) for executable examples.
