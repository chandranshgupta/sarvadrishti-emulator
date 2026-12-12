//! "Home screen sach me ready hai" ka pata lagana, taaki boot overlay Android ke beech ke screens
//! ("Pixel is starting…", Google splash) chhupaye rakhe.
//!
//! `sys.boot_completed=1` serial se aata hai (free), par uske baad bhi kuch der FallbackHome /
//! splash dikhta hai (measured). Isliye boot_completed ke BAAD, har 1.5 s ek halka adb call: launcher
//! top activity hai? Do baar lagataar haan = ready. 45 s ke baad bina haan ke bhi ready maan lo, taaki
//! user kabhi overlay ke peeche na atke. Boot ke dauran adb polling nahi (wo ANR deti thi).

use crate::focus::Adb;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// `dumpsys` ki line launcher ki hai? (FallbackHome / Setup / splash me "Launcher" nahi hota.)
pub fn is_launcher(top_activity_line: &str) -> bool {
    top_activity_line.to_ascii_lowercase().contains("launcher")
}

/// Lagataar kitni haan chahiye (~3 s ka stability) aur kitni der tak ruk sakte hain.
pub const NEEDED_HITS: u32 = 2;
pub const GIVE_UP: Duration = Duration::from_secs(45);
pub const POLL: Duration = Duration::from_millis(1500);

pub fn spawn(rec: sarvadrishti_trace::Recorder, adb_exe: PathBuf, port: u16) {
    let _ = std::thread::Builder::new().name("ready-watch".into()).spawn(move || {
        // Boot_completed ka intezaar (serial se; koi adb nahi). 10 min se zyada nahi.
        let wait_until = Instant::now() + Duration::from_secs(600);
        while !crate::record::android_boot_completed() {
            if Instant::now() > wait_until {
                crate::record::set_launcher_ready();
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        let adb = Adb::new(adb_exe, format!("127.0.0.1:{port}"));
        adb.connect();
        let start = Instant::now();
        let mut hits = 0;
        while start.elapsed() < GIVE_UP {
            // `dumpsys activity` SystemUIAuxiliaryDumpService chalata hai -> SystemUI ANR (measured 2026-12-13).
            // Window manager ka focus dump halka hai aur SystemUI ko nahi chhuta.
            let top = adb.sh("dumpsys window | grep -m1 mCurrentFocus").unwrap_or_default();
            hits = if is_launcher(&top) { hits + 1 } else { 0 };
            if hits >= NEEDED_HITS {
                break;
            }
            std::thread::sleep(POLL);
        }
        rec.event("milestone", "launcher_ready", &[("hits", sarvadrishti_trace::V::U(hits as u64)), ("waited_ms", sarvadrishti_trace::V::U(start.elapsed().as_millis() as u64))]);
        crate::record::set_launcher_ready();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_is_recognised_and_boot_screens_are_not() {
        assert!(is_launcher("  topResumedActivity=ActivityRecord{1 u0 com.google.android.apps.nexuslauncher/.NexusLauncherActivity t5}"));
        assert!(is_launcher("topResumedActivity=ActivityRecord{2 u0 com.android.launcher3/.Launcher t3}"));
        assert!(!is_launcher("topResumedActivity=ActivityRecord{3 u0 com.android.settings/.FallbackHome t1}"));
        assert!(!is_launcher("topResumedActivity=ActivityRecord{4 u0 com.google.android.setupwizard/.SetupWizardActivity t2}"));
        assert!(is_launcher("  mCurrentFocus=Window{5a1 u0 com.google.android.apps.nexuslauncher/com.google.android.apps.nexuslauncher.NexusLauncherActivity}"));
        assert!(!is_launcher("  mCurrentFocus=Window{9f u0 com.android.settings/com.android.settings.FallbackHome}"));
        assert!(!is_launcher(""));
    }
}
