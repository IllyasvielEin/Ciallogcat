use super::*;

// Plain progress, not a credential. All positions are checked against the
// current file. A mark is filter-neutral until at least one row was examined.
#[derive(Default)]
pub(super) struct Cursor {
    pub id: u64,
    pub end: Position,
    pub count: u64,
    pub at: Position,
    pub seen: u64,
    pub filter: u64,
    pub anchor: u64,
    pub tail: bool,
    pub suffix: bool,
}
impl Cursor {
    pub fn mark(src: &Source) -> Self {
        Self {
            id: src.id,
            end: src.end,
            count: src.count,
            at: src.end,
            seen: src.count,
            tail: true,
            suffix: src.count != 0,
            ..Default::default()
        }
    }
    pub fn token(&self) -> String {
        let mode = match (self.tail, self.suffix) {
            (_, true) => "m",
            (true, false) => "t",
            _ => "s",
        };
        let Self {
            id,
            end,
            count,
            at,
            seen,
            filter,
            anchor,
            ..
        } = self;
        format!(
            "{mode}.{id:x}.{:x}.{:x}.{count:x}.{:x}.{:x}.{seen:x}.{filter:x}.{anchor:x}",
            end.offset, end.seq, at.offset, at.seq
        )
    }
    pub fn parse(s: &str) -> Result<Self> {
        let bad = || {
            error(
                "invalid_cursor",
                "invalid cursor, restart without --cursor",
                3,
            )
        };
        let Some((mode @ ("s" | "t" | "m"), body)) = s.split_once('.') else {
            return Err(bad());
        };
        if s.len() > 160 {
            return Err(bad());
        }
        let numbers = body
            .split('.')
            .map(|v| u64::from_str_radix(v, 16))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| bad())?;
        let [id, limit, last, count, offset, seq, seen, filter, anchor] =
            numbers.try_into().map_err(|_| bad())?;
        let c = Self {
            id,
            end: Position {
                offset: limit,
                seq: last,
            },
            count,
            at: Position { offset, seq },
            seen,
            filter,
            anchor,
            tail: mode != "s",
            suffix: mode == "m",
        };
        if offset == 0 || limit == 0 || c.token() != s {
            return Err(bad());
        }
        Ok(c)
    }
    pub fn bind(&mut self, src: &mut Source) -> Result<()> {
        if self.at.offset == 0 && self.end.offset == 0 && self.id == 0 {
            self.id = src.id;
            self.at.offset = src.begin;
        } else if self.id != src.id
            || self.end.offset > src.end.offset
            || self.end.seq > src.end.seq
            || self.count > src.count
            || !(src.begin..=self.end.offset).contains(&self.at.offset)
            || self.at.seq > self.end.seq
            || self.seen > self.count
        {
            return Err(stale());
        }
        if self.tail || self.end.offset == 0 {
            self.end = src.end;
            self.count = src.count;
        } else if self.end.offset != src.end.offset {
            src.end = self.end;
            src.count = self.count;
            src.footer = None;
            src.finalized = false;
        }
        Ok(())
    }
}
