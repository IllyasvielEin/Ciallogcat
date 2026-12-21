use super::*;
use egui::{Key, Modifiers as M, PointerButton as Button, accesskit::Role};
use ui_test_support::*;

#[test]
fn virtualized_table_reports_full_dimensions_and_addresses_visible_rows() {
    let mut h = Harness::new(5000);
    for width in [1280.0, 900.0, 1280.0] {
        h.size.x = width;
        h.paint();
        let table = h.nodes.iter().find(|n| n.role() == Role::Table).unwrap();
        assert_eq!(
            (table.row_count(), table.column_count()),
            (Some(5001), Some(6))
        );
        assert!(table.is_multiselectable());
        let cells: Vec<_> = h.nodes.iter().filter(|n| n.role() == Role::Cell).collect();
        let headers: Vec<_> = h
            .nodes
            .iter()
            .filter(|n| n.role() == Role::ColumnHeader)
            .collect();
        assert_eq!(headers.len(), 6);
        assert!(!cells.is_empty() && cells.len() < 300);
        for c in cells {
            assert!(c.column_index().unwrap() < 6);
            assert!(c.row_index().unwrap() > 0);
            assert_eq!(c.described_by().len(), 1);
            let r = c.bounds().unwrap();
            assert!(r.x1 > r.x0 && r.y1 > r.y0);
        }
    }
    h.key(Key::Home, M::NONE);
    h.paint();
    assert!(h.has("log line 0"));
    h.key(Key::End, M::COMMAND);
    h.paint();
    assert!(h.has("log line 4999"));
}

#[test]
fn full_width_rows_handle_pointer_ranges_toggles_and_context_menu_copy() {
    let mut h = Harness::new(10);
    h.label("log line 1");
    assert_eq!(h.app.view.selected, Some(1));
    assert!(!h.app.view.follow);
    h.click(h.pos("log line 3"), Button::Primary, M::SHIFT);
    h.click(h.pos("log line 2"), Button::Primary, M::COMMAND);
    assert_eq!(h.app.view.selection.indices().collect::<Vec<_>>(), [1, 3]);
    h.click(h.pos("log line 3"), Button::Secondary, M::NONE);
    h.label("复制选中日志");
    assert_eq!(h.copied.len(), 1);
    assert!(h.copied[0].contains("line 1") && h.copied[0].ends_with("line 3"));
    h.click(h.pos("log line 4"), Button::Secondary, M::NONE);
    h.label("复制完整日志");
    assert_eq!(h.copied[1], h.app.view.entries[4].to_string());
    h.click(h.pos("log line 4"), Button::Secondary, M::NONE);
    h.label("仅看此进程");
    assert_eq!(h.app.cfg.filter.package, "com.example.app:remote");
}

#[test]
fn keyboard_navigation_moves_only_among_visible_rows() {
    let rows = [1, 5, 7, 20];
    for (old, key, next) in [
        (None, Key::ArrowDown, 1),
        (None, Key::ArrowUp, 20),
        (Some(5), Key::ArrowDown, 7),
        (Some(20), Key::Home, 1),
        (Some(7), Key::End, 20),
        (Some(1), Key::ArrowUp, 1),
        (Some(20), Key::ArrowDown, 20),
    ] {
        assert_eq!(navigated_selection(&rows, old, key), Some(next));
    }
    assert_eq!(navigated_selection(&[], None, Key::End), None);
}
