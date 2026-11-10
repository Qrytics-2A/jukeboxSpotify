//! A small log file, so "it doesn't work on my machine" can be answered from facts. It records the song
//! title and artist when they change, and nothing else about what you listen to. Trimmed to stay small.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

const MAX_BYTES: u64 = 256 * 1024;
static FILE: OnceLock<PathBuf> = OnceLock::new();

pub fn init(dir: PathBuf) {
    let _ = fs::create_dir_all(&dir);
    let _ = FILE.set(dir.join("jukebox.log"));
}

pub fn path() -> Option<PathBuf> {
    FILE.get().cloned()
}

fn now() -> String {
    // ISO-8601 UTC without a date crate: seconds since the epoch, converted by hand.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // civil-from-days (Howard Hinnant)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

pub fn write(text: &str) {
    let Some(f) = FILE.get() else { return };
    if fs::metadata(f).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = fs::rename(f, f.with_extension("log.old"));
    }
    if let Ok(mut h) = OpenOptions::new().create(true).append(true).open(f) {
        let _ = writeln!(h, "{} {}", now(), text);
    }
}

/// `log!("spotify", "{}", x)` — logging must never break the app, so every failure is swallowed.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(&format!($($arg)*)) };
}
