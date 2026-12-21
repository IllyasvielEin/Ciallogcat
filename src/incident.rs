//! Small, explainable log signatures. A match is a navigation hint, not a diagnosis.
use crate::model::{Level, LogEntry};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hint {
    JavaFatal,
    NativeSignal,
    NativeTombstone,
    Anr,
}

impl Hint {
    pub fn label(self) -> &'static str {
        match self {
            Self::JavaFatal => "疑似 Java 崩溃",
            Self::NativeSignal => "疑似 Native 崩溃（signal）",
            Self::NativeTombstone => "疑似 Native 崩溃（tombstone）",
            Self::Anr => "疑似 ANR",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::JavaFatal => "AndroidRuntime，E/F，消息以 FATAL EXCEPTION: 开头",
            Self::NativeSignal => "libc，F，消息以 Fatal signal 开头",
            Self::NativeTombstone => "DEBUG，F，消息以 *** *** *** 开头",
            Self::Anr => "ActivityManager，E/F，消息以 ANR in 开头",
        }
    }
}

/// The navigation threshold applies to the opening line only. Collectors
/// need all rows from these writers to join stack frames and other details.
pub fn rule(tag: &str) -> Option<(Hint, &'static str, Level)> {
    use Hint::*;
    Some(match tag {
        "AndroidRuntime" => (JavaFatal, "FATAL EXCEPTION:", Level::Error),
        "libc" => (NativeSignal, "Fatal signal ", Level::Fatal),
        "DEBUG" => (NativeTombstone, "*** *** ***", Level::Fatal),
        "ActivityManager" => (Anr, "ANR in ", Level::Error),
        _ => return None,
    })
}

pub fn classify(entry: &LogEntry) -> Option<Hint> {
    let (hint, prefix, minimum) = rule(&entry.log_fields()?.tag)?;
    let message = &entry.message[..entry.message.floor_char_boundary(256)];
    (entry.level >= minimum && message.trim_start().starts_with(prefix)).then_some(hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_require_structured_fields_and_preserve_original_evidence() {
        for (tag, level, text, hint) in [
            (
                "AndroidRuntime",
                Level::Error,
                "FATAL EXCEPTION: main\njava.lang.IllegalStateException",
                Hint::JavaFatal,
            ),
            (
                "libc",
                Level::Fatal,
                "Fatal signal 11 (SIGSEGV)",
                Hint::NativeSignal,
            ),
            (
                "DEBUG",
                Level::Fatal,
                "*** *** *** *** ***",
                Hint::NativeTombstone,
            ),
            (
                "ActivityManager",
                Level::Error,
                "ANR in com.example",
                Hint::Anr,
            ),
        ] {
            let entry = LogEntry::new("", 1, 1, tag, level, text);
            assert_eq!(classify(&entry), Some(hint));
            assert_eq!(entry.message.as_ref(), text);
            let mut wrong_tag = entry.clone();
            wrong_tag.tag = "AppDocumentation".into();
            assert_eq!(classify(&wrong_tag), None);
            let mut wrong_level = entry.clone();
            wrong_level.level = Level::Info;
            assert_eq!(classify(&wrong_level), None);
            assert_eq!(classify(&LogEntry::unparsed(text)), None);
        }
    }
}
