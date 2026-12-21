# Native JSONL documents

The CLI and desktop app share the schema in [document.rs](../src/document.rs).
Every line is a UTF-8 JSON object with `schema_version: 3` and a `type`. The
writer appends LF. The 8 MiB line limit includes that delimiter. A file has
one header, zero or more records, and one final footer. Missing or duplicate
footers, trailing lines, invalid record types and inconsistent identities are
errors. A running session exposes a bounded prefix through `status.json`. Use
`--session-dir` to read it before the footer is available.

## Header

`type: "document"` identifies a new `artifact_id` and its capture `session_id`.
Both are nonzero UUIDs. Every export gets a fresh artifact ID and records the
previous ID in `derived_from_artifact`. The session and record sequences persist.

The `source` object stores the ADB device serial, `kind: "adb"`, the requested
buffer list, `transport_format: "threadtime"` and the device history request.
`capture_scope.mode` is `follow` or `dump`. The optional `start` describes a
`tail` count or a `since` device time. A missing scope uses the default follow
request. Host budgets and device diagnostics are optional. Requested buffers
describe the command as a whole. A row has no inferred buffer ID.

## Records

- All records carry a positive, strictly increasing integer `seq`, `message`
  and `provenance`. The latter repeats `session_id` and `seq` and records a
  positive stream `segment` and spawn `attempt` with `attempt >= segment`.
  `observed_unix_ms` is an optional host receive time. Gaps in sequence
  numbers are legal, for example after filtering.
- An `entry` includes `device_time.text` as reported by logcat, PID, TID,
  level letter and tag. `process` may provide a name and observation source.
  The device timestamp may lack a year or time zone. Query time windows use
  the host observation, so they work independently of the device clock.
- An `event` has a nonempty `event_kind`, normally `logcat_marker`.
  `unparsed` retains other unrecognized text. Neither has structured log
  fields. Consumers should preserve these messages when no field filter applies.
- The optional `text_loss` object records `truncated` and
  `invalid_utf8_replaced` independently. Missing information differs from
  two observed false flags. The archive contains the resulting text.
- Unknown top-level record keys are rejected. The codec serializes the
  supported fields. Preserve the original archive if byte identity matters.

## Footer and coverage

`type: "artifact_end"` requires `finalized: true`, a matching artifact ID,
`record_count` and the actual `first_seq` and `last_seq`. Both endpoints are
null for zero rows. The desktop loader checks the entire sequence and count.
A bounded CLI page describes the evidence examined within its scan budget.

`scope` describes the input range, count and any known `omitted_before`.
A `retained` snapshot contains that entire range. A `filtered` export carries a
filter description and may contain any ordered subset, including zero records.
Further filtering combines the previous selection and the new one with `and`.
Saving a filtered document again preserves its original coverage.

`capture` describes the producer state, known gaps, attempts, recent
observations and stop reason. Its completeness is `unknown` or `partial`.
Finalization confirms file structure only. Device ring-buffer turnover,
reconnects, local budget eviction and filtering can all limit evidence.
Treat the document and optional [query index](agent-query.md) as sensitive.
