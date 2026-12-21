use super::*;
use ui_test_support::*;

#[test]
fn compact_toolbar_supports_long_device_names_and_translated_filter_labels() {
    let mut h = Harness::new(1);
    h.size = egui::vec2(900.0, 560.0);
    h.app.live.device = Some("long-serial-".repeat(40));
    for lang in Language::ALL {
        h.app.cfg.language = Some(lang);
        h.paint();
        for name in ["message_filter", "package_filter"] {
            let rect = h.ctx.read_response(egui::Id::new(name)).unwrap().rect;
            assert!(rect.min.x > 0.0 && rect.max.x < 900.0);
        }
        for label in [".*", "Aa", "Tag", "F"] {
            let pos = h.pos(label);
            assert!(pos.x < 900.0 && pos.y < 120.0, "{label} at {pos:?}");
        }
        for label in ["包名筛选", "消息筛选"] {
            assert!(h.nodes.iter().any(|n| n.label() == Some(&tr!(label))));
        }
    }
}

#[test]
fn diagnostic_panel_shows_an_incomplete_probe_and_copies_the_complete_report() {
    let mut h = Harness::new(1);
    let report = json!({"serial":"other","complete":false,"finished_unix_ms":10,"elapsed_ms":7,
        "observations":[{"probe":"version","status":"permission_denied","stderr":{"text":"no permission"}}]});
    h.app.diagnostics.report = Some(report.clone());
    h.app.diagnose();
    h.paint();
    assert!(h.has("这是另一设备的历史报告。切换设备后请重新查询。"));
    assert!(h.has("version · 无权限"));
    h.label("复制诊断报告");
    assert_eq!(serde_json::from_str::<Value>(&h.copied[0]).unwrap(), report);
    h.key(egui::Key::Escape, egui::Modifiers::NONE);
    assert!(h.app.dialog.is_none());
}

#[test]
fn details_reference_and_copy_use_current_record_identity() {
    let mut h = Harness::new(2);
    h.key(egui::Key::End, egui::Modifiers::NONE);
    h.paint();
    h.label("seq #2 · segment 1");
    let reference: Value = serde_json::from_str(&h.copied[0]).unwrap();
    assert_eq!(reference["seq"], 2);
    assert_eq!(
        reference["session_id"],
        json!(h.app.live.source.session.id())
    );
    h.label("复制");
    assert_eq!(h.copied[1], h.app.view.entries[1].copy_text());
}
