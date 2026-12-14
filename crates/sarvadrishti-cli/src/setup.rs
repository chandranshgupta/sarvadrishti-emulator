//! `sarvadrishti setup` — "marketplace": jo bhi bahar ki cheez chahiye, yahan pinned version, official
//! source, size, checksum aur licence ke saath. Sab project ke `runtime/` folder me aata hai (ya
//! pehle se installed Android SDK use hota hai). Bina user ki haan ke kuch download nahi.
//!
//! `sarvadrishti setup` (JSON status) · `sarvadrishti setup install <id> [--yes]`
//!
//! Windows ke apne tools: `curl.exe` (download), `certutil` (hash), `tar.exe` (unzip).

use crate::focus::run_with_timeout;
use crate::launcher;
use std::path::{Path, PathBuf};
use std::process::Command;
use sarvadrishti_trace::json::escape_into;
use sarvadrishti_trace::settings::Settings;

pub struct Component {
    pub id: &'static str,
    pub name: &'static str,
    pub why: &'static str,
    pub from: &'static str,
    pub licence: &'static str,
    /// Project me is version ke saath asli phone par test hua?
    pub tested: bool,
    pub required: bool,
    pub url: &'static str,
    pub bytes: u64,
    /// (certutil algorithm, hex)
    pub hash: (&'static str, &'static str),
}

const GOOGLE: &str = "Google (dl.google.com)";

/// Pinned list. Google wale sizes/SHA-1 `dl.google.com/android/repository` ki official list se.
pub const COMPONENTS: [Component; 6] = [
    Component {
        id: "platform-tools", name: "adb and disk tools (platform-tools 37.0.3)",
        why: "Talks to the phone and formats its disks", from: GOOGLE,
        licence: "Android SDK Licence", tested: false, required: true,
        url: "https://dl.google.com/android/repository/platform-tools_r37.0.3-win.zip",
        bytes: 8_188_601, hash: ("SHA1", "7fea85bc18d0480bc81d3603952d666f49496e5a"),
    },
    Component {
        id: "emulator", name: "Graphics libraries (Android Emulator 37.3.10)",
        why: "gfxstream: draws the phone's screen on your graphics card", from: GOOGLE,
        licence: "Android SDK Licence", tested: false, required: true,
        url: "https://dl.google.com/android/repository/emulator-windows_x64-16970787.zip",
        bytes: 456_613_348, hash: ("SHA1", "7599293267e61ce67423f87848ff8219da09258b"),
    },
    Component {
        id: "android-image", name: "Android 13 (x86_64, Google APIs, r17)",
        why: "The phone's operating system", from: GOOGLE,
        licence: "Android SDK Licence", tested: true, required: true,
        url: "https://dl.google.com/android/repository/sys-img/google_apis/x86_64-33_r17.zip",
        bytes: 1_707_857_511, hash: ("SHA1", "2b96f5bd5c79bfe1cc645e70b3e630b5755d9711"),
    },
    Component {
        id: "phone", name: "Your phone (new disks)",
        why: "Apps and data; made on your PC from the Android image", from: "created locally",
        licence: "-", tested: true, required: true, url: "", bytes: 0, hash: ("", ""),
    },
    Component {
        id: "scrcpy", name: "App windows (scrcpy 5.0.1)",
        why: "Opens each app in its own window", from: "github.com/Genymobile/scrcpy",
        licence: "Apache-2.0", tested: true, required: false,
        url: "https://github.com/Genymobile/scrcpy/releases/download/v5.0.1/scrcpy-win64-v5.0.1.zip",
        bytes: 11_264_634, hash: ("SHA256", "b12a2c4ee8be317422451fc7dcf8ee20a71b5ea7ef9ad73ddd825a25316227a5"),
    },
    Component {
        id: "arm", name: "ARM apps (libndk_translation)",
        why: "Runs ARM-only apps (arm64-v8a)", from: "github.com/m9rco/Genymotion_ARM_Translation",
        licence: "Third-party proprietary binaries; no licence granted. Your choice and your risk",
        tested: true, required: false,
        url: "https://github.com/m9rco/Genymotion_ARM_Translation/raw/master/package/android12-14/system.zip",
        bytes: 8_691_102, hash: ("SHA256", "16beefcc4f1315fd4b4c7b7fcd5dd0df88ad6f2c0f0e141fc8aea94f3f9670a0"),
    },
];

/// Project folder: exe se upar pehla folder jisme `scripts/` hai; warna exe ka folder.
pub fn project_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.ancestors()
        .skip(1)
        .take(4)
        // Drive root (D:\) par aksar koi bhi user likh sakta hai: wahan se helpers mat uthao.
        .find(|d| d.parent().is_some() && d.join("scripts").is_dir())
        .or_else(|| exe.parent())
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// Android SDK jaisi jagahen, preference order me.
pub fn sdk_roots() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = std::env::var_os("ANDROID_SDK_ROOT") {
        v.push(PathBuf::from(p));
    }
    v.push(project_dir().join("runtime").join("sdk"));
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        v.push(PathBuf::from(l).join("Android").join("Sdk"));
    }
    v
}

/// Pehla SDK root jisme `rel` file hai.
pub fn find_in_sdk(rel: &str) -> Option<PathBuf> {
    sdk_roots().into_iter().map(|r| r.join(rel)).find(|p| p.is_file())
}

pub const ADB: &str = "platform-tools/adb.exe";
pub const MKE2FS: &str = "platform-tools/mke2fs.exe";
pub const GFX: &str = "emulator/lib64/libgfxstream_backend.dll";
pub const IMAGE: &str = "system-images/android-33/google_apis/x86_64/system.img";

fn installed(id: &str, s: &Settings) -> bool {
    match id {
        "platform-tools" => find_in_sdk(ADB).is_some() && find_in_sdk(MKE2FS).is_some(),
        "emulator" => find_in_sdk(GFX).is_some(),
        "android-image" => find_in_sdk(IMAGE).is_some(),
        "phone" => ["userdata.raw", "cache.raw", "encryptionkey.raw"].iter().all(|f| s.disks().join(f).is_file()),
        "scrcpy" => crate::appwindow::find_scrcpy().is_some(),
        // Marker setup likhta hai; haath se install kiya ho to phone me hi pata chalta hai.
        "arm" => s.disks().join("arm-translation.installed").is_file(),
        _ => false,
    }
}

pub fn status_json() -> String {
    let s = Settings::load();
    let mut j = String::from("[");
    for (i, c) in COMPONENTS.iter().enumerate() {
        if i > 0 {
            j.push(',');
        }
        j.push('{');
        for (k, v) in [("id", c.id), ("name", c.name), ("why", c.why), ("from", c.from), ("licence", c.licence), ("url", c.url)] {
            escape_into(&mut j, k);
            j.push(':');
            escape_into(&mut j, v);
            j.push(',');
        }
        j.push_str(&format!(
            "\"bytes\":{},\"tested\":{},\"required\":{},\"installed\":{}}}",
            c.bytes, c.tested, c.required, installed(c.id, &s)
        ));
    }
    j.push(']');
    j
}

fn system_tool(name: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|r| PathBuf::from(r).join("System32").join(name))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn run(program: &Path, args: &[&str], secs: u64) -> Result<String, String> {
    let mut c = Command::new(program);
    c.args(args);
    let out = run_with_timeout(c, None, secs)?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() {
        Ok(text)
    } else {
        let name = program.file_name().and_then(|n| n.to_str()).unwrap_or("tool");
        Err(format!("{name} failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// `certutil -hashfile` output se hex (beech ke spaces bhi hata kar).
pub fn parse_certutil(out: &str) -> Option<String> {
    out.lines()
        .map(|l| l.replace(' ', "").to_ascii_lowercase())
        .find(|l| l.len() >= 40 && l.chars().all(|c| c.is_ascii_hexdigit()))
}

fn download(c: &Component, to: &Path) -> Result<(), String> {
    let matches = |p: &Path| -> Result<bool, String> {
        let out = run(&system_tool("certutil.exe"), &["-hashfile", &p.display().to_string(), c.hash.0], 600)?;
        Ok(parse_certutil(&out).as_deref() == Some(c.hash.1))
    };
    if to.is_file() && matches(to)? {
        println!("already downloaded and verified");
        return Ok(());
    }
    println!("downloading {} ({} bytes)", c.url, c.bytes);
    let part = to.with_extension("part");
    let args = ["-sSL", "--fail", "--retry", "3", "-o", &part.display().to_string(), c.url];
    run(&system_tool("curl.exe"), &args, 7200)?;
    std::fs::rename(&part, to).map_err(|e| e.to_string())?;
    if !matches(to)? {
        let _ = std::fs::remove_file(to);
        return Err("checksum does not match the pinned value; the file was deleted".into());
    }
    println!("checksum verified");
    Ok(())
}

fn unzip(zip: &Path, dest: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    run(&system_tool("tar.exe"), &["-xf", &zip.display().to_string(), "-C", &dest.display().to_string()], 3600).map(|_| ())
}

/// Sparse file banao (NTFS: sirf likhe hue blocks jagah lete hain), phir ext4 format.
fn make_ext4(path: &Path, bytes: u64, label: &str, extra: &[&str]) -> Result<(), String> {
    let f = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let p = path.display().to_string();
    run(&system_tool("fsutil.exe"), &["sparse", "setflag", &p], 30)?;
    f.set_len(bytes).map_err(|e| e.to_string())?;
    drop(f);
    let mke2fs = find_in_sdk(MKE2FS).ok_or("mke2fs not found (install platform-tools first)")?;
    let mut args = vec!["-F", "-q", "-t", "ext4", "-b", "4096", "-L", label];
    args.extend_from_slice(extra);
    args.push(&p);
    run(&mke2fs, &args, 600).map(|_| ())
}

/// Khaali keys, cache aur data disk `dir` me.
fn make_data_disks(dir: &Path, image_dir: &Path) -> Result<(), String> {
    std::fs::copy(image_dir.join("encryptionkey.img"), dir.join("encryptionkey.raw")).map_err(|e| format!("keys: {e}"))?;
    make_ext4(&dir.join("cache.raw"), 69_206_016, "cache", &[])?;
    // Android khud format nahi karta (init_user0_failed); features Google emulator jaise.
    make_ext4(&dir.join("userdata.raw"), 16 << 30, "data", &["-O", "encrypt,project,quota,verity"])
}

/// Analysis phone ke saaf disks, pehli baar par banate hain. Temp folder + rename: adhoora set kabhi use na ho.
pub(crate) fn ensure_analysis_disks(dir: &Path, image_dir: &Path) -> Result<(), String> {
    if dir.is_dir() {
        return Ok(());
    }
    let tmp = dir.with_extension("tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    make_data_disks(&tmp, image_dir)?;
    std::fs::rename(&tmp, dir).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Naye phone ke disks. Maujooda phone ko kabhi overwrite nahi karta.
fn create_phone(s: &Settings) -> Result<(), String> {
    let image = find_in_sdk(IMAGE).ok_or("install the Android image first")?;
    let image_dir = image.parent().ok_or("bad image path")?;
    let d = s.disks();
    if d.join("userdata.raw").exists() {
        return Err(format!("a phone already exists in {}; not touching it", d.display()));
    }
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    println!("copying the system disk (8.6 GB)");
    std::fs::copy(&image, d.join("system.raw")).map_err(|e| format!("system disk: {e}"))?;
    println!("formatting data and cache disks");
    make_data_disks(&d, image_dir)?;
    println!("first boot (about 2 minutes) to make the system disk writable");
    // `adb remount` pehli baar overlay on karta hai aur ek restart maangta hai.
    for pass in 0..2 {
        let adb = launcher::ensure_phone_with(s, false)?;
        let out = adb.run_secs(&["remount"], 180).unwrap_or_else(|e| e);
        println!("{}", out.trim());
        launcher::stop_phone_and_wait()?;
        if pass == 0 && !out.to_ascii_lowercase().contains("reboot") {
            break;
        }
    }
    println!("phone created");
    Ok(())
}

fn git_bash() -> Result<PathBuf, String> {
    ["ProgramFiles", "ProgramW6432", "LOCALAPPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .flat_map(|p| [PathBuf::from(&p).join("Git/bin/bash.exe"), PathBuf::from(&p).join("Programs/Git/bin/bash.exe")])
        .find(|p| p.is_file())
        .ok_or_else(|| "this step needs Git for Windows (https://git-scm.com)".into())
}

fn install_arm(s: &Settings, zip: &Path) -> Result<(), String> {
    let bash = git_bash()?;
    let script = project_dir().join("scripts").join("arm-install.sh");
    if !script.is_file() {
        return Err(format!("{} not found", script.display()));
    }
    let adb = find_in_sdk(ADB).ok_or("install platform-tools first")?;
    let sdk = adb.parent().and_then(Path::parent).ok_or("bad adb path")?.to_path_buf();
    launcher::ensure_phone_with(s, false)?;
    let mut c = Command::new(bash);
    c.arg(&script)
        .arg("--install")
        .arg(zip)
        .env("SARVADRISHTI_NO_RESTART", "1")
        // Zip se nikala hua folder repo jaisa nahi hota: script ko asli disks folder aur engine batao.
        .env("SARVADRISHTI_DISKS", s.disks())
        .env("SARVADRISHTI_BIN", std::env::current_exe().map_err(|e| e.to_string())?)
        .env("ANDROID_SDK_ROOT", sdk)
        .env("SARVADRISHTI_ADB_PORT", launcher::port().to_string());
    let out = run_with_timeout(c, None, 900)?;
    print!("{}", String::from_utf8_lossy(&out.stdout));
    if !out.status.success() {
        return Err(format!("ARM install failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    launcher::stop_phone_and_wait()?;
    std::fs::write(s.disks().join("arm-translation.installed"), "libndk_translation\n").map_err(|e| e.to_string())?;
    println!("ARM support installed; it is active the next time the phone starts");
    Ok(())
}

pub fn install(id: &str, yes: bool) -> Result<(), String> {
    let c = COMPONENTS.iter().find(|c| c.id == id).ok_or_else(|| format!("unknown component {id}"))?;
    let s = Settings::load();
    if installed(c.id, &s) {
        println!("{} is already installed", c.name);
        return Ok(());
    }
    println!("{}\n  from   : {}\n  size   : {} bytes\n  licence: {}", c.name, c.from, c.bytes, c.licence);
    if !yes {
        eprint!("Install it? [y/N] ");
        let mut a = String::new();
        std::io::stdin().read_line(&mut a).map_err(|e| e.to_string())?;
        if !a.trim().eq_ignore_ascii_case("y") {
            return Err("not installed (no consent)".into());
        }
    }
    if c.id == "phone" {
        return create_phone(&s);
    }
    let downloads = project_dir().join("runtime").join("downloads");
    std::fs::create_dir_all(&downloads).map_err(|e| e.to_string())?;
    let zip = downloads.join(c.url.rsplit('/').next().unwrap_or("download.zip"));
    download(c, &zip)?;
    let sdk = project_dir().join("runtime").join("sdk");
    match c.id {
        // Google zips apna top folder laate hain (platform-tools/, emulator/, x86_64/).
        "platform-tools" | "emulator" => unzip(&zip, &sdk)?,
        "android-image" => unzip(&zip, &sdk.join("system-images").join("android-33").join("google_apis"))?,
        "scrcpy" => unzip(&zip, &project_dir().join("local-assets").join("scrcpy"))?,
        "arm" => return install_arm(&s, &zip),
        _ => return Err("no installer".into()),
    }
    if !installed(c.id, &s) {
        return Err("unpacked, but the expected files are missing".into());
    }
    println!("installed {}", c.name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_download_is_https_pinned_and_sized() {
        for c in COMPONENTS.iter().filter(|c| !c.url.is_empty()) {
            assert!(c.url.starts_with("https://"), "{}", c.id);
            let len = if c.hash.0 == "SHA1" { 40 } else { 64 };
            assert!(c.hash.1.len() == len && c.hash.1.chars().all(|x| x.is_ascii_hexdigit()), "{}", c.id);
            assert!(c.bytes > 1_000_000, "{}", c.id);
        }
        assert!(COMPONENTS.iter().any(|c| c.id == "arm" && !c.required), "ARM translator is opt-in");
    }

    #[test]
    fn certutil_output_is_parsed_with_or_without_spaces() {
        let a = "SHA1 hash of x:\r\n7fea85bc18d0480bc81d3603952d666f49496e5a\r\nCertUtil: -hashfile command completed successfully.\r\n";
        assert_eq!(parse_certutil(a).as_deref(), Some("7fea85bc18d0480bc81d3603952d666f49496e5a"));
        let b = "SHA1 hash of x:\r\n7f ea 85 bc 18 d0 48 0b c8 1d 36 03 95 2d 66 6f 49 49 6e 5a\r\n";
        assert_eq!(parse_certutil(b).as_deref(), Some("7fea85bc18d0480bc81d3603952d666f49496e5a"));
        assert!(parse_certutil("CertUtil: error").is_none());
    }

    #[test]
    fn status_lists_every_component() {
        let j = status_json();
        for c in &COMPONENTS {
            assert!(j.contains(&format!("\"id\":\"{}\"", c.id)), "{}", c.id);
        }
    }
}
