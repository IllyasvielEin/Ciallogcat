//! Typography role, metadata contrast and compact menu behavior regressions.
use super::ui_test_support::Harness;
use super::*;

#[test]
fn production_font_chain_separates_ui_and_logs_without_losing_cjk_or_symbols() {
    use egui::epaint::text::Fonts;

    let definitions = app_font_definitions();
    let defaults = egui::FontDefinitions::default();
    let ui = &definitions.families[&FontFamily::Proportional];
    let log = &definitions.families[&FontFamily::Monospace];
    assert_eq!(
        ui.first(),
        defaults.families[&FontFamily::Proportional].first()
    );
    assert_eq!(log.first().map(String::as_str), Some(APP_FONT_NAME));
    assert_eq!(
        &log[1..log.len() - 1],
        &defaults.families[&FontFamily::Monospace]
    );
    assert_eq!(ui.last().map(String::as_str), Some("Noto Sans Mono"));
    assert_eq!(log.last().map(String::as_str), Some("Noto Sans Mono"));

    let mut fonts = Fonts::new(Default::default(), definitions);
    let sample = "中文诊断 道路蹊跷 Il1 O0 10-29 09:00:00.006 PID 4242 /v1/payments 0xff ₿";
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        for size in [12.0, 12.5, 13.0] {
            let id = FontId::new(size, family.clone());
            for ch in sample.chars().filter(|ch| !ch.is_whitespace()) {
                assert!(fonts.has_glyph(&id, ch), "missing {ch} in {id:?}");
            }
            for scale in [1.0, 1.5] {
                let mut view = fonts.with_pixels_per_point(scale);
                let galley = view.layout_no_wrap(sample.into(), id.clone(), Color32::WHITE);
                assert_eq!(galley.job.text.as_str(), sample);
                let width = |text: &str, view: &mut egui::epaint::text::FontsView<'_>| {
                    view.layout_no_wrap(text.into(), id.clone(), Color32::WHITE)
                        .size()
                        .x
                };
                let (wide, narrow) = (width("WWWW", &mut view), width("iiii", &mut view));
                if family == FontFamily::Monospace {
                    assert!((wide - narrow).abs() < 0.1, "log advances changed");
                } else {
                    assert!(wide > narrow * 1.5, "UI must be proportional");
                }
                assert!(view.image().pixels.iter().any(|pixel| pixel.a() != 0));
            }
        }
    }
}

#[test]
fn system_theme_and_legacy_settings_both_drive_the_painted_theme() {
    let legacy: AppConfig = serde_json::from_str(r#"{"dark":false}"#).unwrap();
    assert_eq!(legacy.theme_choice(), ThemeChoice::Light);
    let mut h = Harness::new(0);
    h.key(egui::Key::Comma, egui::Modifiers::COMMAND);
    h.paint();
    h.label("浅色");
    assert_eq!(h.app.cfg.theme_choice(), ThemeChoice::Light);
    assert!(!h.ctx.global_style().visuals.dark_mode);
    h.label("跟随系统");
    assert_eq!(h.app.cfg.theme_choice(), ThemeChoice::System);
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        h.input(egui::RawInput {
            system_theme: Some(theme),
            ..Default::default()
        });
        assert_eq!(
            h.ctx.global_style().visuals.dark_mode,
            theme == egui::Theme::Dark
        );
        assert_eq!(
            h.ctx.global_style().spacing.item_spacing,
            egui::vec2(8.0, 6.0)
        );
    }
}

#[test]
fn shortcuts_and_settings_are_reachable_in_both_languages_at_minimum_size() {
    let mut h = Harness::new(0);
    h.size = egui::vec2(900.0, 560.0);
    for lang in Language::ALL {
        h.app.cfg.language = Some(lang);
        for page in 0..4 {
            h.app.page = page;
            h.action(if page == 3 {
                Action::Help
            } else {
                Action::Settings
            });
            if page == 3 {
                for (key, action) in SHORTCUTS {
                    assert!(h.has(&tr!(*key)) && h.has(&tr!(*action)), "{key}");
                }
            }
            let close = h.pos(&tr!("关闭"));
            assert!(close.x < h.size.x && close.y < h.size.y);
            h.key(egui::Key::Escape, egui::Modifiers::NONE);
            assert!(h.app.dialog.is_none());
        }
    }
}

#[test]
fn language_switch_is_immediate_and_persistable() {
    let mut h = Harness::new(0);
    h.action(Action::Settings);
    h.label("English");
    assert_eq!(h.app.cfg.language(), Language::En);
    assert_eq!(json!(h.app.cfg)["language"], "en");
    assert!(h.has("Settings") && h.has("Start capture"));
    h.label("简体中文");
    assert!(h.has("开始采集"));
}
