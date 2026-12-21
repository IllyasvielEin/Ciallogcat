//! Read-only diagnostics are isolated from the streaming ADB process.
use super::*;
use ciallogcat::diagnostics;

type Request = (PathBuf, String, Vec<LogBuffer>);
pub struct Diagnostics {
    pub report: Option<Value>,
    pub worker: Worker<Request, Value>,
    running: bool,
}
impl Diagnostics {
    pub fn new(wake: WakeSignal) -> Self {
        let collect = |(adb, serial, buffers): Request, cancel: &AtomicBool| {
            diagnostics::collect(
                &adb,
                &serial,
                &buffers,
                Duration::from_secs(10),
                Duration::from_secs(2),
                16384,
                cancel,
            )
        };
        Self {
            worker: Worker::new(wake, collect),
            report: None,
            running: false,
        }
    }
    pub fn poll(&mut self) {
        if let Some(report) = self.worker.take() {
            self.report = Some(report);
            self.running = false;
        }
    }
}
impl CiallogcatApp {
    pub fn diagnose(&mut self) {
        self.dialog = Some(Dialog::Diagnostics);
        if let (Some(path), Some(serial)) = (&self.live.adb, &self.live.device) {
            self.diagnostics.worker.replace(Some((
                path.clone(),
                serial.clone(),
                self.cfg.buffers.clone(),
            )));
            self.diagnostics.running = true;
        }
    }
    pub fn diagnostics_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading(tr!("只读设备诊断"));
        ui.label(tr!(
            "本机日志内存预算 %{limit} MiB，不含队列、快照、剪贴板或总 RSS；设备 logd buffer 容量见下方。",
            limit = self.cfg.memory_limit_mib
        ));
        if self.diagnostics.running {
            ui.spinner();
            if ui.button(tr!("取消查询")).clicked() {
                self.diagnostics.worker.replace(None);
                self.diagnostics.running = false;
            }
        } else if self.live.device.is_none() || self.live.adb.is_none() {
            ui.label(tr!("请选择设备并配置 ADB 后查询。已有报告仍可查看。"));
        } else if ui.button(tr!("重新查询")).clicked() {
            self.diagnose();
        }
        if let Some(report) = &self.diagnostics.report {
            if ui.button(tr!("复制诊断报告")).clicked() {
                self.view
                    .copy
                    .commit(ui.ctx(), serde_json::to_string_pretty(report).unwrap());
            }
            if report["serial"].as_str() != self.live.device.as_deref() {
                ui.label(tr!("这是另一设备的历史报告。切换设备后请重新查询。"));
            }
            ui.label(tr!(
                "设备 %{serial} · 完成于 %{time} · 耗时 %{elapsed} ms",
                serial = report["serial"],
                time = report["finished_unix_ms"],
                elapsed = report["elapsed_ms"]
            ));
            ui.label(if report["complete"] == true {
                tr!("各项查询已完成。")
            } else {
                tr!("部分查询未完成或输出受限；下方逐项保留结果。")
            });
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for p in report["observations"].as_array().into_iter().flatten() {
                        let status = match p["status"].as_str().unwrap_or_default() {
                            "success" => "成功",
                            "unsupported" => "不支持",
                            "permission_denied" => "无权限",
                            "timed_out" => "超时",
                            "cancelled" => "已取消",
                            _ => "未知 / 未成功",
                        };
                        ui.collapsing(
                            format!(
                                "{} · {}",
                                p["probe"].as_str().unwrap_or_default(),
                                tr!(status)
                            ),
                            |ui| {
                                for name in ["stdout", "stderr"] {
                                    let stream=&p[name];
                                    let flag=|field:&str,label:&str| if stream[field]==true {tr!(label)}else{String::new()};
                                    ui.strong(tr!(
                                        "%{label} · 保留 %{retained} / 实际 %{observed} 字节%{truncated}%{lossy}",
                                        label = name, retained = stream["retained_bytes"], observed = stream["observed_bytes"],
                                        truncated = flag("truncated"," · 已截断"), lossy = flag("lossy_utf8"," · 显示发生 UTF-8 替换")
                                    ));
                                    ui.monospace(stream["text"].as_str().unwrap_or_default());
                                }
                                if let Some(e) = p["error"].as_str() {
                                    ui.label(e);
                                }
                            },
                        );
                    }
                });
        }
    }
}
