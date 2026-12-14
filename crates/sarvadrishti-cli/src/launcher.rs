//! App launcher: phone chalu karna, apps ki list (asli naam + icon), app kholna, APK install,
//! desktop shortcut aur `.apk` double-click. Double-click, shortcuts aur Control Center sab yahi
//! commands chalate hain — logic ek hi jagah.
//!
//! `sarvadrishti start | stop | status | apps | launch <pkg> | open <apk> | uninstall <pkg> |
//!  shortcut <pkg> | associate [--remove] | host-info`
//! Machine-readable output (status, apps, host-info) JSON hai.

use crate::focus::{newest_package, run_with_timeout, valid_package, Adb};
use crate::setup::{find_in_sdk, ADB, GFX, IMAGE};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use sarvadrishti_trace::json::escape_into;
use sarvadrishti_trace::settings::{presets, recommended, Settings};

/// Phone par chalne wala app-list helper (`guest/SarvadrishtiApps.java` se bana).
const APPS_DEX: &[u8] = include_bytes!("../guest/sarvadrishti-apps.dex");
const DEFAULT_PORT: u16 = 5556;
/// API 33 `google_apis` x86_64 image ke vbmeta values (`scripts/lib.sh` jaise).
const CMDLINE: &str = "console=ttyS0,115200 earlyprintk=serial,ttyS0 nokaslr 8250.nr_uarts=1 printk.devkmsg=on androidboot.vbmeta.size=6592 androidboot.vbmeta.hash_alg=sha256 androidboot.vbmeta.digest=cc2acf6c582b63336b71fe51ed136e1a7a577e9e868ae7ba916ef6b3965324e5 androidboot.verifiedbootstate=orange androidboot.qemu=1";
pub const WINDOW_TITLE: &str = "Sarvadrishti — Android";

pub(crate) fn port() -> u16 {
    std::env::var("SARVADRISHTI_ADB_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT)
}

fn adb_exe() -> Result<PathBuf, String> {
    find_in_sdk(ADB).ok_or_else(|| "adb not found: run setup (Control Center > Settings > Components)".into())
}

fn adb() -> Result<Adb, String> {
    Ok(Adb::new(adb_exe()?, format!("127.0.0.1:{}", port())))
}

/// Power off aur process khatam hone tak ruko (setup ke restart steps).
pub(crate) fn stop_phone_and_wait() -> Result<(), String> {
    if !phone_running() {
        return Ok(());
    }
    let a = adb()?;
    a.connect();
    let _ = a.sh("reboot -p");
    let start = Instant::now();
    while phone_running() {
        if start.elapsed() > Duration::from_secs(90) {
            return Err("the phone did not shut down in 90 s".into());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_secs(2));
    Ok(())
}

/// Phone ka process chal raha hai = uska adb port busy hai (connect kiye bina pata chalta hai).
fn phone_running() -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port())).is_err()
}

fn booted(adb: &Adb) -> bool {
    adb.connect();
    adb.sh("getprop sys.boot_completed").map(|s| s.trim() == "1").unwrap_or(false)
}

/// `sarvadrishti boot` ke args. System disk: apni writable copy (`system.raw`) ho to wahi, warna Google
/// ki original image copy-on-write.
pub fn boot_args(s: &Settings, host: &sarvadrishti_trace::settings::HostSpec, image: &Path, disks: &Path, port: u16, window: bool) -> Vec<String> {
    let p = |x: PathBuf| x.display().to_string();
    // Auto me is PC ke spec se; manual me settings ki values. Analysis ke minimum uske baad.
    let (auto_vcpus, auto_mem, auto_gpu) = crate::resources::resolve(s, host);
    let mut a: Vec<String> = vec![
        "boot".into(),
        p(image.join("kernel-ranchu")),
        p(image.join("ramdisk.img")),
        "--bootconfig".into(),
        "--gpu".into(),
        "gfxstream".into(),
        "--gpu-gl".into(),
        // Analysis me hamesha software graphics: host GPU library guest data parse na kare.
        if s.is_analysis() { "swiftshader".into() } else { auto_gpu },
        "--cmdline".into(),
        CMDLINE.into(),
    ];
    // Everyday: disks write-through (phone yaad rakhta hai). Analysis: `--disk` = copy-on-write,
    // saare writes memory me, run ke baad gayab; asli disk files kabhi nahi badalti.
    let disk_flag = if s.is_analysis() { "--disk" } else { "--disk-rw" };
    let system = disks.join("system.raw");
    if system.is_file() {
        a.extend([disk_flag.into(), p(system)]);
    } else {
        a.extend(["--disk".into(), p(image.join("system.img"))]);
    }
    let data = data_disks(s, disks);
    for d in ["encryptionkey.raw", "userdata.raw", "cache.raw"] {
        a.extend([disk_flag.into(), p(data.join(d))]);
    }
    // Network: everyday = NAT (private ranges block); analysis = offline sinkhole ya controlled.
    a.extend(["--net".into(), net_mode(s).into()]);
    a.extend(["--memory-diet".into(), s.memory_diet.clone()]);
    if s.is_analysis() {
        a.push("--analysis".into());
        // Analysis phone ek bhara hua (decoy) phone dikhna chahiye; har run ka apna random seed.
        a.push("--decoy".into());
    }
    a.extend([
        "--adb-port".into(),
        port.to_string(),
        "--memory-mb".into(),
        analysis_memory(s, auto_mem).to_string(),
        "--vcpus".into(),
        analysis_vcpus(s, auto_vcpus).min(crate::smp::max_safe_vcpus()).to_string(),
        "--max-exits".into(),
        "9000000000000".into(),
        // Phone user ke band karne tak chale (1 hafte ki safety limit).
        "--seconds".into(),
        "604800".into(),
    ]);
    if window {
        a.push("--window".into());
    }
    a
}

/// Analysis me software graphics + decoy persona chalte hain; 1 CPU / 2 GB par Android ne
/// "System UI isn't responding" diya (measured 2026-12-12: load average 25, swap use, 3 ANR), 2 CPU /
/// 3 GB par 0 ANR. Isliye analysis me kam se kam itna. Ek hi laptop par naapa gaya hai.
pub const ANALYSIS_MIN_MEMORY_MB: u64 = 3072;
pub const ANALYSIS_MIN_VCPUS: u32 = 2;

pub fn analysis_memory(s: &Settings, mem: u64) -> u64 {
    if s.is_analysis() { mem.max(ANALYSIS_MIN_MEMORY_MB) } else { mem }
}

pub fn analysis_vcpus(s: &Settings, vcpus: u32) -> u32 {
    if s.is_analysis() { vcpus.max(ANALYSIS_MIN_VCPUS) } else { vcpus }
}

/// Boot ke `--net` ki value. Analysis me default offline; user `controlled` chun sakta hai.
pub fn net_mode(s: &Settings) -> &'static str {
    match (s.is_analysis(), s.analysis_net.as_str()) {
        (false, _) => "nat",
        (true, "controlled") => "controlled",
        (true, _) => "sinkhole",
    }
}

/// Data/keys/cache disks ka folder. Analysis phone ko apna khaali set milta hai, taaki sample everyday
/// apps, logins ya files na padh sake. `system.raw` dono me wahi hai (usme user data nahi hota).
fn data_disks(s: &Settings, disks: &Path) -> PathBuf {
    if s.is_analysis() { disks.join("analysis") } else { disks.to_path_buf() }
}

/// Phone background me chalu karo (agar chal nahi raha).
fn spawn_phone(s: &Settings, window: bool) -> Result<(), String> {
    if phone_running() {
        return Ok(());
    }
    let missing = |what: &str| format!("{what} not found: run setup (Control Center > Settings > Components)");
    let image = find_in_sdk(IMAGE).and_then(|p| p.parent().map(Path::to_path_buf)).ok_or_else(|| missing("Android 13 image"))?;
    let gfx = find_in_sdk(GFX).and_then(|p| p.parent().map(Path::to_path_buf)).ok_or_else(|| missing("graphics libraries"))?;
    let adb_path = adb_exe()?;
    let disks = s.disks();
    let data = data_disks(s, &disks);
    if s.is_analysis() {
        crate::setup::ensure_analysis_disks(&data, &image)?;
    }
    for d in ["encryptionkey.raw", "userdata.raw", "cache.raw"] {
        if !data.join(d).is_file() {
            return Err(format!("phone disk {d} not found in {} (set the phone folder in Control Center > Settings)", disks.display()));
        }
    }
    std::fs::create_dir_all(&s.data_dir).map_err(|e| format!("create {}: {e}", s.data_dir.display()))?;
    let log = std::fs::File::create(s.data_dir.join("phone.log")).map_err(|e| format!("phone.log: {e}"))?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut c = Command::new(exe);
    c.args(boot_args(s, &crate::resources::detect(), &image, &disks, port(), window))
        .arg("--gpu-lib-dir")
        .arg(&gfx)
        // Focus worker aur window ka APK-install adb isi SDK se dhoondhte hain.
        .env("ANDROID_SDK_ROOT", adb_path.parent().and_then(Path::parent).unwrap_or(Path::new("")))
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP: console nahi, parent band ho to bhi chale.
        c.creation_flags(0x0800_0000 | 0x0000_0200);
    }
    c.spawn().map_err(|e| format!("start phone: {e}"))?;
    Ok(())
}

/// Chalu karo aur Android boot hone tak ruko; phir `adb root`.
fn ensure_phone(s: &Settings) -> Result<Adb, String> {
    ensure_phone_with(s, true)
}

pub(crate) fn ensure_phone_with(s: &Settings, window: bool) -> Result<Adb, String> {
    let adb = adb()?;
    let fresh = !phone_running();
    // Port busy hai par kisi aur user ka process sun raha hai: usse phone mat maano.
    if !fresh && !crate::peer::listener_is_same_user(port()) {
        return Err(format!("port {} is held by a process that is not yours; stop it and try again", port()));
    }
    spawn_phone(s, window)?;
    let start = Instant::now();
    while !booted(&adb) {
        if start.elapsed() > Duration::from_secs(400) {
            return Err("Android did not finish booting in 400 s".into());
        }
        if start.elapsed() > Duration::from_secs(8) && !phone_running() {
            return Err(format!("the phone stopped while booting (see {})", s.data_dir.join("phone.log").display()));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if fresh {
        let _ = adb.run(&["root"]);
        std::thread::sleep(Duration::from_secs(3));
        adb.connect();
    }
    Ok(adb)
}

/// Chalti phone window saamne lao.
#[cfg(windows)]
fn focus_window() {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, name: *const u16) -> *mut std::ffi::c_void;
        fn ShowWindow(h: *mut std::ffi::c_void, cmd: i32) -> i32;
        fn SetForegroundWindow(h: *mut std::ffi::c_void) -> i32;
    }
    let title: Vec<u16> = std::ffi::OsStr::new(WINDOW_TITLE).encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: NUL-terminated title; handle sirf is call me use hota hai.
    unsafe {
        let h = FindWindowW(std::ptr::null(), title.as_ptr());
        if !h.is_null() {
            ShowWindow(h, 9); // SW_RESTORE
            SetForegroundWindow(h);
        }
    }
}
#[cfg(not(windows))]
fn focus_window() {}

fn launch_package(adb: &Adb, pkg: &str) -> Result<(), String> {
    if !valid_package(pkg) {
        return Err(format!("not a valid package name: {pkg}"));
    }
    let out = adb.sh(&format!("monkey -p {pkg} -c android.intent.category.LAUNCHER 1 2>&1"))?;
    if out.contains("No activities found") || out.contains("monkey aborted") {
        return Err(format!("{pkg} has no launchable screen (is it installed?)"));
    }
    focus_window();
    Ok(())
}

/// App ka naam aur window-icon folder (cache; na ho to phone se ek baar poori list).
fn app_identity(adb: &Adb, s: &Settings, pkg: &str) -> (String, Option<PathBuf>) {
    let dir = s.data_dir.join("icons").join(pkg);
    if !dir.join("scrcpy.png").is_file() {
        if let Ok(apps) = fetch_apps(adb, s) {
            cache_identities(s, &apps);
        }
    }
    let label = std::fs::read_to_string(dir.join("label.txt")).unwrap_or_else(|_| pkg.to_string());
    (label, dir.join("scrcpy.png").is_file().then_some(dir))
}

/// Har app ka icon (scrcpy `SCRCPY_ICON_DIR` format) aur naam disk par.
fn cache_identities(s: &Settings, apps: &[App]) {
    for a in apps {
        let dir = s.data_dir.join("icons").join(&a.package);
        if std::fs::create_dir_all(&dir).is_ok() {
            let _ = std::fs::write(dir.join("scrcpy.png"), &a.png);
            let _ = std::fs::write(dir.join("disconnected.png"), &a.png);
            let _ = std::fs::write(dir.join("label.txt"), &a.label);
        }
    }
}

/// App kholo: apni alag window (settings + scrcpy ho to), warna phone window me.
fn open_package(s: &Settings, pkg: &str) -> Result<(), String> {
    let Some(scrcpy) = app_window_tool(s) else {
        return launch_package(&ensure_phone(s)?, pkg);
    };
    // Desktop se: phone bina apni window ke chalu; sirf app ki window dikhe.
    let adb = ensure_phone_with(s, false)?;
    show_app_window(&adb, s, &scrcpy, pkg)
}

/// Alag app window ka scrcpy. Analysis mode me nahi: scrcpy job ke bahar chalta aur clipboard jodta.
fn app_window_tool(s: &Settings) -> Option<PathBuf> {
    if s.app_windows && !s.is_analysis() {
        crate::appwindow::find_scrcpy()
    } else {
        None
    }
}

fn show_app_window(adb: &Adb, s: &Settings, scrcpy: &Path, pkg: &str) -> Result<(), String> {
    // Package guest se aata hai aur file path / argv me jata hai.
    if !valid_package(pkg) {
        return Err(format!("not a valid package name: {pkg}"));
    }
    let (label, icon_dir) = app_identity(adb, s, pkg);
    let exe = adb_exe()?;
    crate::appwindow::open(&crate::appwindow::AppWindow {
        scrcpy,
        adb: &exe,
        serial: &format!("127.0.0.1:{}", port()),
        package: pkg,
        label: &label,
        icon_dir,
        log: &s.data_dir.join(format!("window-{pkg}.log")),
    })
}

/// Ek installed app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub package: String,
    pub system: bool,
    pub version: String,
    pub label: String,
    pub png: Vec<u8>,
}

/// Standard base64 decode (helper ka output). Kharab input = `None`.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

pub fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = u32::from_be_bytes([0, b[0], b[1], b[2]]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Helper output parse karo. `END <n>` na mile ya ginti na mile to error (adhoora output nahi).
pub fn parse_apps(out: &str) -> Result<Vec<App>, String> {
    let mut apps = Vec::new();
    let mut end = None;
    for line in out.lines() {
        if let Some(n) = line.strip_prefix("END ") {
            end = n.trim().parse::<usize>().ok();
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 5 || !valid_package(f[0]) && f[0] != "android" {
            continue;
        }
        let (Some(label), Some(png)) = (base64_decode(f[3]), base64_decode(f[4])) else { continue };
        apps.push(App {
            package: f[0].into(),
            system: f[1] == "1",
            version: f[2].into(),
            label: String::from_utf8_lossy(&label).into_owned(),
            png,
        });
    }
    if end != Some(apps.len()) {
        return Err(format!("app list incomplete ({} read, helper said {end:?})", apps.len()));
    }
    apps.sort_by(|a, b| (a.system, a.label.to_lowercase()).cmp(&(b.system, b.label.to_lowercase())));
    Ok(apps)
}

fn fetch_apps(adb: &Adb, s: &Settings) -> Result<Vec<App>, String> {
    std::fs::create_dir_all(&s.data_dir).map_err(|e| e.to_string())?;
    let local = s.data_dir.join("sarvadrishti-apps.dex");
    std::fs::write(&local, APPS_DEX).map_err(|e| format!("write helper: {e}"))?;
    adb.run(&["push", &local.display().to_string(), "/data/local/tmp/sarvadrishti-apps.dex"])?;
    let out = adb.run_secs(&["shell", "CLASSPATH=/data/local/tmp/sarvadrishti-apps.dex app_process /system/bin SarvadrishtiApps"], 120)?;
    parse_apps(&out)
}

fn apps_json(apps: &[App]) -> String {
    let mut j = String::from("[");
    for (i, a) in apps.iter().enumerate() {
        if i > 0 {
            j.push(',');
        }
        j.push_str("{\"package\":");
        escape_into(&mut j, &a.package);
        j.push_str(",\"label\":");
        escape_into(&mut j, &a.label);
        j.push_str(",\"version\":");
        escape_into(&mut j, &a.version);
        j.push_str(&format!(",\"system\":{},\"icon\":\"data:image/png;base64,{}\"}}", a.system, base64_encode(&a.png)));
    }
    j.push(']');
    j
}

/// PNG ko Windows `.ico` me lapeto (Vista+ PNG-in-ICO). 256 se badi image ke liye size byte 0.
pub fn png_to_ico(png: &[u8]) -> Result<Vec<u8>, String> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("icon is not a PNG".into());
    }
    let dim = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    let byte = |d: u32| if d >= 256 { 0u8 } else { d as u8 };
    let mut ico = vec![0, 0, 1, 0, 1, 0, byte(dim(16)), byte(dim(20)), 0, 0, 1, 0, 32, 0];
    ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.extend_from_slice(png);
    Ok(ico)
}

/// App label se safe Windows file name.
pub fn safe_file_name(label: &str, fallback: &str) -> String {
    let cleaned: String = label
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { ' ' } else { c })
        .collect();
    let t = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let t: String = t.trim_end_matches('.').chars().take(60).collect();
    if t.is_empty() {
        fallback.into()
    } else {
        t
    }
}

fn open_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let p = exe.with_file_name("sarvadrishti-open.exe");
    if !p.is_file() {
        return Err(format!("{} not found (build with `cargo build --release`)", p.display()));
    }
    Ok(p)
}

fn make_shortcut(s: &Settings, app: &App) -> Result<PathBuf, String> {
    let icons = s.data_dir.join("icons");
    std::fs::create_dir_all(&icons).map_err(|e| e.to_string())?;
    let ico = icons.join(format!("{}.ico", app.package));
    std::fs::write(&ico, png_to_ico(&app.png)?).map_err(|e| format!("write icon: {e}"))?;
    let name = safe_file_name(&app.label, &app.package);
    // Values env se jaate hain — app ke label/path script text me nahi (injection nahi).
    const PS: &str = "$d=[Environment]::GetFolderPath('Desktop'); $p=Join-Path $d ($env:XL_NAME + '.lnk'); \
        $s=(New-Object -ComObject WScript.Shell).CreateShortcut($p); $s.TargetPath=$env:XL_TARGET; \
        $s.Arguments='launch ' + $env:XL_PKG; $s.IconLocation=$env:XL_ICON + ',0'; $s.Description='Android app (Sarvadrishti)'; \
        $s.Save(); [Console]::OutputEncoding=[Text.Encoding]::UTF8; Write-Output $p";
    let mut c = Command::new("powershell.exe");
    c.args(["-NoProfile", "-NonInteractive", "-Command", PS])
        .env("XL_NAME", &name)
        .env("XL_TARGET", open_exe()?)
        .env("XL_PKG", &app.package)
        .env("XL_ICON", &ico);
    let out = run_with_timeout(c, None, 30)?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || path.is_empty() {
        return Err(format!("create shortcut: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(PathBuf::from(path))
}

/// `.apk` double-click: sirf current user (HKCU), `--remove` se wapas.
fn associate(remove: bool) -> Result<(), String> {
    let reg = |args: &[&str]| -> Result<(), String> {
        let mut c = Command::new("reg.exe");
        c.args(args);
        let out = run_with_timeout(c, None, 20)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!("registry: {}", String::from_utf8_lossy(&out.stderr).trim()))
        }
    };
    const EXT: &str = r"HKCU\Software\Classes\.apk";
    const PROG: &str = r"HKCU\Software\Classes\sarvadrishti.apk";
    if remove {
        let _ = reg(&["delete", PROG, "/f"]);
        let _ = reg(&["delete", EXT, "/ve", "/f"]);
        return Ok(());
    }
    let exe = open_exe()?.display().to_string();
    let data = Settings::load().data_dir;
    std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    let ico = data.join("brand.ico");
    std::fs::write(&ico, include_bytes!("../brand/brand.ico")).map_err(|e| format!("write icon: {e}"))?;
    reg(&["add", EXT, "/ve", "/d", "sarvadrishti.apk", "/f"])?;
    reg(&["add", PROG, "/ve", "/d", "Android app (Sarvadrishti)", "/f"])?;
    reg(&["add", &format!(r"{PROG}\shell\open\command"), "/ve", "/d", &format!("\"{exe}\" \"%1\""), "/f"])?;
    reg(&["add", &format!(r"{PROG}\DefaultIcon"), "/ve", "/d", &format!("\"{}\",0", ico.display()), "/f"])
}

#[cfg(windows)]
fn host_ram_bytes() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct Status {
        len: u32,
        load: u32,
        total_phys: u64,
        avail_phys: u64,
        rest: [u64; 5],
    }
    extern "system" {
        fn GlobalMemoryStatusEx(s: *mut Status) -> i32;
    }
    let mut s = Status { len: std::mem::size_of::<Status>() as u32, ..Default::default() };
    // SAFETY: struct size field set hai.
    if unsafe { GlobalMemoryStatusEx(&mut s) } == 0 {
        0
    } else {
        s.total_phys
    }
}
#[cfg(not(windows))]
fn host_ram_bytes() -> u64 {
    0
}

/// Fixed drives aur unki free space (data folder chunne ke liye).
#[cfg(windows)]
fn fixed_drives() -> Vec<(String, u64)> {
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let root = format!("{}:\\", (b'A' + i) as char);
            let w: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
            // 3 = DRIVE_FIXED
            if unsafe { GetDriveTypeW(w.as_ptr()) } != 3 {
                return None;
            }
            crate::record::free_disk_bytes(Path::new(&root)).map(|f| (root, f))
        })
        .collect()
}
#[cfg(not(windows))]
fn fixed_drives() -> Vec<(String, u64)> {
    Vec::new()
}

/// Suggested data folder: system drive chhod kar sabse khaali drive; warna default.
pub fn suggest_data_dir(drives: &[(String, u64)], system_drive: &str, fallback: &Path) -> PathBuf {
    drives
        .iter()
        .filter(|(d, _)| !d.to_ascii_uppercase().starts_with(&system_drive.to_ascii_uppercase()))
        .max_by_key(|(_, free)| *free)
        .filter(|(_, free)| *free > 10 << 30)
        .map(|(d, _)| PathBuf::from(d).join("sarvadrishti-data"))
        .unwrap_or_else(|| fallback.to_path_buf())
}

fn host_info() -> String {
    let threads = crate::smp::host_logical_cpus();
    let ram_gb = (host_ram_bytes() as f64 / (1u64 << 30) as f64).round() as u64;
    let drives = fixed_drives();
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let suggested = suggest_data_dir(&drives, &system, &sarvadrishti_trace::settings::base_dir());
    // Is PC par pehle se bana phone (repo ke target/disks) mil jaye to wahi offer karo.
    let existing = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().and_then(Path::parent).map(|t| t.join("disks")))
        .filter(|d| d.join("userdata.raw").is_file());
    let image = find_in_sdk(IMAGE).is_some();
    let mut j = format!("{{\"ram_gb\":{ram_gb},\"threads\":{threads},\"image_present\":{image},\"recommended\":");
    escape_into(&mut j, recommended(ram_gb, threads as u32));
    let spec = crate::resources::detect();
    // Windows Hypervisor Platform chalu hai? (halka capability query; phone start hone se pehle hi pata chale)
    let hv = sarvadrishti_hv::hypervisor_present().unwrap_or(false);
    let st = Settings::load();
    let pick = sarvadrishti_trace::settings::auto_pick_limited(&spec, st.limit_vcpus, st.limit_memory_mb);
    let fit = sarvadrishti_trace::settings::fit(&spec);
    j.push_str(&format!(
        ",\"auto\":{{\"vcpus\":{},\"memory_mb\":{},\"gpu\":\"{}\",\"gpu_hardware\":{},\"avail_mb\":{}}},\"fit\":\"{}\",\"minimum\":{{\"vcpus\":{},\"memory_mb\":{}}},\"ideal\":{{\"vcpus\":{},\"memory_mb\":{}}}",
        pick.vcpus, pick.memory_mb, pick.gpu, spec.gpu_hardware, spec.avail_mb, fit,
        sarvadrishti_trace::settings::MIN_PHONE_VCPUS, sarvadrishti_trace::settings::AUTO_MIN_MEMORY_MB,
        sarvadrishti_trace::settings::IDEAL_PHONE_VCPUS, sarvadrishti_trace::settings::IDEAL_PHONE_MB
    ));
    j.push_str(&format!(",\"hypervisor\":{hv}"));
    j.push_str(",\"suggested_data_dir\":");
    escape_into(&mut j, &suggested.display().to_string());
    j.push_str(",\"existing_phone\":");
    match &existing {
        Some(d) => escape_into(&mut j, &d.display().to_string()),
        None => j.push_str("null"),
    }
    j.push_str(",\"drives\":[");
    for (i, (d, free)) in drives.iter().enumerate() {
        if i > 0 {
            j.push(',');
        }
        j.push_str("{\"root\":");
        escape_into(&mut j, d);
        j.push_str(&format!(",\"free_bytes\":{free}}}"));
    }
    j.push_str("],\"presets\":[");
    for (i, p) in presets(threads as u32).iter().enumerate() {
        if i > 0 {
            j.push(',');
        }
        j.push_str(&format!("{{\"id\":\"{}\",\"memory_mb\":{},\"vcpus\":{},\"max_runs_gb\":{}}}", p.id, p.memory_mb, p.vcpus, p.max_runs_gb));
    }
    j.push_str("]}");
    j
}

/// Apne std handles children ko na do. Warna adb server ya phone process caller ka output pipe
/// pakde rehta hai aur caller (Control Center, script) hamesha ke liye atak jaata hai.
#[cfg(windows)]
fn keep_std_handles_private() {
    extern "system" {
        fn GetStdHandle(which: u32) -> isize;
        fn SetHandleInformation(h: isize, mask: u32, flags: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    // STD_INPUT (-10), STD_OUTPUT (-11), STD_ERROR (-12).
    for which in [-10i32, -11, -12] {
        // SAFETY: apne hi std handles; invalid handle par call bas fail hoti hai.
        unsafe {
            let h = GetStdHandle(which as u32);
            if h != 0 && h != -1 {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}
#[cfg(not(windows))]
fn keep_std_handles_private() {}

/// Subcommand dispatch. `Ok(None)` = yeh launcher command nahi.
pub fn run(cmd: &str, args: &[String]) -> Option<Result<(), String>> {
    let one = |what: &str| args.first().cloned().ok_or_else(|| format!("usage: sarvadrishti {cmd} <{what}>"));
    keep_std_handles_private();
    let s = Settings::load();
    Some(match cmd {
        "start" => spawn_phone(&s, !args.iter().any(|a| a == "--headless")).map(|_| println!("phone starting")),
        "stop" => (|| {
            if !phone_running() {
                println!("phone is not running");
                return Ok(());
            }
            let a = adb()?;
            a.connect();
            a.sh("reboot -p").map(|_| println!("phone shutting down"))
        })(),
        "status" => (|| {
            let running = phone_running();
            let up = running && booted(&adb()?);
            println!("{{\"running\":{running},\"booted\":{up}}}");
            Ok(())
        })(),
        "apps" => (|| {
            if !phone_running() {
                return Err("the phone is not running".into());
            }
            let a = adb()?;
            a.connect();
            let apps = fetch_apps(&a, &s)?;
            cache_identities(&s, &apps);
            println!("{}", apps_json(&apps));
            Ok(())
        })(),
        "launch" => one("package").and_then(|p| {
            if !valid_package(&p) {
                return Err(format!("not a valid package name: {p}"));
            }
            open_package(&s, &p)
        }),
        "open" => one("file.apk").and_then(|p| {
            let path = PathBuf::from(&p);
            if !path.is_file() || !p.to_ascii_lowercase().ends_with(".apk") {
                return Err(format!("not an APK file: {p}"));
            }
            let scrcpy = app_window_tool(&s);
            let a = ensure_phone_with(&s, scrcpy.is_none())?;
            // Absolute path kabhi '-' se shuru nahi hota, isliye adb use option nahi samjhega.
            let apk = std::path::absolute(&path).map_err(|e| format!("{p}: {e}"))?;
            let out = a.run_secs(&["install", "-r", &apk.display().to_string()], 600)?;
            if !out.contains("Success") {
                return Err(format!("install failed: {}", out.trim()));
            }
            let pkg = newest_package(&a.sh("dumpsys package packages")?).ok_or("installed, but the package name was not found")?;
            println!("installed {pkg}");
            match &scrcpy {
                Some(sc) => show_app_window(&a, &s, sc, &pkg),
                None => launch_package(&a, &pkg),
            }
        }),
        "uninstall" => one("package").and_then(|p| {
            if !valid_package(&p) {
                return Err(format!("not a valid package name: {p}"));
            }
            let a = ensure_phone(&s)?;
            let out = a.run_secs(&["uninstall", &p], 120)?;
            if out.contains("Success") {
                println!("uninstalled {p}");
                Ok(())
            } else {
                Err(format!("uninstall failed: {}", out.trim()))
            }
        }),
        "shortcut" => one("package").and_then(|p| {
            let a = ensure_phone(&s)?;
            let app = fetch_apps(&a, &s)?.into_iter().find(|x| x.package == p).ok_or_else(|| format!("{p} is not installed"))?;
            println!("{}", make_shortcut(&s, &app)?.display());
            Ok(())
        }),
        "setup" => match args.first().map(String::as_str) {
            None => {
                println!("{}", crate::setup::status_json());
                Ok(())
            }
            Some("install") => match args.get(1) {
                Some(id) => crate::setup::install(id, args.iter().any(|a| a == "--yes")),
                None => Err("usage: sarvadrishti setup install <id> [--yes]".into()),
            },
            Some(_) => Err("usage: sarvadrishti setup [install <id> [--yes]]".into()),
        },
        "associate" => associate(args.iter().any(|a| a == "--remove")).map(|_| println!("ok")),
        "host-info" => {
            println!("{}", host_info());
            Ok(())
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    /// Analysis phone ko everyday data/keys/cache disk kabhi nahi milni chahiye.
    #[test]
    fn analysis_mode_never_attaches_everyday_data_disks() {
        let dir = std::path::Path::new("D:/p");
        let mut s = Settings::default();
        assert_eq!(data_disks(&s, dir), dir);
        s.mode = "analysis".into();
        assert_eq!(data_disks(&s, dir), dir.join("analysis"));
    }

    use super::*;

    #[test]
    fn base64_round_trips_all_lengths_and_rejects_junk() {
        for n in 0..10usize {
            let d: Vec<u8> = (0..n as u8).map(|i| i.wrapping_mul(77).wrapping_add(3)).collect();
            assert_eq!(base64_decode(&base64_encode(&d)).unwrap(), d, "len {n}");
        }
        assert_eq!(base64_encode(b"hi"), "aGk=");
        assert!(base64_decode("a b!").is_none());
    }

    #[test]
    fn app_list_needs_the_end_marker_and_sorts_user_apps_first() {
        let png = base64_encode(b"\x89PNG");
        let line = |p: &str, sys: u8, l: &str| format!("{p}\t{sys}\t1.0\t{}\t{png}", base64_encode(l.as_bytes()));
        let out = format!("{}\n{}\n{}\nEND 3\n", line("com.sys.app", 1, "Alpha"), line("com.b.app", 0, "zeta"), line("com.a.app", 0, "Beta"));
        let apps = parse_apps(&out).unwrap();
        assert_eq!(apps.iter().map(|a| a.label.as_str()).collect::<Vec<_>>(), ["Beta", "zeta", "Alpha"]);
        assert!(parse_apps(&line("com.a.app", 0, "x")).is_err(), "truncated output is an error");
        assert!(apps_json(&apps).contains("\"package\":\"com.a.app\""));
    }

    #[test]
    fn png_is_wrapped_as_ico() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&128u32.to_be_bytes());
        png.extend_from_slice(&128u32.to_be_bytes());
        let ico = png_to_ico(&png).unwrap();
        assert_eq!(&ico[..8], &[0, 0, 1, 0, 1, 0, 128, 128]);
        assert_eq!(u32::from_le_bytes(ico[14..18].try_into().unwrap()) as usize, png.len());
        assert_eq!(&ico[22..], &png[..]);
        assert!(png_to_ico(b"nope").is_err());
    }

    #[test]
    fn shortcut_names_are_safe() {
        assert_eq!(safe_file_name("Shadow Fight 2", "x"), "Shadow Fight 2");
        assert_eq!(safe_file_name(r#"a/b\c:d*e?"f<g>h|i."#, "x"), "a b c d e f g h i");
        assert_eq!(safe_file_name("  \u{1}..", "com.a.b"), "com.a.b");
    }

    #[test]
    fn data_folder_suggestion_avoids_the_system_drive() {
        let d = vec![("C:\\".into(), 200u64 << 30), ("E:\\".into(), 20 << 30), ("F:\\".into(), 300 << 30)];
        assert_eq!(suggest_data_dir(&d, "C:", Path::new("fb")), PathBuf::from("F:\\").join("sarvadrishti-data"));
        assert_eq!(suggest_data_dir(&d[..1], "C:", Path::new("fb")), PathBuf::from("fb"));
    }

    fn test_host() -> sarvadrishti_trace::settings::HostSpec {
        sarvadrishti_trace::settings::HostSpec { threads: 12, total_mb: 16_384, avail_mb: 10_240, gpu_hardware: true }
    }

    #[test]
    fn auto_resources_follow_the_host_and_manual_ignores_it() {
        let dir = std::env::temp_dir().join(format!("sarvadrishti-auto-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let auto = Settings { resources: "auto".into(), memory_mb: 1024, vcpus: 1, gpu: "angle".into(), ..Default::default() };
        let strong = boot_args(&auto, &test_host(), Path::new("img"), &dir, 5556, false).join(" ");
        assert!(strong.contains("--memory-mb 3072") && strong.contains("--gpu-gl host"), "{strong}");
        assert!(strong.contains(&format!("--vcpus {}", 4.min(crate::smp::max_safe_vcpus()))), "{strong}");
        let weak_host = sarvadrishti_trace::settings::HostSpec { threads: 2, total_mb: 4096, avail_mb: 3000, gpu_hardware: false };
        let weak = boot_args(&auto, &weak_host, Path::new("img"), &dir, 5556, false).join(" ");
        assert!(weak.contains("--memory-mb 2048") && weak.contains("--gpu-gl swiftshader") && weak.contains("--vcpus 1"), "{weak}");
        let manual = Settings { resources: "manual".into(), ..auto };
        let m = boot_args(&manual, &test_host(), Path::new("img"), &dir, 5556, false).join(" ");
        assert!(m.contains("--memory-mb 1024") && m.contains("--gpu-gl angle") && m.contains("--vcpus 1"), "{m}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn analysis_mode_forces_offline_software_graphics_and_throwaway_disks() {
        let dir = std::env::temp_dir().join(format!("sarvadrishti-analysis-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("system.raw"), b"x").unwrap();
        let s = Settings { mode: "analysis".into(), gpu: "host".into(), resources: "manual".into(), ..Default::default() };
        let a = boot_args(&s, &test_host(), Path::new("img"), &dir, 5556, false).join(" ");
        assert!(a.contains("--gpu-gl swiftshader") && !a.contains("--gpu-gl host"), "{a}");
        assert!(!a.contains("--disk-rw"), "analysis me koi disk write-through nahi: {a}");
        let clean = dir.join("analysis").join("userdata.raw");
        assert!(a.contains(&clean.display().to_string()), "analysis ko apni khaali data disk: {a}");
        assert!(a.contains("--net sinkhole") && a.contains("--analysis"), "{a}");
        // Settings me 2 GB / 1 CPU hone par bhi analysis kam se kam 3 GB / 2 CPU leta hai (ANR se bachne ko).
        assert!(a.contains("--memory-mb 3072"), "{a}");
        assert!(a.contains(&format!("--vcpus {}", 2.min(crate::smp::max_safe_vcpus()))), "{a}");
        let c = Settings { analysis_net: "controlled".into(), ..s.clone() };
        assert!(boot_args(&c, &test_host(), Path::new("img"), &dir, 5556, false).join(" ").contains("--net controlled"));
        let e = Settings { resources: "manual".into(), ..Default::default() };
        let a = boot_args(&e, &test_host(), Path::new("img"), &dir, 5556, false).join(" ");
        assert!(a.contains("--disk-rw") && a.contains("--net nat") && !a.contains("--analysis"), "{a}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn boot_args_follow_settings_and_prefer_the_private_system_copy() {
        let dir = std::env::temp_dir().join(format!("sarvadrishti-boot-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s = Settings { memory_mb: 3072, gpu: "swiftshader".into(), resources: "manual".into(), ..Default::default() };
        let a = boot_args(&s, &test_host(), Path::new("img"), &dir, 5556, true).join(" ");
        assert!(a.contains("--memory-mb 3072") && a.contains("--gpu-gl swiftshader") && a.ends_with("--window"));
        assert!(a.contains("system.img") && !a.contains("system.raw"));
        std::fs::write(dir.join("system.raw"), b"x").unwrap();
        assert!(boot_args(&s, &test_host(), Path::new("img"), &dir, 5556, false).join(" ").contains("system.raw"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
