use super::*;
use std::ops::Range;
/// Highlight only ranges intersecting this displayed segment. Matching always
/// happens against the complete message, so anchors and cross-segment regexes
/// retain the same meaning as filtering.
pub(super) fn detail_layout(
    text: &str,
    offset: usize,
    hits: &[Range<usize>],
    current: Option<usize>,
    visuals: &egui::Visuals,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let base = TextFormat {
        font_id: FontId::monospace(12.5),
        color: visuals.text_color(),
        ..Default::default()
    };
    let mut cursor = 0;
    let begin = hits.partition_point(|hit| hit.end <= offset && hit.start < offset);
    for (index, hit) in hits.iter().enumerate().skip(begin) {
        if hit.start > offset + text.len() {
            break;
        }
        let start = hit.start.saturating_sub(offset).min(text.len());
        let end = hit.end.saturating_sub(offset).min(text.len());
        if start < cursor {
            continue;
        }
        job.append(&text[cursor..start], 0.0, base.clone());
        let mut highlighted = base.clone();
        highlighted.background = if current == Some(index) {
            Color32::from_rgb(135, 92, 12)
        } else if visuals.dark_mode {
            Color32::from_rgb(87, 70, 24)
        } else {
            Color32::from_rgb(255, 232, 159)
        };
        highlighted.color = if current == Some(index) || visuals.dark_mode {
            Color32::from_rgb(255, 235, 175)
        } else {
            Color32::from_rgb(100, 60, 0)
        };
        job.append(&text[start..end], 0.0, highlighted);
        cursor = end;
    }
    job.append(&text[cursor..], 0.0, base);
    job
}

pub fn loss_note(truncated: bool, lossy: bool) -> String {
    let mut note = String::new();
    if truncated {
        note += &tr!(" · 已截断");
    }
    if lossy {
        note += &tr!(" · 显示发生 UTF-8 替换");
    }
    note
}

pub fn segments(text: &str) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let end = text.floor_char_boundary(start + 512);
        let end = text[start..end].find('\n').map_or_else(
            || end + usize::from(text[end..].starts_with('\n')),
            |n| start + n + 1,
        );
        rows.push(start..end);
        start = end;
    }
    rows
}
impl CiallogcatApp {
    pub fn context(&mut self, i: usize) {
        let v = &mut self.view;
        if !(v.base..v.end()).contains(&i) || v.filtering() {
            return;
        }
        let stride = self.cfg.row_height + 6.0;
        let rows = (v.base.max(i.saturating_sub(50))..v.end().min(i + 51)).collect();
        if let Some(context) = &mut v.context {
            context.rows = rows;
            context.origin = i;
        } else {
            v.context = Some(reading::Context {
                rows,
                origin: i,
                top: v.matches.get((v.scroll / stride) as usize).copied(),
                fraction: v.scroll % stride,
            });
        }
        v.select(i, false, false);
    }
    pub fn leave_context(&mut self) {
        let v = &mut self.view;
        if let Some(c) = v.context.take() {
            v.clear_selection();
            if v.matches.binary_search(&c.origin).is_ok() {
                v.select(c.origin, false, false);
            } else {
                self.notice = Some(tr!("原日志已过期或不再匹配；已返回当前筛选结果。"));
            }
            v.restore = c
                .top
                .and_then(|i| v.matches.binary_search(&i).ok())
                .map(|r| r as f32 * (self.cfg.row_height + 6.0) + c.fraction);
            v.reveal = v.restore.is_none();
        }
    }
    pub fn incident(&mut self) {
        let v = &self.view;
        let selected = v.selected.map(|i| i - v.base);
        if let Some(i) = v.entries.next_incident(selected) {
            let absolute = i + v.base;
            self.context(absolute);
            self.cfg.show_details = true;
            self.dirty();
        } else {
            self.notice = Some(tr!(
                "保留日志中没有匹配已知崩溃 / ANR 签名的记录；这不证明没有故障。"
            ));
        }
    }
    pub fn details(&mut self, root: &mut egui::Ui) {
        let Some(i) = self.view.selected.filter(|_| self.cfg.show_details) else {
            return;
        };
        let e = self.view.entries[i - self.view.base].clone();
        let maximum = (root.available_height() * 0.66).max(110.0);
        egui::Panel::bottom("detail")
            .resizable(true)
            .default_size(186.0)
            .size_range(110.0..=maximum)
            .show(root, |ui| {
                ui.horizontal_wrapped(|ui| self.detail_actions(ui, i, &e));
                let mut meta = if let Some(f) = e.log_fields() {
                    let model::LogEntry {
                        time,
                        pid,
                        tid,
                        tag,
                        ..
                    } = f;
                    let source = match f.process_source {
                        Some(model::ProcessSource::PsSnapshot) => tr!(" (ps 推测)"),
                        Some(model::ProcessSource::LogLifecycle) => tr!(" (日志推断)"),
                        None => String::new(),
                    };
                    let level = f.level.short();
                    let process = f.process_name();
                    format!("{time}  {level}  {pid} / {tid}  {process}{source}  {tag}")
                } else {
                    format!("[{}]", e.kind.label())
                };
                if let Some(loss) = e.text_loss {
                    meta += &loss_note(loss.truncated, loss.invalid_utf8_replaced);
                }
                ui.add(egui::Label::new(RichText::new(&meta).monospace()).truncate())
                    .on_hover_text(meta);
                self.view.detail_text(ui, i, &e.message);
            });
    }

    fn detail_actions(&mut self, ui: &mut egui::Ui, i: usize, e: &model::LogEntry) {
        ui.strong(tr!("日志详情"));
        let title = if self.view.context.is_some() {
            tr!("返回筛选位置")
        } else {
            tr!("查看上下文")
        };
        if ui.button(title).clicked() {
            self.action(Action::Context, ui.ctx());
        }
        if !self.view.hits.ranges.is_empty() {
            for (title, back) in [("上一个", true), ("下一个", false)] {
                if ui.small_button(tr!(title)).clicked() {
                    self.action(Action::Hit(back), ui.ctx());
                }
            }
            let hits = &self.view.hits;
            let suffix = if hits.capped {
                tr!("+（定位上限）")
            } else {
                String::new()
            };
            ui.label(format!(
                "{} / {}{suffix}",
                hits.current.map_or(0, |x| x + 1),
                hits.ranges.len()
            ));
        }
        if ui.button(tr!("复制")).clicked() {
            self.copy_rows(ui.ctx(), Some(i));
        }
        if let Some(p) = e.provenance {
            let label = format!("seq #{} · segment {}", p.seq, p.segment);
            let hint = format!("{}\n{}", json!(p), tr!("点击复制 session_id / seq 引用"));
            if ui.link(label).on_hover_text(hint).clicked() {
                let reference = json!({"identity_scope":"capture_session","session_id":p.session_id,"seq":p.seq});
                self.view.copy.commit(ui.ctx(), reference.to_string());
            }
        }
        if let Some(h) = ciallogcat::incident::classify(e) {
            ui.strong(tr!(h.label())).on_hover_text(tr!(h.reason()));
        }
    }
}
impl View {
    fn detail_text(&mut self, ui: &mut egui::Ui, i: usize, text: &str) {
        let hits = &mut self.hits;
        let rows = &self.segments;
        if self.searching != Some(i) || rows.is_empty() {
            return;
        }
        let line = ui.text_style_height(&TextStyle::Monospace);
        let mut scroll = egui::ScrollArea::both()
            .id_salt((self.epoch, i))
            .auto_shrink([false, false]);
        if std::mem::take(&mut hits.jump)
            && let Some(hit) = hits.current.map(|n| &hits.ranges[n])
        {
            let row = rows
                .partition_point(|r| r.end <= hit.start)
                .min(rows.len() - 1);
            let prefix = &text[rows[row].start..hit.start];
            let x = ui.fonts_mut(|fonts| {
                fonts
                    .layout_no_wrap(prefix.into(), FontId::monospace(12.5), Color32::WHITE)
                    .size()
                    .x
            });
            scroll = scroll
                .vertical_scroll_offset(row as f32 * (line + ui.spacing().item_spacing.y))
                .horizontal_scroll_offset((x - ui.available_width() * 0.2).max(0.0));
        }
        scroll.show_rows(ui, line, rows.len(), |ui, visible| {
            for r in &rows[visible] {
                let chunk = text[r.clone()].trim_end_matches(['\r', '\n']);
                let job = detail_layout(chunk, r.start, &hits.ranges, hits.current, ui.visuals());
                ui.add(
                    egui::Label::new(job)
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .selectable(true),
                );
            }
        });
    }
}
