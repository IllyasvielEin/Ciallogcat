//! Publish complete snapshots without exposing partial files or overwriting a
//! destination that appeared while a background save was running.
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Publish atomically from the same filesystem, without replacing a competing save.
pub fn write_new_file<T>(
    path: &Path,
    cancel: &AtomicBool,
    write: impl FnOnce(&mut BufWriter<&File>) -> io::Result<T>,
) -> io::Result<T> {
    check_cancel(cancel)?;
    let temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    let mut writer = BufWriter::with_capacity(65536, temp.as_file());
    let result = write(&mut writer)?;
    writer.flush()?;
    drop(writer);
    temp.as_file().sync_all()?;
    check_cancel(cancel)?;
    temp.persist_noclobber(path)?;
    Ok(result)
}

pub fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "operation cancelled",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionId;
    use std::{fs, path::PathBuf};

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("ciallogcat-save-test-{}", SessionId::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn failed_and_cancelled_writes_leave_no_partial_destination() {
        let directory = TestDirectory::new();
        let path = directory.0.join("logs.jsonl");
        let cancel = AtomicBool::new(false);
        let result = write_new_file(&path, &cancel, |writer| {
            writer.write_all(b"partial")?;
            Err::<(), _>(io::Error::other("encoding failed"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 0);
        let result = write_new_file(&path, &cancel, |writer| {
            writer.write_all(b"complete but cancelled")?;
            cancel.store(true, Ordering::Release);
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 0);
    }

    #[test]
    fn publication_never_replaces_a_concurrent_destination() {
        let directory = TestDirectory::new();
        let path = directory.0.join("logs.jsonl");
        let cancel = AtomicBool::new(false);
        let result = write_new_file(&path, &cancel, |writer| {
            writer.write_all(b"snapshot")?;
            fs::write(&path, b"created concurrently")?;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"created concurrently");
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
        fs::remove_file(&path).unwrap();
        write_new_file(&path, &cancel, |writer| writer.write_all(b"complete\n")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"complete\n");
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }
}
