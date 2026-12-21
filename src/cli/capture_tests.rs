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
