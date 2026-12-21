//! A candidate is fully validated off the UI thread. Keep the current view
//! until any drain and optional save have both succeeded.
use super::*;
use ciallogcat::{
    document::{self, Document, DocumentHeader, Summary},
    file_io,
};
use std::{
    fs::File,
    io::{self, BufReader},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAction {
    Open,
    Save,
    Export,
    SaveFirst,
}
use FileAction::*;

type Loaded = Option<(PathBuf, Document)>;

fn open(path: PathBuf, budget: usize, cancel: &AtomicBool) -> io::Result<Loaded> {
    if !path.is_file() {
        return Err(io::Error::other("Expected a regular JSONL file"));
    }
    let reader = BufReader::with_capacity(65536, File::open(&path)?);
    Ok(Some((path, document::load(reader, budget, cancel)?)))
}

fn retained(entries: &LogStore) -> Summary {
    let seq = |e: &model::LogEntry| e.provenance.map(|p| p.seq);
    Summary {
        first: entries.iter().next().and_then(seq),
        last: entries.iter().next_back().and_then(seq),
        count: entries.len() as u64,
    }
}

#[derive(Default)]
pub struct Files {
    pub opened: Loaded,
    worker: Worker<io::Result<Loaded>>,
    pub path: String,
    pub running: Option<FileAction>,
    pub retry: Option<FileAction>,
    candidate: Loaded,
    draining: Option<bool>,
}
impl Files {
    pub fn busy(&self) -> bool {
        self.running.is_some() || self.draining.is_some()
    }
    pub fn cancel(&mut self) {
        self.worker.cancel();
        self.candidate = None;
        self.draining = None;
        self.running = None;
    }
}
impl CiallogcatApp {
    pub fn snapshot(&self) -> Document {
        if let Some((_, d)) = &self.files.opened {
            return d.clone();
        }
        let s = &self.live.source;
        let entries = self.view.entries.clone();
        let mut header = DocumentHeader::live(s.session.id(), s.serial.clone(), s.buffers.clone());
        header.source.capture_scope = s.scope.clone();
        header.source.device_diagnostics = self
            .diagnostics
            .report
            .clone()
            .filter(|r| r["serial"] == s.serial);
        header.source.host_budgets = Some(json!({"memory_limit_mib":self.cfg.memory_limit_mib,
            "snapshot_bytes":s.budget.as_ref().map(|b|b.max_bytes)}));
        let state = if self.live.ctrl.active.is_some() {
            "active"
        } else {
            "stopped"
        };
        let mut end = retained(&entries).finish(&header, s.facts.snapshot(state));
        end.scope.omitted_before = Some(s.facts.omitted());
        Document {
            header,
            entries,
            end,
        }
    }
    pub fn file_allowed(&self, action: FileAction) -> bool {
        !self.files.busy()
            && (action == Open || self.files.opened.is_some() || !self.view.entries.is_empty())
            && (action != Export || (!self.view.busy() && self.view.error.is_none()))
    }
    pub fn submit_file(&mut self, action: FileAction, path: PathBuf) {
        if !self.file_allowed(action) {
            return;
        }
        self.files.path = path.display().to_string();
        self.files.retry = None;
        self.files.running = Some(action);
        let budget = self.cfg.memory_limit_mib * MIB;
        let doc = (action != Open).then(|| self.snapshot());
        let spec = (action == Export).then(|| self.cfg.filter.clone());
        self.files
            .worker
            .submit(self.wake.clone(), path, move |path, cancel| {
                let Some(doc) = doc else {
                    return open(path, budget, cancel);
                };
                file_io::write_new_file(&path, cancel, |out| {
                    document::write_snapshot(out, doc, spec.as_ref(), cancel)
                })?;
                Ok(None)
            });
        self.notice = None;
        self.dialog = None;
    }
    fn replace_view(&mut self, save: bool) {
        self.live.request(Intent::Closed);
        self.files.draining = Some(save);
        self.dialog = Some(Dialog::Replace);
    }
    fn install(&mut self) {
        let Some((path, doc)) = self.files.candidate.take() else {
            return;
        };
        self.dialog = None;
        if doc.entries.memory_bytes() > self.cfg.memory_limit_mib * MIB {
            self.notice = Some(tr!("候选文件超出当前预算，未替换现有日志。"));
            return;
        }
        self.live.source = Default::default();
        self.cfg.filter.package.clear();
        self.view.reset(doc.entries.clone(), false);
        self.files.opened = Some((path, doc));
    }
    pub fn poll_files(&mut self) {
        if let Some(result) = self.files.worker.take() {
            let action = self.files.running.take().unwrap();
            match result {
                Ok(Some(candidate)) => {
                    self.files.candidate = Some(candidate);
                    if self.view.entries.is_empty() && self.live.ctrl.active.is_none() {
                        self.replace_view(false);
                    } else {
                        self.dialog = Some(Dialog::Replace);
                    }
                }
                Ok(None) if action == SaveFirst => self.install(),
                Ok(None) => self.notice = Some(format!("{} · {}", tr!("保存"), self.files.path)),
                Err(e) => {
                    self.files.retry = Some(if action == SaveFirst { Save } else { action });
                    self.files.candidate = None;
                    self.notice = Some(format!("{} · {e}", self.files.path));
                    if action == SaveFirst {
                        self.dialog = None;
                    }
                }
            }
        }
        if self.files.draining.is_some()
            && matches!(
                self.live.ctrl.status,
                ciallogcat::capture_controller::Status::Failed(_)
            )
        {
            self.files.cancel();
            self.dialog = None;
            self.notice = Some(tr!(
                "无法确认旧采集停止，未替换当前日志。请先处理采集错误。"
            ));
        } else if self.live.ctrl.active.is_none()
            && let Some(save) = self.files.draining.take()
        {
            if save {
                self.files.path.clear();
                self.dialog = Some(Dialog::Path(SaveFirst));
            } else {
                self.install();
            }
        }
    }
    pub fn file_modal(&mut self, ui: &mut egui::Ui, action: FileAction) {
        let opening = action == Open;
        ui.heading(match action {
            Open => tr!("打开日志文件"),
            Export => tr!("导出当前筛选结果"),
            _ => tr!("另存保留日志"),
        });
        ui.label(if opening {
            tr!("输入本地原生 JSONL 日志文件路径，也可取消后将文件拖入窗口。")
        } else {
            tr!("输入新文件路径。保存固定快照，不包含后续到达的日志；已有文件不会被覆盖。")
        });
        if !opening {
            let Summary { first, last, count } = retained(&self.view.entries);
            ui.label(if action == Export {
                tr!(
                    "当前匹配 %{matched} / 保留 %{retained} 条；导出保留筛选条件及采集事实。",
                    matched = self.view.matches.len(),
                    retained = count
                )
            } else {
                tr!(
                    "当前保留 %{retained} 条；包括未匹配筛选的记录。",
                    retained = count
                )
            });
            if let (Some(first), Some(last)) = (first, last) {
                ui.label(tr!(
                    "来源保留范围：seq %{first}–%{last}；范围内可能有筛选或历史缺口。",
                    first = first,
                    last = last
                ));
            }
            if action == SaveFirst {
                ui.label(tr!("保存成功后打开文件。当前采集已停止。"));
            }
        }
        let field = ui.add(egui::TextEdit::singleline(&mut self.files.path).desired_width(480.0));
        if self.focus_input {
            field.request_focus();
            self.focus_input = false;
        }
        let submit = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let path = self.files.path.trim();
        if !path.is_empty()
            && (submit
                || ui
                    .button(if opening {
                        tr!("打开并验证")
                    } else {
                        tr!("保存")
                    })
                    .clicked())
        {
            self.submit_file(action, PathBuf::from(path));
            if action == SaveFirst {
                self.dialog = Some(Dialog::Replace);
            }
        }
    }
    pub fn replace_modal(&mut self, ui: &mut egui::Ui) {
        if self.files.busy() {
            ui.spinner();
            ui.label(if self.files.running.is_some() {
                tr!("正在保存当前日志…")
            } else {
                tr!("等待当前采集停止并接收剩余日志…")
            });
        } else if let Some((path, doc)) = &self.files.candidate {
            ui.heading(tr!("打开文件并替换当前视图？"));
            ui.label(tr!(
                "%{path} 已验证，共 %{count} 条记录。",
                path = path.display(),
                count = doc.entries.len()
            ));
            ui.label(tr!("替换后当前内存日志将被移除。可以先停止采集并保存，再打开文件；保存失败会保留原视图。"));
            ui.horizontal(|ui| {
                if ui.button(tr!("保存后打开…")).clicked() {
                    self.replace_view(true);
                }
                if ui.button(tr!("直接替换")).clicked() {
                    self.replace_view(false);
                }
            });
        }
    }
}
#[cfg(test)]
#[path = "file_ui_tests.rs"]
mod tests;
