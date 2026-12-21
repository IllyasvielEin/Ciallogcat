use super::*;
use egui::{Key, Modifiers as M};
use ui_test_support::*;

#[test]
fn copy_is_explicit_tracks_visible_selection_and_respects_text_focus() {
    let mut h = Harness::new(10);
    h.key(Key::Home, M::NONE);
    h.key(Key::ArrowDown, M::SHIFT);
    h.frame(vec![egui::Event::Copy]);
    assert_eq!(
        h.copied,
        [(0..2)
            .map(|i| h.app.view.entries[i].to_string())
            .collect::<Vec<_>>()
            .join("\n")]
    );
    h.focus("message_filter");
    h.frame(vec![egui::Event::Copy]);
    assert_eq!(h.copied.len(), 1);
    h.key(Key::Escape, M::NONE);
    h.app.cfg.filter.query = "line 1".into();
    h.app.view.schedule(Duration::from_millis(50));
    h.frame(vec![egui::Event::Copy]);
    assert_eq!(h.copied.len(), 1);
    h.settle();
    h.key(Key::C, M::COMMAND);
    assert_eq!(h.copied.last().unwrap(), &h.app.view.entries[1].to_string());
}

#[test]
fn ready_large_copy_needs_a_second_click_and_selection_change_cancels_it() {
    let mut h = Harness::new(250);
    for cancel in [true, false] {
        h.key(Key::A, M::COMMAND);
        h.frame(vec![egui::Event::Copy]);
        assert!(h.app.view.copy.pending());
        wait(&h.ctx, &mut h.app, |a| a.view.copy.ready.is_some());
        h.paint();
        assert!(h.copied.is_empty());
        if cancel {
            h.key(Key::Home, M::NONE);
            assert!(h.app.view.copy.ready.is_none());
        } else {
            h.label("复制已准备好");
            assert_eq!(h.copied.len(), 1);
            assert_eq!(h.copied[0].lines().count(), 250);
            assert!(h.copied[0].ends_with("log line 249"));
        }
    }
}

#[test]
fn copy_never_splits_an_oversized_message_or_selection() {
    let mut logs = LogStore::default();
    logs.push(entry("雪".repeat(copy::MAX_BYTES / 3)));
    logs.push(entry("🚀".repeat(copy::MAX_BYTES / 8)));
    let build = |indices: Vec<usize>, cancelled| {
        copy::build(
            (logs.clone(), indices, Language::En),
            &AtomicBool::new(cancelled),
        )
    };
    assert!(build(vec![0], false).is_err());
    assert!(build(vec![1, 1], false).is_err());
    assert!(build(vec![1], true).is_err());
    assert_eq!(build(vec![1], false).unwrap(), logs[1].to_string());
}
