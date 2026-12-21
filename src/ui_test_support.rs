//! Drive the actual root UI with keyboard, pointer and clipboard events.
use super::*;
use model::{LogEntry, ProcessSource};

pub fn append(app: &mut CiallogcatApp, mut row: LogEntry) {
    let s = &mut app.live.source;
    if s.serial.is_empty() {
        s.serial = "fake".into();
        s.buffers = app.cfg.buffers.clone();
        s.session.begin_attempt(&s.buffers, &s.scope).unwrap();
        s.session.stream_started().unwrap();
    }
    row.provenance = Some(
        s.session
            .next_record(Some(1_700_000_000_000 + s.session.last_seq()))
            .unwrap(),
    );
    app.view.entries.push(row);
}

pub fn entry(text: impl Into<Arc<str>>) -> LogEntry {
    let mut row = LogEntry::new(
        "12-20 18:20:20.000",
        23456,
        23457,
        "Shop",
        Level::Info,
        text.into(),
    );
    row.process = Some("com.example.app:remote".into());
    row.process_source = Some(ProcessSource::PsSnapshot);
    row
}

pub fn wait(ctx: &egui::Context, app: &mut CiallogcatApp, end: impl Fn(&CiallogcatApp) -> bool) {
    let start = Instant::now();
    loop {
        app.poll(ctx);
        if end(app) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timeout, notice {:?}, filter {:?}",
            app.notice,
            app.view.error
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

pub struct Harness {
    pub ctx: egui::Context,
    pub app: CiallogcatApp,
    pub labels: Vec<(String, egui::Rect)>,
    pub copied: Vec<String>,
    pub nodes: Vec<egui::accesskit::Node>,
    pub size: egui::Vec2,
}

impl Harness {
    pub fn new(rows: usize) -> Self {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let cfg = AppConfig {
            filter_history: vec!["timeout".into(), "fatal".into()],
            language: Some(Language::ZhCn),
            ..Default::default()
        };
        let mut app = CiallogcatApp::with_config(&ctx, cfg, None);
        app.live.packages = vec!["com.example.app".into(), "com.example.other".into()];
        for i in 0..rows {
            append(&mut app, entry(format!("log line {i}")));
        }
        let mut h = Self {
            ctx,
            app,
            labels: vec![],
            copied: vec![],
            nodes: vec![],
            size: egui::vec2(1280.0, 820.0),
        };
        h.settle();
        h
    }
    pub fn settle(&mut self) {
        wait(&self.ctx, &mut self.app, |a| {
            !a.view.busy() && !a.files.busy()
        });
        self.paint();
    }
    pub fn paint(&mut self) {
        for _ in 0..3 {
            self.frame(vec![]);
        }
    }
    pub fn frame(&mut self, mut events: Vec<egui::Event>) {
        let modifiers = events
            .iter()
            .find_map(|e| match e {
                egui::Event::Key { modifiers, .. }
                | egui::Event::PointerButton { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        events.insert(0, egui::Event::ModifiersChanged(modifiers));
        self.input(egui::RawInput {
            events,
            ..Default::default()
        });
    }
    pub fn input(&mut self, mut raw: egui::RawInput) {
        raw.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size));
        let mut output = self.ctx.run_ui(raw, |ui| {
            self.app.poll(ui.ctx());
            self.app.render(ui);
        });
        output.textures_delta.clear();
        for command in output.platform_output.commands {
            if let egui::OutputCommand::CopyText(text) = command {
                self.copied.push(text);
            }
        }
        self.nodes = output
            .platform_output
            .accesskit_update
            .into_iter()
            .flat_map(|u| u.nodes.into_iter().map(|(_, node)| node))
            .collect();
        fn collect(s: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match s {
                egui::Shape::Text(t) => {
                    out.push((t.galley.text().into(), t.visual_bounding_rect()))
                }
                egui::Shape::Vec(v) => {
                    for s in v {
                        collect(s, out)
                    }
                }
                _ => (),
            }
        }
        self.labels.clear();
        for s in output.shapes {
            collect(&s.shape, &mut self.labels);
        }
    }
    pub fn has(&self, text: &str) -> bool {
        self.labels.iter().any(|(t, _)| t == text)
    }
    pub fn pos(&self, text: &str) -> egui::Pos2 {
        self.labels
            .iter()
            .rev()
            .find(|(t, _)| t == text)
            .unwrap_or_else(|| {
                panic!(
                    "missing {text} in {:?}",
                    self.labels.iter().map(|(t, _)| t).collect::<Vec<_>>()
                )
            })
            .1
            .center()
    }
    pub fn click(
        &mut self,
        pos: egui::Pos2,
        button: egui::PointerButton,
        modifiers: egui::Modifiers,
    ) {
        self.frame(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![egui::Event::PointerButton {
                button,
                pos,
                pressed,
                modifiers,
            }]);
        }
        self.paint();
    }
    pub fn label(&mut self, text: &str) {
        self.click(
            self.pos(text),
            egui::PointerButton::Primary,
            egui::Modifiers::NONE,
        );
    }
    pub fn focus(&mut self, id: &str) {
        let p = self
            .ctx
            .read_response(egui::Id::new(id))
            .unwrap()
            .rect
            .center();
        self.click(p, egui::PointerButton::Primary, egui::Modifiers::NONE);
    }
    pub fn key(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        for pressed in [true, false] {
            self.frame(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            }]);
        }
    }
    pub fn action(&mut self, a: Action) {
        self.app.action(a, &self.ctx);
        self.paint();
    }
}
