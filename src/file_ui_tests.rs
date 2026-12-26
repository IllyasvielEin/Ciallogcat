use super::*;
use std::fs;

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ciallogcat-file-ui-{}",
            ciallogcat::session::SessionId::new_v4()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

use crate::ui_test_support::*;

fn make(dir: &Directory, n: usize) -> PathBuf {
    let mut h = Harness::new(n);
    h.app.diagnostics.report = Some(json!({"serial":"fake","complete":true}));
    let path = dir.0.join(format!("logs-{n}.jsonl"));
    h.app.submit_file(Save, path.clone());
    h.settle();
    assert!(path.exists(), "{:?}", h.app.notice);
    path
}

fn read(path: PathBuf) -> Document {
    open(path, 64 * MIB, &AtomicBool::new(false))
        .unwrap()
        .unwrap()
        .1
}

#[test]
fn snapshots_freeze_rows_filter_and_identity_across_live_and_offline_exports() {
    let dir = Directory::new();
    let path = make(&dir, 5);
    let original = read(path.clone());
    assert_eq!(
        original.header.source.device_diagnostics.unwrap()["serial"],
        "fake"
    );
    let mut h = Harness::new(0);
    h.app.submit_file(Open, path);
    h.settle();
    assert!(!h.app.view.follow);
    assert_eq!(h.app.view.entries.len(), 5);
    assert_eq!(
        h.app.view.entries[2].provenance,
        original.entries[2].provenance
    );
    h.app.cfg.filter.query = "line [13]".into();
    h.app.cfg.filter.regex = true;
    h.app.view.schedule(Duration::ZERO);
    h.settle();
    let out = dir.0.join("selected.jsonl");
    h.app.submit_file(Export, out.clone());
    h.app.cfg.filter.query = "log line 4".into();
    h.settle();
    let selected = read(out.clone());
    assert_eq!(selected.end.scope.kind, "filtered");
    assert_eq!(selected.end.scope.filter.unwrap()["query"], "line [13]");
    assert_eq!(selected.end.scope.source_record_count, 5);
    assert_eq!(
        selected.header.derived_from_artifact,
        Some(original.header.artifact_id)
    );
    assert_eq!(selected.header.session_id, original.header.session_id);
    assert_ne!(selected.header.artifact_id, original.header.artifact_id);
    assert_eq!(
        selected
            .entries
            .iter()
            .map(|e| e.provenance.unwrap().seq)
            .collect::<Vec<_>>(),
        [2, 4]
    );
    h.action(Action::CloseFile);
    assert!(h.app.view.entries.is_empty());
    h.app.submit_file(Open, out);
    h.settle();
    let copy = dir.0.join("offline-copy.jsonl");
    h.app.submit_file(Save, copy.clone());
    h.settle();
    let resaved = read(copy);
    assert_eq!(resaved.end.scope.kind, "filtered");
    assert_eq!(resaved.entries.len(), 2);
}

#[test]
fn live_export_excludes_later_rows_and_other_device_diagnostics() {
    let dir = Directory::new();
    let mut h = Harness::new(4);
    h.app.diagnostics.report = Some(json!({"serial":"not-selected"}));
    h.app.cfg.filter.query = "line 1".into();
    h.app.view.schedule(Duration::ZERO);
    assert!(!h.app.file_allowed(Export));
    h.settle();
    let path = dir.0.join("live.jsonl");
    h.app.submit_file(Export, path.clone());
    append(&mut h.app, entry("line 1 too"));
    h.app.cfg.filter = FilterSpec::default();
    h.settle();
    let saved = read(path);
    assert_eq!(saved.entries.len(), 1);
    assert_eq!(saved.entries[0].provenance.unwrap().seq, 2);
    assert_eq!(saved.end.scope.source_record_count, 4);
    assert!(saved.header.source.device_diagnostics.is_none());
    assert_eq!(h.app.view.entries.len(), 5);
}

#[test]
fn malformed_oversized_and_cancelled_imports_preserve_the_current_view() {
    let dir = Directory::new();
    let good = make(&dir, 4);
    let bad = dir.0.join("truncated.jsonl");
    let mut bytes = fs::read(&good).unwrap();
    bytes.truncate(bytes.len() - 20);
    fs::write(&bad, bytes).unwrap();
    let mut h = Harness::new(2);
    let source = h.app.live.source.session.id();
    h.app.submit_file(Open, bad.clone());
    h.settle();
    assert_eq!(h.app.files.retry, Some(Open));
    assert_eq!(h.app.files.path, bad.display().to_string());
    h.label("修改路径重试…");
    assert_eq!(h.app.dialog, Some(Dialog::Path(Open)));
    h.key(egui::Key::Escape, egui::Modifiers::NONE);
    assert!(h.app.dialog.is_none());
    h.app.submit_file(Open, good.clone());
    h.app.files.cancel();
    h.settle();
    assert!(h.app.files.retry.is_none() && h.app.files.candidate.is_none());
    assert!(open(good.clone(), 1, &AtomicBool::new(false)).is_err());
    assert!(open(good, 64 * MIB, &AtomicBool::new(true)).is_err());
    assert_eq!(h.app.view.entries.len(), 2);
    assert_eq!(source, h.app.live.source.session.id());
}

#[test]
fn replacement_demands_confirmation_and_only_commits_after_a_successful_save() {
    let dir = Directory::new();
    let good = make(&dir, 7);
    let contents = fs::read(&good).unwrap();
    let mut h = Harness::new(3);
    for mode in ["cancel", "exists", "save"] {
        h.app.submit_file(Open, good.clone());
        h.settle();
        assert_eq!(h.app.dialog, Some(Dialog::Replace));
        assert_eq!(h.app.view.entries.len(), 3);
        if mode == "cancel" {
            h.label("取消");
            assert!(h.app.files.candidate.is_none());
        } else {
            h.label("保存后打开…");
            assert_eq!(h.app.dialog, Some(Dialog::Path(SaveFirst)));
            let dst = if mode == "exists" {
                good.clone()
            } else {
                dir.0.join("backup.jsonl")
            };
            h.app.submit_file(SaveFirst, dst.clone());
            h.settle();
            if mode == "exists" {
                assert_eq!(h.app.files.retry, Some(Save));
                assert_eq!(fs::read(&dst).unwrap(), contents);
            } else {
                assert_eq!(read(dst).entries.len(), 3);
                assert_eq!(h.app.view.entries.len(), 7);
                assert_eq!(h.app.files.opened.as_ref().unwrap().0, good);
                return;
            }
        }
        assert_eq!(h.app.view.entries.len(), 3);
        assert!(h.app.files.opened.is_none());
    }
}

#[test]
fn dropping_a_single_file_and_keyboard_open_follow_the_same_validation_path() {
    #[derive(Debug)]
    struct Dropped(PathBuf);
    impl egui::DroppedFile for Dropped {
        fn path(&self) -> &std::path::Path {
            &self.0
        }
        fn bytes(&self) -> Result<Vec<u8>, String> {
            unreachable!("read via the file worker")
        }
    }
    let dir = Directory::new();
    let good = make(&dir, 3);
    let file = Arc::new(Dropped(good.clone()));
    let mut h = Harness::new(0);
    h.input(egui::RawInput {
        dropped_files: vec![file.clone(), file.clone()],
        ..Default::default()
    });
    assert!(!h.app.files.busy());
    assert!(h.app.notice.is_some());
    h.input(egui::RawInput {
        dropped_files: vec![file],
        ..Default::default()
    });
    h.settle();
    assert_eq!(h.app.view.entries.len(), 3);
    h.key(egui::Key::O, egui::Modifiers::COMMAND);
    h.paint();
    h.frame(vec![egui::Event::Text(good.display().to_string())]);
    h.key(egui::Key::Enter, egui::Modifiers::NONE);
    h.settle();
    assert_eq!(h.app.dialog, Some(Dialog::Replace));
    h.label("直接替换");
    h.settle();
    assert_eq!(h.app.files.opened.as_ref().unwrap().0, good);
}

#[test]
fn a_loaded_file_cannot_be_silently_trimmed_by_a_smaller_budget() {
    let mut h = Harness::new(1);
    let row = entry("x".repeat(100_000));
    for _ in 0..170 {
        append(&mut h.app, row.clone());
    }
    h.app.files.opened = Some((PathBuf::from("loaded.jsonl"), h.app.snapshot()));
    h.app.draft = 16;
    h.app.apply_budget();
    h.settle();
    assert_eq!(h.app.view.entries.len(), 171);
    assert_eq!(h.app.cfg.memory_limit_mib, 300);
    assert!(h.app.notice.is_some());
}

#[test]
fn save_then_open_finishes_when_the_live_reader_drains_without_rows() {
    let dir = Directory::new();
    let good = make(&dir, 3);
    let backup = dir.0.join("empty.jsonl");
    let mut h = Harness::new(0);
    h.app.choose("dev".into());
    let live = &mut h.app.live;
    let id = live.ctrl.poll(Instant::now(), true).unwrap();
    live.ctrl.started(id, Instant::now());
    let source = &mut live.source;
    source.buffers = h.app.cfg.buffers.clone();
    source
        .session
        .begin_attempt(&source.buffers, &source.scope)
        .unwrap();
    source.session.stream_started().unwrap();

    h.app.submit_file(Open, good.clone());
    h.settle();
    h.label("保存后打开…");
    assert!(h.app.live.ctrl.is_stopping());
    h.app.live.ctrl.exited(id, String::new(), Instant::now());
    h.app.live.source.session.exited(Some(0), "");
    h.settle();
    assert_eq!(h.app.dialog, Some(Dialog::Path(SaveFirst)));
    h.app.files.path = backup.display().to_string();
    h.paint();
    h.label("保存");
    h.settle();
    assert_eq!(h.app.dialog, None, "{:?}", h.app.notice);
    assert_eq!(h.app.files.opened.as_ref().unwrap().0, good);
    assert!(read(backup).entries.is_empty());
}
