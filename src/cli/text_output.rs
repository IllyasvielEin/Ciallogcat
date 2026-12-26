//! Terminal formatting is independent of the filter and stored evidence.
use super::*;
use ciallogcat::model::LogEntry;
use jiff::tz::TimeZone;
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) struct Text {
    format: String,
    display: String,
    explicit: bool,
    zone: Option<TimeZone>,
    width: usize,
    truncated: u64,
    last_received: Option<(u64, String)>,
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
            zone,
            width: a.number("process-width", 32, 0, 4096)? as usize,
            truncated: 0,
            last_received: None,
        })
    }
    pub fn summary(&self) -> Value {
        json!({"display_time":self.display,"time_format":self.format,"process_width":self.width,"process_names_truncated":self.truncated})
    }
    fn write_received(&mut self, out: &mut impl Write, e: &LogEntry) -> io::Result<()> {
        let Some(ms) = e.provenance.and_then(|p| p.observed_unix_ms) else {
            return if self.explicit || e.log_fields().is_none() {
                out.write_all(b"[received-time-unavailable]")
            } else {
                write!(out, "[received-time-unavailable; device-text={:?}]", e.time)
            };
        };
        // Rows from one burst often share a millisecond. The timezone and
        // presentation are fixed for this stream, but device text can vary.
        if let Some((last, text)) = &self.last_received
            && *last == ms
        {
            return out.write_all(text.as_bytes());
        }
        let text = self.received(ms);
        out.write_all(text.as_bytes())?;
        self.last_received = Some((ms, text));
        Ok(())
    }

    fn received(&self, ms: u64) -> String {
        let epoch = || format!("{}.{:03}", ms / 1000, ms % 1000);
        let label = if self.explicit {
            " [received; host-observation]"
        } else {
            ""
        };
        if self.format == "epoch" {
            return format!("{}{label}", epoch());
        }
        let Some(t) = query_filter::calendar(i128::from(ms) * 1_000_000) else {
            return format!("{} [received; calendar-unavailable]", epoch());
        };
        let mut z = t.to_zoned(self.zone.clone().unwrap_or(TimeZone::UTC));
        let rfc = self.format == "rfc3339";
        let note = if self.zone.is_none() {
            " [local-timezone-unavailable; shown-in-utc]"
        } else if rfc && z.offset().seconds() % 60 != 0 {
            z = t.to_zoned(TimeZone::UTC);
            " [local-offset-unrepresentable; shown-in-utc]"
        } else {
            ""
        };
        let pattern = match (rfc, z.offset().seconds()) {
            (true, 0) => "%FT%T%.3fZ",
            (true, _) => "%FT%T%.3f%:z",
            _ => "%F %T%.3f%:z",
        };
        format!("{}{label}{note}", z.strftime(pattern))
    }
    pub fn write(&mut self, out: &mut impl Write, e: &LogEntry) -> Result<()> {
        if self.display != "device" {
            self.write_received(out, e)?;
        }
        if self.display == "both" {
            out.write_all(b" | ")?;
        }
        if self.display != "received" {
            if e.time.is_empty() {
                out.write_all(b"[device-time-unavailable]")?;
            } else {
                write!(
                    out,
                    "[device-text={:?}; no-absolute-time; unconverted]",
                    e.time
                )?;
            }
        }
        if let Some(f) = e.log_fields() {
            let (name, short) = process_field(f.process_name(), self.width);
            write!(
                out,
                " {:>5} {:>5} {} {name} {}: ",
                f.pid,
                f.tid,
                f.level.short(),
                f.tag
            )?;
            self.truncated += short as u64;
        } else {
            write!(out, " [{}] ", e.kind.label())?;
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
fn process_field(name: &str, width: usize) -> (Cow<'_, str>, bool) {
    fn fit<'a>(clusters: impl Iterator<Item = &'a str>, mut remaining: usize) -> usize {
        let mut bytes = 0;
        for cluster in clusters {
            let Some(rest) = remaining.checked_sub(cluster.width()) else {
                break;
            };
            bytes += cluster.len();
            remaining = rest;
        }
        bytes
    }
    if width == 0 {
        return (Cow::Borrowed(name), false);
    }
    // Printable ASCII has one display column per byte. Keep controls
    // (including CRLF) and non-ASCII names on the grapheme-aware path.
    if name.bytes().all(|b| (b' '..=b'~').contains(&b)) {
        if name.len() > width {
            let left = &name[..(width - 1) / 2];
            let right = &name[name.len() - width / 2..];
            return (format!("{left}…{right}").into(), true);
        }
        return (format!("{name:<width$}").into(), false);
    }
    let truncated = name.width() > width;
    let mut rendered = if truncated {
        let left = fit(name.graphemes(true), (width - 1) / 2);
        let right = fit(name[left..].graphemes(true).rev(), width / 2);
        format!("{}…{}", &name[..left], &name[name.len() - right..])
    } else {
        name.to_owned()
    };
    rendered.extend(std::iter::repeat_n(
        ' ',
        width.saturating_sub(rendered.width()),
    ));
    (rendered.into(), truncated)
}
