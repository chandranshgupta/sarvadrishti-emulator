//! Kaunsa run sach me chal raha hai: `live.sock` ho AUR run.json ka process zinda ho.
//! Sirf socket file dekhna kaafi nahi — crash/force-kill ke baad woh padi rehti hai.

use std::path::Path;

/// `run.json` se `"pid":N` (hamara hi likha hua simple JSON).
pub fn run_json_pid(json: &str) -> Option<u32> {
    let rest = &json[json.find("\"pid\":")? + 6..];
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    rest[..end].parse().ok()
}

#[cfg(windows)]
pub fn process_alive(pid: u32) -> bool {
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn WaitForSingleObject(h: isize, ms: u32) -> u32;
        fn CloseHandle(h: isize) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_TIMEOUT: u32 = 0x102;
    // SAFETY: handle sirf is call me khula aur band hota hai.
    unsafe {
        let h = OpenProcess(SYNCHRONIZE, 0, pid);
        if h == 0 {
            return false;
        }
        let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        CloseHandle(h);
        alive
    }
}

#[cfg(not(windows))]
pub fn process_alive(_pid: u32) -> bool {
    true
}

pub fn is_live_run(dir: &Path) -> bool {
    // Windows AF_UNIX socket ek reparse point hai: `exists()` use follow karke false deta hai,
    // isliye symlink_metadata (follow nahi karta).
    if std::fs::symlink_metadata(dir.join("live.sock")).is_err() {
        return false;
    }
    let pid = std::fs::read_to_string(dir.join("run.json")).ok().as_deref().and_then(run_json_pid);
    pid.map_or(true, process_alive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leftover_socket_from_a_dead_process_is_not_live() {
        assert_eq!(run_json_pid(r#"{"run":"x","pid":1234,"version":"0.1.0"}"#), Some(1234));
        assert_eq!(run_json_pid("{}"), None);
        let dir = std::env::temp_dir().join(format!("xl{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_live_run(&dir), "no socket");
        std::fs::write(dir.join("live.sock"), "").unwrap();
        std::fs::write(dir.join("run.json"), format!("{{\"pid\":{},\"x\":1}}", std::process::id())).unwrap();
        assert!(is_live_run(&dir), "this process is alive");
        if cfg!(windows) {
            std::fs::write(dir.join("run.json"), "{\"pid\":2147483632,\"x\":1}").unwrap();
            assert!(!is_live_run(&dir), "dead pid");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
