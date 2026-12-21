//! Inclusive host-time lower bounds, exclusive upper bounds. A cursor fixes
//! the relative clock anchor even when the host clock moves between pages.
use super::*;
use ciallogcat::{
    filter::{FilterSpec, compile_matcher, entry_matches},
    model::{Level, LogEntry},
};
use jiff::Timestamp;
use regex::Regex;

/// Jiff 0.2.38's from_nanosecond checks the integer width but may construct
/// an out-of-calendar timestamp. Use its checked seconds constructor instead.
pub(super) fn calendar(ns: i128) -> Option<Timestamp> {
    let secs = i64::try_from(ns / 1_000_000_000).ok()?;
    Timestamp::new(secs, (ns % 1_000_000_000) as i32).ok()
}

// Bind the cursor to every input, including the fixed relative-time anchor.
#[derive(Serialize)]
pub(super) struct Filter {
    pub spec: FilterSpec,
    pub pid: Option<u32>,
    pub tid: Option<u32>,
    pub package: String,
    pub since: Option<i128>,
    pub until: Option<i128>,
    pub basis: String,
    pub anchor: u64,
    #[serde(skip)]
    matcher: Option<Regex>,
}
impl Filter {
    pub fn parse(a: &mut Args, anchor: u64, crashes: bool) -> Result<Self> {
        let mut field = |key: &str| {
            let s = a.take(key).unwrap_or_default();
            if s.len() > 4096 {
                return Err(usage(format!("--{key} exceeds 4096 bytes")));
            }
            Ok(s)
        };
        let (query, tag_include, tag_exclude) =
            (field("query")?, field("tag")?, field("tag-exclude")?);
        let package = field("package")?.trim().to_owned();
        let min_level = match &*a.take("min-level").unwrap_or_default().to_ascii_uppercase() {
            "" | "V" | "VERBOSE" => Level::Verbose,
            "D" | "DEBUG" => Level::Debug,
            "I" | "INFO" => Level::Info,
            "W" | "WARN" | "WARNING" => Level::Warn,
            "E" | "ERROR" => Level::Error,
            "A" | "F" | "ASSERT" | "FATAL" => Level::Fatal,
            _ => return Err(usage("invalid --min-level")),
        };
        let spec = FilterSpec {
            package: if crashes {
                String::new()
            } else {
                package.clone()
            },
            query,
            tag_include,
            tag_exclude,
            min_level,
            regex: a.has("regex"),
            case_sensitive: !a.has("ignore-case"),
        };
        let matcher = compile_matcher(&spec).map_err(usage)?;
        let mut id = |key| {
            a.number(key, u64::MAX, 0, u32::MAX as u64)
                .map(|n| u32::try_from(n).ok())
        };
        let (pid, tid) = (id("pid")?, id("tid")?);
        let mut time = |key| a.take(key).map(|s| parse_time(&s, anchor)).transpose();
        let (since, until) = (time("since")?, time("until")?);
        if since.zip(until).is_some_and(|(a, b)| a >= b) {
            return Err(usage("--since must precede --until"));
        }
        Ok(Self {
            spec,
            matcher,
            pid,
            tid,
            package,
            since,
            until,
            basis: a.choice("time-basis", "received|device")?,
            anchor,
        })
    }
    pub fn window(&self) -> Value {
        let bound = |ns: i128| {
            let time = calendar(ns).map(|t| t.to_string());
            json!({"unix_ns":ns.to_string(),"rfc3339":time})
        };
        json!({"basis":self.basis,"anchor_unix_ms":self.timed().then_some(self.anchor),
            "since_inclusive":self.since.map(bound),"until_exclusive":self.until.map(bound)})
    }
    pub fn timed(&self) -> bool {
        self.since.is_some() || self.until.is_some()
    }
    pub fn contains(&self, ms: u64) -> bool {
        let t = ms as i128 * 1_000_000;
        self.since.is_none_or(|s| t >= s) && self.until.is_none_or(|u| t < u)
    }
    pub fn matches(&self, e: &LogEntry) -> Result<bool> {
        let log = e.log_fields();
        if self.pid.is_some_and(|id| log.map(|f| f.pid) != Some(id))
            || self.tid.is_some_and(|id| log.map(|f| f.tid) != Some(id))
            || !entry_matches(e, &self.spec, self.matcher.as_ref())
        {
            return Ok(false);
        }
        if !self.timed() {
            return Ok(true);
        }
        match (
            self.basis.as_str(),
            e.provenance.and_then(|p| p.observed_unix_ms),
        ) {
            ("received", Some(ms)) => Ok(self.contains(ms)),
            _ => Err(error(
                "time_unavailable",
                "no absolute timestamp for the selected clock",
                3,
            )),
        }
    }
}

fn parse_time(s: &str, anchor: u64) -> Result<i128> {
    let bad = || usage("expected RFC3339 with an explicit offset or an age like 5m");
    for (unit, secs) in [('s', 1), ('m', 60), ('h', 3600), ('d', 86400)] {
        if let Some(n) = s.strip_suffix(unit)
            && n.bytes().all(|b| b.is_ascii_digit())
        {
            let age = n
                .parse::<i128>()
                .ok()
                .and_then(|n| n.checked_mul(secs * 1_000_000_000))
                .ok_or_else(bad)?;
            return Ok(anchor as i128 * 1_000_000 - age);
        }
    }
    static SHAPE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(
            r"(?x) ^ [0-9]{4}-[0-9]{2}-[0-9]{2} [Tt] [0-9]{2}:[0-9]{2}:[0-5][0-9]
        (\.[0-9]{1,9})? ([Zz]|[+-]([01][0-9]|2[0-3]):[0-5][0-9]) $",
        )
        .unwrap()
    });
    if !SHAPE.is_match(s) || s.starts_with("0000") || s.ends_with("-00:00") {
        return Err(bad());
    }
    s.parse::<Timestamp>()
        .map(|t| t.as_nanosecond())
        .map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extreme_dates_remain_numeric_without_invoking_an_invalid_calendar() {
        for ns in [
            i128::MIN,
            i128::MAX,
            Timestamp::MIN.as_nanosecond() - 1,
            Timestamp::MAX.as_nanosecond() + 1,
            parse_time("999999999999999s", 1234).unwrap(),
        ] {
            assert_eq!(calendar(ns), None);
        }
        for ts in [Timestamp::MIN, Timestamp::MAX, Timestamp::UNIX_EPOCH] {
            assert_eq!(calendar(ts.as_nanosecond()), Some(ts));
        }
        assert_eq!(calendar(-1).unwrap().as_nanosecond(), -1);
    }
    #[test]
    fn absolute_and_relative_times_are_exact_and_strict() {
        for (input, expected) in [
            ("1970-01-01T01:00:00.123456789+01:00", 123456789),
            ("1969-12-31T23:59:59.999999999Z", -1),
            ("1m", -59000000000),
            ("0s", 1000000000),
        ] {
            assert_eq!(parse_time(input, 1000).unwrap(), expected);
        }
        for bad in [
            "2023-02-29T00:00:00Z",
            "2026-01-01T23:00:60Z",
            "2026-10-01T00:00:00-00:00",
            "1.2m",
            "",
            "1",
            "-1s",
            "99999999999999999999999999999999999d",
        ] {
            assert!(parse_time(bad, 0).is_err(), "{bad}");
        }
    }
}
