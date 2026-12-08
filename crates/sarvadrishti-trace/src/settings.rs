//! User ki settings: runtime (`sarvadrishti`) aur Control Center dono yahi ek file padhte hain.
//!
//! File: `%LOCALAPPDATA%\sarvadrishti\settings.conf` (`SARVADRISHTI_SETTINGS` se badal sakte hain), simple
//! `key=value` lines. File na ho to defaults — lean: end par RAM carve band, runs cap chhota.

use std::path::{Path, PathBuf};

pub const MIN_MEMORY_MB: u64 = 1024;
/// Guest RAM 32-bit MMIO hole (0xC000_0000) ke neeche rehni chahiye.
pub const MAX_MEMORY_MB: u64 = 3072;
pub const GPU_MODES: [&str; 3] = ["host", "swiftshader", "angle"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Runs, icons, logs yahan. Phone ke disks alag (`disks_dir`).
    pub data_dir: PathBuf,
    /// Phone ke disk files (system.raw, userdata.raw, ...). `None` = `<data_dir>\disks`.
    pub disks_dir: Option<PathBuf>,
    pub memory_mb: u64,
    pub vcpus: u32,
    pub gpu: String,
    /// Runs folder ka cap (GB). 0 = kabhi kuch delete nahi.
    pub max_runs_gb: u64,
    /// Har run ke end par RAM se strings/DEX nikaalna (~450 MB per run). Default band.
    pub carve_at_exit: bool,
    /// Har app apni alag window me (shortcut/Open); band ho to ek phone window me.
    pub app_windows: bool,
    pub setup_done: bool,
}

/// `%LOCALAPPDATA%\sarvadrishti` — settings file aur default data folder.
pub fn base_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("sarvadrishti"))
        .unwrap_or_else(|| PathBuf::from("sarvadrishti-data"))
}

pub fn settings_path() -> PathBuf {
    std::env::var_os("SARVADRISHTI_SETTINGS").map(PathBuf::from).unwrap_or_else(|| base_dir().join("settings.conf"))
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            data_dir: base_dir(),
            disks_dir: None,
            memory_mb: 2048,
            vcpus: 1,
            gpu: "host".into(),
            max_runs_gb: 2,
            carve_at_exit: false,
            app_windows: true,
            setup_done: false,
        }
    }
}

impl Settings {
    pub fn runs_dir(&self) -> PathBuf {
        self.data_dir.join("runs")
    }
    pub fn disks(&self) -> PathBuf {
        self.disks_dir.clone().unwrap_or_else(|| self.data_dir.join("disks"))
    }

    /// Saari values range me hon; folder paths absolute aur ek line ke.
    pub fn validate(&self) -> Result<(), String> {
        if !(MIN_MEMORY_MB..=MAX_MEMORY_MB).contains(&self.memory_mb) {
            return Err(format!("phone memory must be {MIN_MEMORY_MB}..={MAX_MEMORY_MB} MB"));
        }
        if !(1..=16).contains(&self.vcpus) {
            return Err("CPUs must be 1..=16".into());
        }
        if !GPU_MODES.contains(&self.gpu.as_str()) {
            return Err(format!("graphics must be one of {}", GPU_MODES.join(", ")));
        }
        if self.max_runs_gb > 1000 {
            return Err("storage cap must be 0..=1000 GB".into());
        }
        for (name, p) in [("data folder", Some(&self.data_dir)), ("disks folder", self.disks_dir.as_ref())] {
            let Some(p) = p else { continue };
            let s = p.to_str().ok_or_else(|| format!("{name}: path is not valid text"))?;
            if !p.is_absolute() || s.chars().any(|c| c.is_control()) {
                return Err(format!("{name} must be a full path such as D:\\sarvadrishti"));
            }
        }
        Ok(())
    }

    /// Anjaan keys aur kharab values ignore (default rehta hai) — purani/haath se likhi file se crash nahi.
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let line = line.trim_start_matches('\u{feff}').trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "data_dir" if !v.is_empty() => s.data_dir = PathBuf::from(v),
                "disks_dir" if !v.is_empty() => s.disks_dir = Some(PathBuf::from(v)),
                "memory_mb" => s.memory_mb = v.parse().ok().filter(|m| (MIN_MEMORY_MB..=MAX_MEMORY_MB).contains(m)).unwrap_or(s.memory_mb),
                "vcpus" => s.vcpus = v.parse().ok().filter(|n| (1..=16).contains(n)).unwrap_or(s.vcpus),
                "gpu" if GPU_MODES.contains(&v) => s.gpu = v.into(),
                "max_runs_gb" => s.max_runs_gb = v.parse().ok().filter(|g| *g <= 1000).unwrap_or(s.max_runs_gb),
                "carve_at_exit" => s.carve_at_exit = v == "true",
                "app_windows" => s.app_windows = v != "false",
                "setup_done" => s.setup_done = v == "true",
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let mut t = String::from("# sarvadrishti settings (Control Center se badlo)\n");
        t.push_str(&format!("data_dir={}\n", self.data_dir.display()));
        if let Some(d) = &self.disks_dir {
            t.push_str(&format!("disks_dir={}\n", d.display()));
        }
        t.push_str(&format!(
            "memory_mb={}\nvcpus={}\ngpu={}\nmax_runs_gb={}\ncarve_at_exit={}\napp_windows={}\nsetup_done={}\n",
            self.memory_mb, self.vcpus, self.gpu, self.max_runs_gb, self.carve_at_exit, self.app_windows, self.setup_done
        ));
        t
    }

    pub fn load() -> Settings {
        Self::load_from(&settings_path())
    }
    pub fn load_from(path: &Path) -> Settings {
        std::fs::read_to_string(path).map(|t| Settings::parse(&t)).unwrap_or_default()
    }
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        }
        std::fs::write(path, self.to_text()).map_err(|e| format!("write {}: {e}", path.display()))
    }
}

/// Ek ready-made profile. `Settings` ke resource fields hi badalta hai.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    pub id: &'static str,
    pub memory_mb: u64,
    pub vcpus: u32,
    pub max_runs_gb: u64,
}

/// Is PC ke liye Low / Balanced / Max. CPUs: host ke 2 threads Windows ke liye chhodte hain.
pub fn presets(host_threads: u32) -> [Preset; 3] {
    let cap = host_threads.saturating_sub(2).max(1);
    [
        Preset { id: "low", memory_mb: 2048, vcpus: 1, max_runs_gb: 2 },
        Preset { id: "balanced", memory_mb: 3072, vcpus: 2.min(cap), max_runs_gb: 5 },
        Preset { id: "max", memory_mb: 3072, vcpus: 4.min(cap), max_runs_gb: 20 },
    ]
}

/// Recommendation: 12 GB+ RAM aur 6+ threads wale PC par balanced, warna low. (`max` kabhi auto
/// nahi: 4 vCPUs par abhi device handling bottleneck hai.)
pub fn recommended(host_ram_gb: u64, host_threads: u32) -> &'static str {
    if host_ram_gb >= 12 && host_threads >= 6 {
        "balanced"
    } else {
        "low"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_ignores_junk() {
        let mut s = Settings { data_dir: PathBuf::from(r"F:\sarvadrishti data"), memory_mb: 3072, vcpus: 2, setup_done: true, ..Default::default() };
        s.disks_dir = Some(PathBuf::from(r"F:\disks"));
        assert_eq!(Settings::parse(&s.to_text()), s);
        let j = Settings::parse("\u{feff}memory_mb=999999\nvcpus=0\ngpu=rm -rf\nwhat=1\nno equals\ncarve_at_exit=yes\n");
        assert_eq!(j, Settings::default(), "bad values fall back to defaults");
    }

    #[test]
    fn defaults_are_lean() {
        let d = Settings::default();
        assert!(!d.carve_at_exit && d.max_runs_gb <= 2 && d.vcpus == 1);
    }

    #[test]
    fn validation_rejects_bad_values_and_relative_paths() {
        assert!(Settings::default().validate().is_ok() || !Settings::default().data_dir.is_absolute());
        let ok = Settings { data_dir: PathBuf::from(r"C:\x"), ..Default::default() };
        assert!(ok.validate().is_ok());
        assert!(Settings { data_dir: PathBuf::from("rel"), ..ok.clone() }.validate().is_err());
        assert!(Settings { memory_mb: 512, ..ok.clone() }.validate().is_err());
        assert!(Settings { gpu: "x".into(), ..ok.clone() }.validate().is_err());
    }

    #[test]
    fn presets_leave_the_host_two_threads_and_recommendation_is_conservative() {
        assert_eq!(presets(12).map(|p| p.vcpus), [1, 2, 4]);
        assert_eq!(presets(4).map(|p| p.vcpus), [1, 2, 2]);
        assert_eq!(presets(2).map(|p| p.vcpus), [1, 1, 1]);
        assert_eq!(recommended(16, 12), "balanced");
        assert_eq!(recommended(8, 12), "low");
        assert_eq!(recommended(32, 4), "low");
    }
}
