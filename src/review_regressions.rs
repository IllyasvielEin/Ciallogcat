use super::*;
use adb::DeviceInfo;
use ui_test_support::*;

#[test]
fn regex_failure_removes_stale_matches_and_recovery_uses_only_the_latest_draft() {
    let mut h = Harness::new(5);
    h.app.view.select(2, false, false);
    for (query, regex, sensitive, expected) in [
        ("[", true, false, vec![]),
        ("LINE [13]$", true, false, vec![1, 3]),
        ("LINE [13]$", true, true, vec![]),
        ("line [13]$", false, false, vec![]),
        ("line", false, true, vec![0, 1, 2, 3, 4]),
    ] {
        h.app.cfg.filter = FilterSpec {
            query: query.into(),
            regex,
            case_sensitive: sensitive,
            ..Default::default()
        };
        h.app.view.schedule(Duration::ZERO);
        h.settle();
        assert_eq!(h.app.view.error.is_some(), query == "[");
        assert_eq!(h.app.view.matches, expected);
        assert!(h.app.view.selected.is_none());
    }
}

#[test]
fn discovery_only_applies_packages_from_the_selected_device() {
    let mut h = Harness::new(0);
    let live = &mut h.app.live;
    live.device = Some("active".into());
    let (tx, rx) = std::sync::mpsc::channel();
    let wake = WakeSignal::new(move || tx.send(()).unwrap());
    live.discovery.submit(wake.clone(), (), |_, _| {
        Ok(vec![DeviceInfo {
            serial: "active".into(),
            state: "device".into(),
            model: None,
            transport: "USB",
        }])
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    for serial in ["stale", "active"] {
        live.package_query
            .submit(wake.clone(), serial, |s, _| Ok(vec![format!("com.{s}")]));
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }
    h.app.poll(&h.ctx);
    assert!(h.app.live.available());
    assert_eq!(h.app.live.packages, ["com.active"]);
    h.action(Action::Toggle);
    assert!(h.app.live.requested());
    h.action(Action::Toggle);
    assert!(!h.app.live.requested());
    // A completed response from a previously selected ADB path may still
    // be unread when a user applies a new (or missing) executable.
    let live = &mut h.app.live;
    live.adb = Some("old-adb".into());
    live.package_query
        .submit(wake, (), |_, _| Ok(vec!["old.app".into()]));
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    live.refresh(None);
    h.app.poll(&h.ctx);
    assert!(h.app.live.devices.is_empty() && h.app.live.packages.is_empty());
    h.action(Action::Disconnect);
    assert!(h.app.live.device.is_none());
    assert!(h.app.live.packages.is_empty());
}

#[test]
fn package_filter_warns_about_unresolved_incidents_and_can_be_removed() {
    let mut h = Harness::new(1);
    append(
        &mut h.app,
        model::LogEntry::new(
            "",
            1,
            2,
            "AndroidRuntime",
            Level::Error,
            "FATAL EXCEPTION: main",
        ),
    );
    h.app.cfg.filter.package = "com.example.app".into();
    h.app.view.schedule(Duration::ZERO);
    h.settle();
    assert_eq!(h.app.view.entries.unresolved_count(), 1);
    assert_eq!(h.app.view.entries.incident_count(), 1);
    assert_eq!(h.app.view.matches, [0]);
    h.label("清除包名限制以查看");
    h.settle();
    assert_eq!(h.app.view.matches, [0, 1]);
}

#[test]
fn disconnect_and_reselection_preserve_process_history_and_original_id() {
    let mut h = Harness::new(5);
    let id = h.app.live.source.session.id();
    h.app.choose("fake".into());
    for action in [Action::Toggle, Action::Disconnect] {
        h.action(action);
        h.app.choose("fake".into());
        h.settle();
        assert_eq!(h.app.live.source.session.id(), id);
        assert_eq!(h.app.view.entries.len(), 5);
        assert_eq!(
            h.app.view.entries[0].process_name(),
            "com.example.app:remote"
        );
    }
}

#[test]
fn mixed_metadata_filters_are_applied_as_one_draft() {
    let mut h = Harness::new(0);
    for (tag, process, level) in [
        ("Shop", "com.example.app", Level::Error),
        ("ShopDebug", "com.example.app", Level::Warn),
        ("Shop", "com.example.app", Level::Info),
        ("Shop", "com.example.app2", Level::Warn),
        ("Shop", "com.example.app:worker", Level::Warn),
    ] {
        let mut row = entry("hello");
        row.tag = tag.into();
        row.process = Some(process.into());
        row.level = level;
        append(&mut h.app, row);
    }
    h.app.cfg.filter = FilterSpec {
        tag_include: "Shop".into(),
        tag_exclude: "Debug".into(),
        package: "com.example.app".into(),
        min_level: Level::Warn,
        ..Default::default()
    };
    h.app.view.schedule(Duration::ZERO);
    h.settle();
    assert_eq!(h.app.view.matches, [0, 4]);
}

#[test]
fn first_device_keeps_the_configured_package_filter() {
    let ctx = egui::Context::default();
    let mut cfg = AppConfig::default();
    cfg.filter.package = "com.example.app".into();
    let mut app = CiallogcatApp::with_config(&ctx, cfg, None);
    app.choose("dev".into());
    assert_eq!(app.live.device.as_deref(), Some("dev"));
    assert_eq!(app.cfg.filter.package, "com.example.app");
}

#[test]
fn dismissing_a_regex_error_preserves_the_hidden_file_retry() {
    let mut h = Harness::new(2);
    h.app.cfg.filter.query = "[".into();
    h.app.cfg.filter.regex = true;
    h.app.view.schedule(Duration::ZERO);
    h.app.notice = Some("cannot save file".into());
    h.app.files.retry = Some(FileAction::Save);
    h.settle();
    assert!(h.app.view.error.is_some());
    assert!(!h.has("cannot save file"));
    if h.has("×") {
        h.label("×");
    }
    h.app.cfg.filter.query.clear();
    h.app.view.schedule(Duration::ZERO);
    h.settle();
    assert!(h.app.view.error.is_none());
    assert_eq!(h.app.notice.as_deref(), Some("cannot save file"));
    assert_eq!(h.app.files.retry, Some(FileAction::Save));
}
