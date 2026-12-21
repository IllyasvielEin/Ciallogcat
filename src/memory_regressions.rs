//! Cross a filter generation and a retention boundary while older chunks are shared.
use super::*;
use ui_test_support::*;

#[test]
fn incremental_filter_keeps_publishing_while_new_batches_arrive() {
    let mut h = Harness::new(0);
    let row = entry("message");
    for _ in 0..14000 {
        h.app.view.entries.push(row.clone());
    }
    let mut count = 0;
    for _ in 0..4 {
        h.app.poll(&h.ctx);
        let v = &mut h.app.view;
        assert!(v.busy());
        assert!(v.matches.len() > count && v.matches.len() <= count + 2048);
        count = v.matches.len();
        for _ in 0..200 {
            v.entries.push(row.clone());
        }
    }
    h.settle();
    assert_eq!(h.app.view.matches, (0..14800).collect::<Vec<_>>());
}

#[test]
fn latest_filter_wins_over_an_older_large_snapshot_and_over_clear() {
    let mut h = Harness::new(0);
    let messages = [entry("first"), entry("second")];
    for i in 0..15000 {
        h.app.view.entries.push(messages[i % 2].clone());
    }
    for q in ["first", "second"] {
        h.app.cfg.filter.query = q.into();
        h.app.view.schedule(Duration::ZERO);
        h.app.poll(&h.ctx);
    }
    h.settle();
    assert_eq!(
        h.app.view.matches,
        (1..15000).step_by(2).collect::<Vec<_>>()
    );
    h.app.view.schedule(Duration::ZERO);
    h.app.poll(&h.ctx);
    h.app.clear();
    append(&mut h.app, entry("second"));
    h.settle();
    assert_eq!(h.app.view.matches, [0]);
}

#[test]
fn trim_preserves_absolute_row_identity_fractional_scroll_and_only_visible_selection() {
    let mut h = Harness::new(0);
    let row = entry("y".repeat(65536));
    for _ in 0..300 {
        append(&mut h.app, row.clone());
    }
    h.settle();
    let v = &mut h.app.view;
    v.select(0, false, false);
    v.select(295, false, true);
    let snapshot = v.entries.clone();
    let stride = h.app.cfg.row_height + 6.0;
    v.scroll = stride * 120.0 + 0.5;
    v.schedule(Duration::ZERO);
    v.poll(&h.ctx, &h.app.cfg.filter);
    h.app.draft = 1;
    h.app.apply_budget();
    assert_eq!(h.app.cfg.memory_limit_mib, 16);
    let v = &h.app.view;
    assert!(v.entries.memory_bytes() <= 16 * MIB * 9 / 10);
    assert!(v.base > 0);
    assert_eq!(v.restore, Some((120 - v.base) as f32 * stride + 0.5));
    assert_eq!(snapshot.len(), 300);
    assert_eq!(v.entries[0].provenance.unwrap().seq, v.base as u64 + 1);
    h.settle();
    let v = &h.app.view;
    assert_eq!(v.selected, Some(295));
    assert_eq!(v.selection.indices().collect::<Vec<_>>(), [295]);
    assert_eq!(v.matches, (v.base..300).collect::<Vec<_>>());
    assert_eq!(
        h.app.snapshot().end.scope.omitted_before,
        Some(v.base as u64)
    );
}

#[test]
fn cancelled_budget_edits_do_not_apply_and_reopening_uses_committed_limit() {
    let mut h = Harness::new(2);
    h.app.page = 2;
    h.action(Action::Settings);
    h.app.draft = 16;
    h.paint();
    h.label("取消修改");
    assert_eq!(h.app.draft, 300);
    h.app.draft = 120;
    h.key(egui::Key::Escape, egui::Modifiers::NONE);
    h.action(Action::Settings);
    assert_eq!(h.app.draft, 300);
    h.app.draft = 140;
    h.paint();
    h.label("应用预算");
    assert_eq!(h.app.cfg.memory_limit_mib, 140);
    h.app.draft = 8192;
    h.app.apply_budget();
    assert_eq!(h.app.cfg.memory_limit_mib, 4096);
}
