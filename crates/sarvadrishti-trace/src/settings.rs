//! User ki settings: runtime (`sarvadrishti`) aur Control Center dono yahi ek file padhte hain.
//!
//! File: `%LOCALAPPDATA%\sarvadrishti\settings.conf` (`SARVADRISHTI_SETTINGS` se badal sakte hain), simple
//! `key=value` lines. File na ho to defaults — lean: end par RAM carve band, runs cap chhota.

use std::path::{Path, PathBuf};

pub const MIN_MEMORY_MB: u64 = 1024;
/// Guest RAM 32-bit MMIO hole (0xC000_0000) ke neeche rehni chahiye.
pub const MAX_MEMORY_MB: u64 = 3072;
pub const GPU_MODES: [&str; 3] = ["host", "swiftshader", "angle"];
/// Phone ke do mode: `everyday` (rozana use) aur `analysis` (hostile app; offline, software
/// graphics, throwaway disk, decoy persona).
pub const MODES: [&str; 2] = ["everyday", "analysis"];
/// Analysis mode ka network: `offline` (sinkhole, default) ya `controlled` (filtered internet + log).
pub const ANALYSIS_NETS: [&str; 2] = ["offline", "controlled"];
/// `auto`: har start par is PC ke spec dekh kar CPUs/memory/graphics chuno; `manual`: settings ki values.
pub const RESOURCE_MODES: [&str; 2] = ["auto", "manual"];
/// Memory diet: emulator apna working set Windows ko wapas de (`auto` = jab PC par memory kam ho).
pub const DIET_MODES: [&str; 3] = ["auto", "always", "off"];
/// Auto kabhi isse chhota phone nahi banata. Ye "minimum": wo sabse chhota phone jo verified chala
/// (1 CPU, 2 GB; ek laptop par naapa gaya).
pub const AUTO_MIN_MEMORY_MB: u64 = 2048;
pub const MIN_PHONE_VCPUS: u32 = 1;
/// "Ideal" = Auto ka upar ka ceiling: 4 vCPUs (benchmark me naapa gaya sabse bada config) aur 3 GB
/// (abhi ka RAM limit). Isse zyada Auto kabhi nahi leta.
pub const IDEAL_PHONE_VCPUS: u32 = 4;
pub const IDEAL_PHONE_MB: u64 = MAX_MEMORY_MB;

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
    /// `everyday` ya `analysis`. Analysis me graphics/network/disk settings se upar ye mode jeetta hai.
    pub mode: String,
    /// Sirf analysis mode me: `offline` ya `controlled`.
    pub analysis_net: String,
    /// `auto` ya `manual` (CPUs, memory, graphics kaun chune).
    pub resources: String,
    /// Auto ke liye user ki upar-seema: "itne se zyada nahi". 0 = koi extra limit nahi (ideal tak).
    pub limit_vcpus: u32,
    pub limit_memory_mb: u64,
    /// `auto`, `always` ya `off`.
    pub memory_diet: String,
}

impl Settings {
    pub fn is_analysis(&self) -> bool {
        self.mode == "analysis"
    }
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
            mode: "everyday".into(),
            analysis_net: "offline".into(),
            resources: "auto".into(),
            limit_vcpus: 0,
            limit_memory_mb: 0,
            memory_diet: "auto".into(),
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
        if !MODES.contains(&self.mode.as_str()) {
            return Err(format!("mode must be one of {}", MODES.join(", ")));
        }
        if !DIET_MODES.contains(&self.memory_diet.as_str()) {
            return Err(format!("memory diet must be one of {}", DIET_MODES.join(", ")));
        }
        if self.limit_vcpus > 16 {
            return Err("CPU limit must be 0 (none) or 1..=16".into());
        }
        if self.limit_memory_mb != 0 && !(AUTO_MIN_MEMORY_MB..=MAX_MEMORY_MB).contains(&self.limit_memory_mb) {
            return Err(format!("memory limit must be 0 (none) or {AUTO_MIN_MEMORY_MB}..={MAX_MEMORY_MB} MB"));
        }
        if !RESOURCE_MODES.contains(&self.resources.as_str()) {
            return Err(format!("resources must be one of {}", RESOURCE_MODES.join(", ")));
        }
        if !ANALYSIS_NETS.contains(&self.analysis_net.as_str()) {
            return Err(format!("analysis network must be one of {}", ANALYSIS_NETS.join(", ")));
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
                "mode" if MODES.contains(&v) => s.mode = v.into(),
                "analysis_net" if ANALYSIS_NETS.contains(&v) => s.analysis_net = v.into(),
                "resources" if RESOURCE_MODES.contains(&v) => s.resources = v.into(),
                "memory_diet" if DIET_MODES.contains(&v) => s.memory_diet = v.into(),
                "limit_vcpus" => s.limit_vcpus = v.parse().ok().filter(|n| *n <= 16).unwrap_or(0),
                "limit_memory_mb" => s.limit_memory_mb = v.parse().ok().filter(|m| *m == 0 || (AUTO_MIN_MEMORY_MB..=MAX_MEMORY_MB).contains(m)).unwrap_or(0),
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
            "memory_mb={}\nvcpus={}\ngpu={}\nmax_runs_gb={}\ncarve_at_exit={}\napp_windows={}\nsetup_done={}\nmode={}\nanalysis_net={}\nresources={}\nlimit_vcpus={}\nlimit_memory_mb={}\nmemory_diet={}\n",
            self.memory_mb, self.vcpus, self.gpu, self.max_runs_gb, self.carve_at_exit, self.app_windows, self.setup_done,
            self.mode, self.analysis_net, self.resources, self.limit_vcpus, self.limit_memory_mb, self.memory_diet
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

/// Is PC ke spec jo Auto ko chahiye (cli ka `resources.rs` asli machine se bharta hai).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostSpec {
    pub threads: u32,
    pub total_mb: u64,
    /// Abhi khaali (available) RAM.
    pub avail_mb: u64,
    /// Asli hardware GPU mila (Microsoft Basic Render / software adapter nahi).
    pub gpu_hardware: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoPick {
    pub vcpus: u32,
    pub memory_mb: u64,
    pub gpu: &'static str,
}

/// Auto ka faisla: host ke liye hamesha jagah chhodta hai (2 threads, ~2.5 GB RAM). 4 vCPUs sirf
/// 8+ threads aur 6 GB+ khaali RAM par (benchmark me wahi configs naape gaye hain).
pub fn auto_pick(h: &HostSpec) -> AutoPick {
    auto_pick_limited(h, 0, 0)
}

/// Auto + user ki upar-seema (`0` = koi limit nahi). Limit kabhi minimum (1 CPU, 2 GB) se neeche
/// nahi le jaati: usse chhota phone chalta hi nahi.
pub fn auto_pick_limited(h: &HostSpec, limit_vcpus: u32, limit_memory_mb: u64) -> AutoPick {
    let cpu_cap = h.threads.saturating_sub(2).max(1);
    let want = if h.threads >= 8 && h.avail_mb >= 6144 {
        4
    } else if h.threads >= 4 && h.avail_mb >= 3584 {
        2
    } else {
        1
    };
    // Floor 2 GB: usse kam par Android theek se nahi chalta (verified minimum). Khaali RAM bahut kam ho to
    // Windows ko thoda kam milega, par phone chalta rahega.
    let memory_mb = (h.avail_mb.saturating_sub(2560) / 512 * 512).clamp(AUTO_MIN_MEMORY_MB, MAX_MEMORY_MB);
    let mut vcpus = want.min(cpu_cap).min(IDEAL_PHONE_VCPUS);
    let mut memory_mb = memory_mb.min(IDEAL_PHONE_MB);
    if limit_vcpus > 0 {
        vcpus = vcpus.min(limit_vcpus.max(MIN_PHONE_VCPUS));
    }
    if limit_memory_mb > 0 {
        memory_mb = memory_mb.min(limit_memory_mb.max(AUTO_MIN_MEMORY_MB));
    }
    AutoPick { vcpus, memory_mb, gpu: if h.gpu_hardware { "host" } else { "swiftshader" } }
}

/// Is PC ka minimum/ideal ke saath haal: `below_minimum` (phone chalega par PC par bojh),
/// `ok` (chalega, ideal se kam) ya `ideal`.
pub fn fit(h: &HostSpec) -> &'static str {
    if h.threads < 2 || h.avail_mb < AUTO_MIN_MEMORY_MB {
        "below_minimum"
    } else {
        let p = auto_pick(h);
        if p.vcpus >= IDEAL_PHONE_VCPUS && p.memory_mb >= IDEAL_PHONE_MB { "ideal" } else { "ok" }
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

    fn spec(threads: u32, avail_mb: u64, gpu: bool) -> HostSpec {
        HostSpec { threads, total_mb: avail_mb * 2, avail_mb, gpu_hardware: gpu }
    }

    #[test]
    fn auto_scales_with_the_pc_and_always_leaves_room_for_windows() {
        // Taqatwar PC: 12 threads, 10 GB khaali.
        assert_eq!(auto_pick(&spec(12, 10_240, true)), AutoPick { vcpus: 4, memory_mb: 3072, gpu: "host" });
        // Mid PC: 6 threads, 5 GB khaali.
        assert_eq!(auto_pick(&spec(6, 5120, true)), AutoPick { vcpus: 2, memory_mb: 2560, gpu: "host" });
        // Kamzor PC: 2 threads, 3 GB khaali, GPU nahi.
        assert_eq!(auto_pick(&spec(2, 3072, false)), AutoPick { vcpus: 1, memory_mb: 2048, gpu: "swiftshader" });
        // Bahut zyada RAM bhi 3 GB se upar nahi jaati (abhi ka limit).
        assert_eq!(auto_pick(&spec(16, 65_536, true)).memory_mb, MAX_MEMORY_MB);
        // Kam khaali RAM par CPUs bhi kam (busy PC).
        assert_eq!(auto_pick(&spec(12, 3000, true)).vcpus, 1);
    }

    #[test]
    fn user_limits_cap_auto_but_never_below_the_minimum() {
        let big = spec(16, 20_000, true);
        assert_eq!(auto_pick_limited(&big, 2, 2048), AutoPick { vcpus: 2, memory_mb: 2048, gpu: "host" });
        assert_eq!(auto_pick_limited(&big, 0, 0), auto_pick(&big));
        // Limit minimum se chhoti maange to bhi 1 CPU / 2 GB milta hai.
        assert_eq!(auto_pick_limited(&big, 1, 1024).memory_mb, AUTO_MIN_MEMORY_MB);
        assert_eq!(auto_pick_limited(&big, 1, 1024).vcpus, 1);
        // Limit PC se bhi bada ho to PC ka haq hi chalta hai.
        assert_eq!(auto_pick_limited(&spec(4, 3600, true), 8, 3072).vcpus, 2);
    }

    #[test]
    fn fit_reports_how_the_pc_compares_to_minimum_and_ideal() {
        assert_eq!(fit(&spec(12, 10_240, true)), "ideal");
        assert_eq!(fit(&spec(6, 5120, true)), "ok");
        assert_eq!(fit(&spec(4, 1500, true)), "below_minimum");
        assert_eq!(fit(&spec(1, 8000, true)), "below_minimum");
    }

    #[test]
    fn memory_diet_defaults_to_auto_and_rejects_junk() {
        assert_eq!(Settings::default().memory_diet, "auto");
        let s = Settings::parse("memory_diet=always\n");
        assert_eq!(s.memory_diet, "always");
        assert_eq!(Settings::parse(&s.to_text()), s);
        assert_eq!(Settings::parse("memory_diet=nope\n").memory_diet, "auto");
        assert!(Settings { memory_diet: "x".into(), ..Default::default() }.validate().is_err());
    }

    #[test]
    fn limits_round_trip_and_bad_values_fall_back() {
        let s = Settings { limit_vcpus: 2, limit_memory_mb: 2560, ..Default::default() };
        assert_eq!(Settings::parse(&s.to_text()), s);
        let j = Settings::parse("limit_vcpus=99\nlimit_memory_mb=512\n");
        assert_eq!((j.limit_vcpus, j.limit_memory_mb), (0, 0));
        assert!(Settings { limit_memory_mb: 512, ..Default::default() }.validate().is_err());
    }

    #[test]
    fn auto_never_exceeds_host_headroom() {
        for threads in 1..=24 {
            for avail in [512u64, 2048, 3600, 6144, 20_000] {
                let p = auto_pick(&spec(threads, avail, true));
                assert!(p.vcpus >= 1 && p.vcpus <= threads.saturating_sub(2).max(1), "{threads}/{avail}: {p:?}");
                assert!((MIN_MEMORY_MB..=MAX_MEMORY_MB).contains(&p.memory_mb));
                assert!(p.memory_mb % 512 == 0);
                // Jab RAM kaafi ho to host ke liye 2.5 GB bachta hai; warna floor 2 GB.
                assert!(p.memory_mb == AUTO_MIN_MEMORY_MB || p.memory_mb + 2560 <= avail, "host ke liye jagah nahi: {threads}/{avail}: {p:?}");
            }
        }
    }

    #[test]
    fn resources_default_auto_and_parse() {
        assert_eq!(Settings::default().resources, "auto");
        let s = Settings::parse("resources=manual\n");
        assert_eq!(s.resources, "manual");
        assert_eq!(Settings::parse("resources=turbo\n").resources, "auto");
        assert_eq!(Settings::parse(&s.to_text()), s);
    }

    #[test]
    fn mode_defaults_to_everyday_and_rejects_junk() {
        let d = Settings::default();
        assert_eq!((d.mode.as_str(), d.analysis_net.as_str()), ("everyday", "offline"));
        assert!(!d.is_analysis());
        let s = Settings::parse("mode=analysis\nanalysis_net=controlled\n");
        assert!(s.is_analysis() && s.analysis_net == "controlled");
        assert_eq!(Settings::parse(&s.to_text()), s);
        let j = Settings::parse("mode=root\nanalysis_net=open\n");
        assert_eq!((j.mode.as_str(), j.analysis_net.as_str()), ("everyday", "offline"));
        let bad = Settings { mode: "x".into(), ..Default::default() };
        assert!(bad.validate().is_err());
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
