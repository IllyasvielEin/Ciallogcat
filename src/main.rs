use ciallogcat::{
    WakeSignal, adb,
    capture_controller::Intent,
    filter::{self, FilterSpec},
    log_store::LogStore,
    model::{self, Level, LogBuffer},
    session::SessionId,
    worker::Worker,
};
use config::{AppConfig, SavedFilter, ThemeChoice};
use eframe::egui::{
    self, Align, Color32, FontFamily, FontId, Layout, RichText, TextFormat, TextStyle,
    text::LayoutJob,
};
use file_ui::FileAction;
use i18n::{Language, tr};
use reading::View;
use regex::Regex;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
rust_i18n::i18n!("locales");

mod level_color;
use level_color::LevelColor;
mod capture_ui;
mod config;
mod copy;
mod diagnostics_ui;
mod file_ui;
mod font_fallback;
mod history;
mod i18n;
mod log_table_ui;
#[cfg(test)]
mod performance;
mod process_watch;
mod reading;
mod reading_ui;
mod selection;
mod settings_ui;

const MIB: usize = 1024 * 1024;
const SHORTCUTS: &[(&str, &str)] = &[
    ("Ctrl+F 或 /", "聚焦消息筛选"),
    ("↑ ↓ Home End", "选择日志"),
    ("Shift+单击 / Shift+↑↓", "选择范围"),
    ("Ctrl+单击", "切换单行选择"),
    ("Ctrl+A", "全选筛选结果"),
    ("Ctrl+C", "复制选中日志"),
    ("Ctrl+End", "回到最新并跟随"),
    ("Ctrl+Enter", "查看 / 退出上下文"),
    ("F3 / Shift+F3", "下一个 / 上一个详情命中"),
    ("F8", "下一个疑似崩溃 / ANR"),
    ("Ctrl+O", "打开日志文件"),
    ("Ctrl+Shift+S", "另存保留日志"),
    ("F1", "显示本帮助"),
    ("Ctrl+,", "打开设置"),
    ("Esc", "退出输入或选择"),
];
const APP_FONT_NAME: &str = "Cascadia Next SC NF";
fn wake_signal(ctx: &egui::Context) -> WakeSignal {
    let ctx = ctx.clone();
    WakeSignal::new(move || ctx.request_repaint())
}

fn main() -> eframe::Result {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("Ciallogcat GUI {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    // Windows delivers title-bar movement on the same thread that presents
    // frames. CIALLOGCAT_VSYNC=0 opts into a non-vsync experiment for comparing
    // movement latency. Keep the verified eframe default otherwise: the
    // experimental mode produced blank native captures on the tested driver.
    if cfg!(target_os = "windows") && std::env::var("CIALLOGCAT_VSYNC").as_deref() == Ok("0") {
        options.wgpu_options.surface.present_mode = eframe::wgpu::PresentMode::AutoNoVsync;
    }
    let surface = options.wgpu_options.surface;

    eframe::run_native(
        "Ciallogcat",
        options,
        Box::new(move |cc| {
            if let Some(path) = std::env::var_os("CIALLOGCAT_GRAPHICS_REPORT")
                && let Some(state) = &cc.wgpu_render_state
            {
                let adapter = state.adapter.get_info();
                let report = format!(
                    "adapter={}\nbackend={:?}\ndevice_type={:?}\ndriver={}\ndriver_info={}\nrequested_present_mode={:?}\nrequested_frame_latency={:?}\n",
                    adapter.name,
                    adapter.backend,
                    adapter.device_type,
                    adapter.driver,
                    adapter.driver_info,
                    surface.present_mode,
                    surface.desired_maximum_frame_latency
                );
                if let Err(error) = std::fs::write(path, report) {
                    eprintln!("Failed to write graphics report: {error}");
                }
            }
            Ok(Box::new(CiallogcatApp::new(cc)))
        }),
    )
}

fn apply_theme(ctx: &egui::Context, choice: ThemeChoice) {
    ctx.set_theme(match choice {
        ThemeChoice::System => egui::ThemePreference::System,
        ThemeChoice::Dark => egui::ThemePreference::Dark,
        ThemeChoice::Light => egui::ThemePreference::Light,
    });
    ctx.set_visuals_of(egui::Theme::Dark, egui::Visuals::dark());
    ctx.set_visuals_of(egui::Theme::Light, egui::Visuals::light());

    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(8.0, 5.0);
        style.spacing.interact_size.y = 27.0;
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(13.0, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(12.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(12.5, FontFamily::Monospace),
        );
    });
}

fn app_font_definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        APP_FONT_NAME.to_owned(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../assets/fonts/CascadiaNextSCNF-Regular.ttf"
        ))),
    );

    // Controls use egui's proportional Latin; Cascadia supplies CJK coverage.
    // Log messages, identifiers and editable query text keep the exact old chain.
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .push(APP_FONT_NAME.to_owned());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, APP_FONT_NAME.to_owned());

    font_fallback::install(&mut fonts);
    fonts
}

fn navigated_selection(
    matches: &[usize],
    selected: Option<usize>,
    key: egui::Key,
) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    let position = selected.and_then(|index| matches.binary_search(&index).ok());
    let target = match key {
        egui::Key::Home => 0,
        egui::Key::End => matches.len() - 1,
        egui::Key::ArrowUp => position.map_or(matches.len() - 1, |index| index.saturating_sub(1)),
        egui::Key::ArrowDown => position.map_or(0, |index| (index + 1).min(matches.len() - 1)),
        _ => return selected,
    };
    Some(matches[target])
}

#[cfg(test)]
mod review_regressions;

#[cfg(test)]
mod popup_regressions;

#[cfg(test)]
mod ui_test_support;

#[cfg(all(test, feature = "ui-snapshot"))]
mod ui_snapshots;

#[cfg(test)]
mod ui_audit_regressions;

#[cfg(test)]
mod log_table_regressions;

#[cfg(test)]
mod memory_regressions;

#[cfg(test)]
mod clear_cancel_regressions;

#[cfg(test)]
mod reading_regressions;

#[cfg(test)]
mod copy_regressions;

#[cfg(test)]
mod typography_regressions;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialog {
    Settings,
    Help,
    SaveFilter,
    Clear,
    Path(FileAction),
    Replace,
    Diagnostics,
}
#[derive(Clone, Copy)]
enum Action {
    Toggle,
    Disconnect,
    Refresh,
    Follow,
    Clear,
    File(FileAction),
    CloseFile,
    Settings,
    Help,
    Focus,
    SelectAll,
    Context,
    Incident,
    Hit(bool),
    Escape,
}

struct CiallogcatApp {
    cfg: AppConfig,
    live: capture_ui::Live,
    view: View,
    files: file_ui::Files,
    diagnostics: diagnostics_ui::Diagnostics,
    columns: log_table_ui::LogColumns,
    dialog: Option<Dialog>,
    switching: Option<String>,
    notice: Option<String>,
    preset: String,
    focus_input: bool,
    page: usize,
    draft: usize,
    save_at: Option<Instant>,
    rate: (Instant, u64, f32),
}

impl CiallogcatApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let cfg = AppConfig::load();
        let adb = if cfg.adb_path.is_empty() {
            adb::find_adb()
        } else {
            Some(PathBuf::from(&cfg.adb_path))
        };
        Self::with_config(&cc.egui_ctx, cfg, adb)
    }
    fn with_config(ctx: &egui::Context, cfg: AppConfig, adb: Option<PathBuf>) -> Self {
        ctx.set_fonts(app_font_definitions());
        apply_theme(ctx, cfg.theme_choice());
        i18n::set(cfg.language());
        let wake = wake_signal(ctx);
        let mut view = View::new(wake.clone());
        view.schedule(Duration::ZERO);
        Self {
            live: capture_ui::Live::new(&cfg, adb, wake.clone()),
            view,
            files: file_ui::Files::new(wake.clone()),
            diagnostics: diagnostics_ui::Diagnostics::new(wake),
            columns: Default::default(),
            dialog: None,
            switching: None,
            notice: None,
            preset: String::new(),
            focus_input: false,
            page: 0,
            draft: cfg.memory_limit_mib,
            save_at: None,
            rate: (Instant::now(), 0, 0.0),
            cfg,
        }
    }
    fn dirty(&mut self) {
        self.save_at = Some(Instant::now() + Duration::from_millis(600));
    }
    fn history(&mut self) {
        history::record(&mut self.cfg.filter_history, &self.cfg.filter.query);
        self.dirty();
    }
    fn clear(&mut self) {
        let src = &mut self.live.source;
        src.facts
            .view_cleared(self.view.entries.len(), src.session.last_seq());
        self.view.reset(LogStore::default(), self.view.follow);
    }
    fn switch(&mut self, serial: String) {
        if self.files.opened.is_some() || self.live.source.serial != serial {
            self.live.request(Intent::Closed);
            self.files.opened = None;
            self.live.source = Default::default();
            self.live.source.serial = serial.clone();
            self.view.reset(LogStore::default(), true);
            self.cfg.filter.package.clear();
        }
        self.live.device = Some(serial);
        self.live.packages();
        self.live.start(&self.cfg);
    }
    fn choose(&mut self, serial: String) {
        if self.files.busy() {
            return;
        }
        if self.files.opened.is_some()
            || (!self.view.entries.is_empty() && self.live.source.serial != serial)
        {
            self.switching = Some(serial);
            self.dialog = Some(Dialog::Clear);
        } else {
            self.switch(serial);
        }
    }
    fn trim(&mut self) {
        if self.files.opened.is_some() {
            return;
        }
        let n = self
            .view
            .trim(self.cfg.memory_limit_mib * MIB, self.cfg.row_height + 6.0);
        self.live.source.facts.retention_removed(n);
    }
    fn action(&mut self, a: Action, ctx: &egui::Context) {
        use Action::*;
        match a {
            Toggle if self.live.requested() => self.live.request(Intent::Paused),
            Toggle => self.live.start(&self.cfg),
            Disconnect => self.live.request(Intent::Closed),
            Refresh => {
                if self.cfg.adb_path.is_empty() {
                    self.live.adb = adb::find_adb();
                }
                self.live.refresh();
            }
            Follow => {
                self.leave_context();
                self.view.follow = true;
                self.view.reveal = true;
            }
            Clear => self.dialog = Some(Dialog::Clear),
            File(op) if self.file_allowed(op) => {
                self.files.path.clear();
                self.focus_input = true;
                self.dialog = Some(Dialog::Path(op));
            }
            CloseFile if !self.files.busy() => {
                self.files.opened = None;
                self.view.reset(LogStore::default(), true);
            }
            File(_) | CloseFile => (),
            Settings => {
                self.draft = self.cfg.memory_limit_mib;
                self.dialog = Some(Dialog::Settings);
            }
            Help => self.dialog = Some(Dialog::Help),
            Focus => ctx.memory_mut(|m| m.request_focus(egui::Id::new("message_filter"))),
            SelectAll => self.view.select_all(),
            Context if self.view.context.is_some() => self.leave_context(),
            Context => {
                if let Some(i) = self.view.selected {
                    self.context(i);
                }
            }
            Incident => self.incident(),
            Hit(back) => self.view.hits.advance(back),
            Escape if self.view.context.is_some() => self.leave_context(),
            Escape => self.view.clear_selection(),
        }
        ctx.request_repaint();
    }
    fn shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key::*, Modifiers as M};
        if ctx.text_edit_focused() {
            if ctx.input(|i| i.key_pressed(Escape)) {
                ctx.memory_mut(|m| m.stop_text_input());
                egui::Popup::close_all(ctx);
            }
            return;
        }
        if egui::Popup::is_any_open(ctx) {
            return;
        }
        for (mods, key, a) in [
            (M::COMMAND, F, Action::Focus),
            (M::NONE, Slash, Action::Focus),
            (M::COMMAND, End, Action::Follow),
            (M::COMMAND, A, Action::SelectAll),
            (M::COMMAND, Enter, Action::Context),
            (M::NONE, F8, Action::Incident),
            (M::SHIFT, F3, Action::Hit(true)),
            (M::NONE, F3, Action::Hit(false)),
            (M::COMMAND, O, Action::File(FileAction::Open)),
            (M::COMMAND | M::SHIFT, S, Action::File(FileAction::Save)),
            (M::COMMAND, Comma, Action::Settings),
            (M::NONE, F1, Action::Help),
            (M::NONE, Escape, Action::Escape),
        ] {
            if ctx.input_mut(|i| i.consume_key(mods, key)) {
                if key == Slash {
                    ctx.input_mut(|i| {
                        i.events
                            .retain(|e| !matches!(e,egui::Event::Text(t) if t=="/"))
                    });
                }
                self.action(a, ctx);
                return;
            }
        }
        for key in [ArrowUp, ArrowDown, Home, End] {
            if ctx.input(|i| i.key_pressed(key) && !i.modifiers.command && !i.modifiers.alt)
                && let Some(target) = navigated_selection(self.view.rows(), self.view.selected, key)
            {
                self.view
                    .select(target, ctx.input(|i| i.modifiers.shift), false);
            }
        }
    }
    fn poll(&mut self, ctx: &egui::Context) {
        self.live.poll(ctx, &mut self.view, &self.cfg);
        self.trim();
        self.poll_files();
        self.diagnostics.poll();
        self.view.poll(ctx, &self.cfg.filter);
        if let Some(err) = self.view.copy.poll().or_else(|| self.live.error.take()) {
            self.notice = Some(err);
        }
        if self.rate.0.elapsed() >= Duration::from_secs(1) {
            let n = self.live.source.session.last_seq();
            self.rate = (
                Instant::now(),
                n,
                n.saturating_sub(self.rate.1) as f32 / self.rate.0.elapsed().as_secs_f32(),
            );
        }
        if self.save_at.is_some_and(|t| Instant::now() >= t) {
            self.save_at = None;
            #[cfg(not(test))]
            if let Err(e) = self.cfg.save() {
                self.notice = Some(tr!("设置保存失败：%{error}", error = e));
            }
        }
    }
    fn render(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        i18n::set(self.cfg.language());
        let before = self.cfg.filter.clone();
        if self.dialog.is_none() {
            self.shortcuts(&ctx);
            if !self.files.busy() {
                match ctx.input(|i| i.raw.dropped_files.clone()).as_slice() {
                    [] => (),
                    [file] => self.submit_file(FileAction::Open, file.path().to_owned()),
                    _ => self.notice = Some(tr!("请一次打开一个本地 JSONL 文件。")),
                }
            }
        }
        if self.dialog.is_some() {
            ui.disable();
        }
        self.toolbar(ui);
        self.notices(ui);
        self.status_bar(ui);
        self.details(ui);
        self.table(ui);
        self.dialogs(&ctx);
        if before != self.cfg.filter {
            self.leave_context();
            self.view.schedule(Duration::from_millis(120));
            self.dirty();
            ctx.request_repaint();
        }
        if self.dialog.is_none()
            && !self.view.selection.is_empty()
            && !ctx.text_edit_focused()
            && !egui::Popup::is_any_open(&ctx)
            && (ctx.input(|i| i.events.contains(&egui::Event::Copy))
                || ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::C)))
            && !ctx.output(|o| {
                o.commands
                    .iter()
                    .any(|c| matches!(c, egui::OutputCommand::CopyText(_)))
            })
        {
            self.copy_rows(&ctx, None);
        }
        if let Some(due) = self.save_at {
            ctx.request_repaint_after(due.saturating_duration_since(Instant::now()));
        }
    }
}
impl eframe::App for CiallogcatApp {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll(ctx);
    }
    fn ui(&mut self, root: &mut egui::Ui, _: &mut eframe::Frame) {
        self.render(root);
    }
}
impl Drop for CiallogcatApp {
    fn drop(&mut self) {
        self.live.request(Intent::Closed);
        self.history();
        #[cfg(not(test))]
        let _ = self.cfg.save();
    }
}

impl CiallogcatApp {
    fn toolbar(&mut self, root: &mut egui::Ui) {
        let ctx = root.ctx().clone();
        egui::Panel::top("capture")
            .exact_size(44.0)
            .show(root, |ui| {
                ui.horizontal_centered(|ui| {
                    let narrow = ui.available_width() < 1060.0;
                    if narrow {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.spacing_mut().button_padding.x = 5.0;
                    }
                    let label = self
                        .live
                        .device
                        .as_ref()
                        .map_or_else(|| tr!("选择设备"), |s| s.clone());
                    let mut pick = None;
                    egui::ComboBox::from_id_salt("devices")
                        .width(if narrow { 130.0 } else { 205.0 })
                        .truncate()
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            if self.live.devices.is_empty() {
                                ui.label(tr!("无设备"));
                            }
                            for d in &self.live.devices {
                                let selected = self.live.device.as_ref() == Some(&d.serial);
                                if ui
                                    .add_enabled(
                                        d.available(),
                                        egui::Button::selectable(selected, d.display_name()),
                                    )
                                    .on_hover_text(&d.serial)
                                    .clicked()
                                {
                                    pick = Some(d.serial.clone());
                                }
                            }
                        });
                    if let Some(s) = pick {
                        self.choose(s);
                    }
                    if ui
                        .add_enabled(!self.live.querying, egui::Button::new(tr!("↻ 刷新")))
                        .clicked()
                    {
                        self.action(Action::Refresh, &ctx);
                    }
                    let active = self.live.requested();
                    if ui
                        .add_enabled(
                            active || self.live.available(),
                            egui::Button::new(if active {
                                tr!("暂停采集")
                            } else if matches!(
                                self.live.ctrl.status(),
                                ciallogcat::capture_controller::Status::Failed(_)
                            ) {
                                tr!("重试采集")
                            } else {
                                tr!("开始采集")
                            }),
                        )
                        .clicked()
                    {
                        self.action(Action::Toggle, &ctx);
                    }
                    if ui
                        .add_enabled(self.live.device.is_some(), egui::Button::new(tr!("断开")))
                        .clicked()
                    {
                        self.action(Action::Disconnect, &ctx);
                    }
                    ui.menu_button(tr!("采集设置"), |ui| self.capture_menu(ui));
                    ui.menu_button(tr!("视图"), |ui| {
                        if ui
                            .checkbox(&mut self.cfg.show_details, tr!("选中时显示详情"))
                            .changed()
                        {
                            self.dirty();
                        }
                        for (label, key, a) in [
                            ("下一个疑似崩溃 / ANR", "F8", Action::Incident),
                            ("快捷键…", "F1", Action::Help),
                            ("设置…", "Ctrl+,", Action::Settings),
                        ] {
                            if ui
                                .add(egui::Button::new(tr!(label)).shortcut_text(key))
                                .clicked()
                            {
                                self.action(a, &ctx);
                                ui.close();
                            }
                        }
                    });
                    ui.menu_button(tr!("文件"), |ui| {
                        for (label, key, op) in [
                            ("打开日志…", "Ctrl+O", FileAction::Open),
                            ("另存保留日志…", "Ctrl+Shift+S", FileAction::Save),
                            ("导出当前筛选结果…", "", FileAction::Export),
                        ] {
                            if ui
                                .add_enabled(
                                    self.file_allowed(op),
                                    egui::Button::new(tr!(label)).shortcut_text(key),
                                )
                                .clicked()
                            {
                                self.action(Action::File(op), &ctx);
                                ui.close();
                            }
                        }
                        if ui
                            .add_enabled(
                                self.files.opened.is_some() && !self.files.busy(),
                                egui::Button::new(tr!("关闭文件")),
                            )
                            .clicked()
                        {
                            self.action(Action::CloseFile, &ctx);
                            ui.close();
                        }
                        ui.label(tr!("可将原生 JSONL 日志文件拖入窗口打开。"));
                    });
                    ui.menu_button(tr!("筛选方案"), |ui| {
                        let mut deleted = false;
                        self.cfg.saved_filters.retain(|p| {
                            ui.horizontal(|ui| {
                                if ui.selectable_label(false, &p.name).clicked() {
                                    self.cfg.filter = p.filter.clone();
                                    ui.close();
                                }
                                let keep = !ui
                                    .small_button("×")
                                    .on_hover_text(tr!("删除筛选方案"))
                                    .clicked();
                                deleted |= !keep;
                                keep
                            })
                            .inner
                        });
                        if deleted {
                            self.dirty();
                        }
                        if ui.button(tr!("保存当前筛选…")).clicked() {
                            self.dialog = Some(Dialog::SaveFilter);
                            self.focus_input = true;
                            self.preset.clear();
                            ui.close();
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button(if self.view.follow {
                                tr!("暂停跟随")
                            } else {
                                tr!("↓ 回到最新")
                            })
                            .clicked()
                        {
                            if self.view.follow {
                                self.view.follow = false;
                            } else {
                                self.action(Action::Follow, &ctx);
                            }
                        }
                        ui.separator();
                        if ui
                            .add_enabled(
                                !self.view.entries.is_empty() && self.files.opened.is_none(),
                                egui::Button::new(tr!("清空视图")),
                            )
                            .clicked()
                        {
                            self.action(Action::Clear, &ctx);
                        }
                    });
                })
            });
        egui::Panel::top("filters")
            .exact_size(44.0)
            .show(root, |ui| ui.horizontal_centered(|ui| self.filters(ui)));
    }
    fn capture_menu(&mut self, ui: &mut egui::Ui) {
        ui.set_max_width(405.0);
        if ui.button(tr!("只读设备诊断…")).clicked() {
            self.diagnose();
            ui.close();
        }
        ui.horizontal(|ui| {
            ui.label("ADB");
            if ui.text_edit_singleline(&mut self.cfg.adb_path).changed() {
                self.dirty();
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            for b in LogBuffer::CHOICES {
                let mut selected = self.live.buffers.contains(&b);
                if ui.checkbox(&mut selected, b.name()).changed() {
                    self.live.buffers.retain(|x| {
                        x != &b && (!selected || (*x != LogBuffer::All && b != LogBuffer::All))
                    });
                    if selected {
                        self.live.buffers.push(b);
                    }
                }
            }
        });
        self.live.draft.ui(ui);
        ui.label(tr!("影响后续采集；已有日志保留"));
        if let Ok(scope) = self.live.draft.parse()
            && ui
                .add_enabled(
                    !self.live.buffers.is_empty(),
                    egui::Button::new(tr!("应用")),
                )
                .clicked()
        {
            self.cfg.capture_scope = scope;
            LogBuffer::normalize(&mut self.live.buffers);
            self.cfg.buffers = self.live.buffers.clone();
            self.live.adb = if self.cfg.adb_path.is_empty() {
                adb::find_adb()
            } else {
                Some(PathBuf::from(&self.cfg.adb_path))
            };
            self.live.refresh();
            if self.live.requested() {
                self.live.start(&self.cfg);
            }
            self.dirty();
            ui.close();
        }
    }
    fn filters(&mut self, ui: &mut egui::Ui) {
        let narrow = ui.available_width() < 1050.0;
        if narrow {
            ui.spacing_mut().item_spacing.x = 4.0;
        }
        for package in [true, false] {
            let (text, id, hint, label, width) = if package {
                (
                    &mut self.cfg.filter.package,
                    "package_filter",
                    "包名 · 全部进程",
                    "包名筛选",
                    if narrow { 160.0 } else { 190.0 },
                )
            } else {
                (
                    &mut self.cfg.filter.query,
                    "message_filter",
                    "筛选消息 · / 聚焦",
                    "消息筛选",
                    (ui.available_width() - if narrow { 405.0 } else { 435.0 }).max(120.0),
                )
            };
            let field = ui.add_sized(
                [width, 28.0],
                egui::TextEdit::singleline(text)
                    .id(egui::Id::new(id))
                    .font(TextStyle::Monospace)
                    .hint_text(tr!(hint))
                    .vertical_align(Align::Center),
            );
            ui.ctx()
                .accesskit_node_builder(field.id, |node| node.set_label(tr!(label)));
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            let popup = field.id.with("choices");
            if field.gained_focus() || field.clicked() || field.changed() {
                egui::Popup::open_id(ui.ctx(), popup);
            }
            if field.lost_focus() {
                if !package && (enter || !egui::Popup::is_id_open(ui.ctx(), popup)) {
                    self.history();
                }
                if enter {
                    egui::Popup::close_all(ui.ctx());
                }
            }
            egui::Popup::from_response(&field)
                .id(popup)
                .open_memory(None)
                .width(340.0)
                .close_behavior(if field.clicked() {
                    egui::PopupCloseBehavior::IgnoreClicks
                } else {
                    egui::PopupCloseBehavior::CloseOnClickOutside
                })
                .layout(Layout::top_down_justified(Align::Min))
                .show(|ui| self.suggestions(ui, package));
        }
        let f = &mut self.cfg.filter;
        ui.toggle_value(&mut f.regex, ".*")
            .on_hover_text(tr!("使用正则"));
        ui.toggle_value(&mut f.case_sensitive, "Aa")
            .on_hover_text(tr!("区分大小写"));
        ui.menu_button(
            if f.tag_include.is_empty() && f.tag_exclude.is_empty() {
                "Tag"
            } else {
                "Tag •"
            },
            |ui| {
                ui.label(tr!("Tag 子串匹配（不支持正则）· 区分大小写"));
                for (text, label) in [
                    (&mut f.tag_include, "Tag 包含"),
                    (&mut f.tag_exclude, "Tag 排除"),
                ] {
                    ui.label(tr!(label));
                    let e = ui.text_edit_singleline(text);
                    ui.ctx()
                        .accesskit_node_builder(e.id, |n| n.set_label(tr!(label)));
                }
                if ui.button(tr!("清除 Tag 条件")).clicked() {
                    f.tag_include.clear();
                    f.tag_exclude.clear();
                }
            },
        );
        for level in Level::ALL {
            let color = level.color(ui.visuals().dark_mode);
            let label = tr!("%{level} 及以上", level = format!("{level:?}"));
            let r = ui
                .add_sized(
                    [28.0, 28.0],
                    egui::Button::selectable(
                        level == f.min_level,
                        RichText::new(level.short()).color(color).strong(),
                    ),
                )
                .on_hover_text(&label);
            if r.clicked() {
                f.min_level = level;
            }
            ui.ctx()
                .accesskit_node_builder(r.id, |n| n.set_label(label));
        }
    }
    fn suggestions(&mut self, ui: &mut egui::Ui, package: bool) {
        if package {
            let name = &mut self.cfg.filter.package;
            if ui
                .selectable_label(name.is_empty(), tr!("全部进程"))
                .clicked()
            {
                name.clear();
                ui.close();
            }
            let query = name.trim().to_ascii_lowercase();
            egui::ScrollArea::vertical()
                .max_height(235.0)
                .show(ui, |ui| {
                    for p in self
                        .live
                        .packages
                        .iter()
                        .filter(|p| p.to_ascii_lowercase().contains(&query))
                    {
                        if ui.selectable_label(name == p, p).clicked() {
                            name.clone_from(p);
                            ui.close();
                        }
                    }
                });
            if ui.button(tr!("刷新包列表")).clicked() {
                self.live.packages();
            }
        } else {
            let mut changed = false;
            if self.cfg.filter_history.is_empty() {
                ui.label(tr!("暂无筛选历史"));
            }
            egui::ScrollArea::vertical()
                .max_height(235.0)
                .show(ui, |ui| {
                    self.cfg.filter_history.retain(|q| {
                        ui.horizontal(|ui| {
                            let delete = ui
                                .small_button("×")
                                .on_hover_text(tr!("删除此条历史"))
                                .clicked();
                            changed |= delete;
                            if ui
                                .add(
                                    egui::Button::selectable(*q == self.cfg.filter.query, q)
                                        .truncate(),
                                )
                                .clicked()
                            {
                                self.cfg.filter.query.clone_from(q);
                                ui.close();
                            }
                            !delete
                        })
                        .inner
                    });
                });
            if ui.button(tr!("清空历史")).clicked() {
                self.cfg.filter_history.clear();
                changed = true;
            }
            if changed {
                self.dirty();
            }
        }
    }
}

impl CiallogcatApp {
    fn notices(&mut self, root: &mut egui::Ui) {
        if let Some((path, doc)) = &self.files.opened {
            egui::Panel::top("offline").show(root, |ui| {
                let health = if doc.end.capture.completeness == "partial" {
                    tr!("已知不完整")
                } else {
                    tr!("未知")
                };
                ui.add(
                    egui::Label::new(format!(
                        "{} · {} · {} · {}",
                        path.display(),
                        doc.header.source.device_serial,
                        doc.end.scope.kind,
                        health
                    ))
                    .truncate(),
                );
            });
        }
        if let Some(c) = &self.view.context {
            let expired = c.origin < self.view.base;
            let n = c.rows.len();
            egui::Panel::top("context").show(root, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button(tr!("返回筛选位置")).clicked() {
                        self.leave_context();
                    }
                    ui.label(tr!(
                        "上下文 · %{count} 条 · 暂时显示前后各 50 条，不受筛选条件隐藏",
                        count = n
                    ));
                    if expired {
                        ui.label(tr!("原日志已过期"));
                    }
                })
            });
        }
        if !self.cfg.filter.package.trim().is_empty() {
            egui::Panel::top("ownership").show(root, |ui| {
                ui.horizontal_wrapped(|ui| self.ownership(ui));
            });
        }
    }

    fn ownership(&mut self, ui: &mut egui::Ui) {
        let count = self.view.entries.unresolved_count();
        if count > 0 {
            ui.label(tr!(
                "包名基于近期 ps 推测；%{count} 条已解析日志归属未知，可能被隐藏（含崩溃）。",
                count = count
            ));
            if ui.button(tr!("清除包名限制以查看")).clicked() {
                self.cfg.filter.package.clear();
            }
        }
        let w = &self.live.source.watch;
        ui.menu_button(tr!("进程变化"), |ui| {
            ui.label(tr!(
                "来自定期 ps 快照；出现/消失是主机侧观测，不是精确的启动/退出时间。"
            ));
            if !w.current_known || w.package != self.cfg.filter.package.trim() {
                ui.label(tr!("等待当前应用的新进程快照；未知不等于没有进程。"));
            }
            if w.truncated_sample {
                ui.label(tr!("本次最多跟踪 128 个进程，已达上限。"));
            }
            if w.package == self.cfg.filter.package.trim() {
                for e in w.recent.iter().rev() {
                    ui.label(format!("{} · {} · {}", tr!(e.label()), e.pid, e.name));
                }
                if w.omitted_changes > 0 {
                    ui.label(tr!(
                        "另有 %{count} 条较早观察已从此列表移除。",
                        count = w.omitted_changes
                    ));
                }
            }
        });
    }

    fn status_bar(&mut self, root: &mut egui::Ui) {
        egui::Panel::bottom("status")
            .exact_size(30.0)
            .show(root, |ui| {
                ui.horizontal_centered(|ui| self.status_controls(ui));
            });
    }

    fn status_controls(&mut self, ui: &mut egui::Ui) {
        let v = &mut self.view;
        let state = if self.files.opened.is_some() {
            tr!("文件 · 只读")
        } else {
            self.live.label()
        };
        ui.add(egui::Label::new(&state).truncate())
            .on_hover_text(state);
        let dropped = if v.base == 0 {
            String::new()
        } else {
            tr!(" · 已移除 %{count} 条", count = v.base)
        };
        ui.label(tr!(
            "%{count} 条日志 · %{rate}/秒%{dropped}",
            count = v.entries.len(), rate = self.rate.2 : {:.0}, dropped = dropped
        ));
        ui.label(tr!("%{count} 条匹配", count = v.matches.len()))
            .on_hover_text(tr!(
                "保留日志 ≈ %{used} / %{limit} MiB",
                used = v.entries.memory_bytes() as f64 / MIB as f64 : {:.1},
                limit = self.cfg.memory_limit_mib
            ));
        if v.busy() {
            ui.spinner()
                .on_hover_text(tr!("筛选中，当前结果可能尚未完整"));
        }
        if v.copy.pending {
            if ui
                .small_button(tr!("取消复制"))
                .on_hover_text(tr!(
                    "正在准备完整日志；完成后需点击复制，不会自动覆盖剪贴板。"
                ))
                .clicked()
            {
                v.copy.cancel();
            }
            if v.copy.ready.is_some() && ui.small_button(tr!("复制已准备好")).clicked() {
                let text = v.copy.ready.take().unwrap();
                v.copy.commit(ui.ctx(), text);
            }
        }
        if let Some(op) = self.files.running {
            ui.spinner();
            ui.label(if op == FileAction::Open {
                tr!("正在验证并打开…")
            } else {
                tr!("正在保存固定快照…")
            });
            if ui.small_button(tr!("取消操作")).clicked() {
                self.files.cancel();
            }
        }
        if let Some(op) = self.files.retry
            && ui.small_button(tr!("修改路径重试…")).clicked()
        {
            self.focus_input = true;
            self.dialog = Some(Dialog::Path(op));
        }
        if let Some(message) = v.error.as_ref().or(self.notice.as_ref()) {
            ui.menu_button(tr!("详情"), |ui| {
                ui.set_max_width(410.0);
                ui.label(message);
                if ui.button(tr!("复制诊断")).clicked() {
                    v.copy.commit(ui.ctx(), message.clone());
                }
            });
            let dismiss = ui.small_button("×").clicked();
            ui.add(egui::Label::new(message).truncate());
            if dismiss {
                self.notice = None;
                self.files.retry = None;
            }
        }
    }
}
