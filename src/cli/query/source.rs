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
    // Use the opened handle throughout, even if the path is replaced.
    same_file::Handle::from_file(file.try_clone()?).map(hash)
}

pub(super) struct Source {
    pub reader: BufReader<File>,
    pub header: DocumentHeader,
    pub begin: u64,
    pub end: Position,
    pub bytes: u64,
    pub count: u64,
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
        let stamp = (!session)
            .then(|| meta.modified())
            .transpose()?
            .map(|t| (bytes, t));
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
            let seq = end.records.last.unwrap_or(0);
            if session && (seq != src.end.seq || end.records.count != src.count) {
                return Err(invalid("footer outside session boundary"));
            }
            if !session {
                src.status = json!({"state":"offline","capture_completeness":end.capture.completeness,
                "known_gap_count":end.capture.known_gaps.len(),"capture_state":end.capture.state});
            }
            src.count = end.records.count;
            src.end = Position { offset: last, seq };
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
            || self.footer.as_ref().is_some_and(|f| f.records != summary)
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
    /// The remaining window always ends at `end`. Reuse nearby rows when
    /// walking backwards, especially when --same-pid skips many records.
    pub fn read_previous(&mut self, end: u64, window: &mut Vec<u8>) -> Result<u64> {
        let available = end - self.begin;
        let size = available.min(self.reader.capacity() as u64) as usize;
        loop {
            let split = window[..window.len().saturating_sub(1)]
                .iter()
                .rposition(|&b| b == b'\n');
            if split.is_some() || window.len() as u64 == available {
                let start = split.map_or(0, |i| i + 1);
                self.line.clear();
                self.line.extend_from_slice(&window[start..]);
                window.truncate(start);
                return Ok(end - self.line.len() as u64);
            }
            if window.len() == size {
                // A single record spans more than one window. Keep the
                // ordinary bounded line reader and its validation here.
                window.clear();
                let start = self.previous(end)?;
                self.read(start)?;
                return Ok(start);
            }
            self.seek(end - size as u64)?;
            window.resize(size, 0);
            self.reader.read_exact(window)?;
            self.reads += size as u64;
        }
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
