//! Terminal formatting is independent of the filter and stored evidence.
use super::*;
use ciallogcat::model::LogEntry;
use jiff::{Timestamp, tz::TimeZone};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) struct Text {
    format: String,
    display: String,
    explicit: bool,
    zone: TimeZone,
    fallback: bool,
    width: usize,
    truncated: u64,
}

impl Text {
    pub fn parse(a: &mut Args, basis: &str) -> Result<Self> {
        let explicit = a.0.contains_key("display-time");
        let display = if explicit {
            a.choice("display-time", "received|device|both")?
        } else {
            basis.into()
        };
        let format = a.choice("time-format", "readable|epoch|rfc3339")?;
        let zone = if a.choice("timezone", "local|utc")? == "local" && format != "epoch" {
            TimeZone::try_system().ok().filter(|tz| !tz.is_unknown())
        } else {
            Some(TimeZone::UTC)
        };
        Ok(Self {
            format,
            display,
            explicit,
            fallback: zone.is_none(),
            zone: zone.unwrap_or(TimeZone::UTC),
            width: a.number("process-width", 32, 0, 4096)? as usize,
            truncated: 0,
        })
    }
    pub fn summary(&self) -> Value {
        json!({"display_time":self.display,"time_format":self.format,"process_width":self.width,"process_names_truncated":self.truncated})
    }
    fn received(&self, e: &LogEntry) -> String {
        let Some(ms) = e.provenance.and_then(|p| p.observed_unix_ms) else {
            return if self.explicit || e.log_fields().is_none() {
                "[received-time-unavailable]".into()
            } else {
                format!("[received-time-unavailable; device-text={:?}]", e.time)
            };
        };
        let epoch = || format!("{}.{:03}", ms / 1000, ms % 1000);
        let label = if self.explicit {
            " [received; host-observation]"
        } else {
            ""
        };
        if self.format == "epoch" {
            return format!("{}{label}", epoch());
        }
        let Some(t) = i64::try_from(ms)
            .ok()
            .and_then(|ms| Timestamp::from_millisecond(ms).ok())
        else {
            return format!("{} [received; calendar-unavailable]", epoch());
        };
        let mut z = t.to_zoned(self.zone.clone());
        let mut note = if self.fallback {
            " [local-timezone-unavailable; shown-in-utc]"
        } else {
            ""
        };
        let rfc = self.format == "rfc3339";
        if rfc && z.offset().seconds() % 60 != 0 {
            z = t.to_zoned(TimeZone::UTC);
            note = " [local-offset-unrepresentable; shown-in-utc]";
        }
        let sep = if rfc { 'T' } else { ' ' };
        let offset = if rfc && z.offset().seconds() == 0 {
            "Z".into()
        } else {
            z.strftime("%:z").to_string()
        };
        format!(
            "{}{sep}{}.{:03}{offset}{label}{note}",
            z.date(),
            z.strftime("%H:%M:%S"),
            ms % 1000
        )
    }
    pub fn write(&mut self, out: &mut impl Write, e: &LogEntry) -> Result<()> {
        let device = || {
            if e.time.is_empty() {
                "[device-time-unavailable]".into()
            } else {
                format!("[device-text={:?}; no-absolute-time; unconverted]", e.time)
            }
        };
        let time = match self.display.as_str() {
            "device" => device(),
            "both" => format!("{} | {}", self.received(e), device()),
            _ => self.received(e),
        };
        if let Some(f) = e.log_fields() {
            let (name, short) = process_field(f.process_name(), self.width);
            write!(
                out,
                "{time} {:>5} {:>5} {} {name} {}: ",
                f.pid,
                f.tid,
                f.level.short(),
                f.tag
            )?;
            self.truncated += short as u64;
        } else {
            write!(out, "{time} [{}] ", e.kind.label())?;
        }
        out.write_all(e.message.as_bytes())?;
        if !e.message.ends_with('\n') {
            out.write_all(b"\n")?;
        }
        Ok(())
    }
}

/// A deterministic display-column budget, not a byte/character limit. Keep
/// complete grapheme clusters (including combining marks and emoji sequences)
/// on both sides so renderer/process suffixes remain useful. Only this derived
/// display field changes: the original record and message stay untouched.
fn process_field(name: &str, width: usize) -> (String, bool) {
    if width == 0 {
        return (name.to_owned(), false);
    }
    let original_width = UnicodeWidthStr::width(name);
    if original_width <= width {
        return (
            format!("{name}{}", " ".repeat(width - original_width)),
            false,
        );
    }
    let left_budget = (width - 1) / 2;
    let right_budget = width - 1 - left_budget;
    let mut prefix_end = 0;
    let mut left_width = 0;
    for (offset, grapheme) in name.grapheme_indices(true) {
        let columns = UnicodeWidthStr::width(grapheme);
        if left_width + columns > left_budget {
            break;
        }
        left_width += columns;
        prefix_end = offset + grapheme.len();
    }
    let mut suffix_start = name.len();
    let mut right_width = 0;
    for (offset, grapheme) in name.grapheme_indices(true).rev() {
        let columns = UnicodeWidthStr::width(grapheme);
        if offset < prefix_end || right_width + columns > right_budget {
            break;
        }
        right_width += columns;
        suffix_start = offset;
    }
    let compact = format!("{}…{}", &name[..prefix_end], &name[suffix_start..]);
    let columns = UnicodeWidthStr::width(compact.as_str());
    (
        format!("{compact}{}", " ".repeat(width.saturating_sub(columns))),
        true,
    )
}
