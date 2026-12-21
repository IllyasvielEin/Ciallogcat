use super::*;
use egui::{Key::*, Modifiers as M};
use ui_test_support::*;

#[test]
fn switching_input_popups_and_choosing_a_suggestion_does_not_select_underlying_logs() {
    let mut h = Harness::new(5);
    h.key(End, M::NONE);
    for id in [
        "message_filter",
        "message_filter",
        "package_filter",
        "message_filter",
    ] {
        h.focus(id);
        assert!(egui::Popup::is_id_open(
            &h.ctx,
            egui::Id::new(id).with("choices")
        ));
        assert_eq!(h.has("timeout"), id == "message_filter");
        assert_eq!(h.has("com.example.app"), id == "package_filter");
        assert_eq!(h.app.view.selected, Some(4));
    }
    h.label("timeout");
    assert_eq!(h.app.cfg.filter.query, "timeout");
    assert!(!egui::Popup::is_any_open(&h.ctx));
    h.focus("package_filter");
    h.label("com.example.app");
    assert_eq!(h.app.cfg.filter.package, "com.example.app");
    h.focus("package_filter");
    h.label("全部进程");
    assert!(h.app.cfg.filter.package.is_empty());
}

#[test]
fn focused_input_keeps_edit_shortcuts_and_escape_before_row_navigation() {
    let mut h = Harness::new(5);
    h.key(Home, M::NONE);
    h.key(F, M::COMMAND);
    assert!(h.ctx.text_edit_focused());
    h.frame(vec![egui::Event::Text("line".into())]);
    h.key(ArrowDown, M::NONE);
    h.key(A, M::COMMAND);
    h.key(F8, M::NONE);
    assert_eq!(h.app.cfg.filter.query, "line");
    assert_eq!(h.app.view.selection.indices().collect::<Vec<_>>(), [0]);
    h.key(Escape, M::NONE);
    assert!(!egui::Popup::is_any_open(&h.ctx));
    assert_eq!(h.app.view.selected, Some(0));
    h.key(Escape, M::NONE);
    assert_eq!(h.app.view.selected, None);
    h.frame(vec![
        egui::Event::Key {
            key: Slash,
            pressed: true,
            physical_key: None,
            repeat: false,
            modifiers: M::NONE,
        },
        egui::Event::Text("/".into()),
    ]);
    assert_eq!(h.app.cfg.filter.query, "line");
    assert!(h.ctx.text_edit_focused());
}

#[test]
fn history_keeps_entered_text_exact_and_clear_is_explicit() {
    let mut h = Harness::new(0);
    h.focus("message_filter");
    h.frame(vec![egui::Event::Text(" request timeout ".into())]);
    h.key(Enter, M::NONE);
    assert_eq!(
        h.app.cfg.filter_history,
        [" request timeout ", "timeout", "fatal"]
    );
    h.focus("message_filter");
    h.label("清空历史");
    assert!(h.app.cfg.filter_history.is_empty());
    assert_eq!(h.app.cfg.filter.query, " request timeout ");
}

#[test]
fn save_filter_can_cancel_and_upsert_a_named_multifield_preset() {
    let mut h = Harness::new(1);
    for (method, tag) in [(0, "discard"), (1, "OkHttp"), (2, "Input")] {
        h.app.dialog = Some(Dialog::SaveFilter);
        h.app.focus_input = true;
        h.app.preset = "Network".into();
        h.app.cfg.filter.tag_include = tag.into();
        h.app.cfg.filter.case_sensitive = true;
        h.paint();
        if method == 0 {
            h.key(Escape, M::NONE);
            assert!(h.app.cfg.saved_filters.is_empty());
        } else {
            if method == 1 {
                h.label("保存");
            } else {
                h.key(Enter, M::NONE);
            }
            assert_eq!(h.app.cfg.saved_filters.len(), 1);
            assert_eq!(h.app.cfg.saved_filters[0].filter, h.app.cfg.filter);
        }
        assert!(h.app.dialog.is_none());
    }
}
