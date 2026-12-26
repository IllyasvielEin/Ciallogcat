use super::*;
use egui::{Key::*, Modifiers as M};
use ui_test_support::*;

#[test]
fn read_around_an_anchor_and_return_to_the_filtered_view() {
    let mut h = Harness::new(200);
    h.app.cfg.filter.query = "line 11".into();
    h.app.view.schedule(Duration::ZERO);
    h.settle();
    let v = &mut h.app.view;
    let filtered = v.matches.clone();
    v.select(115, false, false);
    v.scroll = 2.5 * (h.app.cfg.row_height + 6.0);
    h.app.context(115);
    assert_eq!(h.app.view.rows(), (65..=165).collect::<Vec<_>>());
    append(&mut h.app, entry("line 112"));
    h.settle();
    assert_eq!(h.app.view.rows().len(), 101);
    h.key(ArrowDown, M::NONE);
    assert_eq!(h.app.view.selected, Some(116));
    h.key(Escape, M::NONE);
    assert!(h.app.view.context.is_none());
    assert_eq!(h.app.view.selected, Some(115));
    assert_eq!(h.app.view.matches, [filtered, vec![200]].concat());
    h.key(Enter, M::COMMAND);
    assert!(h.app.view.context.is_some());
    h.key(End, M::COMMAND);
    assert!(h.app.view.follow);
    assert!(h.app.view.context.is_none());
}

#[test]
fn f8_walks_all_incidents_even_outside_a_filter() {
    let mut h = Harness::new(5);
    for (level, tag, text) in [
        (Level::Error, "AndroidRuntime", "FATAL EXCEPTION: main"),
        (Level::Fatal, "libc", "Fatal signal 11"),
        (Level::Error, "ActivityManager", "ANR in com.test"),
    ] {
        append(&mut h.app, model::LogEntry::new("", 1, 3, tag, level, text));
    }
    h.app.cfg.filter.query = "line".into();
    h.app.view.schedule(Duration::ZERO);
    h.settle();
    assert_eq!(h.app.view.matches.len(), 5);
    for i in [5, 6, 7, 5] {
        h.key(F8, M::NONE);
        assert_eq!(h.app.view.selected, Some(i));
        assert_eq!(h.app.view.context.as_ref().unwrap().origin, i);
        assert!(h.has("日志详情"));
    }
    h.key(Escape, M::NONE);
    assert!(h.app.view.selected.is_none());
    assert_eq!(h.app.view.rows(), &[0, 1, 2, 3, 4]);
}

#[test]
fn f3_uses_whole_message_matches_and_wraps_in_both_directions() {
    let mut h = Harness::new(0);
    let message = format!("{}🚀Abc\r\nabc", "雪".repeat(170));
    append(&mut h.app, entry(message.clone()));
    h.app.cfg.filter.query = "abc".into();
    h.app.view.schedule(Duration::ZERO);
    h.settle();
    h.key(Home, M::NONE);
    wait(&h.ctx, &mut h.app, |app| app.view.hits.ranges.len() == 2);
    for (mods, n) in [(M::NONE, 0), (M::SHIFT, 1), (M::NONE, 0), (M::NONE, 1)] {
        h.key(F3, mods);
        assert_eq!(h.app.view.hits.current, Some(n));
    }
    let v = &h.app.view;
    assert_eq!(
        v.segments
            .iter()
            .map(|r| &message[r.clone()])
            .collect::<String>(),
        message
    );
    assert!(v.segments.iter().all(|r| r.len() <= 512));
    assert_eq!(&message[v.hits.ranges[0].clone()], "Abc");
    assert_eq!(v.hits.ranges[1].end, message.len());
}

#[test]
fn long_details_cap_hits_and_invalidate_on_selection_or_search_change() {
    let mut h = Harness::new(0);
    for text in ["a".repeat(10000), "a雪🚀".repeat(1250)] {
        append(&mut h.app, entry(text));
    }
    h.app.cfg.filter.query = "a".into();
    h.app.view.schedule(Duration::ZERO);
    h.settle();
    h.key(Home, M::NONE);
    wait(&h.ctx, &mut h.app, |a| a.view.hits.capped);
    assert_eq!(h.app.view.hits.ranges.len(), 4096);
    h.key(ArrowDown, M::NONE);
    wait(&h.ctx, &mut h.app, |a| a.view.hits.ranges.len() == 1250);
    assert!(!h.app.view.hits.capped);
    h.app.cfg.filter.query = "🚀".into();
    h.app.view.schedule(Duration::ZERO);
    assert!(h.app.view.hits.ranges.is_empty());
    h.settle();
    wait(&h.ctx, &mut h.app, |a| !a.view.hits.ranges.is_empty());
    assert_eq!(h.app.view.hits.ranges[0], 4..8);
}

#[test]
fn highlight_keeps_cross_boundary_and_zero_width_matches_valid() {
    for (at, part, expected) in [(0, "prefix", "fix"), (6, "后缀", "后")] {
        let job =
            reading_ui::detail_layout(part, at, &[3..9, 9..9], Some(0), &egui::Visuals::dark());
        assert_eq!(job.text, part);
        let highlighted = job
            .sections
            .iter()
            .filter(|s| s.format.background != Color32::TRANSPARENT)
            .map(|s| &part[s.byte_range.start.0..s.byte_range.end.0])
            .collect::<String>();
        assert_eq!(highlighted, expected);
    }
}

#[test]
fn repeated_f8_returns_to_the_original_reading_position() {
    let mut h = Harness::new(300);
    for pid in [1, 2] {
        append(
            &mut h.app,
            model::LogEntry::new(
                "",
                pid,
                pid,
                "AndroidRuntime",
                Level::Error,
                "FATAL EXCEPTION: main",
            ),
        );
    }
    h.settle();
    h.app.view.follow = false;
    h.app.view.restore = Some(120.5 * (h.app.cfg.row_height + 6.0));
    h.paint();
    let original = h.app.view.scroll;
    assert!(original > 100.0 * h.app.cfg.row_height);
    for index in [300, 301] {
        h.key(F8, M::NONE);
        assert_eq!(h.app.view.context.as_ref().unwrap().origin, index);
    }
    h.key(Escape, M::NONE);
    h.paint();
    assert!(h.app.view.context.is_none());
    assert_eq!(h.app.view.scroll, original);
}

#[test]
fn detail_newline_after_a_full_chunk_adds_no_blank_row() {
    let line = "x".repeat(512);
    let message = format!("{line}\ny");
    let rows: Vec<_> = reading_ui::segments(&message)
        .into_iter()
        .map(|range| message[range].trim_end_matches('\n'))
        .collect();
    assert_eq!(rows, [line.as_str(), "y"]);
}
