//! Appearance and reading changes apply immediately. Memory changes require Apply.
use super::*;

impl CiallogcatApp {
    pub fn submit_input(
        &mut self,
        ui: &mut egui::Ui,
        field: egui::Response,
        ok: &str,
        valid: bool,
    ) -> bool {
        if std::mem::take(&mut self.focus_input) {
            field.request_focus();
        }
        valid
            && (ui.button(tr!(ok)).clicked()
                || field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
    }

    pub fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.dialog else { return };
        let modal = egui::Modal::new(egui::Id::new("app_dialog")).show(ctx, |ui| {
            ui.set_width(ctx.content_rect().width().min(600.0) - 32.0);
            let mut cancel = tr!("取消");
            match dialog {
                Dialog::Settings => {
                    self.settings(ui);
                    cancel = tr!("关闭");
                }
                Dialog::Help => {
                    ui.heading(tr!("键盘快捷键"));
                    egui::Grid::new("shortcuts")
                        .striped(true)
                        .spacing([18.0, 2.0])
                        .show(ui, |ui| {
                            for &(k, v) in SHORTCUTS {
                                ui.monospace(tr!(k));
                                ui.label(tr!(v));
                                ui.end_row();
                            }
                        });
                    ui.label(tr!("输入框聚焦时，方向键与快捷键优先用于编辑。"));
                    cancel = tr!("关闭");
                    if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F1)) {
                        self.dialog = None;
                    }
                }
                Dialog::Diagnostics => {
                    self.diagnostics_ui(ui);
                    cancel = tr!("关闭");
                }
                Dialog::Clear => {
                    ui.heading(tr!("清空本地保留日志？"));
                    ui.label(if let Some(serial) = &self.switching {
                        tr!("切换到 %{serial} 会清空当前本地保留日志。", serial = serial)
                    } else {
                        tr!("清空所有本地保留日志，确认后无法恢复。采集状态不变。")
                    });
                    ui.label(tr!("不会清空设备上的日志，也不会重新补回这些历史记录。"));
                    if ui.button(tr!("清空并继续")).clicked() {
                        if let Some(serial) = self.switching.take() {
                            self.switch(serial);
                        } else {
                            self.clear();
                        }
                        self.dialog = None;
                    }
                }
                Dialog::SaveFilter => {
                    ui.heading(tr!("保存筛选方案"));
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.preset)
                            .hint_text(tr!("例如：网络失败")),
                    );
                    if self.submit_input(ui, edit, "保存", !self.preset.trim().is_empty()) {
                        let name = self.preset.trim();
                        self.cfg.saved_filters.retain(|p| p.name != name);
                        self.cfg.saved_filters.push(SavedFilter {
                            name: name.into(),
                            filter: self.cfg.filter.clone(),
                        });
                        self.dirty();
                        self.dialog = None;
                    }
                }
                Dialog::Path(op) => self.file_modal(ui, op),
                Dialog::Replace => self.replace_modal(ui),
            }
            if ui.button(cancel).clicked() {
                ui.close();
            }
        });
        if modal.should_close() && self.dialog == Some(dialog) {
            if matches!(dialog, Dialog::Replace | Dialog::Path(_)) {
                self.files.cancel();
            }
            self.switching = None;
            self.dialog = None;
        }
    }
    pub fn apply_budget(&mut self) {
        let limit = self.draft.clamp(16, 4096);
        if self.files.opened.is_some() && self.view.entries.memory_bytes() > limit * MIB {
            self.notice = Some(tr!(
                "当前文件超出此预算；请先关闭文件。离线文件不会被静默裁剪。"
            ));
            return;
        }
        self.cfg.memory_limit_mib = limit;
        self.trim();
        self.view.matches.shrink_to_fit();
        self.dirty();
    }
    fn settings(&mut self, ui: &mut egui::Ui) {
        ui.heading(tr!("设置"));
        ui.horizontal(|ui| {
            for (i, name) in ["外观", "日志阅读", "内存"].iter().enumerate() {
                ui.selectable_value(&mut self.page, i, tr!(*name));
            }
        });
        ui.separator();
        ui.set_min_height(300.0);
        match self.page {
            0 => {
                let mut lang = self.cfg.language();
                let mut theme = self.cfg.theme_choice();
                ui.label(tr!("语言 / Language"));
                ui.horizontal(|ui| {
                    for l in Language::ALL {
                        ui.selectable_value(&mut lang, l, l.native_name());
                    }
                });
                ui.label(tr!("主题"));
                ui.horizontal(|ui| {
                    for (key, label) in [
                        (ThemeChoice::System, "跟随系统"),
                        (ThemeChoice::Dark, "深色"),
                        (ThemeChoice::Light, "浅色"),
                    ] {
                        ui.selectable_value(&mut theme, key, tr!(label));
                    }
                });
                if lang != self.cfg.language() || theme != self.cfg.theme_choice() {
                    self.cfg.theme = Some(theme);
                    self.cfg.language = Some(lang);
                    i18n::set(lang);
                    apply_theme(ui.ctx(), theme);
                    self.dirty();
                }
            }
            1 => {
                let old = (self.cfg.row_height, self.cfg.show_details);
                ui.checkbox(&mut self.cfg.show_details, tr!("选中时显示详情"));
                ui.label(tr!("日志行高"));
                ui.horizontal(|ui| {
                    for (label, h) in [("紧凑", 22.0), ("标准", 25.0), ("宽松", 30.0)] {
                        ui.selectable_value(&mut self.cfg.row_height, h, tr!(label));
                    }
                });
                ui.add(egui::Slider::new(&mut self.cfg.row_height, 21.0..=34.0).suffix(" px"));
                if old != (self.cfg.row_height, self.cfg.show_details) {
                    self.view.reveal = true;
                    self.dirty();
                }
            }
            _ => {
                ui.label(tr!("日志内存预算"));
                let input = ui.add(
                    egui::DragValue::new(&mut self.draft)
                        .range(16..=4096)
                        .suffix(" MiB"),
                );
                ui.label(tr!("仅估算保留日志；不含快照、队列、剪贴板及进程总内存。"));
                let used = self.view.entries.memory_bytes();
                ui.label(tr!("当前保留 ≈ %{used} MiB",used=used as f64/MIB as f64 : {:.1}));
                if used > self.draft * MIB {
                    let warning = if self.files.opened.is_some() {
                        tr!("当前文件超出此预算；请先关闭文件。离线文件不会被静默裁剪。")
                    } else {
                        tr!("应用后立即移除最旧日志，降至预算约 90%；无法撤销。")
                    };
                    ui.colored_label(ui.visuals().warn_fg_color, warning);
                }
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            self.draft != self.cfg.memory_limit_mib,
                            egui::Button::new(tr!("应用预算")),
                        )
                        .clicked()
                    {
                        self.apply_budget();
                    }
                    if ui.button(tr!("取消修改")).clicked() {
                        ui.data_mut(|d| d.remove_temp::<String>(input.id));
                        input.surrender_focus();
                        self.draft = self.cfg.memory_limit_mib;
                    }
                });
            }
        }
    }
}
