# Ciallogcat GUI v1.5.0

This release aligns the desktop viewer with the streamlined v1.5.0 shared core and consolidates background workers and UI workflows while keeping all desktop features intact. It contains **GUI downloads only**; the CLI is released separately as [cli-v1.5.0](https://github.com/IllyasvielEin/ciallogcat/releases/tag/cli-v1.5.0).

## Breaking changes

- Remove legacy experimental protobuf and arbitrary unknown-extension storage compatibility from the shared core document codec; offline open/save/export uses the streamlined native text-based JSONL format shared with CLI v1.5.0.

## Improvements

- Unify background copy, detail-search, and file I/O worker lifecycles and streamline the desktop application state machine without removing live capture, filtering, retention budgets, multi-row selection/copy, F3/F8 navigation, diagnostics, localization, themes, or shortcuts.
- Benefit from the faster shared core text parsing, capture pipeline, and JSONL document codec introduced in v1.5.0.

## Versions

This release is **gui-v1.5.0** and contains only GUI downloads. CLI is released separately as [cli-v1.5.0](https://github.com/IllyasvielEin/ciallogcat/releases/tag/cli-v1.5.0); the internal core package is 1.5.0. The GUI DEB package remains `ciallogcat`.

## Validation and downloads

The release pipeline verifies Linux/Windows GUI and core tests, strict Clippy, release builds, binary version smoke checks, native X11 window startup smoke, and Ubuntu 24.04 container DEB installation/removal. Native interactive desktop UX, IME, and real Android device runs remain outside automated CI.

Downloads: Linux x86_64 tar.gz, Windows x86_64 ZIP, Ubuntu 24.04 x86_64 DEB, and three matching SHA-256 files (six assets). Install ADB separately. This stable GUI release updates Latest.
