//! Validated device history requests, shared by GUI and CLI. These limits are
//! independent of host duration, retained/output bytes and admitted records.
use crate::model::LogBuffer;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum HistoryStart {
    Tail(u32),
    Since(String),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum Scope {
    Follow { start: HistoryStart },
    Dump { start: Option<HistoryStart> },
}

/// Apply the same validation to the CLI, persisted GUI settings and documents.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Scope")]
pub struct CaptureScope(Scope);

impl TryFrom<Scope> for CaptureScope {
    type Error = String;
    fn try_from(scope: Scope) -> Result<Self, String> {
        let scope = Self(scope);
        match scope.start() {
            Some(HistoryStart::Tail(n)) if !(1..=i32::MAX as u32).contains(n) => {
                Err("history count must be between 1 and 2147483647".into())
            }
            Some(HistoryStart::Since(s)) if !device_time(s) => {
                Err("expected MM-DD HH:MM:SS.fraction, YYYY-MM-DD HH:MM:SS.fraction or Unix SECONDS.fraction".into())
            }
            _ => Ok(scope),
        }
    }
}

/// Preserve device time verbatim. The fraction distinguishes Unix seconds
/// from a record count. Use a leap year for yearless Feb 29.
fn device_time(s: &str) -> bool {
    let Some((base, frac)) = s.split_once('.') else {
        return false;
    };
    let digits = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    if s.len() > 29 || frac.len() > 9 || !digits(frac) {
        return false;
    }
    if digits(base) {
        return base.parse::<i64>().is_ok();
    }
    let full = if base.len() == 14 {
        format!("2000-{base}")
    } else {
        base.to_owned()
    };
    full.len() == 19
        && full.as_bytes()[10] == b' '
        && !full.starts_with("0000")
        && !full.ends_with(":60")
        && full.parse::<jiff::civil::DateTime>().is_ok()
}

impl Default for CaptureScope {
    fn default() -> Self {
        Self(Scope::Follow {
            start: HistoryStart::Tail(1),
        })
    }
}

impl CaptureScope {
    pub fn from_inputs(
        dump: bool,
        tail: Option<&str>,
        since: Option<&str>,
    ) -> Result<Self, String> {
        use HistoryStart::*;
        let start = match (tail, since) {
            (Some(_), Some(_)) => {
                return Err("history count and time are mutually exclusive".into());
            }
            (Some(n), _) => {
                let count = n
                    .parse()
                    .ok()
                    .filter(|_| !n.starts_with('+'))
                    .ok_or("invalid history count")?;
                Some(Tail(count))
            }
            (_, Some(t)) => Some(Since(t.to_owned())),
            _ => None,
        };
        if dump {
            Scope::Dump { start }.try_into()
        } else {
            Scope::Follow {
                start: start.unwrap_or(Tail(1)),
            }
            .try_into()
        }
    }

    pub fn is_dump(&self) -> bool {
        matches!(self.0, Scope::Dump { .. })
    }

    pub fn start(&self) -> Option<&HistoryStart> {
        match &self.0 {
            Scope::Follow { start } => Some(start),
            Scope::Dump { start } => start.as_ref(),
        }
    }

    pub fn logcat_args(&self) -> Vec<String> {
        let value = match self.start() {
            Some(HistoryStart::Tail(n)) => n.to_string(),
            Some(HistoryStart::Since(s)) => s.clone(),
            None => return vec!["-d".into()],
        };
        vec![if self.is_dump() { "-t" } else { "-T" }.into(), value]
    }
}

/// Comma-separated, exact buffer names. Empty tokens and duplicates are likely
/// caller mistakes; `all` must stand alone. Defaults use LogBuffer::defaults().
pub fn parse_buffers(value: &str) -> Result<Vec<LogBuffer>, String> {
    let mut buffers = Vec::new();
    for name in value.split(',') {
        let buffer = LogBuffer::CHOICES
            .into_iter()
            .find(|b| b.name() == name)
            .ok_or_else(|| "buffers must be main,system,crash,events,radio or all".to_string())?;
        if buffers.contains(&buffer) {
            return Err("duplicate buffer".to_string());
        }
        buffers.push(buffer);
    }
    if buffers.len() > 1 && buffers.contains(&LogBuffer::All) {
        return Err("buffer all must be used alone".to_string());
    }
    LogBuffer::normalize(&mut buffers);
    Ok(buffers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_validation_rejects_ambiguous_counts_impossible_dates_and_injection() {
        for value in [
            "0.0",
            "1792742400.123456789",
            "02-29 23:59:59.9",
            "2000-02-29 00:00:00.000",
        ] {
            assert_eq!(
                CaptureScope::from_inputs(false, None, Some(value))
                    .unwrap()
                    .logcat_args()[1],
                value
            );
        }
        for value in [
            "1792742400",
            ".1",
            "1.",
            "-1.0",
            "+1.0",
            "1e9.0",
            "1.0000000000",
            "9223372036854775808.0",
            "2025-02-29 00:00:00.0",
            "1900-02-29 00:00:00.0",
            "04-31 00:00:00.0",
            "13-01 00:00:00.0",
            "01-01 24:00:00.0",
            "01-01 00:60:00.0",
            "01-01 00:00:60.0",
            "1.0;id",
            "$(id)",
            "1.0\n",
            "1.0 -c",
            "--clear",
            "１.0",
            " 1.0",
        ] {
            assert!(
                CaptureScope::from_inputs(false, None, Some(value)).is_err(),
                "{value:?}"
            );
        }
    }

    #[test]
    fn deserialization_cannot_bypass_validated_values() {
        for value in ["0", "2147483648", "4294967296", "-1", "1.0", "\"1\""] {
            let data = format!(r#"{{"mode":"follow","start":{{"kind":"tail","value":{value}}}}}"#);
            assert!(serde_json::from_str::<CaptureScope>(&data).is_err());
        }
        assert!(
            serde_json::from_str::<CaptureScope>(
                r#"{"mode":"follow","start":{"kind":"since","value":"1;id"}}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<CaptureScope>(
                r#"{"mode":"dump","start":{"kind":"since","value":"1000"}}"#
            )
            .is_err()
        );
        for value in ["+1", "-1", "1 ", "", "０", "0", "2147483648"] {
            assert!(
                CaptureScope::from_inputs(false, Some(value), None).is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn mutually_exclusive_history_and_strict_buffers() {
        assert!(CaptureScope::from_inputs(false, Some("1"), Some("1.0")).is_err());
        assert_eq!(
            parse_buffers("crash,main").unwrap(),
            [LogBuffer::Main, LogBuffer::Crash]
        );
        for value in [
            "",
            "main,",
            "main,main",
            "all,main",
            "main;id",
            " main",
            "-c",
        ] {
            assert!(parse_buffers(value).is_err(), "{value}");
        }
    }
}
