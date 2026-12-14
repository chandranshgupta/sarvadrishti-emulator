//! Settings, phone aur apps ke actions. Phone/app ka asli logic runtime (`sarvadrishti.exe`) me hai —
//! Control Center bas wahi commands chalata hai (double-click aur shortcuts bhi unhi se).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Command;
use sarvadrishti_trace::settings::{settings_path, Settings};

/// `sarvadrishti.exe` dhoondo: `SARVADRISHTI_BIN`, phir hamare exe ke bagal me, phir repo ke `target/release`.
fn sarvadrishti_exe() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("SARVADRISHTI_BIN") {
        return Ok(PathBuf::from(p));
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    for dir in me.ancestors().skip(1).take(5) {
        for cand in [dir.join("sarvadrishti.exe"), dir.join("target").join("release").join("sarvadrishti.exe")] {
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    Err("sarvadrishti.exe not found. Build it with `cargo build --release` in the project folder.".into())
}

/// Ek `sarvadrishti` command chalao; stdout lautao, fail par stderr ka message.
fn sarvadrishti(args: &[&str]) -> Result<String, String> {
    let mut c = Command::new(sarvadrishti_exe()?);
    c.args(args).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = c.output().map_err(|e| format!("run sarvadrishti: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.trim().trim_start_matches("error: ").to_string())
    }
}

/// UI thread na ruke: command alag thread par.
async fn background(args: Vec<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || sarvadrishti(&args.iter().map(String::as_str).collect::<Vec<_>>()))
        .await
        .map_err(|e| e.to_string())?
}

fn valid_package(s: &str) -> bool {
    s.len() <= 200
        && s.contains('.')
        && !s.starts_with('.')
        && !s.contains("..")
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
}

#[derive(Serialize, Deserialize)]
pub struct SettingsDto {
    data_dir: String,
    disks_dir: String,
    memory_mb: u64,
    vcpus: u32,
    gpu: String,
    max_runs_gb: u64,
    carve_at_exit: bool,
    app_windows: bool,
    setup_done: bool,
    /// `everyday` ya `analysis`; purane UI/file me na ho to default.
    #[serde(default = "default_mode")]
    mode: String,
    #[serde(default = "default_analysis_net")]
    analysis_net: String,
    #[serde(default = "default_resources")]
    resources: String,
    #[serde(default)]
    limit_vcpus: u32,
    #[serde(default)]
    limit_memory_mb: u64,
    #[serde(default = "default_diet")]
    memory_diet: String,
}

fn default_diet() -> String {
    "auto".into()
}

fn default_resources() -> String {
    "auto".into()
}

fn default_mode() -> String {
    "everyday".into()
}

fn default_analysis_net() -> String {
    "offline".into()
}

impl From<Settings> for SettingsDto {
    fn from(s: Settings) -> Self {
        SettingsDto {
            data_dir: s.data_dir.display().to_string(),
            disks_dir: s.disks_dir.map(|d| d.display().to_string()).unwrap_or_default(),
            memory_mb: s.memory_mb,
            vcpus: s.vcpus,
            gpu: s.gpu,
            max_runs_gb: s.max_runs_gb,
            carve_at_exit: s.carve_at_exit,
            app_windows: s.app_windows,
            setup_done: s.setup_done,
            mode: s.mode,
            analysis_net: s.analysis_net,
            resources: s.resources,
            limit_vcpus: s.limit_vcpus,
            limit_memory_mb: s.limit_memory_mb,
            memory_diet: s.memory_diet,
        }
    }
}

impl SettingsDto {
    fn into_settings(self) -> Settings {
        let disks = self.disks_dir.trim();
        Settings {
            data_dir: PathBuf::from(self.data_dir.trim()),
            disks_dir: (!disks.is_empty()).then(|| PathBuf::from(disks)),
            memory_mb: self.memory_mb,
            vcpus: self.vcpus,
            gpu: self.gpu,
            max_runs_gb: self.max_runs_gb,
            carve_at_exit: self.carve_at_exit,
            app_windows: self.app_windows,
            setup_done: self.setup_done,
            mode: self.mode,
            analysis_net: self.analysis_net,
            resources: self.resources,
            limit_vcpus: self.limit_vcpus,
            limit_memory_mb: self.limit_memory_mb,
            memory_diet: self.memory_diet,
        }
    }
}

#[tauri::command]
pub fn get_settings() -> SettingsDto {
    Settings::load().into()
}

#[tauri::command]
pub async fn save_settings(settings: SettingsDto) -> Result<(), String> {
    let s = settings.into_settings();
    s.validate()?;
    // Mode/network chalte phone me nahi badalte: analysis ki guarantee beech me dheeli na ho.
    let current = Settings::load();
    if (current.mode != s.mode || current.analysis_net != s.analysis_net) && s.setup_done {
        // Probe fail = pata nahi: tab badlav rok do, "band hai" mat maano.
        let status = phone_status().await.map_err(|e| format!("cannot check that the phone is stopped: {e}"))?;
        let running = status.get("running").and_then(|r| r.as_bool()).unwrap_or(true);
        if running {
            return Err("Stop the phone before changing the mode or its network.".into());
        }
    }
    // Data folder abhi banao taaki galat drive/permission turant pata chale.
    std::fs::create_dir_all(s.runs_dir()).map_err(|e| format!("cannot use {}: {e}", s.data_dir.display()))?;
    s.save_to(&settings_path())
}

#[tauri::command]
pub async fn host_info() -> Result<serde_json::Value, String> {
    let out = background(vec!["host-info".into()]).await?;
    serde_json::from_str(&out).map_err(|e| format!("host-info: {e}"))
}

#[tauri::command]
pub async fn phone_status() -> Result<serde_json::Value, String> {
    let out = background(vec!["status".into()]).await?;
    serde_json::from_str(&out).map_err(|e| format!("status: {e}"))
}

#[tauri::command]
pub async fn phone_start() -> Result<String, String> {
    background(vec!["start".into()]).await
}

#[tauri::command]
pub async fn phone_stop() -> Result<String, String> {
    background(vec!["stop".into()]).await
}

#[tauri::command]
pub async fn list_apps() -> Result<serde_json::Value, String> {
    let out = background(vec!["apps".into()]).await?;
    serde_json::from_str(&out).map_err(|e| format!("app list: {e}"))
}

#[tauri::command]
pub async fn app_action(action: String, package: String) -> Result<String, String> {
    if !["launch", "shortcut", "uninstall"].contains(&action.as_str()) {
        return Err(format!("unknown action {action}"));
    }
    if !valid_package(&package) {
        return Err(format!("not a valid package name: {package}"));
    }
    background(vec![action, package]).await
}

#[tauri::command]
pub async fn open_apk(path: String) -> Result<String, String> {
    if !path.to_ascii_lowercase().ends_with(".apk") || !std::path::Path::new(&path).is_file() {
        return Err(format!("not an APK file: {path}"));
    }
    background(vec!["open".into(), path]).await
}

#[tauri::command]
pub async fn components() -> Result<serde_json::Value, String> {
    let out = background(vec!["setup".into()]).await?;
    serde_json::from_str(&out).map_err(|e| format!("setup: {e}"))
}

/// Install button = user ki haan (size aur licence button ke paas dikhte hain).
#[tauri::command]
pub async fn install_component(id: String) -> Result<String, String> {
    if !["platform-tools", "emulator", "android-image", "phone", "scrcpy", "arm"].contains(&id.as_str()) {
        return Err(format!("unknown component {id}"));
    }
    background(vec!["setup".into(), "install".into(), id, "--yes".into()]).await
}

#[tauri::command]
pub async fn associate_apk(remove: bool) -> Result<String, String> {
    let mut args = vec!["associate".to_string()];
    if remove {
        args.push("--remove".into());
    }
    background(args).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_dto_round_trips_and_empty_disks_means_default() {
        let s = Settings { data_dir: PathBuf::from(r"F:\d"), ..Default::default() };
        let back = SettingsDto::from(s.clone()).into_settings();
        assert_eq!(back, s);
        assert!(back.disks_dir.is_none());
        assert!(valid_package("com.a.b") && !valid_package("a; rm") && !valid_package("x"));
    }
}
