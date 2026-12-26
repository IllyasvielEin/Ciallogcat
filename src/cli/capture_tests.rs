//! Writer publication is tied to complete flushed batches, including metadata.
use super::*;

#[cfg(windows)]
#[test]
fn status_publication_survives_a_reader_blocking_replacement_briefly() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut status = Status {
        kind: "status".into(),
        record_schema_version: document::SCHEMA_VERSION,
        session_dir: dir.path().into(),
        ..Status::default()
    };
    status.publish().unwrap();
    let reader = File::options()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ without FILE_SHARE_DELETE
        .open(dir.path().join("status.json"))
        .unwrap();
    let close = thread::spawn(move || {
        thread::sleep(Duration::from_millis(25));
        drop(reader);
    });
    status.state = "completed".into();
    let result = status.publish();
    close.join().unwrap();
    result.unwrap();
    assert!(read(dir.path()).unwrap().terminal());
}

struct Output {
    written: Arc<Mutex<Vec<u8>>>,
    space: usize,
    flushes: usize,
}
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.space == 0 {
            return Err(io::Error::other("disk full"));
        }
        let n = self.space.min(bytes.len());
        self.space -= n;
        self.written.lock().unwrap().extend_from_slice(&bytes[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.flushes == 0 {
            return Err(io::Error::other("failed flush"));
        }
        self.flushes -= 1;
        Ok(())
    }
}

#[test]
fn partial_write_or_flush_failure_never_advances_either_boundary() {
    for (space, flushes, bytes, seq) in [
        (99, 3, 20, 4),
        (99, 2, 13, 4),
        (99, 1, 7, 0),
        (12, 9, 7, 0),
        (0, 0, 0, 0),
    ] {
        let (tx, rx) = mpsc::sync_channel(3);
        let progress = Arc::new(Mutex::new(Progress::default()));
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = Output {
            written: output.clone(),
            space,
            flushes,
        };
        let mut summary = Summary::default();
        for line in ["header\n", "first\n", "footer\n"] {
            if line == "first\n" {
                summary.push(4).unwrap();
            }
            tx.send(Batch {
                data: line.as_bytes().to_vec(),
                summary,
                publish: true,
                ..Default::default()
            })
            .unwrap();
        }
        drop(tx);
        let result = write_batches(Box::new(sink), PathBuf::new(), rx, progress.clone());
        assert_eq!(result.is_ok(), bytes == 20);
        let mut state = Status::default();
        progress.lock().unwrap().apply(&mut state);
        assert_eq!(
            (state.bytes, state.visible_end.offset, state.visible_end.seq),
            (bytes, bytes, seq)
        );
        assert_eq!(state.entries, u64::from(seq != 0));
        assert_eq!(
            &output.lock().unwrap()[..bytes as usize],
            &b"header\nfirst\nfooter\n"[..bytes as usize]
        );
    }
}

#[test]
fn delayed_flush_keeps_previous_progress_visible_to_status() {
    struct Paused(mpsc::SyncSender<()>, mpsc::Receiver<()>);
    impl Write for Paused {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.send(()).unwrap();
            self.1.recv_timeout(Duration::from_secs(2)).unwrap();
            Ok(())
        }
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let (enqueue, arrived) = mpsc::sync_channel(1);
    let (resume, delay) = mpsc::sync_channel(1);
    let progress = Arc::new(Mutex::new(Progress::default()));
    let visible = progress.clone();
    let writer = thread::spawn(move || {
        write_batches(
            Box::new(Paused(enqueue, delay)),
            PathBuf::new(),
            rx,
            progress,
        )
    });
    let batch = || Batch {
        data: b"row\n".to_vec(),
        ..Default::default()
    };
    tx.send(batch()).unwrap();
    arrived.recv_timeout(Duration::from_secs(2)).unwrap();
    tx.send(batch()).unwrap();
    assert!(matches!(
        tx.try_send(batch()),
        Err(mpsc::TrySendError::Full(_))
    ));
    drop(tx);
    for n in [0, 4] {
        assert_eq!(visible.lock().unwrap().bytes, n);
        resume.send(()).unwrap();
        if n == 0 {
            arrived.recv_timeout(Duration::from_secs(2)).unwrap();
        }
    }
    writer.join().unwrap().unwrap();
    assert_eq!(visible.lock().unwrap().bytes, 8);
}

pub(super) mod start_race {
    use super::*;

    const WORKER: &str = "cli::capture::tests::start_race::worker";
    const SESSION: &str = "start-race";
    const RELEASE: &str = "release-worker";

    pub(in crate::cli::capture) fn configure(cmd: &mut Command, dir: &Path) {
        if dir.ends_with(SESSION) {
            *cmd = Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", WORKER, "--ignored"])
                .env("CIALLOGCAT_TEST_SESSION", dir)
                .env("CIALLOGCAT_FAKE_SCENARIO", "history")
                .env_remove("CIALLOGCAT_FAKE_TRACE");
        }
    }

    // Force the worker to publish and exit between the parent's first status
    // lookup and try_wait. Child caches the exit for subsequent polls.
    pub(in crate::cli::capture) fn finish_after_status_check(
        dir: &Path,
        worker: &mut std::process::Child,
    ) {
        if !dir.ends_with(SESSION) || dir.join(RELEASE).exists() {
            return;
        }
        fs::write(dir.join(RELEASE), []).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while worker.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = worker.kill();
                let _ = worker.wait();
                panic!("capture worker timed out");
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    #[ignore = "internal worker released by the start race tests"]
    fn worker() {
        let dir = PathBuf::from(std::env::var_os("CIALLOGCAT_TEST_SESSION").unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dir.join(RELEASE).exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        let root = dir.parent().unwrap();
        let running = root.join("exit-running").exists();
        let foreign_pid = root.join("foreign-pid").exists();
        if running || foreign_pid || root.join("foreign-start-id").exists() {
            let header =
                DocumentHeader::live(SessionId::new_v4(), "TEST".into(), LogBuffer::defaults());
            let mut data = Vec::new();
            document::encode(&mut data, &header).unwrap();
            let bytes = data.len() as u64;
            fs::write(dir.join("logs.jsonl"), data).unwrap();
            Status {
                kind: "status".into(),
                worker_pid: if foreign_pid { 0 } else { std::process::id() },
                start_id: Some(SessionId::nil()),
                session_dir: dir,
                session_id: Some(header.session_id),
                artifact_id: Some(header.artifact_id),
                record_schema_version: document::SCHEMA_VERSION,
                state: if running { "running" } else { "completed" }.into(),
                readiness: Some("adb_process_started".into()),
                bytes,
                visible_end: Position {
                    offset: bytes,
                    seq: 0,
                },
                ..Default::default()
            }
            .publish()
            .unwrap();
            std::process::exit(1);
        }
        let config = config(&dir, None);
        if let Err(e) = execute("__worker", Some(dir.to_str().unwrap().into()), config) {
            std::process::exit(e.exit);
        }
    }

    fn config(dir: &Path, start_id: Option<SessionId>) -> Config {
        Config {
            start_id,
            adb: dir.parent().unwrap().join("adb"),
            serial: "TEST-USB".into(),
            buffers: LogBuffer::defaults(),
            scope: CaptureScope::from_inputs(true, None, None).unwrap(),
            duration_secs: 5,
            max_entries: 100,
            max_bytes: 65536,
        }
    }

    #[test]
    fn start_rejects_foreign_worker_or_launch() {
        for (fixture, expected) in [
            ("foreign-pid", None),
            ("foreign-start-id", Some(SessionId::new_v4())),
        ] {
            let root = tempfile::tempdir().unwrap();
            fs::write(root.path().join(fixture), []).unwrap();
            let dir = root.path().join(SESSION);
            let result = execute(
                "start",
                Some(dir.to_str().unwrap().into()),
                config(&dir, expected),
            );
            let status = read(&dir).unwrap();
            assert_eq!(status.state, "completed");
            assert!(query::mark(&dir, &status).is_ok());
            let err = result.unwrap_err();
            assert_eq!((err.code, err.exit), ("invalid_session", 3), "{fixture}");
        }
    }

    #[test]
    fn start_rejects_exited_worker_with_running_status() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("exit-running"), []).unwrap();
        let dir = root.path().join(SESSION);
        let result = start(Some(dir.to_str().unwrap().into()), None);
        let status = read(&dir).unwrap();
        assert_eq!(status.state, "running");
        assert!(query::mark(&dir, &status).is_ok());
        let err = result.unwrap_err();
        assert_eq!((err.code, err.exit), ("session_failed", 3));
    }

    #[cfg(unix)]
    #[test]
    fn start_observes_worker_completion_between_polls() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let adb = root.path().join("adb");
        fs::copy(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/fake_adb.py"
            ),
            &adb,
        )
        .unwrap();
        fs::set_permissions(&adb, fs::Permissions::from_mode(0o700)).unwrap();
        let dir = root.path().join(SESSION);
        let result = start(Some(dir.to_str().unwrap().into()), None);
        let status = read(&dir).unwrap();
        assert_eq!(status.state, "completed");
        assert_eq!(status.entries, 3);
        assert!(status.readiness.is_some());
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn start_observes_worker_adb_error_between_polls() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(SESSION);
        let result = start(Some(dir.to_str().unwrap().into()), None);
        let status = read(&dir).unwrap();
        assert_eq!(status.state, "failed");
        let message = status.error.unwrap();
        assert!(message.contains("failed to start adb logcat"), "{message}");
        let err = result.unwrap_err();
        assert_eq!((err.code, err.exit), ("adb_error", 4));
        assert_eq!(err.message, message);
    }
}
