use regex::{Regex, RegexBuilder};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::log_store::LogStore;
use crate::model::{Level, LogEntry};

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FilterSpec {
    pub package: String,
    /// Case-sensitive literal Tag substrings; independent of the message regex.
    pub tag_include: String,
    pub tag_exclude: String,
    pub min_level: Level,
    pub query: String,
    #[serde(alias = "use_regex")]
    pub regex: bool,
    pub case_sensitive: bool,
}

pub struct FilterResult {
    pub matches: Vec<usize>,
    pub matcher: Option<Regex>,
    pub scanned: usize,
    pub base: usize,
}

pub fn scan(
    (entries, spec, base): (LogStore, FilterSpec, usize),
    cancel: &AtomicBool,
) -> Result<FilterResult, String> {
    let matcher = compile_matcher(&spec)?;
    let mut matches = Vec::new();
    if matcher.is_none() && !spec.requires_log_fields() {
        // All row kinds match. Keep cancellation responsive without reading the rows.
        for i in 0..entries.len() {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            matches.push(base + i);
        }
    } else {
        for (i, e) in entries.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            if entry_matches(e, &spec, matcher.as_ref()) {
                matches.push(base + i);
            }
        }
    }
    Ok(FilterResult {
        matches,
        matcher,
        scanned: entries.len(),
        base,
    })
}

pub fn compile_matcher(spec: &FilterSpec) -> Result<Option<Regex>, String> {
    if spec.query.is_empty() {
        return Ok(None);
    }
    let literal = (!spec.regex).then(|| regex::escape(&spec.query));
    RegexBuilder::new(literal.as_deref().unwrap_or(&spec.query))
        .case_insensitive(!spec.case_sensitive)
        .build()
        .map(Some)
        .map_err(|error| format!("Invalid regex: {error}"))
}

impl FilterSpec {
    pub fn matches_tag(&self, tag: &str) -> bool {
        (self.tag_include.is_empty() || tag.contains(&self.tag_include))
            && (self.tag_exclude.is_empty() || !tag.contains(&self.tag_exclude))
    }

    /// A default Verbose threshold means no level restriction. Any real
    /// metadata predicate (including Tag exclusion) requires an actual log row.
    pub fn requires_log_fields(&self) -> bool {
        !self.package.trim().is_empty()
            || !self.tag_include.is_empty()
            || !self.tag_exclude.is_empty()
            || self.min_level != Level::Verbose
    }
}

pub fn entry_matches(entry: &LogEntry, spec: &FilterSpec, matcher: Option<&Regex>) -> bool {
    let metadata_matches = if let Some(fields) = entry.log_fields() {
        entry.matches_package(spec.package.trim())
            && spec.matches_tag(&fields.tag)
            && fields.level >= spec.min_level
    } else {
        !spec.requires_log_fields()
    };
    metadata_matches && matcher.is_none_or(|matcher| matcher.is_match(&entry.message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn entry(message: &str) -> LogEntry {
        let mut entry = LogEntry::new("", 1, 1, "Tag", Level::Info, message);
        entry.process = Some(Arc::from("com.example.app:worker"));
        entry
    }

    #[test]
    fn plain_text_is_not_treated_as_regex() {
        let spec = FilterSpec {
            package: String::new(),
            tag_include: String::new(),
            tag_exclude: String::new(),
            min_level: Level::Verbose,
            query: ".*".to_owned(),
            regex: false,
            case_sensitive: false,
        };
        let matcher = compile_matcher(&spec).unwrap().unwrap();
        assert!(matcher.is_match("literal .* value"));
        assert!(!matcher.is_match("anything"));
    }

    #[test]
    fn tag_literals_are_case_sensitive_and_exclusion_wins_independently_of_message_regex() {
        let mut spec = FilterSpec {
            package: String::new(),
            tag_include: "Net.*".into(),
            tag_exclude: "Noise".into(),
            min_level: Level::Verbose,
            query: "request|response".into(),
            regex: true,
            case_sensitive: false,
        };
        let matcher = compile_matcher(&spec).unwrap();
        for (tag, expected) in [
            ("Net.*Client", true),
            ("Net.*Noise", false),
            ("net.*Client", false),
            ("Network", false),
        ] {
            let row = LogEntry::new("", 1, 1, tag, Level::Info, "REQUEST");
            assert_eq!(
                entry_matches(&row, &spec, matcher.as_ref()),
                expected,
                "{tag}"
            );
        }
        spec.tag_include.clear();
        spec.tag_exclude.clear();
        assert!(entry_matches(&entry("REQUEST"), &spec, matcher.as_ref()));
    }

    #[test]
    fn metadata_filters_require_log_fields_but_message_and_default_level_do_not() {
        let base = FilterSpec {
            package: String::new(),
            tag_include: String::new(),
            tag_exclude: String::new(),
            min_level: Level::Verbose,
            query: "banner".into(),
            regex: false,
            case_sensitive: true,
        };
        let matcher = compile_matcher(&base).unwrap();
        let absent = Regex::new("missing").unwrap();
        for kind in [
            crate::model::LogEntryKind::Marker,
            crate::model::LogEntryKind::Unparsed,
        ] {
            let mut row = entry("banner");
            row.kind = kind;
            // Deliberately populated internal slots must never become observations.
            assert!(entry_matches(&row, &base, matcher.as_ref()));
            assert!(!entry_matches(&row, &base, Some(&absent)));
            for variant in 0..4 {
                let mut spec = base.clone();
                match variant {
                    0 => spec.package = "com.example.app".into(),
                    1 => spec.tag_include = "Tag".into(),
                    2 => spec.tag_exclude = "Absent".into(),
                    _ => spec.min_level = Level::Debug,
                }
                assert!(!entry_matches(&row, &spec, matcher.as_ref()));
                assert!(entry_matches(&entry("banner"), &spec, matcher.as_ref()));
            }
            let mut whitespace_package = base.clone();
            whitespace_package.package = "  ".into();
            assert!(entry_matches(&row, &whitespace_package, matcher.as_ref()));
        }
    }

    #[test]
    fn package_and_regex_are_combined() {
        let spec = FilterSpec {
            package: "com.example.app".to_owned(),
            tag_include: String::new(),
            tag_exclude: String::new(),
            min_level: Level::Debug,
            query: "timeout|failed".to_owned(),
            regex: true,
            case_sensitive: false,
        };
        let matcher = compile_matcher(&spec).unwrap().unwrap();
        assert!(entry_matches(
            &entry("Request FAILED"),
            &spec,
            Some(&matcher)
        ));
        assert!(!entry_matches(
            &entry("Request complete"),
            &spec,
            Some(&matcher)
        ));
    }
    #[test]
    fn large_and_small_records_honor_cancellation() {
        for size in [1, 128 * 1024] {
            let mut logs = LogStore::default();
            let row = LogEntry::marker("x".repeat(size));
            for _ in 0..512 {
                logs.push(row.clone());
            }
            assert!(
                scan(
                    (logs.clone(), FilterSpec::default(), 0),
                    &AtomicBool::new(true)
                )
                .is_err()
            );
            assert_eq!(
                scan((logs, FilterSpec::default(), 7), &AtomicBool::new(false))
                    .unwrap()
                    .matches,
                (7..519).collect::<Vec<_>>()
            );
        }
    }
}
