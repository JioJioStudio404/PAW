//! Small shared helpers for the unlock-test module.

use chrono::Local;

/// Local wall-clock timestamp stamped on each checked item (`YYYY-MM-DD HH:MM:SS`).
pub fn get_local_date_string() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}
