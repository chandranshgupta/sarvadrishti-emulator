//! Har app apni alag Windows window me: scrcpy (Apache-2.0, pinned v5.0.1) Android par ek naya
//! virtual display banata hai, app wahan kholta hai aur use window me dikhata hai. Phone ek hi
//! rehta hai (logins/files shared). Binary repo me nahi — `local-assets/scrcpy/` (get-scrcpy.sh).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Window ka size/density: 540x960 phone CPU par encode halka rehta hai.
const DISPLAY: &str = "540x960/240";

/// `SARVADRISHTI_SCRCPY`, ya exe se upar ke folders me `scrcpy/` ya `local-assets/scrcpy/<release>/`.
pub fn find_scrcpy() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("SARVADRISHTI_SCRCPY") {
        return Some(PathBuf::from(p)).filter(|p| p.is_file());
    }
    let me = std::env::current_exe().ok()?;
    // Drive root par aksar koi bhi user likh sakta hai: wahan se scrcpy mat chalao.
    me.ancestors().skip(1).take(4).filter(|d| d.parent().is_some()).find_map(find_under)
}

fn find_under(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("scrcpy").join("scrcpy.exe");
    if direct.is_file() {
        return Some(direct);
    }
    let mut releases: Vec<PathBuf> = std::fs::read_dir(dir.join("local-assets").join("scrcpy"))
        .ok()?
        .flatten()
        .map(|e| e.path().join("scrcpy.exe"))
        .filter(|p| p.is_file())
        .collect();
    releases.sort();
    releases.pop()
}

/// Window title: app ka naam (isi se dobara kholne par wahi window saamne aati hai).
pub fn window_title(label: &str) -> String {
    format!("{label} — Sarvadrishti")
}

#[cfg(windows)]
pub fn raise_window(title: &str) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, name: *const u16) -> *mut std::ffi::c_void;
        fn ShowWindow(h: *mut std::ffi::c_void, cmd: i32) -> i32;
        fn SetForegroundWindow(h: *mut std::ffi::c_void) -> i32;
    }
    let w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: NUL-terminated title; handle sirf is call me.
    unsafe {
        let h = FindWindowW(std::ptr::null(), w.as_ptr());
        if h.is_null() {
            return false;
        }
        ShowWindow(h, 9); // SW_RESTORE
        SetForegroundWindow(h);
        true
    }
}
#[cfg(not(windows))]
pub fn raise_window(_title: &str) -> bool {
    false
}

pub struct AppWindow<'a> {
    pub scrcpy: &'a Path,
    pub adb: &'a Path,
    pub serial: &'a str,
    pub package: &'a str,
    pub label: &'a str,
    /// `scrcpy.png` + `disconnected.png` wala folder (window/taskbar icon = app ka icon).
    pub icon_dir: Option<PathBuf>,
    pub log: &'a Path,
}

pub fn scrcpy_args(serial: &str, package: &str, title: &str) -> Vec<String> {
    vec![
        "--serial".into(),
        serial.into(),
        format!("--new-display={DISPLAY}"),
        format!("--start-app={package}"),
        format!("--window-title={title}"),
        "--no-audio".into(), // sarvadrishti me audio device nahi hai
    ]
}

/// Window kholo. Pehle se khuli ho to saamne lao. scrcpy turant mar jaye to uska error lautao.
pub fn open(w: &AppWindow) -> Result<(), String> {
    let title = window_title(w.label);
    if raise_window(&title) {
        return Ok(());
    }
    let log = std::fs::File::create(w.log).map_err(|e| format!("{}: {e}", w.log.display()))?;
    let mut c = Command::new(w.scrcpy);
    c.args(scrcpy_args(w.serial, w.package, &title))
        .env("ADB", w.adb) // SDK wala adb: do versions ek doosre ka server na maarein
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    if let Some(d) = &w.icon_dir {
        c.env("SCRCPY_ICON_DIR", d);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000 | 0x0000_0200); // no console, apna process group
    }
    let mut child = c.spawn().map_err(|e| format!("start app window: {e}"))?;
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        if let Ok(Some(status)) = child.try_wait() {
            let text = std::fs::read_to_string(w.log).unwrap_or_default();
            let why = text.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("see the log");
            return Err(format!("app window closed at once ({status}): {why}"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_app_gets_its_own_new_display_and_title() {
        let a = scrcpy_args("127.0.0.1:5556", "com.a.b", &window_title("Clock")).join(" ");
        assert!(a.contains("--new-display=540x960/240") && a.contains("--start-app=com.a.b"));
        assert!(a.contains("--window-title=Clock — Sarvadrishti") && a.contains("--serial 127.0.0.1:5556"));
    }

    #[test]
    fn finds_the_downloaded_release_folder() {
        let root = std::env::temp_dir().join(format!("sarvadrishti-scrcpy-{}", std::process::id()));
        let rel = root.join("local-assets").join("scrcpy").join("scrcpy-win64-v5.0.1");
        std::fs::create_dir_all(&rel).unwrap();
        assert!(find_under(&root).is_none());
        std::fs::write(rel.join("scrcpy.exe"), b"x").unwrap();
        assert_eq!(find_under(&root), Some(rel.join("scrcpy.exe")));
        let _ = std::fs::remove_dir_all(&root);
    }
}
