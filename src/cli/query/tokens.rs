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
        let mut token = if self.suffix {
            "m"
        } else if self.tail {
            "t"
        } else {
            "s"
        }
        .to_owned();
        for n in [
            self.id,
            self.end.offset,
            self.end.seq,
            self.count,
            self.at.offset,
            self.at.seq,
            self.seen,
            self.filter,
            self.anchor,
        ] {
            use std::fmt::Write;
            write!(token, ".{n:x}").unwrap();
        }
        token
    }
    pub fn parse(s: &str) -> Result<Self> {
        let bad = || {
            error(
                "invalid_cursor",
                "invalid cursor, restart without --cursor",
                3,
            )
        };
        if s.len() > 160 {
            return Err(bad());
        }
        let mut fields = s.split('.');
        let mode = fields.next().unwrap();
        if !matches!(mode, "m" | "s" | "t") {
            return Err(bad());
        }
        let mut next = || {
            fields
                .next()
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                .ok_or_else(bad)
        };
        let c = Self {
            id: next()?,
            end: Position {
                offset: next()?,
                seq: next()?,
            },
            count: next()?,
            at: Position {
                offset: next()?,
                seq: next()?,
            },
            seen: next()?,
            filter: next()?,
            anchor: next()?,
            tail: mode != "s",
            suffix: mode == "m",
        };
        if c.at.offset == 0 || c.end.offset == 0 || c.token() != s {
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
