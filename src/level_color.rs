//! Desktop presentation for headless log levels.

use ciallogcat::model::Level;
use eframe::egui::Color32;

pub fn color(level: Level, dark: bool) -> Color32 {
    let (night, day) = match level {
        Level::Verbose => ([142, 151, 166], [91, 100, 114]),
        Level::Debug => ([112, 161, 255], [45, 103, 196]),
        Level::Info => ([101, 203, 152], [28, 130, 79]),
        Level::Warn => ([239, 190, 82], [166, 102, 0]),
        Level::Error | Level::Fatal => ([255, 111, 118], [194, 48, 55]),
    };
    let [r, g, b] = if dark { night } else { day };
    Color32::from_rgb(r, g, b)
}
