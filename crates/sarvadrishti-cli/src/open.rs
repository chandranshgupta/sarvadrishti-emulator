//! `sarvadrishti-open.exe`: double-click aur desktop shortcuts ke liye (koi console window nahi).
//! `sarvadrishti-open <file.apk>` ya `sarvadrishti-open launch <package>` -> saath wala `sarvadrishti.exe` chalata hai;
//! fail ho to error ek message box me.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::Command;

#[cfg(windows)]
fn message(text: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(h: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (t, c) = (wide(text), wide("sarvadrishti"));
    // SAFETY: dono strings NUL-terminated aur call tak zinda.
    unsafe { MessageBoxW(0, t.as_ptr(), c.as_ptr(), 0x10) };
}
#[cfg(not(windows))]
fn message(text: &str) {
    eprintln!("{text}");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let forward: Vec<String> = match args.as_slice() {
        [file] if file.to_ascii_lowercase().ends_with(".apk") => vec!["open".into(), file.clone()],
        [verb, pkg] if verb == "launch" => vec![verb.clone(), pkg.clone()],
        _ => return message("Open an .apk file with this program, or use an sarvadrishti app shortcut."),
    };
    let Ok(sarvadrishti) = std::env::current_exe().map(|e| e.with_file_name("sarvadrishti.exe")) else { return message("cannot find sarvadrishti.exe") };
    let mut c = Command::new(sarvadrishti);
    c.args(&forward);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    match c.output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => message(String::from_utf8_lossy(&o.stderr).trim()),
        Err(e) => message(&format!("could not run sarvadrishti.exe: {e}")),
    }
}
