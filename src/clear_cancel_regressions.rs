use super::*;
use egui::{Key, Modifiers, PointerButton};
use ui_test_support::*;

#[test]
fn clearing_is_local_confirmed_and_preserves_capture_identity() {
    for following in [true, false] {
        let mut h = Harness::new(2);
        h.app.view.follow = following;
        let id = h.app.live.source.session.id();
        for method in 0..3 {
            h.action(Action::Clear);
            assert!(h.has("清空本地保留日志？"));
            match method {
                0 => h.key(Key::Escape, Modifiers::NONE),
                1 => h.label("取消"),
                _ => h.click(
                    egui::pos2(50.0, 50.0),
                    PointerButton::Primary,
                    Modifiers::NONE,
                ),
            }
            assert!(h.app.dialog.is_none());
            assert_eq!(h.app.view.entries.len(), 2);
            assert_eq!(h.app.view.follow, following);
        }
        h.action(Action::Clear);
        h.label("清空并继续");
        assert!(h.app.view.entries.is_empty());
        assert_eq!(h.app.view.follow, following);
        append(&mut h.app, entry("after"));
        let p = h.app.view.entries[0].provenance.unwrap();
        assert_eq!((p.session_id, p.seq), (id, 3));
        assert_eq!(h.app.snapshot().end.scope.omitted_before, Some(2));
    }
}

#[test]
fn switching_devices_is_destructive_only_after_confirmation() {
    let mut h = Harness::new(5);
    h.app.choose("fake".into());
    assert!(h.app.dialog.is_none());
    let id = h.app.live.source.session.id();
    h.app.choose("other".into());
    h.paint();
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.app.live.device.as_deref(), Some("fake"));
    assert!(h.app.switching.is_none());
    assert_eq!(h.app.view.entries.len(), 5);
    h.app.choose("other".into());
    h.paint();
    h.label("清空并继续");
    assert_ne!(h.app.live.source.session.id(), id);
    assert_eq!(h.app.live.device.as_deref(), Some("other"));
    assert!(h.app.view.entries.is_empty());
}
