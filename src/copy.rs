//! Only an explicit click may transfer the result of a large background copy.
use super::*;

pub const MAX_BYTES: usize = 16 * MIB;
type Request = (LogStore, Vec<usize>, Language);

pub fn build((entries, indices, language): Request, cancel: &AtomicBool) -> Result<String, String> {
    i18n::set(language);
    let mut text = String::new();
    for i in indices {
        if cancel.load(Ordering::Relaxed) {
            return Err(tr!("已取消复制准备。"));
        }
        let row = &entries[i];
        if !text.is_empty() {
            text.push('\n');
        }
        use std::fmt::Write;
        write!(text, "{row}").unwrap();
        if text.len() > MAX_BYTES {
            return Err(tr!(
                "所选日志至少需要 %{minimum} 字节，超过剪贴板上限 %{limit} 字节。请减少选择的行数。",
                minimum = text.len(),
                limit = MAX_BYTES
            ));
        }
    }
    Ok(text)
}

pub struct Clipboard {
    worker: Worker<Request, Result<String, String>>,
    pub pending: bool,
    pub ready: Option<String>,
}
impl Clipboard {
    pub fn new(wake: WakeSignal) -> Self {
        Self {
            worker: Worker::new(wake, build),
            pending: false,
            ready: None,
        }
    }
    pub fn cancel(&mut self) {
        if self.pending {
            self.worker.replace(None);
        }
        self.pending = false;
        self.ready = None;
    }
    pub fn poll(&mut self) -> Option<String> {
        match self.worker.take()? {
            Ok(text) => {
                self.ready = Some(text);
                None
            }
            Err(e) => {
                self.pending = false;
                Some(e)
            }
        }
    }
    pub fn commit(&mut self, ctx: &egui::Context, text: String) {
        self.cancel();
        ctx.copy_text(text);
    }
}
impl CiallogcatApp {
    pub fn copy_rows(&mut self, ctx: &egui::Context, row: Option<usize>) {
        let v = &mut self.view;
        v.copy.cancel();
        if v.filtering() {
            self.notice = Some(tr!(
                "所选日志仍在检查筛选；请在筛选完成后重新复制，本次未复制任何内容。"
            ));
            return;
        }
        let indices: Vec<_> = if let Some(i) = row {
            vec![i - v.base]
        } else {
            v.selection.indices().map(|i| i - v.base).collect()
        };
        if indices.is_empty() {
            return;
        }
        let small = indices.len() < 64
            && indices
                .iter()
                .map(|&i| v.entries[i].payload_bytes())
                .sum::<usize>()
                < 65536;
        let job = (v.entries.clone(), indices, self.cfg.language());
        if small {
            match build(job, &AtomicBool::new(false)) {
                Ok(text) => v.copy.commit(ctx, text),
                Err(e) => self.notice = Some(e),
            }
        } else {
            v.copy.pending = true;
            v.copy.worker.replace(Some(job));
        }
    }
}
