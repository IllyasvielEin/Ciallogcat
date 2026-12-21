//! A single published fence for sequential, indexed and point reads.
use super::*;
use crate::cli::session_management::{self, Position, Status};
use ciallogcat::document::{ArtifactEnd, DocumentHeader, MAX_RECORD_BYTES, Summary};
use std::io::{BufReader, Seek, SeekFrom};

pub(super) fn stale() -> Error {
    error(
        "stale_cursor",
        "source identity or published range changed",
        3,
    )
}

pub(in crate::cli) fn identity(file: &File) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata()?;
        Ok(hash((m.dev(), m.ino())))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: the owned handle is live and the OS initializes the output on success.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        Ok(hash((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        )))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok(hash(file.metadata()?.created()?))
    }
}

pub(super) struct Source {
    pub reader: BufReader<File>,
    pub header: DocumentHeader,
    pub begin: u64,
    pub end: Position,
    pub bytes: u64,
    pub count: u64,
    pub finalized: bool,
    pub active: bool,
    pub id: u64,
    pub path: PathBuf,
    pub session: bool,
    pub status: Value,
    pub footer: Option<ArtifactEnd>,
    pub line: Vec<u8>,
    pub reads: u64,
}
impl Source {
    pub fn open(path: &Path, session: bool) -> Result<Self> {
        let state = session
            .then(|| session_management::read(path))
            .transpose()?;
        Self::load(path, state.as_ref())
    }
    pub fn load(path: &Path, state: Option<&Status>) -> Result<Self> {
        let session = state.is_some();
        let path = if session {
            path.join("logs.jsonl")
        } else {
            path.to_owned()
        };
        if !path.symlink_metadata()?.is_file() {
            return Err(invalid("expected a regular file"));
        }
        let file = File::open(&path)?;
        let meta = file.metadata()?;
        let bytes = state.map_or(meta.len(), |s| s.bytes);
        if bytes == 0 || bytes > meta.len() {
            return Err(invalid("invalid published file size"));
        }
        let mut reader = BufReader::with_capacity(16384, file);
        let mut line = Vec::new();
        let header =
            document::read_header(&mut reader.by_ref().take(bytes), &mut line).map_err(invalid)?;
        let begin = line.len() as u64;
        let stamp = if session {
            None
        } else {
            Some((bytes, meta.modified()?))
        };
        let id = hash((
            path.canonicalize()?,
            identity(reader.get_ref())?,
            stamp,
            &line,
        ));
        let mut src = Self {
            reader,
            header,
            begin,
            bytes,
            end: Position {
                offset: bytes,
                seq: 0,
            },
            id,
            path,
            session,
            line,
            count: 0,
            active: false,
            status: Value::Null,
            finalized: false,
            footer: None,
            reads: begin,
        };
        let h = &src.header;
        if let Some(s) = state {
            if s.artifact_id != Some(h.artifact_id) || s.session_id != Some(h.session_id) {
                return Err(invalid("session identity mismatch"));
            }
            src.count = s.entries;
            src.end = s.visible_end;
            src.active = !s.terminal() && !s.stale;
            src.status = json!({"state":s.state,"stale":s.stale,"readiness":s.readiness,"updated_unix_ms":s.updated_unix_ms,
                "artifact_id":s.artifact_id,"session_id":s.session_id,"capture_completeness":s.capture_completeness,"stream_interruptions":s.stream_interruptions});
        }
        let mut last = bytes;
        if last > begin {
            last = src.previous(bytes)?;
            src.read(last)?;
        }
        if session && !src.line.ends_with(b"\n") {
            return Err(invalid("unpublished partial line"));
        }
        if !session
            || state.is_some_and(|s| {
                s.shutdown
                    .as_ref()
                    .is_some_and(|v| v["footer_write"] == "confirmed")
            })
        {
            let end: ArtifactEnd = serde_json::from_slice(&src.line)?;
            end.validate(&src.header).map_err(invalid)?;
            let seq = end.last_seq.unwrap_or(0);
            if session && (seq != src.end.seq || end.record_count != src.count) {
                return Err(invalid("footer outside session boundary"));
            }
            if !session {
                src.status = json!({"state":"offline","capture_completeness":end.capture.completeness,
                "known_gap_count":end.capture.known_gaps.len(),"capture_state":end.capture.state});
            }
            src.count = end.record_count;
            src.end = Position { offset: last, seq };
            src.finalized = true;
            src.footer = Some(end);
        } else if last < bytes && src.row()?.provenance.unwrap().seq != src.end.seq {
            return Err(invalid("wrong published sequence"));
        }
        if (src.end.offset == begin) != (src.count == 0) {
            return Err(invalid("invalid empty range"));
        }
        Ok(src)
    }
    pub fn seek(&mut self, offset: u64) -> Result<()> {
        self.reader.seek(SeekFrom::Start(offset))?;
        Ok(())
    }
    pub fn next(&mut self, offset: u64) -> Result<u64> {
        if offset >= self.end.offset {
            return Err(invalid("read outside fence"));
        }
        let n = document::read_line(
            &mut self.reader.by_ref().take(self.end.offset - offset),
            &mut self.line,
        )
        .map_err(invalid)? as u64;
        if n == 0 {
            return Err(invalid("unexpected end of document"));
        }
        self.reads += n;
        Ok(offset + n)
    }
    pub fn read(&mut self, offset: u64) -> Result<u64> {
        self.seek(offset)?;
        self.next(offset)
    }
    pub fn row(&self) -> Result<LogEntry> {
        document::decode_record(&self.line, &self.header).map_err(invalid)
    }
    pub fn validate(&self, summary: Summary) -> Result<()> {
        if summary.count != self.count
            || summary.last.unwrap_or(0) != self.end.seq
            || self.footer.as_ref().is_some_and(|f| f.summary() != summary)
        {
            return Err(invalid("record range disagrees with footer or status"));
        }
        Ok(())
    }
    /// Find the start of a line ending immediately before the given offset.
    pub fn previous(&mut self, end: u64) -> Result<u64> {
        let mut pos = end.saturating_sub(1);
        let mut block = [0; 4096];
        while pos > self.begin {
            if end - pos > MAX_RECORD_BYTES {
                return Err(invalid("line exceeds 8 MiB"));
            }
            let n = (pos - self.begin).min(block.len() as u64) as usize;
            pos -= n as u64;
            self.seek(pos)?;
            self.reader.read_exact(&mut block[..n])?;
            self.reads += n as u64;
            if let Some(i) = block[..n].iter().rposition(|&b| b == b'\n') {
                return Ok(pos + i as u64 + 1);
            }
        }
        Ok(self.begin)
    }
    pub fn find(&mut self, seq: u64) -> Result<(u64, u64, LogEntry)> {
        let (mut lo, mut hi) = (self.begin, self.end.offset);
        while lo < hi {
            let start = self.previous(lo.midpoint(hi) + 1)?;
            let end = self.read(start)?;
            let row = self.row()?;
            match row.provenance.unwrap().seq.cmp(&seq) {
                std::cmp::Ordering::Less => lo = end,
                std::cmp::Ordering::Greater => hi = start,
                std::cmp::Ordering::Equal => return Ok((start, end, row)),
            }
        }
        Err(error(
            "record_not_found",
            "sequence absent from snapshot",
            3,
        ))
    }
}
