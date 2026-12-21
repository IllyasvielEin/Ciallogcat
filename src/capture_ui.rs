//! Small desktop history controls and budgets for finite snapshots.
use super::*;
use ciallogcat::capture_scope::{CaptureScope, HistoryStart};

pub(super) struct ScopeDraft {
    mode: usize,
    count: String,
    time: String,
}

impl From<&CaptureScope> for ScopeDraft {
    fn from(scope: &CaptureScope) -> Self {
        let mut draft = Self {
            mode: 0,
            count: "1".into(),
            time: String::new(),
        };
        let start = match scope {
            CaptureScope::Follow { start } => Some(start),
            CaptureScope::Dump { start } => {
                draft.mode = 2;
                start.as_ref()
            }
        };
        match start {
            Some(HistoryStart::Tail(count)) => draft.count = u32::from(*count).to_string(),
            Some(HistoryStart::Since(time)) => {
                draft.mode += 1;
                draft.time = time.as_str().into();
            }
            None => draft.mode = 4,
        }
        draft
    }
}

impl ScopeDraft {
    pub fn parse(&self) -> Result<CaptureScope, String> {
        CaptureScope::from_inputs(
            self.mode >= 2,
            matches!(self.mode, 0 | 2).then_some(self.count.trim()),
            matches!(self.mode, 1 | 3).then_some(self.time.trim()),
        )
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        const MODES: [&str; 5] = [
            "最近 N 条后持续采集（-T）",
            "指定时间后持续采集（-T）",
            "最近 N 条快照（-t）",
            "指定时间后快照（-t）",
            "当前 buffer 快照（-d）",
        ];
        // A submenu participates in the parent menu's open/close lifecycle.
        // A separate ComboBox popup replaces that parent and disappears with it.
        ui.menu_button(tr!(MODES[self.mode]), |ui| {
            for (mode, label) in MODES.iter().enumerate() {
                ui.selectable_value(&mut self.mode, mode, tr!(*label));
            }
        });
        if matches!(self.mode, 0 | 2) {
            ui.horizontal(|ui| {
                ui.label(tr!("历史条数"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.count)
                        .desired_width(150.0)
                        .char_limit(10),
                );
            });
        } else if matches!(self.mode, 1 | 3) {
            ui.add(
                egui::TextEdit::singleline(&mut self.time)
                    .desired_width(310.0)
                    .char_limit(29)
                    .hint_text(tr!(
                        "2026-10-24 08:00:00.000 或 Unix 时间戳（秒，可带小数）"
                    )),
            );
            ui.label(tr!(
                "按设备时间；Unix 时间戳须带小数点。不是精确的断点续传位置。"
            ));
        }
        if self.mode >= 2 {
            ui.label(tr!("快照最多 15 秒 / 100,000 条；新增日志使用日志内存预算 90% 以内的剩余空间，上限 64 MiB。"));
            ui.label(tr!(
                "任一预算先到即停止，已有日志保留；设备历史可能已被淘汰。"
            ));
        }
        if let Err(error) = self.parse() {
            ui.colored_label(Color32::from_rgb(220, 135, 64), error);
        }
    }
}

pub(super) struct SnapshotBudget {
    pub deadline: Instant,
    pub max_bytes: usize,
    pub records: u64,
    pub bytes: usize,
    pub stop_reason: Option<&'static str>,
}

impl SnapshotBudget {
    pub fn new(now: Instant, memory_limit_mib: usize, retained_bytes: usize) -> Self {
        Self {
            deadline: now + Duration::from_secs(15),
            max_bytes: ((memory_limit_mib * MIB) * 9 / 10)
                .saturating_sub(retained_bytes)
                .min(64 * MIB),
            records: 0,
            bytes: 0,
            stop_reason: None,
        }
    }

    pub fn check_time(&mut self, now: Instant) {
        if now >= self.deadline && self.stop_reason.is_none() {
            self.stop_reason = Some("snapshot_duration_limit");
        }
    }

    pub fn admit(&mut self, bytes: usize, now: Instant) -> bool {
        self.check_time(now);
        if self.stop_reason.is_some() {
            return false;
        }
        if self
            .bytes
            .checked_add(bytes)
            .is_none_or(|sum| sum > self.max_bytes)
        {
            self.stop_reason = Some("snapshot_byte_limit");
            return false;
        }
        self.bytes += bytes;
        self.records += 1;
        if self.records == 100_000 {
            self.stop_reason = Some("snapshot_record_limit");
        }
        true
    }
}

use adb::{BackendEvent, DeviceInfo, LogcatEvent};
use ciallogcat::{
    capture_controller::{Command, Controller, Intent, Status, Target},
    capture_facts::CaptureFacts,
    process_names::ProcessNames,
    session::Session,
};
use std::sync::mpsc;

#[derive(Default)]
pub struct Source {
    pub serial: String,
    pub session: Session,
    pub facts: CaptureFacts,
    pub scope: CaptureScope,
    pub buffers: Vec<LogBuffer>,
    pub budget: Option<SnapshotBudget>,
    pub watch: process_watch::Watcher,
    names: ProcessNames,
    diagnostic: Option<String>,
}

pub struct Live {
    pub adb: Option<PathBuf>,
    pub devices: Vec<DeviceInfo>,
    pub device: Option<String>,
    pub packages: Vec<String>,
    pub ctrl: Controller,
    pub source: Source,
    pub draft: ScopeDraft,
    pub buffers: Vec<LogBuffer>,
    pub error: Option<String>,
    pub querying: bool,
    pub tx: mpsc::SyncSender<BackendEvent>,
    rx: mpsc::Receiver<BackendEvent>,
    wake: WakeSignal,
    discover: Instant,
    sample: Instant,
    sampling: Option<Arc<AtomicBool>>,
    handle: Option<adb::LogcatHandle>,
    owner: Option<SessionId>,
    new_request: bool,
}
impl Live {
    pub fn new(cfg: &AppConfig, adb: Option<PathBuf>, wake: WakeSignal) -> Self {
        let (tx, rx) = mpsc::sync_channel(4096);
        Self {
            adb,
            devices: vec![],
            device: None,
            packages: vec![],
            ctrl: Controller::default(),
            source: Source::default(),
            draft: ScopeDraft::from(&cfg.capture_scope),
            buffers: cfg.buffers.clone(),
            error: None,
            querying: false,
            tx,
            rx,
            wake,
            discover: Instant::now(),
            sample: Instant::now(),
            sampling: None,
            handle: None,
            owner: None,
            new_request: false,
        }
    }
    pub fn available(&self) -> bool {
        self.devices
            .iter()
            .any(|d| Some(&d.serial) == self.device.as_ref() && d.available())
    }
    pub fn requested(&self) -> bool {
        matches!(self.ctrl.intent(), Intent::Capture(_))
            && !matches!(self.ctrl.status(), Status::Failed(_))
    }
    pub fn label(&self) -> String {
        match self.ctrl.status() {
            Status::Closed if self.adb.is_none() => tr!("未找到 ADB"),
            Status::Closed | Status::Waiting => tr!("等待设备"),
            Status::Paused => tr!("已暂停采集"),
            Status::Starting => tr!("正在启动 Logcat"),
            Status::Running => tr!("实时 Logcat"),
            Status::Stopping => tr!("正在停止并接收剩余日志"),
            Status::Backoff {
                deadline, retry, ..
            } => tr!(
                "%{seconds}s 后重连 %{retry}/3",
                seconds = deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f32()
                    .ceil(),
                retry = retry
            ),
            Status::Failed(e) => i18n::localize_message(e),
        }
    }
    pub fn refresh(&mut self) {
        if !self.querying
            && let Some(adb) = &self.adb
        {
            self.querying = true;
            self.discover = Instant::now() + Duration::from_secs(2);
            adb::spawn_device_query(adb.clone(), self.tx.clone(), self.wake.clone());
        }
    }
    pub fn packages(&mut self) {
        if let (Some(adb), Some(serial)) = (&self.adb, &self.device) {
            adb::spawn_package_query(
                adb.clone(),
                serial.clone(),
                self.tx.clone(),
                self.wake.clone(),
            );
        }
    }
    pub fn request(&mut self, intent: Intent) {
        let closing = matches!(intent, Intent::Closed);
        if let Some(Command::Stop { .. }) = self.ctrl.request(intent, true, Instant::now()) {
            self.source
                .facts
                .stop_requested("user", self.source.session.last_seq());
            if let Some(h) = &mut self.handle {
                h.stop();
            }
            if let Some(flag) = &self.sampling {
                flag.store(true, Ordering::Release);
            }
        }
        if closing {
            self.device = None;
            self.packages.clear();
        }
        self.wake.notify();
    }
    pub fn start(&mut self, cfg: &AppConfig) {
        if let Some(serial) = self.device.clone() {
            self.new_request = true;
            self.request(Intent::Capture(Target {
                serial,
                buffers: cfg.buffers.clone(),
            }));
        }
    }
    fn launch(&mut self, id: u64, target: Target, cfg: &AppConfig, retained: usize) {
        let source = &mut self.source;
        self.owner = Some(source.session.id());
        source.scope = cfg.capture_scope.clone();
        source.buffers = target.buffers;
        if std::mem::take(&mut self.new_request) {
            source.budget = source
                .scope
                .is_dump()
                .then(|| SnapshotBudget::new(Instant::now(), cfg.memory_limit_mib, retained));
        }
        source.names = Default::default();
        source.diagnostic = None;
        source.watch.invalidate();
        let Some(attempt) = source.session.begin_attempt() else {
            self.ctrl.exited(
                id,
                tr!("日志 attempt 计数已耗尽，采集已停止。"),
                Instant::now(),
            );
            return;
        };
        source.facts.begin_attempt_with_scope(
            attempt,
            &source.buffers,
            &source.scope,
            source.session.last_seq(),
        );
        match adb::start_logcat_with_scope(
            self.adb.as_ref().unwrap(),
            &target.serial,
            &source.buffers,
            id,
            self.tx.clone(),
            self.wake.clone(),
            &source.scope,
        ) {
            Ok(handle) => self.handle = Some(handle),
            Err(error) => {
                source.facts.exited(None, &error, source.session.last_seq());
                self.ctrl.exited(id, error, Instant::now());
            }
        }
    }
    fn log(&mut self, id: u64, event: LogcatEvent, view: &mut View) {
        if self.ctrl.active_id() != Some(id) {
            return;
        }
        let now = Instant::now();
        let s = &mut self.source;
        let own = self.owner == Some(s.session.id());
        let seq = s.session.last_seq();
        match event {
            LogcatEvent::Exited { code, error } => {
                self.handle = None;
                let completed = own
                    && s.scope.is_dump()
                    && !self.ctrl.is_stopping()
                    && code == Some(0)
                    && error.is_none();
                let message = error
                    .or_else(|| s.diagnostic.take())
                    .unwrap_or_else(|| format!("Logcat {code:?}"));
                if completed {
                    s.facts.snapshot_completed(seq);
                    self.ctrl.completed(id, now);
                    self.error = Some(tr!("历史快照已完成；未开启持续跟随。"));
                } else {
                    self.ctrl.exited(id, message.clone(), now);
                }
                if own {
                    s.facts.exited(code, &message, seq);
                    s.watch.invalidate();
                }
            }
            _ if !own => (),
            LogcatEvent::Started => {
                self.ctrl.started(id, now);
                if let Some(segment) = s.session.stream_started() {
                    s.facts.stream_started(segment, seq);
                } else {
                    self.error = Some(tr!("日志 segment 计数已耗尽，采集已停止。"));
                    self.request(Intent::Paused);
                }
            }
            LogcatEvent::Stderr(message) => s.diagnostic = Some(message),
            LogcatEvent::Entry(row) => {
                let (at, ms) = (row.received_at(), row.received_unix_ms());
                let mut e = row.into_inner();
                s.names.observe(&e);
                s.names
                    .attribute(&mut e, at, s.scope == CaptureScope::default());
                if let Some(b) = &mut s.budget
                    && !b.admit(view.entries.next_push_memory_bytes(&e), now)
                {
                    s.facts.record_discarded();
                    return;
                }
                e.provenance = s.session.next_record(ms);
                if e.provenance.is_some() {
                    view.entries.push(e);
                } else {
                    s.facts.fault(seq);
                    self.ctrl
                        .halt(tr!("无法分配唯一日志身份，采集已停止。"), now);
                    if let Some(h) = &mut self.handle {
                        h.stop();
                    }
                }
            }
        }
    }
    fn event(&mut self, event: BackendEvent, view: &mut View, cfg: &AppConfig) {
        match event {
            BackendEvent::Devices(result) => {
                self.querying = false;
                match result {
                    Ok(list) => self.devices = list,
                    Err(e) => self.error = Some(e),
                }
            }
            BackendEvent::Packages { serial, result } => {
                if Some(&serial) == self.device.as_ref() {
                    match result {
                        Ok(names) => self.packages = names,
                        Err(e) => self.error = Some(e),
                    }
                }
            }
            BackendEvent::Processes {
                session_id,
                result,
                observed_from,
                observed_until,
                ..
            } => {
                self.sampling = None;
                let s = &mut self.source;
                if self.ctrl.active_id() != Some(session_id)
                    || self.owner != Some(s.session.id())
                    || self.ctrl.is_stopping()
                {
                    return;
                }
                s.names
                    .update_ps(result.ok(), observed_from, observed_until);
                if s.names.sample().is_empty() {
                    s.watch.invalidate();
                } else {
                    for change in s.watch.observe(&cfg.filter.package, s.names.sample()) {
                        s.facts
                            .process_observation(json!(change), s.session.last_seq());
                    }
                }
            }
            BackendEvent::Logcat { session_id, event } => self.log(session_id, event, view),
        }
    }
    pub fn poll(&mut self, ctx: &egui::Context, view: &mut View, cfg: &AppConfig) {
        let deadline = Instant::now() + Duration::from_millis(4);
        while let Ok(event) = self.rx.try_recv() {
            self.event(event, view, cfg);
            if Instant::now() >= deadline {
                ctx.request_repaint();
                break;
            }
        }
        let now = Instant::now();
        let wake = |at: Instant| ctx.request_repaint_after(at.saturating_duration_since(now));
        if now >= self.discover {
            self.refresh();
        }
        if !self.querying && self.adb.is_some() {
            wake(self.discover);
        }
        if let Some(Command::Start { id, target }) =
            self.ctrl.poll(now, self.available() && self.adb.is_some())
        {
            self.launch(id, target, cfg, view.entries.memory_bytes());
        }
        if let Some(t) = self.ctrl.next_deadline(now) {
            wake(t);
        }
        if self.ctrl.is_stopping() || self.owner != Some(self.source.session.id()) {
            return;
        }
        if let Some(id) = self.ctrl.active_id() {
            if let Some(b) = &mut self.source.budget {
                b.check_time(now);
                if let Some(reason) = b.stop_reason {
                    self.source
                        .facts
                        .stop_requested(reason, self.source.session.last_seq());
                    self.request(Intent::Paused);
                    let label = match reason {
                        "snapshot_record_limit" => "100,000 条上限",
                        "snapshot_duration_limit" => "15 秒期限",
                        _ => "日志内存预算上限",
                    };
                    self.error = Some(tr!(
                        "快照达到%{limit}，正在停止并接收剩余诊断。",
                        limit = tr!(label)
                    ));
                } else {
                    wake(b.deadline);
                }
            } else if self.sampling.is_none()
                && let Some(adb) = &self.adb
            {
                if now >= self.sample {
                    self.sample = now + Duration::from_millis(750);
                    self.sampling = Some(adb::spawn_process_query(
                        adb.clone(),
                        self.source.serial.clone(),
                        id,
                        self.tx.clone(),
                        self.wake.clone(),
                    ));
                }
                wake(self.sample);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_test_support::*;
    use model::LogEntry;

    #[test]
    fn draft_roundtrips_all_history_modes_and_rejects_invalid_values() {
        for (mode, flag) in ["-T", "-T", "-t", "-t", "-d"].into_iter().enumerate() {
            let mut draft = ScopeDraft {
                mode,
                count: "42".into(),
                time: "12-20 12:34:56.001".into(),
            };
            let scope = draft.parse().unwrap();
            assert_eq!(scope.logcat_args()[0], flag);
            assert_eq!(ScopeDraft::from(&scope).parse().unwrap(), scope);
            draft.count = "0".into();
            draft.time = "tomorrow".into();
            assert_eq!(draft.parse().is_ok(), mode == 4);
        }
    }
    #[test]
    fn finite_snapshot_limits_apply_at_the_boundary_and_keep_the_first_reason() {
        let now = Instant::now();
        let mut budget = SnapshotBudget::new(now, 4096, 0);
        assert_eq!(budget.max_bytes, 64 * MIB);
        assert!(budget.admit(budget.max_bytes, now));
        assert!(!budget.admit(1, now));
        budget.check_time(budget.deadline);
        assert_eq!(budget.stop_reason, Some("snapshot_byte_limit"));
        let mut budget = SnapshotBudget::new(now, 16, 16 * MIB);
        assert_eq!(budget.max_bytes, 0);
        assert!(!budget.admit(1, now));
        let mut budget = SnapshotBudget::new(now, 16, MIB);
        assert!(!budget.admit(1, now + Duration::from_secs(15)));
        assert_eq!(budget.stop_reason, Some("snapshot_duration_limit"));
        let mut budget = SnapshotBudget::new(now, 16, MIB);
        for _ in 0..100000 {
            assert!(budget.admit(1, now));
        }
        assert!(!budget.admit(1, now));
        assert_eq!(budget.stop_reason, Some("snapshot_record_limit"));
    }

    fn simulate(h: &mut Harness) -> u64 {
        let live = &mut h.app.live;
        live.source.serial = "dev".into();
        live.source.buffers = LogBuffer::defaults();
        live.device = Some("dev".into());
        live.start(&h.app.cfg);
        let Some(Command::Start { id, .. }) = live.ctrl.poll(Instant::now(), true) else {
            panic!()
        };
        live.owner = Some(live.source.session.id());
        let n = live.source.session.begin_attempt().unwrap();
        live.source
            .facts
            .begin_attempt(n, &live.source.buffers, live.source.session.last_seq());
        live.log(id, LogcatEvent::Started, &mut h.app.view);
        id
    }
    fn row(text: &str) -> LogcatEvent {
        LogcatEvent::Entry(
            LogEntry::new("12-20 12:34:56.001", 777, 2, "Example", Level::Info, text).into(),
        )
    }
    fn ended() -> LogcatEvent {
        LogcatEvent::Exited {
            code: Some(0),
            error: None,
        }
    }
    #[test]
    fn drain_survives_pause_but_late_events_do_not_cross_device_or_attempt_boundaries() {
        let mut h = Harness::new(0);
        let first = simulate(&mut h);
        let live = &mut h.app.live;
        let v = &mut h.app.view;
        live.log(first, row("running"), v);
        live.request(Intent::Paused);
        live.log(first, row("drain"), v);
        live.log(first, ended(), v);
        live.log(first, row("late"), v);
        assert_eq!(v.entries.len(), 2);
        let second = simulate(&mut h);
        let v = &mut h.app.view;
        let live = &mut h.app.live;
        live.log(first, row("stale"), v);
        live.log(second, row("resumed"), v);
        let p = v.entries[2].provenance.unwrap();
        assert_eq!((p.seq, p.segment, p.attempt), (3, 2, 2));
        assert_eq!(live.source.facts.snapshot("active").completeness, "partial");
        h.app.switch("another".into());
        let live = &mut h.app.live;
        let v = &mut h.app.view;
        live.log(second, row("from previous device"), v);
        live.log(second, ended(), v);
        assert!(v.entries.is_empty());
        assert!(live.ctrl.active_id().is_none());
        assert_eq!(live.source.session.last_seq(), 0);
    }
    #[test]
    fn process_samples_never_rewrite_queued_or_retained_history() {
        let mut h = Harness::new(0);
        let id = simulate(&mut h);
        let live = &mut h.app.live;
        let v = &mut h.app.view;
        let queued = row("queued");
        let now = Instant::now();
        let sample = |name: &str, session_id| BackendEvent::Processes {
            serial: "dev".into(),
            session_id,
            observed_from: now,
            observed_until: now,
            result: Ok([(777, name.into())].into()),
        };
        live.event(sample("com.example", id), v, &h.app.cfg);
        live.log(id, queued, v);
        live.log(id, row("one"), v);
        live.event(sample("stale", id + 1), v, &h.app.cfg);
        live.log(id, row("two"), v);
        live.event(sample("com.other", id), v, &h.app.cfg);
        live.log(id, row("three"), v);
        assert!(v.entries[0].process.is_none());
        assert_eq!(v.entries[1].process_name(), "com.example");
        assert_eq!(v.entries[2].process_name(), "com.example");
        assert_eq!(v.entries[3].process_name(), "com.other");
        live.source.scope = CaptureScope::Dump { start: None };
        live.log(id, row("historical"), v);
        assert!(v.entries[4].process.is_none());
        live.log(id, ended(), v);
        assert!(!live.requested());
        assert!(live.ctrl.active_id().is_none());
    }
}
