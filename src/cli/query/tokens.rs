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
        let end = self.end;
        let at = self.at;
        format!(
            "{mode}.{:x}.{:x}.{:x}.{:x}.{:x}.{:x}.{:x}.{:x}.{:x}",
            self.id,
            end.offset,
            end.seq,
            self.count,
            at.offset,
            at.seq,
            self.seen,
            self.filter,
            self.anchor
        )
    }
    pub fn parse(s: &str) -> Result<Self> {
        let bad = || error("invalid_cursor", "restart without --cursor", 3);
        if s.len() > 160 {
            return Err(bad());
        }
        let mut parts = s.split('.');
        let mode = parts.next().ok_or_else(bad)?;
        let mut number =
            || u64::from_str_radix(parts.next().ok_or_else(bad)?, 16).map_err(|_| bad());
        let cursor = Self {
            id: number()?,
            end: Position {
                offset: number()?,
                seq: number()?,
            },
            count: number()?,
            at: Position {
                offset: number()?,
                seq: number()?,
            },
            seen: number()?,
            filter: number()?,
            anchor: number()?,
            tail: mode != "s",
            suffix: mode == "m",
        };
        // Re-encoding also rejects unknown modes, noncanonical numbers and trailing fields.
        if cursor.at.offset == 0 || cursor.end.offset == 0 || cursor.token() != s {
            return Err(bad());
        }
        Ok(cursor)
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
