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
            mode: if scope.is_dump() { 2 } else { 0 },
            count: "1".into(),
            time: String::new(),
        };
        match scope.start() {
            Some(HistoryStart::Tail(count)) => draft.count = count.to_string(),
            Some(HistoryStart::Since(time)) => {
                draft.mode += 1;
                draft.time.clone_from(time);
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

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<CaptureScope> {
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
                        "2026-10-24 08:00:00.000 或 Unix 时间戳（秒，须带小数点）"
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
        self.parse()
            .inspect_err(|e| {
                ui.colored_label(Color32::from_rgb(220, 135, 64), e);
            })
            .ok()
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
    capture_controller::{Controller, Intent, Status},
    process_names::ProcessNames,
    session::Session,
};
use std::sync::mpsc;

#[derive(Default)]
pub struct Source {
    pub serial: String,
    pub session: Session,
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
    pub discovery: Worker<Result<Vec<DeviceInfo>, String>>,
    pub package_query: Worker<Result<Vec<String>, String>>,
    tx: mpsc::SyncSender<BackendEvent>,
    rx: mpsc::Receiver<BackendEvent>,
    wake: WakeSignal,
    discover: Instant,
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
            discovery: Default::default(),
            package_query: Default::default(),
            tx,
            rx,
            wake,
            discover: Instant::now(),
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
        self.ctrl.intent == Intent::Capture && !matches!(&self.ctrl.status, Status::Failed(_))
    }
    pub fn label(&self) -> String {
        match &self.ctrl.status {
            Status::Idle if self.ctrl.intent == Intent::Paused => tr!("已暂停采集"),
            Status::Idle if self.adb.is_none() => tr!("未找到 ADB"),
            Status::Idle => tr!("等待设备"),
            Status::Starting => tr!("正在启动 Logcat"),
            Status::Running(_) => tr!("实时 Logcat"),
            Status::Stopping(_) => tr!("正在停止并接收剩余日志"),
            Status::Backoff(deadline, _) if *deadline <= Instant::now() => tr!("等待设备"),
            Status::Backoff(deadline, _) => tr!(
                "%{seconds}s 后重连 %{retry}/3",
                seconds = deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f32()
                    .ceil(),
                retry = self.ctrl.retry
            ),
            Status::Failed(e) => i18n::localize_message(e),
        }
    }
    pub fn refresh(&mut self, adb: Option<PathBuf>) {
        if self.adb != adb {
            self.discovery.cancel();
            self.devices.clear();
            self.package_query.cancel();
            self.packages.clear();
            self.adb.clone_from(&adb);
            self.packages();
        }
        if let Some(path) = adb {
            self.discover = Instant::now() + Duration::from_secs(2);
            self.discovery.submit(self.wake.clone(), path, adb::devices);
        }
    }
    pub fn packages(&mut self) {
        if let (Some(adb), Some(serial)) = (&self.adb, &self.device) {
            let request = (adb.clone(), serial.clone());
            self.package_query
                .submit(self.wake.clone(), request, adb::packages);
        }
    }
    pub fn request(&mut self, intent: Intent) {
        let closing = matches!(intent, Intent::Closed);
        if self.ctrl.request(intent, Instant::now()) {
            self.source.session.stop_requested("user");
            if let Some(h) = &mut self.handle {
                h.stop();
            }
        }
        if closing {
            self.device = None;
            self.packages.clear();
            self.package_query.cancel();
        }
        self.wake.notify();
    }
    pub fn start(&mut self) {
        if self.device.is_some() {
            self.new_request = true;
            self.request(Intent::Capture);
        }
    }
    fn launch(&mut self, id: u64, cfg: &AppConfig, retained: usize) {
        let source = &mut self.source;
        self.owner = Some(source.session.id());
        source.scope = cfg.capture_scope.clone();
        source.buffers.clone_from(&cfg.buffers);
        if std::mem::take(&mut self.new_request) {
            source.budget = source
                .scope
                .is_dump()
                .then(|| SnapshotBudget::new(Instant::now(), cfg.memory_limit_mib, retained));
        }
        source.names = Default::default();
        source.diagnostic = None;
        source.watch.invalidate();
        if source
            .session
            .begin_attempt(&source.buffers, &source.scope)
            .is_none()
        {
            self.ctrl.exited(
                id,
                tr!("日志 attempt 计数已耗尽，采集已停止。"),
                Instant::now(),
            );
            return;
        }
        match adb::start_logcat_with_scope(
            self.adb.as_ref().unwrap(),
            &source.serial,
            &source.buffers,
            id,
            self.tx.clone(),
            self.wake.clone(),
            &source.scope,
        ) {
            Ok(handle) => self.handle = Some(handle),
            Err(error) => {
                source.session.exited(None, &error);
                self.ctrl.exited(id, error, Instant::now());
            }
        }
    }
    fn log(&mut self, id: u64, event: LogcatEvent, view: &mut View, package: &str) {
        if self.ctrl.active != Some(id) {
            return;
        }
        let now = Instant::now();
        let s = &mut self.source;
        let own = self.owner == Some(s.session.id());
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
                    s.session.snapshot_completed();
                    self.ctrl.completed(id, now);
                    self.error = Some(tr!("历史快照已完成；未开启持续跟随。"));
                } else {
                    self.ctrl.exited(id, message.clone(), now);
                }
                if own {
                    s.session.exited(code, &message);
                    s.watch.invalidate();
                }
            }
            _ if !own => (),
            LogcatEvent::Processes(sample) => {
                if self.ctrl.is_stopping() {
                    return;
                }
                s.names.update_ps(sample);
                if s.names.sample().is_empty() {
                    s.watch.invalidate();
                } else {
                    for change in s.watch.observe(package, s.names.sample()) {
                        s.session.process_observation(json!(change));
                    }
                }
            }
            LogcatEvent::Started => {
                self.ctrl.started(id, now);
                if s.session.stream_started().is_none() {
                    self.error = Some(tr!("日志 segment 计数已耗尽，采集已停止。"));
                    self.request(Intent::Paused);
                }
            }
            LogcatEvent::Stderr(message) => s.diagnostic = Some(message),
            LogcatEvent::Entry(row) => {
                let (mut e, ms) = row.attributed(&mut s.names, &s.scope);
                if let Some(b) = &mut s.budget
                    && !b.admit(view.entries.next_push_memory_bytes(&e), now)
                {
                    s.session.record_discarded();
                    return;
                }
                e.provenance = s.session.next_record(ms);
                if e.provenance.is_some() {
                    view.entries.push(e);
                } else {
                    s.session.fault();
                    self.ctrl.status = Status::Failed(tr!("无法分配唯一日志身份，采集已停止。"));
                    if let Some(h) = &mut self.handle {
                        h.stop();
                    }
                }
            }
        }
    }
    pub fn poll(&mut self, ctx: &egui::Context, view: &mut View, cfg: &AppConfig) {
        if let Some(devices) = self.discovery.take() {
            match devices {
                Ok(list) => self.devices = list,
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(packages) = self.package_query.take() {
            match packages {
                Ok(list) => self.packages = list,
                Err(e) => self.error = Some(e),
            }
        }
        let deadline = Instant::now() + Duration::from_millis(4);
        while let Ok((id, event)) = self.rx.try_recv() {
            self.log(id, event, view, &cfg.filter.package);
            if Instant::now() >= deadline {
                ctx.request_repaint();
                break;
            }
        }
        let now = Instant::now();
        let wake = |at: Instant| ctx.request_repaint_after(at.saturating_duration_since(now));
        if !self.discovery.busy() && self.adb.is_some() {
            if now >= self.discover {
                self.refresh(self.adb.clone());
            }
            wake(self.discover);
        }
        if let Some(id) = self.ctrl.poll(now, self.available() && self.adb.is_some()) {
            self.launch(id, cfg, view.entries.memory_bytes());
        }
        if let Some(t) = self.ctrl.next_deadline(now) {
            wake(t);
        }
        if self.ctrl.is_stopping() || self.owner != Some(self.source.session.id()) {
            return;
        }
        if self.ctrl.active.is_some()
            && let Some(b) = &mut self.source.budget
        {
            b.check_time(now);
            if let Some(reason) = b.stop_reason {
                self.source.session.stop_requested(reason);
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
        live.start();
        let Some(id) = live.ctrl.poll(Instant::now(), true) else {
            panic!()
        };
        live.owner = Some(live.source.session.id());
        live.source
            .session
            .begin_attempt(&live.source.buffers, &live.source.scope)
            .unwrap();
        live.log(id, LogcatEvent::Started, &mut h.app.view, "");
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
    fn reselect_device(h: &mut Harness) {
        h.app.live.devices = vec![adb::DeviceInfo {
            serial: "dev".into(),
            model: Some("Phone".into()),
            state: "device".into(),
            transport: "USB",
        }];
        h.paint();
        h.label("dev");
        h.label("Phone · USB");
    }

    #[test]
    fn reselecting_the_running_device_keeps_its_reader() {
        let mut h = Harness::new(0);
        let id = simulate(&mut h);
        reselect_device(&mut h);
        assert_eq!(h.app.live.ctrl.active, Some(id));
        assert!(matches!(h.app.live.ctrl.status, Status::Running(_)));
    }

    #[test]
    fn reselecting_the_paused_device_does_not_resume() {
        let mut h = Harness::new(0);
        let id = simulate(&mut h);
        h.app.live.request(Intent::Paused);
        h.app.live.log(id, ended(), &mut h.app.view, "");
        reselect_device(&mut h);
        assert_eq!(h.app.live.ctrl.intent, Intent::Paused);
    }

    #[test]
    fn expired_backoff_waits_for_the_unplugged_device() {
        let mut h = Harness::new(0);
        let live = &mut h.app.live;
        live.adb = Some("adb".into());
        live.discover = Instant::now() + Duration::from_secs(60);
        live.device = Some("dev".into());
        let past = Instant::now() - Duration::from_secs(2);
        live.ctrl.request(Intent::Capture, past);
        let id = live.ctrl.poll(past, true).unwrap();
        live.ctrl.started(id, past);
        live.ctrl.exited(id, "offline".into(), past);
        live.poll(&h.ctx, &mut h.app.view, &h.app.cfg);
        assert!(live.requested());
        assert!(live.ctrl.active.is_none());
        assert_eq!(live.label(), tr!("等待设备"));
    }

    #[test]
    fn unix_time_hint_does_not_offer_an_optional_fraction() {
        let mut h = Harness::new(0);
        h.app.live.draft.mode = 1;
        h.app.live.draft.time = "1792742400".into();
        assert!(h.app.live.draft.parse().is_err());
        h.app.live.draft.time.clear();
        h.label("采集设置");
        assert!(h.has("指定时间后持续采集（-T）"));
        for (text, _) in &h.labels {
            assert!(
                !text.contains("可带小数"),
                "misleading timestamp hint: {text}"
            );
        }
    }

    #[test]
    fn drain_survives_pause_but_late_events_do_not_cross_device_or_attempt_boundaries() {
        let mut h = Harness::new(0);
        let first = simulate(&mut h);
        let live = &mut h.app.live;
        let v = &mut h.app.view;
        live.log(first, row("running"), v, "");
        live.request(Intent::Paused);
        live.log(first, row("drain"), v, "");
        live.log(first, ended(), v, "");
        live.log(first, row("late"), v, "");
        assert_eq!(v.entries.len(), 2);
        let second = simulate(&mut h);
        let v = &mut h.app.view;
        let live = &mut h.app.live;
        live.log(first, row("stale"), v, "");
        live.log(second, row("resumed"), v, "");
        let p = v.entries[2].provenance.unwrap();
        assert_eq!((p.seq, p.segment, p.attempt), (3, 2, 2));
        assert_eq!(
            live.source.session.snapshot("active").completeness,
            "partial"
        );
        h.app.switch("another".into());
        let live = &mut h.app.live;
        let v = &mut h.app.view;
        live.log(second, row("from previous device"), v, "");
        live.log(second, ended(), v, "");
        assert!(v.entries.is_empty());
        assert!(live.ctrl.active.is_none());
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
        let sample = |name: &str| {
            LogcatEvent::Processes(ciallogcat::process_names::Sample {
                observed_from: now,
                observed_until: now,
                result: Ok([(777, name.into())].into()),
            })
        };
        live.log(id, sample("com.example"), v, "");
        live.log(id, queued, v, "");
        live.log(id, row("one"), v, "");
        live.log(id + 1, sample("stale"), v, "");
        live.log(id, row("two"), v, "");
        live.log(id, sample("com.other"), v, "");
        live.log(id, row("three"), v, "");
        assert!(v.entries[0].process.is_none());
        assert_eq!(v.entries[1].process_name(), "com.example");
        assert_eq!(v.entries[2].process_name(), "com.example");
        assert_eq!(v.entries[3].process_name(), "com.other");
        live.source.scope = CaptureScope::from_inputs(true, None, None).unwrap();
        live.log(id, row("historical"), v, "");
        assert!(v.entries[4].process.is_none());
        live.log(id, ended(), v, "");
        assert!(!live.requested());
        assert!(live.ctrl.active.is_none());
    }
}
