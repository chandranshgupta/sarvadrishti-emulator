//! sarvadrishti Control Center backend (Tauri). Rule: runtime hamesha record karta hai; yeh app sirf
//! dikhata hai aur (jab user chune) commands bhejta hai. Runtime ke saath baat `sarvadrishti-trace` ke
//! AF_UNIX live channel se hoti hai (`<run>/live.sock`) — koi network port nahi.
//!
//! Frontend (`ui/`) sirf in commands/events se baat karta hai:
//! - `list_runs`      -> runs root ke saare run folders (live ya purane)
//! - `watch_run`      -> live channel se jud kar `sarvadrishti-lines` events (batches) emit karo
//! - `send_command`   -> ek validated command (ping | dump | focus ... ) bhejo
//! - `read_run_file`  -> run folder ki ek file ka (chhota) hissa, sirf safe naam
//!
//! Security: frontend se aaya `run` sirf run id hai; path khud banate hain aur runs root ke
//! andar hi rehne dete hain. File names sirf `[A-Za-z0-9._-]`, koi `..` ya separator nahi.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;

use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use sarvadrishti_trace::channel::Client;

/// Runs root: `SARVADRISHTI_RUNS_DIR` ya user settings ka data folder (runtime jaisa).
fn runs_root() -> PathBuf {
    if let Some(d) = std::env::var_os("SARVADRISHTI_RUNS_DIR") {
        return PathBuf::from(d);
    }
    sarvadrishti_trace::settings::Settings::load().runs_dir()
}

/// Run id check: sirf wahi characters jo `sarvadrishti-trace` ke run id me aate hain.
fn valid_run_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// File naam check (path traversal band).
fn valid_file_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('.')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

fn run_dir(id: &str) -> Result<PathBuf, String> {
    if !valid_run_id(id) {
        return Err(format!("invalid run id: {id}"));
    }
    Ok(runs_root().join(id))
}

use sarvadrishti_trace::live::is_live_run as is_live;

#[derive(Serialize)]
struct FileInfo {
    name: String,
    bytes: u64,
}

#[derive(Serialize)]
struct RunInfo {
    id: String,
    dir: String,
    live: bool,
    /// `run.json` se (agar padh paye).
    pid: Option<u64>,
    started_unix_ms: Option<u64>,
    args: Vec<String>,
    files: Vec<FileInfo>,
}

/// `run.json` ka chhota parser: hum sirf apna likha hua format padhte hain (flat object).
fn read_run_json(dir: &Path) -> (Option<u64>, Option<u64>, Vec<String>) {
    let Ok(text) = std::fs::read_to_string(dir.join("run.json")) else { return (None, None, Vec::new()) };
    let num = |key: &str| -> Option<u64> {
        let i = text.find(&format!("\"{key}\":"))? + key.len() + 3;
        text[i..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()
    };
    let mut args = Vec::new();
    if let Some(i) = text.find("\"args\":[") {
        let body = &text[i + 8..];
        let mut cur = String::new();
        let (mut in_str, mut esc) = (false, false);
        for c in body.chars() {
            if in_str {
                if esc {
                    cur.push(match c {
                        'n' => '\n',
                        't' => '\t',
                        o => o,
                    });
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    in_str = false;
                    args.push(std::mem::take(&mut cur));
                } else {
                    cur.push(c);
                }
            } else if c == '"' {
                in_str = true;
            } else if c == ']' {
                break;
            }
        }
    }
    (num("pid"), num("started_unix_ms"), args)
}

#[tauri::command]
fn list_runs() -> Vec<RunInfo> {
    let root = runs_root();
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&root) else { return out };
    for e in rd.flatten() {
        let dir = e.path();
        let Some(id) = dir.file_name().and_then(|n| n.to_str()).map(String::from) else { continue };
        if !dir.is_dir() || !valid_run_id(&id) {
            continue;
        }
        let (pid, started, args) = read_run_json(&dir);
        let mut files: Vec<FileInfo> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|f| {
                let name = f.file_name().to_str()?.to_string();
                // symlink_metadata: live.sock jaisi reparse points bhi dikhein, crash na ho.
                let md = std::fs::symlink_metadata(f.path()).ok()?;
                Some(FileInfo { name, bytes: if md.is_dir() { 0 } else { md.len() } })
            })
            .collect();
        files.sort_by(|a, b| a.name.cmp(&b.name));
        out.push(RunInfo { live: is_live(&dir), id, dir: dir.display().to_string(), pid, started_unix_ms: started, args, files });
    }
    // Naya run pehle (run id sortable hai).
    out.sort_by(|a, b| b.id.cmp(&a.id));
    out
}

/// Har run ka chalta reader (stop flag). Dobara chunne par naya connection (poora replay) banta hai
/// aur purana band hota hai.
#[derive(Default)]
struct Watches(Mutex<HashMap<String, Arc<AtomicBool>>>);

/// Har stream ka unique token: frontend purane stream ke bache hue batches ignore karta hai.
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

#[derive(Serialize, Clone)]
struct Lines {
    run: String,
    token: u64,
    lines: Vec<String>,
}

#[derive(Serialize, Clone)]
struct Closed {
    run: String,
    token: u64,
}

#[tauri::command]
fn watch_run(app: AppHandle, state: State<'_, Watches>, run: String) -> Result<u64, String> {
    let dir = run_dir(&run)?;
    if !is_live(&dir) {
        return Err("this run is not live (no live.sock)".into());
    }
    let mut client = Client::connect(&dir.join("live.sock")).map_err(|e| format!("connect: {e}"))?;
    let token = NEXT_TOKEN.fetch_add(1, Ordering::SeqCst);
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut w = state.0.lock().map_err(|_| "state poisoned")?;
        if let Some(old) = w.insert(run.clone(), stop.clone()) {
            old.store(true, Ordering::SeqCst); // purana reader agli line par nikal jayega
        }
    }
    let pending: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new(AtomicBool::new(false));
    // Flusher: lines ko batches me bhejo (har 150 ms) — UI par ek-ek event ka toofan nahi.
    {
        let (app, run, pending, done) = (app.clone(), run.clone(), pending.clone(), done.clone());
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(150));
            let batch: Vec<String> = match pending.lock() {
                Ok(mut p) => std::mem::take(&mut *p),
                Err(_) => return,
            };
            if !batch.is_empty() {
                let _ = app.emit("sarvadrishti-lines", Lines { run: run.clone(), token, lines: batch });
            }
            if done.load(Ordering::SeqCst) {
                let rest: Vec<String> = pending.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
                if !rest.is_empty() {
                    let _ = app.emit("sarvadrishti-lines", Lines { run: run.clone(), token, lines: rest });
                }
                let _ = app.emit("sarvadrishti-closed", Closed { run: run.clone(), token });
                return;
            }
        });
    }
    let app2 = app.clone();
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            match client.read_line() {
                Ok(Some(line)) => {
                    if let Ok(mut p) = pending.lock() {
                        p.push(line);
                    }
                }
                _ => break,
            }
        }
        done.store(true, Ordering::SeqCst);
        // Sirf apni entry hatao (naya reader tab tak apni flag daal chuka ho sakta hai).
        if let Ok(mut w) = app2.state::<Watches>().0.lock() {
            if w.get(&run).is_some_and(|f| Arc::ptr_eq(f, &stop)) {
                w.remove(&run);
            }
        }
    });
    Ok(token)
}

/// Ek command bhejo. Naya connection har baar: nateeja (command/span events) watch stream me aata hai.
#[tauri::command]
fn send_command(run: String, line: String) -> Result<(), String> {
    let dir = run_dir(&run)?;
    // Server bhi validate karta hai; yahan bhi: koi newline/control char nahi, 256 bytes tak.
    if line.len() > 256 || line.chars().any(|c| c.is_control()) {
        return Err("invalid command line".into());
    }
    let c = Client::connect(&dir.join("live.sock")).map_err(|e| format!("connect: {e}"))?;
    c.send_line(&line).map_err(|e| e.to_string())?;
    // Server ko line process karne ka mauka do, phir connection band.
    std::thread::sleep(Duration::from_millis(300));
    Ok(())
}

/// Run folder ki ek file ke pehle `max_bytes` (UTF-8 lossy). Sirf safe naam, sirf run folder ke andar.
#[tauri::command]
fn read_run_file(run: String, name: String, max_bytes: Option<usize>) -> Result<String, String> {
    use std::io::Read;
    if !valid_file_name(&name) {
        return Err(format!("invalid file name: {name}"));
    }
    let path = run_dir(&run)?.join(&name);
    let md = std::fs::symlink_metadata(&path).map_err(|e| format!("{name}: {e}"))?;
    if !md.is_file() {
        return Err(format!("{name} is not a regular file"));
    }
    let cap = max_bytes.unwrap_or(1 << 20).min(8 << 20);
    let mut buf = Vec::new();
    std::fs::File::open(&path).and_then(|f| f.take(cap as u64).read_to_end(&mut buf)).map_err(|e| format!("{name}: {e}"))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Ek purana run hatao (sirf khatam hua run, sirf runs folder ke andar).
#[tauri::command]
fn delete_run(run: String) -> Result<(), String> {
    let dir = run_dir(&run)?;
    if is_live(&dir) {
        return Err("this phone is still running".into());
    }
    if !dir.join("run.json").is_file() {
        return Err("not a run folder".into());
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("delete {run}: {e}"))
}

#[tauri::command]
fn runs_dir() -> String {
    runs_root().display().to_string()
}

fn main() {
    tauri::Builder::default()
        .manage(Watches::default())
        .invoke_handler(tauri::generate_handler![
            list_runs,
            watch_run,
            send_command,
            read_run_file,
            runs_dir,
            delete_run,
            actions::get_settings,
            actions::save_settings,
            actions::host_info,
            actions::phone_status,
            actions::phone_start,
            actions::phone_stop,
            actions::list_apps,
            actions::app_action,
            actions::open_apk,
            actions::associate_apk,
            actions::components,
            actions::install_component
        ])
        .run(tauri::generate_context!())
        .expect("error while running sarvadrishti Control Center");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_ids_and_file_names_cannot_escape_the_runs_folder() {
        assert!(valid_run_id("20261202T183027Z-506c"));
        for bad in ["", "..", "a/b", "a\\b", "x y", "a:b"] {
            assert!(!valid_run_id(bad), "{bad}");
        }
        assert!(valid_file_name("strings-1.txt"));
        for bad in ["", "..", ".hidden", "a/b", "a\\b", "a b", "..\\x"] {
            assert!(!valid_file_name(bad), "{bad}");
        }
    }

    #[test]
    fn run_json_is_read_back() {
        let dir = std::env::temp_dir().join(format!("cc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("run.json"),
            "{\"run\":\"R\",\"pid\":4242,\"version\":\"0.1.0\",\"started_unix_ms\":1796151295134,\"args\":[\"boot\",\"--focus\",\"a \\\"b\\\"\"]}\n",
        )
        .unwrap();
        let (pid, started, args) = read_run_json(&dir);
        assert_eq!((pid, started), (Some(4242), Some(1796151295134)));
        assert_eq!(args, ["boot", "--focus", "a \"b\""]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
