//! Optional, disposable accelerator. Only complete, validated prefixes are
//! published. Checksummed sections let readers verify exactly the postings,
//! bit columns and slot pages they need before emitting any results.
use super::*;
use ciallogcat::model::{Level, package_owns_process};
use crc32fast::hash as crc;
use std::{
    collections::{HashMap, HashSet},
    io::{Seek, SeekFrom},
};

const MAGIC: &[u8] = b"CLIDX003";
const HEAD: u64 = 44;
const PAGE: usize = 256;
const BLOCK: usize = 8;
const BITS: usize = 2048;
type Region = (u32, u32, u32); // relative offset, length, CRC32
#[derive(Default, Serialize, Deserialize)]
struct Directory {
    rows: usize,
    len: u32,
    pages: Vec<(u64, u64, Region)>,
    postings: HashMap<String, Region>,
}

fn bad() -> io::Error {
    io::Error::other("invalid or stale sidecar")
}
fn stamp(file: &File) -> io::Result<u64> {
    let m = file.metadata()?;
    Ok(hash((source::identity(file)?, m.modified()?, m.len())))
}
fn gram(s: &[u8]) -> [usize; 2] {
    let x = u32::from_le_bytes(s.try_into().unwrap());
    let h = (x ^ (x >> 16)).wrapping_mul(0x9e3779b1) as usize;
    [h >> 21, (h >> 10) & (BITS - 1)]
}
fn archive_path(src: &Source) -> PathBuf {
    if src.session {
        return src.path.with_file_name("capture.idx");
    }
    let mut path = src.path.as_os_str().to_owned();
    path.push(".idx");
    path.into()
}

#[derive(Default)]
struct Chunk {
    slots: Vec<[u64; 3]>, // byte offset, sequence, observed milliseconds
    terms: HashMap<String, Vec<u8>>,
    // Transposed bloom masks: one byte holds the same bit for eight blocks.
    masks: Vec<[u8; BITS]>,
    text_bytes: usize,
}
pub(in crate::cli) struct Writer {
    file: File,
    logs: File,
    len: u64,
    chunk: Chunk,
    started: HashSet<&'static str>,
}
impl Writer {
    fn new(mut file: File, logs: File) -> io::Result<Self> {
        file.write_all(&[0; HEAD as usize])?;
        Ok(Self {
            file,
            logs,
            len: HEAD,
            chunk: Chunk::default(),
            started: HashSet::new(),
        })
    }
    pub fn live(dir: &Path) -> io::Result<Self> {
        Self::new(
            new_file(&dir.join("capture.idx"))?,
            File::open(dir.join("logs.jsonl"))?,
        )
    }
    pub fn push(&mut self, offset: u64, e: &LogEntry) -> io::Result<()> {
        let c = &mut self.chunk;
        let id = e.provenance.unwrap();
        let i = c.slots.len();
        c.slots
            .push([offset, id.seq, id.observed_unix_ms.unwrap_or(u64::MAX)]);
        if let Some(f) = e.log_fields() {
            let mut add = |key: String| {
                c.terms
                    .entry(key)
                    .or_default()
                    .extend_from_slice(&(i as u32).to_le_bytes())
            };
            add(format!("l{}", f.level.short()));
            add(format!("p{}", f.pid));
            add(format!("t{}", f.tag));
            add(f
                .process
                .as_ref()
                .map_or_else(|| "?".into(), |s| format!("a{s}")));
            // Only a matching opener can make later lines from this tag
            // relevant. Keep that knowledge across chunks and live flushes.
            if let Some((_, prefix, _)) = ciallogcat::incident::rule(&f.tag)
                && (self.started.contains(prefix)
                    || crashes::lines(e).any(|line| line.starts_with(prefix)))
            {
                self.started.insert(prefix);
                add("c".into());
            }
        }
        if i.is_multiple_of(BLOCK * 8) {
            c.masks.push([0; BITS]);
        }
        let mask = c.masks.last_mut().unwrap();
        let bit = 1 << (i / BLOCK % 8);
        for column in e.message.as_bytes().windows(4).flat_map(gram) {
            mask[column] |= bit;
        }
        c.text_bytes += e.payload_bytes();
        if i + 1 == 65536 || c.text_bytes >= 32 * 1024 * 1024 {
            self.flush_chunk()?;
        }
        Ok(())
    }
    fn flush_chunk(&mut self) -> io::Result<()> {
        let c = std::mem::take(&mut self.chunk);
        if c.slots.is_empty() {
            return Ok(());
        }
        let mut d = Directory {
            rows: c.slots.len(),
            ..Default::default()
        };
        let mut data = Vec::new();
        // Tiny live bursts are cheaper to read directly than to pad to 2048 columns.
        if d.rows >= 64 {
            for i in 0..BITS {
                let start = data.len();
                data.extend(c.masks.iter().map(|m| m[i]));
                data.extend_from_slice(&crc(&data[start..]).to_le_bytes());
            }
        }
        let mut section = |bytes: &[u8]| {
            let region = (data.len() as u32, bytes.len() as u32, crc(bytes));
            data.extend_from_slice(bytes);
            region
        };
        for slots in c.slots.chunks(PAGE) {
            let (mut lo, mut hi) = (u64::MAX, 0);
            let mut buf = Vec::with_capacity(PAGE * 24);
            for slot in slots {
                lo = lo.min(slot[2]);
                hi = hi.max(slot[2]);
                for x in slot {
                    buf.extend_from_slice(&x.to_le_bytes());
                }
            }
            d.pages.push((lo, hi, section(&buf)));
        }
        for (key, bytes) in c.terms {
            d.postings.insert(key, section(&bytes));
        }
        d.len = data.len() as u32;
        let meta = serde_json::to_vec(&d)?;
        self.file.seek(SeekFrom::Start(self.len))?;
        self.file.write_all(&(meta.len() as u32).to_le_bytes())?;
        self.file.write_all(&crc(&meta).to_le_bytes())?;
        self.file.write_all(&meta)?;
        self.file.write_all(&data)?;
        self.len += 8 + (meta.len() + data.len()) as u64;
        Ok(())
    }
    pub fn publish(&mut self, bytes: u64) -> io::Result<()> {
        self.flush_chunk()?;
        let mut head = MAGIC.to_vec();
        for n in [
            source::identity(&self.logs)?,
            bytes,
            stamp(&self.logs)?,
            self.len,
        ] {
            head.extend_from_slice(&n.to_le_bytes());
        }
        head.extend_from_slice(&crc(&head).to_le_bytes());
        self.file.rewind()?;
        self.file.write_all(&head)?;
        self.file.flush()
    }
}

pub(super) fn build(src: &mut Source) -> Result<PathBuf> {
    let path = archive_path(src);
    let existing = path.symlink_metadata().is_ok();
    if existing
        && (!path.symlink_metadata()?.is_file()
            || !matches!(
                read(&mut File::open(&path)?, 0, MAGIC.len())?.as_slice(),
                MAGIC | b"CLIDX002"
            ))
    {
        return Err(invalid("index path occupied by another file"));
    }
    let temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    let original = stamp(src.reader.get_ref())?;
    let mut writer = Writer::new(temp.reopen()?, File::open(&src.path)?)?;
    let mut summary = document::Summary::default();
    let mut offset = src.begin;
    src.seek(offset)?;
    while offset < src.end.offset {
        let end = src.next(offset)?;
        let e = src.row()?;
        summary.push(e.provenance.unwrap().seq).map_err(invalid)?;
        writer.push(offset, &e)?;
        offset = end;
    }
    src.validate(summary)?;
    writer.publish(src.bytes)?;
    if stamp(&writer.logs)? != original {
        return Err(invalid("file changed during indexing"));
    }
    drop(writer);
    if existing {
        temp.persist(&path)
    } else {
        temp.persist_noclobber(&path)
    }
    .map_err(|e| e.error)?;
    Ok(path)
}

#[derive(Default)]
pub(super) struct Plan {
    pub hits: Vec<(u64, u64, u64)>, // ordinal, byte offset, sequence
    pub unresolved: u64,
}

fn literal(f: &Filter) -> Vec<usize> {
    if !f.spec.case_sensitive {
        return Vec::new();
    }
    let q = &f.spec.query;
    let words = if f.spec.regex {
        let Ok(hir) = regex_syntax::parse(q) else {
            return Vec::new();
        };
        let seq = regex_syntax::hir::literal::Extractor::new().extract(&hir);
        seq.longest_common_prefix().unwrap_or_default().to_owned()
    } else {
        q.as_bytes().to_owned()
    };
    let mut bits: Vec<_> = words.windows(4).take(24).flat_map(gram).collect();
    bits.sort_unstable();
    bits.dedup();
    bits
}

fn read(file: &mut File, at: u64, n: usize) -> io::Result<Vec<u8>> {
    if n > 64 * 1024 * 1024 {
        return Err(bad());
    }
    file.seek(SeekFrom::Start(at))?;
    let mut buf = vec![0; n];
    file.read_exact(&mut buf)?;
    Ok(buf)
}
fn int(slice: &[u8]) -> u32 {
    u32::from_le_bytes(slice[..4].try_into().unwrap())
}
fn long(slice: &[u8]) -> u64 {
    u64::from_le_bytes(slice[..8].try_into().unwrap())
}

pub(super) fn plan(src: &mut Source, f: &Filter, crash: bool, from: u64) -> Option<Plan> {
    let path = archive_path(src);
    if !src.session && !path.exists() {
        build(src).ok()?;
    }
    let bits = literal(f);
    let spec = &f.spec;
    // Prefer a selective posting; the shared predicate always checks the rest.
    let prefix = if crash {
        'c'
    } else if f.pid.is_some() {
        'p'
    } else if !spec.package.is_empty() {
        'a'
    } else if !spec.tag_include.is_empty() || !spec.tag_exclude.is_empty() {
        't'
    } else if spec.min_level > Level::Verbose {
        'l'
    } else {
        ' '
    };
    let time = f.timed() && f.basis == "received";
    if prefix == ' ' && bits.is_empty() && !time {
        return None;
    }
    let accepts = |key: &str| match prefix {
        'c' => true,
        'p' => key.parse::<u32>().ok() == f.pid,
        'a' => package_owns_process(&spec.package, key),
        't' => {
            key.contains(&spec.tag_include)
                && (spec.tag_exclude.is_empty() || !key.contains(&spec.tag_exclude))
        }
        'l' => key
            .chars()
            .next()
            .and_then(Level::from_letter)
            .is_some_and(|l| l >= spec.min_level),
        _ => false,
    };
    let load = || -> io::Result<Plan> {
        if !path.symlink_metadata()?.is_file() {
            return Err(bad());
        }
        let mut file = File::open(path)?;
        let head = read(&mut file, 0, HEAD as usize)?;
        let len = file.metadata()?.len();
        // The live writer flushes rows and index before status advances. The
        // index must describe the actual file, but a reader can have an older
        // published fence. Candidate ordinals below never cross that fence.
        let indexed_bytes = long(&head[16..]);
        let published_prefix = src.session && src.footer.is_none();
        if &head[..8] != MAGIC
            || long(&head[8..]) != source::identity(src.reader.get_ref())?
            || indexed_bytes != src.reader.get_ref().metadata()?.len()
            || indexed_bytes < src.bytes
            || (!published_prefix && indexed_bytes != src.bytes)
            || long(&head[24..]) != stamp(src.reader.get_ref())?
            || long(&head[32..]) != len
            || int(&head[40..]) != crc(&head[..40])
        {
            return Err(bad());
        }
        let mut pos = HEAD;
        let mut base = 0;
        let mut plan = Plan::default();
        while pos < len {
            let h = read(&mut file, pos, 8)?;
            let meta = read(&mut file, pos + 8, int(&h) as usize)?;
            if crc(&meta) != int(&h[4..]) {
                return Err(bad());
            }
            let d: Directory = serde_json::from_slice(&meta)?;
            let start = pos + 8 + meta.len() as u64;
            pos = start + d.len as u64;
            if pos > len || d.rows == 0 || d.rows > 65536 || d.pages.len() != d.rows.div_ceil(PAGE)
            {
                return Err(bad());
            }
            let begin = base;
            base += d.rows as u64;
            if base <= from || begin >= src.count {
                continue;
            }
            let section = |file: &mut File, (at, n, check): Region| -> io::Result<Vec<u8>> {
                if at as u64 + n as u64 > d.len as u64 {
                    return Err(bad());
                }
                let buf = read(file, start + at as u64, n as usize)?;
                if crc(&buf) != check {
                    return Err(bad());
                }
                Ok(buf)
            };
            let mut candidates = vec![prefix == ' '; d.rows];
            for (name, region) in d.postings {
                let unresolved = name == "?" && !f.package.is_empty();
                if !unresolved && !name.strip_prefix(prefix).is_some_and(accepts) {
                    continue;
                }
                let list = section(&mut file, region)?;
                if !list.len().is_multiple_of(4) {
                    return Err(bad());
                }
                for n in list.as_chunks::<4>().0 {
                    let i = int(n) as usize;
                    if unresolved {
                        let idx = begin + i as u64;
                        plan.unresolved += u64::from(idx >= from && idx < src.count);
                    } else {
                        *candidates.get_mut(i).ok_or_else(bad)? = true;
                    }
                }
            }
            let width = d.rows.div_ceil(BLOCK * 8);
            let mut blocks = vec![255u8; width];
            if d.rows >= 64 {
                for &bit in &bits {
                    let data = read(&mut file, start + (bit * (width + 4)) as u64, width + 4)?;
                    if crc(&data[..width]) != int(&data[width..]) {
                        return Err(bad());
                    }
                    for (v, b) in blocks.iter_mut().zip(data) {
                        *v &= b;
                    }
                }
            }
            for (j, (lo, hi, region)) in d.pages.into_iter().enumerate() {
                let first = j * PAGE;
                let n = PAGE.min(d.rows - first);
                if time
                    && hi != u64::MAX
                    && (f.since.is_some_and(|s| hi as i128 * 1_000_000 < s)
                        || f.until.is_some_and(|u| lo as i128 * 1_000_000 >= u))
                {
                    continue;
                }
                if !candidates[first..first + n].contains(&true)
                    || blocks[first / 64..(first + n).div_ceil(64)]
                        .iter()
                        .all(|&b| b == 0)
                {
                    continue;
                }
                let data = section(&mut file, region)?;
                if data.len() != n * 24 {
                    return Err(bad());
                }
                for (k, slot) in data.as_chunks::<24>().0.iter().enumerate() {
                    let i = first + k;
                    let ordinal = begin + i as u64;
                    if !candidates[i]
                        || ordinal < from
                        || ordinal >= src.count
                        || blocks[i / 64] & (1 << (i / BLOCK % 8)) == 0
                    {
                        continue;
                    }
                    let ms = long(&slot[16..]);
                    if time && ms != u64::MAX && !f.contains(ms) {
                        continue;
                    }
                    let (offset, seq) = (long(slot), long(&slot[8..]));
                    if offset < src.begin
                        || offset >= src.end.offset
                        || seq == 0
                        || seq > src.end.seq
                    {
                        return Err(bad());
                    }
                    plan.hits.push((ordinal, offset, seq));
                    if plan.hits.len() > 65536 {
                        return Err(bad());
                    }
                }
            }
        }
        if base < src.count || (!published_prefix && base != src.count) {
            return Err(bad());
        }
        Ok(plan)
    };
    load().ok()
}
