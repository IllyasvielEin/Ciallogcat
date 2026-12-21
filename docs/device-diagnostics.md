# Read-only device diagnostics

Run the read-only probe set through `ciallogcat::diagnostics::collect` and
`ciallogcat-cli diagnose`. It does not run during normal capture unless the
caller requests it. Real-device/OEM validation remains outstanding; the current
evidence is bounded subprocess mock coverage on Linux.

```sh
ciallogcat-cli diagnose --serial DEVICE_SERIAL
ciallogcat-cli diagnose --serial DEVICE_SERIAL --buffers events,radio \
  --timeout-ms 10000 --probe-timeout-ms 2000 --max-output-bytes 16384
ciallogcat-cli diagnose --help
```

The fixed probe list, in execution order, is:

| Probe | Read-only ADB request after `-s SERIAL` |
| --- | --- |
| `adb_features` | `features` |
| `logcat_help` | `shell -T -n 'exec logcat --help'` |
| `buffer_sizes` | `shell -T -n 'exec logcat -b BUFFER … -g'` |
| `statistics` | `shell -T -n 'exec logcat -b BUFFER … -S'` |
| `prune_rules` | `shell -T -n 'exec logcat -b BUFFER … -p'` |
| `android_sdk` | `shell -T -n 'getprop ro.build.version.sdk'` |
| `android_release` | `shell -T -n 'getprop ro.build.version.release'` |
| `build_fingerprint` | `shell -T -n 'getprop ro.build.fingerprint'` |

The command list is closed. There is no arbitrary command option, no `setprop`,
and no `-c`, `-G`, or `-P` mutation. Remote command words are fixed literals or
typed buffer names. Serial is a separate host ADB argument, never part of the
remote shell command. `-n` disconnects stdin; `-T` disables a PTY. Selected
buffers default to `main,system,crash`; accepted names match capture, including
`all` alone. Prune output can describe daemon-wide policy even when buffers are
selected; it is retained as returned, without inferring per-buffer policies.

## Interpreting the report

The `device_diagnostics` JSON object reports the serial, requested buffers,
host time, elapsed time, deadlines, cancellation, byte caps and eight
`observations`. Each observation includes the fixed arguments, whether the
probe was attempted, status, process exit information when available and
both output streams. A failed probe leaves the other observations available.

Each stream preserves a prefix as `text` plus `retained_bytes` and
`observed_bytes`. Check `truncated`, `lossy_utf8`, `eof` and `read_error`
before relying on it. A timeout can end a probe before the pipe reaches EOF.
The collector keeps draining after the retention cap and enforces both the
per-probe and overall deadlines.

`shell_v2` summarizes the features response as `advertised`,
`not_advertised` or `unknown`. `complete` requires all probes to succeed with
complete, untruncated, lossless output. A partial report can still identify
a permission error or a device log buffer limit. Device buffer sizes and
desktop memory retention are independent.

In the desktop app, open device diagnostics to run, cancel, repeat or copy
the report. Check the displayed serial after changing devices. Review
fingerprints, package names and log statistics before sharing.
