//! Run id: UTC time + process id, jaise `20261201T173012Z-1a2b`. Sortable aur har run me unique.

use std::time::{SystemTime, UNIX_EPOCH};

/// Unix seconds -> (year, month, day, hour, min, sec) UTC. Howard Hinnant ka civil_from_days.
pub fn civil_utc(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32, (rem % 60) as u32)
}

pub fn format_run_id(unix_secs: u64, pid: u32) -> String {
    let (y, mo, d, h, mi, s) = civil_utc(unix_secs);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z-{pid:x}")
}

/// Is process ke liye abhi ka run id.
pub fn new_run_id() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format_run_id(secs, std::process::id())
}

pub fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_instants() {
        // 2026-12-01 17:30:12 UTC = 1796146212
        assert_eq!(format_run_id(1_796_146_212, 0x1a2b), "20261201T173012Z-1a2b");
        assert_eq!(format_run_id(0, 1), "19700101T000000Z-1");
        // Leap day: 2024-02-29 00:00:00 UTC = 1709164800
        assert_eq!(civil_utc(1_709_164_800), (2024, 2, 29, 0, 0, 0));
    }
}
