//! Small table-specific layout state and semantic cell wrappers.
use super::*;
use egui_extras::{Column, TableBuilder};

pub(super) const HEADERS: [&str; 6] = ["TIME", "LV", "PID / TID", "PROCESS", "TAG", "MESSAGE"];

#[derive(Default)]
pub(super) struct LogColumns {
    compact: Option<bool>,
    // Explicit drags override only that column for this application session.
    manual: [Option<f32>; 2],
    // egui applies divider motion after painting; capture its width next frame.
    dragging: [bool; 2],
}
impl LogColumns {
    pub(super) fn prepare(&mut self, compact: bool) -> bool {
        if self.dragging.iter().any(|dragging| *dragging) {
            return false;
        }
        let changed = self.compact.is_some_and(|old| old != compact);
        self.compact = Some(compact);
        changed
    }
    pub(super) fn widths(&self, compact: bool) -> [f32; 2] {
        let defaults = if compact {
            [140.0, 110.0]
        } else {
            [210.0, 165.0]
        };
        std::array::from_fn(|i| self.manual[i].unwrap_or(defaults[i]))
    }
    pub(super) fn finish(&mut self, ctx: &egui::Context, table_id: egui::Id, widths: [f32; 2]) {
        for (i, width) in widths.into_iter().enumerate() {
            if self.dragging[i] {
                self.manual[i] = Some(width);
            }
            self.dragging[i] = ctx
                .read_response(table_id.with("resize_column").with(i + 3))
                .is_some_and(|response| response.dragged());
        }
    }
}

/// Real focusable row widget. The first cell supplies the row y range, but
/// its narrow horizontal clip must not limit row hit-testing or focus bounds.
pub(super) fn row_response(
    ui: &mut egui::Ui,
    identity: egui::Id,
    table: egui::Rect,
    clip: egui::Rect,
) -> egui::Response {
    let rect = egui::Rect::from_x_y_ranges(table.x_range(), ui.max_rect().y_range());
    let clip = egui::Rect::from_x_y_ranges(clip.x_range(), ui.clip_rect().y_range());
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .id(identity)
            .max_rect(rect)
            .sense(egui::Sense::click()),
    );
    row.set_clip_rect(clip);
    row.set_min_size(rect.size());
    row.response()
}

pub(super) fn cell(
    ui: &mut egui::Ui,
    row_id: egui::Id,
    row: usize,
    column: usize,
    value: &str,
    header: Option<egui::Id>,
    paint: impl FnOnce(&mut egui::Ui),
) -> egui::Id {
    if column != 0 {
        // Field cells are hover-only; the stable full-width row owns pointer
        // actions as well as focus. Its semantic children are not six buttons.
        ui.ctx()
            .accesskit_node_builder(ui.unique_id(), |node| node.set_hidden());
    }
    let rect = ui.max_rect();
    let inner = ui.scope_builder(
        egui::UiBuilder::new()
            .id(row_id.with(("field", column)))
            .accessibility_parent(row_id),
        |ui| {
            let id = ui.unique_id();
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_role(if header.is_some() {
                    egui::accesskit::Role::Cell
                } else {
                    egui::accesskit::Role::ColumnHeader
                });
                node.set_row_index(row);
                node.set_column_index(column);
                node.set_label(value);
                if let Some(header) = header {
                    node.set_described_by(vec![header.accesskit_id()]);
                }
            });
            paint(ui);
            id
        },
    );
    ui.ctx().accesskit_node_builder(inner.inner, |node| {
        node.set_bounds(egui::accesskit::Rect {
            x0: rect.min.x as f64,
            y0: rect.min.y as f64,
            x1: rect.max.x as f64,
            y1: rect.max.y as f64,
        });
    });
    inner.inner
}

fn preview(text: &str) -> &str {
    let s = &text[..text.floor_char_boundary(2048)];
    let end = s.find('\n').unwrap_or(s.len());
    if text.as_bytes().get(end) == Some(&b'\n') {
        s[..end].trim_end_matches('\r')
    } else {
        &s[..end]
    }
}

enum Request {
    Select(usize, egui::Modifiers),
    Open(usize),
    Copy(Option<usize>),
    Filter(String),
}
impl CiallogcatApp {
    fn empty_label(&self) -> String {
        if self.view.busy() {
            tr!("正在筛选日志…")
        } else if self.view.error.is_some() {
            tr!("正则无效。请修改消息条件，或关闭 .*。")
        } else if !self.view.entries.is_empty() {
            tr!("没有匹配日志。请检查包名、Tag 包含/排除、最低级别及消息筛选条件。")
        } else if self.files.opened.is_some() {
            tr!("文件中没有日志记录。可以打开其他文件或选择设备开始采集。")
        } else if self.live.adb.is_none() {
            tr!(
                "安装 Android platform-tools 后，点击刷新以查找 ADB。\n也可通过文件 / Ctrl+O 打开原生 JSONL，无需设备。"
            )
        } else if self.live.device.is_none() {
            tr!(
                "连接并授权 Android 设备，然后在上方选择。\n也可通过文件 / Ctrl+O 打开原生 JSONL，无需设备。"
            )
        } else if !self.live.requested() {
            tr!("采集已暂停。点击开始采集继续接收日志。")
        } else {
            tr!("正在等待所选设备的日志…")
        }
    }
    pub fn table(&mut self, root: &mut egui::Ui) {
        let mut request = None;
        let ctx = root.ctx().clone();
        egui::CentralPanel::default().show(root, |ui| {
            if self.view.rows().is_empty() {
                ui.centered_and_justified(|ui| ui.label(self.empty_label()));
                return;
            }
            let v = &mut self.view;
            let rect = ui.max_rect();
            let clip = ui.clip_rect();
            if ui.is_enabled()
                && ctx.input(|i| {
                    i.pointer.hover_pos().is_some_and(|p| rect.contains(p))
                        && (i.pointer.any_pressed() || i.smooth_scroll_delta.y > 0.0)
                })
            {
                v.follow = false;
                v.reveal = false;
            }
            ui.style_mut().interaction.selectable_labels = false;
            let compact = rect.width() < 1050.0;
            let reset = self.columns.prepare(compact);
            let mut widths = self.columns.widths(compact);
            let id = ui.id().with(egui::IdSalt::new("log_table"));
            let mut table = TableBuilder::new(ui)
                .id_salt("log_table")
                .striped(true)
                .resizable(true)
                .cell_layout(Layout::left_to_right(Align::Center))
                .column(Column::exact(145.0))
                .column(Column::exact(32.0))
                .column(Column::exact(90.0))
                .column(Column::initial(widths[0]).at_least(100.0))
                .column(Column::initial(widths[1]).at_least(80.0))
                .column(Column::remainder().at_least(180.0))
                .min_scrolled_height(0.0)
                .animate_scrolling(false)
                .stick_to_bottom(v.follow);
            if reset {
                table.reset();
            }
            let reveal = std::mem::take(&mut v.reveal);
            let restore = v.restore.take();
            let rows = v.rows();
            if v.follow && reveal {
                table = table.scroll_to_row(rows.len() - 1, Some(Align::BOTTOM));
            } else if reveal && let Some(pos) = v.selected.and_then(|i| rows.binary_search(&i).ok())
            {
                table = table.scroll_to_row(pos, None);
            } else if !v.follow
                && let Some(y) = restore
            {
                table = table.vertical_scroll_offset(y);
            }
            let mut headers = [egui::Id::NULL; 6];
            let mut parent = egui::Id::NULL;
            let out = table
                .header(30.0, |mut r| {
                    for (n, h) in HEADERS.iter().enumerate() {
                        r.col(|ui| {
                            if n == 0 {
                                parent = ui.unique_id();
                                ctx.accesskit_node_builder(parent, |node| {
                                    node.set_role(egui::accesskit::Role::Row);
                                    node.set_row_index(0);
                                });
                            }
                            if (3..=4).contains(&n) {
                                widths[n - 3] = ui.max_rect().width();
                            }
                            headers[n] = cell(ui, parent, 0, n, h, None, |ui| {
                                ui.strong(*h);
                            });
                        });
                    }
                })
                .body(|body| {
                    body.rows(self.cfg.row_height, rows.len(), |mut row| {
                        let pos = row.index();
                        let i = rows[pos];
                        let selected = v.selection.contains(i);
                        row.set_selected(selected);
                        let e = &v.entries[i - v.base];
                        let log = e.log_fields();
                        let ids =
                            log.map_or_else(String::new, |f| format!("{} / {}", f.pid, f.tid));
                        let msg = preview(&e.message);
                        let prefix = if log.is_none() {
                            format!("[{}] ", e.kind.label())
                        } else {
                            String::new()
                        };
                        let fields = [
                            log.map_or("", |f| preview(&f.time)),
                            log.map_or("", |f| f.level.short()),
                            &ids,
                            log.map_or("", |f| preview(f.process_name())),
                            log.map_or("", |f| preview(&f.tag)),
                            msg,
                        ];
                        let mut response = None;
                        for (column, text) in fields.iter().enumerate() {
                            row.col(|ui| {
                                if column == 0 {
                                    response = Some(row_response(
                                        ui,
                                        egui::Id::new((v.epoch, i)),
                                        rect,
                                        clip,
                                    ));
                                }
                                let id = response.as_ref().unwrap().id;
                                cell(ui, id, pos + 1, column, text, Some(headers[column]), |ui| {
                                    let dark = ui.visuals().dark_mode;
                                    if column == 5 {
                                        let hits: Vec<_> = v
                                            .matcher
                                            .iter()
                                            .flat_map(|r| r.find_iter(msg))
                                            .take(24)
                                            .map(|m| {
                                                m.start() + prefix.len()..m.end() + prefix.len()
                                            })
                                            .collect();
                                        let text = reading_ui::detail_layout(
                                            &format!("{prefix}{msg}"),
                                            0,
                                            &hits,
                                            None,
                                            ui.visuals().text_color(),
                                            dark,
                                        );
                                        ui.add(egui::Label::new(text).truncate());
                                    } else {
                                        let mut t = RichText::new(*text).monospace().size(12.0);
                                        if matches!(column, 1 | 4) && !selected {
                                            t = t.color(e.level.color(dark));
                                        }
                                        ui.add(egui::Label::new(t).truncate());
                                    }
                                });
                            });
                        }
                        let r = response.unwrap() | row.response();
                        ctx.accesskit_node_builder(r.id, |node| {
                            node.set_role(egui::accesskit::Role::Row);
                            node.set_label(format!("{prefix}{}", fields.join(" ")));
                            node.set_row_index(pos + 1);
                            node.set_selected(selected);
                        });
                        if reveal && v.selected == Some(i) && !ctx.text_edit_focused() {
                            r.request_focus();
                        }
                        if r.has_focus() && !selected {
                            ctx.layer_painter(r.layer_id)
                                .with_clip_rect(clip)
                                .rect_stroke(
                                    r.rect,
                                    0.0,
                                    egui::Stroke::new(1.0, Color32::GRAY),
                                    egui::StrokeKind::Inside,
                                );
                        }
                        if r.clicked() {
                            r.request_focus();
                            request = Some(Request::Select(i, ctx.input(|i| i.modifiers)));
                        }
                        r.context_menu(|ui| {
                            if v.context.is_none() && ui.button(tr!("查看上下文")).clicked() {
                                request = Some(Request::Open(i));
                            }
                            if selected && ui.button(tr!("复制选中日志")).clicked() {
                                request = Some(Request::Copy(None));
                            }
                            if ui.button(tr!("复制完整日志")).clicked() {
                                request = Some(Request::Copy(Some(i)));
                            }
                            if let Some(p) = &e.process
                                && ui.button(tr!("仅看此进程")).clicked()
                            {
                                request = Some(Request::Filter(p.to_string()));
                            }
                            if request.is_some() {
                                ui.close();
                            }
                        });
                    })
                });
            ctx.accesskit_node_builder(ui.unique_id(), |node| {
                node.set_role(egui::accesskit::Role::Table);
                node.set_label(tr!("筛选后的日志"));
                node.set_row_count(rows.len() + 1);
                node.set_column_count(6);
                node.set_multiselectable();
            });
            v.scroll = out.state.offset.y;
            self.columns.finish(&ctx, id, widths);
        });
        match request {
            Some(Request::Select(i, m)) => self.view.select(i, m.shift, m.command),
            Some(Request::Open(i)) => self.context(i),
            Some(Request::Copy(i)) => self.copy_rows(&ctx, i),
            Some(Request::Filter(name)) => self.cfg.filter.package = name,
            None => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responsive_defaults_return_without_overwriting_individual_drags() {
        let mut columns = LogColumns::default();
        assert!(!columns.prepare(false));
        assert_eq!(columns.widths(false), [210.0, 165.0]);
        assert!(columns.prepare(true));
        assert_eq!(columns.widths(true), [140.0, 110.0]);
        assert!(!columns.prepare(true));
        assert!(columns.prepare(false));
        assert_eq!(columns.widths(false), [210.0, 165.0]);
        columns.manual[0] = Some(188.0);
        assert!(columns.prepare(true));
        assert_eq!(columns.widths(true), [188.0, 110.0]);
        assert!(columns.prepare(false));
        assert_eq!(columns.widths(false), [188.0, 165.0]);
    }

    #[test]
    fn breakpoint_reset_waits_for_pending_actual_divider_drag() {
        let mut columns = LogColumns::default();
        columns.prepare(false);
        columns.dragging[1] = true;
        assert!(!columns.prepare(true));
        assert_eq!(columns.compact, Some(false));
        columns.finish(
            &egui::Context::default(),
            egui::Id::new("test"),
            [210.0, 135.0],
        );
        assert_eq!(columns.manual, [None, Some(135.0)]);
        assert!(columns.prepare(true));
        assert_eq!(columns.widths(true), [140.0, 135.0]);
    }
}
