//! `sarvadrishti boot` ka recording wiring (step 2): run folder, console lines -> events, per-second
//! counters, serial/milestones, RAM dumps + strings, aur `sarvadrishti watch` client.
//! Recorder khud `sarvadrishti-trace` crate me hai; yahan sirf VMM-specific glue.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use sarvadrishti_hv::Exit;
use sarvadrishti_trace::live::is_live_run;
use sarvadrishti_trace::{Recorder, V};

static CURRENT: OnceLock<Recorder> = OnceLock::new();

/// Process ka active run (crash handler bhi isi me likhta hai).
pub fn set_current(rec: &Recorder) {
    let _ = CURRENT.set(rec.clone());
}
pub fn current() -> Option<&'static Recorder> {
    CURRENT.get()
}

/// pcap timestamps ke liye wall-clock (Unix epoch se). Wireshark asli time dikhata hai aur
/// App Focus apne socket observations ko packets se mila sakta hai.
pub fn wall_now() -> std::time::Duration {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default()
}

/// Runs root: user settings ke data folder me (`<data_dir>\runs`).
pub fn default_runs_dir() -> PathBuf {
    sarvadrishti_trace::settings::Settings::load().runs_dir()
}

/// Console line ko bhi event banao. `label : value` format ho to `name=label`, `value` field.
#[track_caller]
pub fn log_line(rec: &Recorder, text: &str) {
    let t = text.trim_end();
    if t.is_empty() {
        return;
    }
    match t.split_once(" : ") {
        Some((k, v)) if !k.trim().is_empty() && k.len() <= 40 => {
            rec.event("log", k.trim(), &[("value", V::from(v.trim()))]);
        }
        _ => rec.event("log", "text", &[("text", V::from(t))]),
    }
}

/// `println!` + event. Format bilkul println jaisa.
#[macro_export]
macro_rules! say {
    ($rec:expr) => {{
        println!();
    }};
    ($rec:expr, $($a:tt)*) => {{
        let __line = format!($($a)*);
        println!("{}", __line);
        $crate::record::log_line(&$rec, &__line);
    }};
}

pub const EXIT_KINDS: [&str; 10] =
    ["halt", "io_port", "memory", "cpuid", "msr", "interrupt_window", "canceled", "unsupported", "other", "serial_io"];

pub fn exit_kind(e: &Exit) -> usize {
    match e {
        Exit::Halt => 0,
        Exit::IoPort { port, .. } if (0x3f8..=0x3ff).contains(port) => 9,
        Exit::IoPort { .. } => 1,
        Exit::Memory { .. } => 2,
        Exit::Cpuid { .. } => 3,
        Exit::Msr { .. } => 4,
        Exit::InterruptWindow => 5,
        Exit::Canceled => 6,
        Exit::Unsupported(_) => 7,
        Exit::Other(_) => 8,
    }
}

/// Har exit kind ka count; `take_delta` pichle snapshot se farq deta hai.
#[derive(Default)]
pub struct ExitCounts {
    pub total: [u64; EXIT_KINDS.len()],
    last: [u64; EXIT_KINDS.len()],
}

impl ExitCounts {
    pub fn bump(&mut self, e: &Exit) {
        self.total[exit_kind(e)] += 1;
    }
    pub fn take_delta(&mut self) -> [u64; EXIT_KINDS.len()] {
        let mut d = [0; EXIT_KINDS.len()];
        for i in 0..d.len() {
            d[i] = self.total[i] - self.last[i];
        }
        self.last = self.total;
        d
    }
}

/// Is process ka (CPU time in 100 ns, working set bytes). Windows ke asli counters.
#[cfg(windows)]
pub fn process_metrics() -> Option<(u64, u64)> {
    #[repr(C)]
    #[derive(Default)]
    struct Pmc {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        qpp: usize,
        qp: usize,
        qpnp: usize,
        qnp: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(h: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        fn K32GetProcessMemoryInfo(h: isize, pmc: *mut Pmc, cb: u32) -> i32;
    }
    let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
    let mut pmc = Pmc { cb: std::mem::size_of::<Pmc>() as u32, ..Default::default() };
    // SAFETY: pseudo-handle + valid out pointers.
    unsafe {
        let h = GetCurrentProcess();
        if GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) == 0 {
            return None;
        }
        if K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb) == 0 {
            return None;
        }
    }
    Some((k + u, pmc.working_set as u64))
}

#[cfg(not(windows))]
pub fn process_metrics() -> Option<(u64, u64)> {
    None
}

/// `path` wali drive par free bytes (caller ke liye available).
#[cfg(windows)]
pub fn free_disk_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let w: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let (mut a, mut t, mut f) = (0u64, 0u64, 0u64);
    // SAFETY: NUL-terminated path, valid out pointers.
    (unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut a, &mut t, &mut f) } != 0).then_some(a)
}

#[cfg(not(windows))]
pub fn free_disk_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Kernel serial ka tap: naye bytes `serial.txt` me, har poori line ek `serial` event, aur
/// pehchaane hue boot milestones ek baar `milestone` event.
pub struct SerialTap {
    file: Option<std::fs::File>,
    offset: usize,
    partial: Vec<u8>,
    seen: [bool; MILESTONES.len()],
}

/// (serial text ka tukda, milestone naam) — kernel ke asli boot messages.
/// Android ne boot poora kiya (init ka `sys.boot_completed=1` action). Boot overlay isi par hatta hai;
/// serial console se padha jaata hai, isliye adb polling ki zaroorat nahi (wo boot me ANR deti thi).
static BOOT_COMPLETED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Launcher sach me top par aa gaya (ya intezaar ka waqt khatam). `readywatch` set karta hai.
static LAUNCHER_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_launcher_ready() {
    LAUNCHER_READY.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Boot overlay hatane ki shart: boot_completed AUR launcher ready.
pub fn android_ready() -> bool {
    android_boot_completed() && LAUNCHER_READY.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn android_boot_completed() -> bool {
    BOOT_COMPLETED.load(std::sync::atomic::Ordering::Relaxed)
}

const MILESTONES: [(&str, &str); 5] = [
    ("Linux version", "kernel_started"),
    ("Run /init as init process", "init_started"),
    ("Freeing unused kernel", "kernel_init_done"),
    ("init: Service 'zygote'", "zygote_seen"),
    ("processing action (sys.boot_completed=1)", "android_boot_completed"),
];

impl SerialTap {
    pub fn new(rec: &Recorder) -> Self {
        let file = match std::fs::File::create(rec.path("serial.txt")) {
            Ok(f) => Some(f),
            Err(e) => {
                rec.event("error", "serial_file", &[("error", V::from(e.to_string()))]);
                None
            }
        };
        SerialTap { file, offset: 0, partial: Vec::new(), seen: [false; MILESTONES.len()] }
    }

    pub fn pump(&mut self, rec: &Recorder, out: &[u8]) {
        if out.len() <= self.offset {
            return;
        }
        let new = &out[self.offset..];
        self.offset = out.len();
        if let Some(f) = &mut self.file {
            let _ = f.write_all(new);
        }
        for &b in new {
            if b == b'\n' {
                let line = String::from_utf8_lossy(&self.partial).trim_end_matches('\r').to_string();
                self.partial.clear();
                for (i, (needle, name)) in MILESTONES.iter().enumerate() {
                    if !self.seen[i] && line.contains(needle) {
                        self.seen[i] = true;
                        if *name == "android_boot_completed" {
                            BOOT_COMPLETED.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        rec.event("milestone", name, &[("serial", V::from(line.as_str()))]);
                    }
                }
                rec.event("serial", "line", &[("text", V::from(line))]);
            } else if self.partial.len() < 4096 {
                self.partial.push(b);
            }
        }
    }
}

/// Guest RAM snapshot do hisson me, taaki phone na jame:
/// 1. `ram.snapshot` (VM ruka hua, ~3 s / 3 GB): RAM jaisi hai waisi `ram-<tag>.bin` me.
/// 2. `ram.extract` (background thread jab `background`, VM chalta rehta hai): usi file se
///    `strings-<tag>.txt` (saari ASCII + UTF-16LE strings) aur `dex-<tag>.txt`.
///
/// `keep_bin = false` (`--no-ram-dump`): extraction ke baad `.bin` delete. Pehle live RAM se
/// seedha strings nikalte the — 3 GB par ~15 s freeze aur Android ANR (2026-12-02 measured).
pub fn ram_dump(
    rec: &Recorder,
    ram: &[u8],
    tag: &str,
    keep_bin: bool,
    background: bool,
) -> Option<std::thread::JoinHandle<()>> {
    let mut sp = rec.span("ram.snapshot");
    sp.set("tag", tag);
    sp.set("ram_bytes", ram.len() as u64);
    let bin = rec.path(&format!("ram-{tag}.bin"));
    // Disk guard: RAM + 1 GiB margin na ho to dump skip — disk bharna phone tod sakta hai.
    let need = ram.len() as u64 + (1 << 30);
    if let Some(free) = free_disk_bytes(rec.dir()).filter(|f| *f < need) {
        rec.event("skip", "ram_dump", &[("reason", V::from("low disk")), ("free", V::U(free)), ("need", V::U(need))]);
        sp.fail("low disk");
        return None;
    }
    if let Err(e) = std::fs::write(&bin, ram) {
        sp.fail(format!("write {}: {e}", bin.display()));
        return None;
    }
    rec.touch("file", &bin.display().to_string(), "write", ram.len() as u64);
    sp.end();
    rec.flush();
    let (r, t) = (rec.clone(), tag.to_string());
    let job = move || extract_from_bin(&r, &bin, &t, keep_bin);
    if background {
        match std::thread::Builder::new().name(format!("ram-extract-{tag}")).spawn(job) {
            Ok(h) => Some(h),
            Err(e) => {
                rec.event("error", "ram_extract_thread", &[("error", V::from(e.to_string()))]);
                None
            }
        }
    } else {
        job();
        None
    }
}

/// Snapshot file se strings + DEX. File read-only map hoti hai (RAM commit nahi hoti).
fn extract_from_bin(rec: &Recorder, bin: &Path, tag: &str, keep_bin: bool) {
    let mut sp = rec.span("ram.extract");
    sp.set("tag", tag);
    let map = match ReadMap::open(bin) {
        Ok(m) => m,
        Err(e) => {
            sp.fail(format!("map {}: {e}", bin.display()));
            return;
        }
    };
    extract_core(rec, map.bytes(), tag, &mut sp);
    drop(map);
    if !keep_bin {
        match std::fs::remove_file(bin) {
            Ok(()) => rec.event("cleanup", "ram_bin_removed", &[("reason", V::from("--no-ram-dump"))]),
            Err(e) => sp.fail(format!("remove {}: {e}", bin.display())),
        }
    }
    sp.end();
    rec.flush();
}

/// End-of-run dump: VM ruka hua hai, isliye strings seedha live RAM se (3 GB file likh kar
/// dobara padhne me ~60 s lagte the). Raw `.bin` sirf `write_bin` (`--ram-dump-at-exit`) par.
pub fn ram_final(rec: &Recorder, ram: &[u8], write_bin: bool) {
    if write_bin {
        let _ = ram_dump(rec, ram, "final", true, false);
        return;
    }
    let mut sp = rec.span("ram.extract");
    sp.set("tag", "final");
    sp.set("source", "live_ram");
    extract_core(rec, ram, "final", &mut sp);
    sp.end();
    rec.flush();
}

/// Strings (ASCII + UTF-16LE) aur DEX headers `ram` slice se files me.
fn extract_core(rec: &Recorder, ram: &[u8], tag: &str, sp: &mut sarvadrishti_trace::Span) {
    let sp_path = rec.path(&format!("strings-{tag}.txt"));
    match std::fs::File::create(&sp_path) {
        Ok(f) => {
            let mut w = std::io::BufWriter::with_capacity(1 << 20, f);
            match sarvadrishti_hv::mem_carve::write_all_strings(ram, 6, 4096, &mut w).and_then(|t| w.flush().map(|_| t)) {
                Ok(t) => {
                    sp.set("strings_ascii", t.ascii);
                    sp.set("strings_utf16", t.utf16);
                    sp.set("strings_truncated", t.truncated);
                    let size = std::fs::metadata(&sp_path).map(|m| m.len()).unwrap_or(0);
                    rec.touch("file", &sp_path.display().to_string(), "write", size);
                }
                Err(e) => sp.fail(format!("strings: {e}")),
            }
        }
        Err(e) => sp.fail(format!("create strings file: {e}")),
    }
    let dex = sarvadrishti_hv::mem_carve::carve_dex_headers(ram, usize::MAX);
    let body: String = dex.iter().map(|d| format!("{:#010x}\t{}\n", d.offset, d.file_size)).collect();
    let dex_path = rec.path(&format!("dex-{tag}.txt"));
    match std::fs::write(&dex_path, &body) {
        Ok(()) => rec.touch("file", &dex_path.display().to_string(), "write", body.len() as u64),
        Err(e) => sp.fail(format!("dex file: {e}")),
    }
    sp.set("dex_headers", dex.len() as u64);
}

/// Read-only file view. Windows: memory-mapped (3 GB file bhi heap me copy nahi hoti).
struct ReadMap {
    #[cfg(windows)]
    view: *const u8,
    #[cfg(windows)]
    len: usize,
    #[cfg(windows)]
    handles: (isize, isize),
    #[cfg(not(windows))]
    data: Vec<u8>,
}

impl ReadMap {
    #[cfg(windows)]
    fn open(path: &Path) -> std::io::Result<ReadMap> {
        use std::os::windows::io::IntoRawHandle;
        extern "system" {
            fn CreateFileMappingW(f: isize, sa: *const u8, prot: u32, hi: u32, lo: u32, name: *const u16) -> isize;
            fn MapViewOfFile(m: isize, access: u32, hi: u32, lo: u32, n: usize) -> *const u8;
        }
        const PAGE_READONLY: u32 = 0x02;
        const FILE_MAP_READ: u32 = 0x04;
        let file = std::fs::File::open(path)?;
        let len = file.metadata()?.len() as usize;
        if len == 0 {
            return Err(std::io::Error::other("empty snapshot"));
        }
        let fh = file.into_raw_handle() as isize;
        // SAFETY: valid file handle; read-only mapping of the whole file.
        let mh = unsafe { CreateFileMappingW(fh, std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null()) };
        if mh == 0 {
            close_handle(fh);
            return Err(std::io::Error::last_os_error());
        }
        let view = unsafe { MapViewOfFile(mh, FILE_MAP_READ, 0, 0, 0) };
        if view.is_null() {
            let e = std::io::Error::last_os_error();
            close_handle(mh);
            close_handle(fh);
            return Err(e);
        }
        Ok(ReadMap { view, len, handles: (fh, mh) })
    }

    #[cfg(not(windows))]
    fn open(path: &Path) -> std::io::Result<ReadMap> {
        Ok(ReadMap { data: std::fs::read(path)? })
    }

    fn bytes(&self) -> &[u8] {
        #[cfg(windows)]
        // SAFETY: view `len` bytes ka valid read-only mapping hai jab tak self zinda hai.
        return unsafe { std::slice::from_raw_parts(self.view, self.len) };
        #[cfg(not(windows))]
        return &self.data;
    }
}

#[cfg(windows)]
fn close_handle(h: isize) {
    extern "system" {
        fn CloseHandle(h: isize) -> i32;
    }
    unsafe { CloseHandle(h) };
}

#[cfg(windows)]
impl Drop for ReadMap {
    fn drop(&mut self) {
        extern "system" {
            fn UnmapViewOfFile(p: *const u8) -> i32;
        }
        // SAFETY: view MapViewOfFile se aaya; ek hi baar unmap.
        unsafe { UnmapViewOfFile(self.view) };
        close_handle(self.handles.1);
        close_handle(self.handles.0);
    }
}

// SAFETY: read-only mapping; koi mutation nahi, thread ke beech move safe.
#[cfg(windows)]
unsafe impl Send for ReadMap {}

/// `run.json`: discovery ke liye (Control Center / `sarvadrishti watch`).
pub fn write_run_json(rec: &Recorder, args: &[String]) {
    let mut s = String::from("{\"run\":");
    sarvadrishti_trace::json::escape_into(&mut s, rec.run_id());
    s.push_str(&format!(",\"pid\":{},\"version\":", std::process::id()));
    sarvadrishti_trace::json::escape_into(&mut s, env!("CARGO_PKG_VERSION"));
    s.push_str(&format!(",\"started_unix_ms\":{},\"args\":[", sarvadrishti_trace::runid::unix_ms()));
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        sarvadrishti_trace::json::escape_into(&mut s, a);
    }
    s.push_str("]}\n");
    let p = rec.path("run.json");
    match std::fs::write(&p, &s) {
        Ok(()) => rec.touch("file", &p.display().to_string(), "write", s.len() as u64),
        Err(e) => rec.event("error", "run_json", &[("error", V::from(e.to_string()))]),
    }
}

/// Ek run folder: naam (sortable = purana pehle), size bytes, abhi chal raha hai?
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunInfo {
    pub name: String,
    pub bytes: u64,
    pub live: bool,
}

/// Kaunse runs hatane hain taaki `keep_bytes` ke andar aa jaye. Sabse purane pehle; chalte hue
/// (live) runs kabhi nahi, aur `protect` (naya run jo abhi ban raha hai) bhi nahi.
pub fn runs_to_prune(runs: &[RunInfo], keep_bytes: u64, protect: &str) -> Vec<String> {
    let mut total: u64 = runs.iter().map(|r| r.bytes).sum();
    let mut sorted: Vec<&RunInfo> = runs.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let mut out = Vec::new();
    for r in sorted {
        if total <= keep_bytes {
            break;
        }
        if r.live || r.name == protect {
            continue;
        }
        total -= r.bytes;
        out.push(r.name.clone());
    }
    out
}

fn dir_bytes(p: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                stack.push(e.path());
            } else {
                total += m.len();
            }
        }
    }
    total
}

/// Naya run shuru hone se pehle purane runs hatao (cap `max_gb`; 0 = band). Har hata hua run
/// event me. Sirf `<root>/<naam>` folders jinme `run.json` hai (dusri cheezein kabhi nahi).
pub fn prune_runs(rec: &Recorder, root: &Path, max_gb: u64) {
    if max_gb == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(root) else { return };
    let mut runs = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() || !p.join("run.json").is_file() {
            continue;
        }
        let live = is_live_run(&p);
        runs.push(RunInfo { name: e.file_name().to_string_lossy().into_owned(), bytes: dir_bytes(&p), live });
    }
    let total: u64 = runs.iter().map(|r| r.bytes).sum();
    let victims = runs_to_prune(&runs, max_gb << 30, rec.run_id());
    rec.event(
        "cleanup",
        "runs_scan",
        &[("runs", V::U(runs.len() as u64)), ("total_bytes", V::U(total)), ("cap_gb", V::U(max_gb)), ("to_delete", V::U(victims.len() as u64))],
    );
    for v in victims {
        let bytes = runs.iter().find(|r| r.name == v).map_or(0, |r| r.bytes);
        match std::fs::remove_dir_all(root.join(&v)) {
            Ok(()) => rec.event("cleanup", "run_deleted", &[("run", V::from(v.as_str())), ("bytes", V::U(bytes))]),
            Err(e) => rec.event("error", "run_delete", &[("run", V::from(v.as_str())), ("error", V::from(e.to_string()))]),
        }
    }
}

/// `sarvadrishti watch [--runs-dir D] [--run ID] [--dump]`: chal rahe run ke live channel se lines print.
pub fn cmd_watch(args: &[String]) -> Result<(), String> {
    let mut root = default_runs_dir();
    let mut run: Option<String> = None;
    let mut dump = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--runs-dir" => {
                i += 1;
                root = PathBuf::from(args.get(i).ok_or("--runs-dir needs a path")?);
            }
            "--run" => {
                i += 1;
                run = Some(args.get(i).ok_or("--run needs an id")?.clone());
            }
            "--dump" => dump = true,
            other => return Err(format!("unknown flag {other}")),
        }
        i += 1;
    }
    let dir = match run {
        Some(r) => root.join(r),
        None => latest_live_run(&root)?,
    };
    let sock = dir.join("live.sock");
    let mut c = sarvadrishti_trace::channel::Client::connect(&sock).map_err(|e| format!("connect {}: {e}", sock.display()))?;
    eprintln!("watching {}", dir.display());
    if dump {
        c.send_line("dump").map_err(|e| e.to_string())?;
    }
    while let Some(line) = c.read_line().map_err(|e| e.to_string())? {
        println!("{line}");
    }
    Ok(())
}

/// `sarvadrishti focus <pkg> | --apk <path> | --off | --dump [--run ID] [--runs-dir D]`: chalte phone ko
/// App Focus command bhejo aur uska nateeja (span_end / error) aane tak events dikhao.
pub fn cmd_focus(args: &[String]) -> Result<(), String> {
    let mut root = default_runs_dir();
    let mut run: Option<String> = None;
    let mut command: Option<(String, &'static str)> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--runs-dir" => {
                i += 1;
                root = PathBuf::from(args.get(i).ok_or("--runs-dir needs a path")?);
            }
            "--run" => {
                i += 1;
                run = Some(args.get(i).ok_or("--run needs an id")?.clone());
            }
            "--off" => command = Some(("unfocus".into(), "focus.stop")),
            "--dump" => command = Some(("focus-dump".into(), "focus.app_dump")),
            "--filediff" => command = Some(("filediff".into(), "decoy.filediff")),
            "--apk" => {
                i += 1;
                let p = std::fs::canonicalize(args.get(i).ok_or("--apk needs a path")?).map_err(|e| format!("--apk: {e}"))?;
                // Windows canonical path ka `\\?\` prefix adb ko nahi chahiye.
                let p = p.display().to_string().trim_start_matches(r"\\?\").to_string();
                command = Some((format!("focus-apk {p}"), "focus.start"));
            }
            p if !p.starts_with("--") => {
                if !crate::focus::valid_package(p) {
                    return Err(format!("not a valid package name: {p}"));
                }
                command = Some((format!("focus {p}"), "focus.start"));
            }
            other => return Err(format!("unknown flag {other}")),
        }
        i += 1;
    }
    let (line, done_span) = command.ok_or("usage: sarvadrishti focus <package> | --apk <path> | --off | --dump")?;
    let dir = match run {
        Some(r) => root.join(r),
        None => latest_live_run(&root)?,
    };
    let sock = dir.join("live.sock");
    let mut c = sarvadrishti_trace::channel::Client::connect(&sock).map_err(|e| format!("connect {}: {e}", sock.display()))?;
    c.send_line(&line).map_err(|e| e.to_string())?;
    let done = format!(r#""kind":"span_end","name":"{done_span}""#);
    // Replay (purani history) ko `replay_end` marker tak chhodo; uske baad ki lines hamare command ki hain.
    let mut live = false;
    while let Some(l) = c.read_line().map_err(|e| e.to_string())? {
        if !live {
            live = l.contains(r#""name":"replay_end""#);
            continue;
        }
        if l.contains(r#""kind":"focus"#) || l.contains(r#""name":"focus."#) || l.contains(r#""kind":"error""#) {
            println!("{l}");
        }
        if l.contains(&done) {
            return if l.contains(r#""status":"ok""#) { Ok(()) } else { Err("focus command failed (see event above)".into()) };
        }
    }
    Err("channel closed before the command finished".into())
}

/// Chalta hua run jiska `live.sock` hai aur jiska process (run.json ka pid) zinda hai. Ek se zyada
/// phones chal rahe hon to andaza nahi lagate (galat phone par `focus --off` ho jaata tha) —
/// error me sab ids dikhate hain; `--run <id>` do. Crash se bacha stale socket ginti me nahi.
fn latest_live_run(root: &Path) -> Result<PathBuf, String> {
    let mut live: Vec<String> = Vec::new();
    for e in std::fs::read_dir(root).map_err(|e| format!("read {}: {e}", root.display()))?.flatten() {
        let p = e.path();
        if is_live_run(&p) {
            live.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    live.sort();
    match pick_live_run(&live) {
        Ok(name) => Ok(root.join(name)),
        Err(e) => Err(format!("{e} (under {})", root.display())),
    }
}

/// Live runs me se ek chuno: sirf tab jab ek hi ho.
pub fn pick_live_run(live: &[String]) -> Result<String, String> {
    match live {
        [] => Err("no running sarvadrishti".into()),
        [one] => Ok(one.clone()),
        many => Err(format!("{} phones are running ({}); pick one with --run <id>", many.len(), many.join(", "))),
    }
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_lines_become_structured_events() {
        let root = std::env::temp_dir().join(format!("sarvadrishti-rec-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let rec = Recorder::create_with_id(&root, "R", sarvadrishti_trace::Level::Normal).unwrap();
        log_line(&rec, "memory                 : 2048 MiB");
        log_line(&rec, "wall-clock budget (5 s) exhausted");
        let mut tap = SerialTap::new(&rec);
        tap.pump(&rec, b"[ 0.0] Linux version 5.15\n[ 1.0] Run /init as init process\npart");
        rec.flush();
        let ev = std::fs::read_to_string(rec.path("events.jsonl")).unwrap();
        assert!(ev.contains(r#""kind":"log","name":"memory""#) && ev.contains(r#""value":"2048 MiB""#), "{ev}");
        assert!(ev.contains(r#""name":"text""#));
        assert!(ev.contains(r#""kind":"milestone","name":"kernel_started""#));
        assert!(ev.contains(r#""kind":"milestone","name":"init_started""#));
        assert_eq!(ev.matches(r#""kind":"serial""#).count(), 2, "partial line waits for its newline");
        drop(tap);
        let serial = std::fs::read_to_string(rec.path("serial.txt")).unwrap();
        assert!(serial.ends_with("part"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pruning_removes_oldest_finished_runs_first_and_never_live_or_new_ones() {
        let r = |n: &str, gb: u64, live: bool| RunInfo { name: n.into(), bytes: gb << 30, live };
        let runs = vec![r("2026-1", 5, false), r("2026-2", 5, true), r("2026-3", 5, false), r("2026-4", 5, false), r("2026-5", 5, false)];
        // 25 GB, cap 12: 2026-1, 2026-3, 2026-4 jaate hain (live 2026-2 aur naya 2026-5 bachte hain).
        assert_eq!(runs_to_prune(&runs, 12 << 30, "2026-5"), ["2026-1", "2026-3", "2026-4"]);
        assert!(runs_to_prune(&runs, 100 << 30, "2026-5").is_empty(), "cap ke andar kuch nahi hatta");
        // Cap itna chhota ki sirf protected/live bachen: jo hata sakte hain wahi hatte hain.
        assert_eq!(runs_to_prune(&runs, 0, "2026-5"), ["2026-1", "2026-3", "2026-4"]);
    }

    #[test]
    fn prune_deletes_only_run_folders_over_the_cap() {
        let root = std::env::temp_dir().join(format!("sarvadrishti-prune-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for n in ["A-old", "B-mid"] {
            let d = root.join(n);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("run.json"), "{}").unwrap();
            std::fs::write(d.join("ram.bin"), vec![0u8; 1 << 20]).unwrap();
        }
        let other = root.join("not-a-run");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("keep.txt"), "x").unwrap();
        let rec = Recorder::create_with_id(&root, "Z-new", sarvadrishti_trace::Level::Normal).unwrap();
        std::fs::write(rec.path("run.json"), "{}").unwrap();
        // 1 GB cap ke andar sab: kuch nahi hatta.
        prune_runs(&rec, &root, 1);
        assert!(root.join("A-old").exists() && root.join("B-mid").exists());
        // Chhota cap simulate: runs_to_prune se (cap bytes me) — folder-level hatana alag test me.
        let runs = vec![RunInfo { name: "A-old".into(), bytes: 2 << 20, live: false }, RunInfo { name: "B-mid".into(), bytes: 2 << 20, live: false }];
        assert_eq!(runs_to_prune(&runs, 3 << 20, "Z-new"), ["A-old"]);
        assert!(other.join("keep.txt").exists(), "non-run folders are never touched");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn with_several_phones_running_the_cli_refuses_to_guess() {
        assert_eq!(pick_live_run(&["a".into()]).unwrap(), "a");
        assert!(pick_live_run(&[]).unwrap_err().contains("no running"));
        let e = pick_live_run(&["a".into(), "b".into()]).unwrap_err();
        assert!(e.contains("2 phones") && e.contains("--run") && e.contains("a, b"), "{e}");
    }

    #[test]
    fn exit_deltas_reset_after_each_snapshot() {
        let mut c = ExitCounts::default();
        c.bump(&Exit::Halt);
        c.bump(&Exit::Halt);
        c.bump(&Exit::IoPort { port: 0x3f8, size: 1, is_write: true, rax: 0, instr_len: 1 });
        let d = c.take_delta();
        assert_eq!((d[0], d[9]), (2, 1));
        assert_eq!(c.take_delta()[0], 0);
    }

    #[test]
    fn ram_dump_writes_strings_and_dex_and_respects_no_bin() {
        let root = std::env::temp_dir().join(format!("sarvadrishti-dump-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let rec = Recorder::create_with_id(&root, "R", sarvadrishti_trace::Level::Normal).unwrap();
        let mut ram = vec![0u8; 4096];
        ram[64..80].copy_from_slice(b"http://c2.test/a");
        ram[512..520].copy_from_slice(b"dex\n035\0");
        ram[544..548].copy_from_slice(&4096u32.to_le_bytes());
        ram[548..552].copy_from_slice(&0x70u32.to_le_bytes());
        // Foreground, bin nahi rakhna: extraction ke baad .bin hat jaata hai.
        assert!(ram_dump(&rec, &ram, "t1", false, false).is_none());
        assert!(!rec.path("ram-t1.bin").exists());
        assert!(std::fs::read_to_string(rec.path("strings-t1.txt")).unwrap().contains("http://c2.test/a"));
        assert!(std::fs::read_to_string(rec.path("dex-t1.txt")).unwrap().starts_with("0x00000200\t4096"));
        // Background: snapshot turant, extraction thread me (VM ke liye freeze sirf snapshot ka).
        ram_dump(&rec, &ram, "t2", true, true).expect("background job").join().unwrap();
        assert_eq!(std::fs::read(rec.path("ram-t2.bin")).unwrap(), ram);
        assert!(std::fs::read_to_string(rec.path("strings-t2.txt")).unwrap().contains("http://c2.test/a"));
        rec.flush();
        let ev = std::fs::read_to_string(rec.path("events.jsonl")).unwrap();
        assert_eq!(ev.matches(r#""kind":"span_end","name":"ram.snapshot""#).count(), 2);
        assert_eq!(ev.matches(r#""name":"ram.extract""#).count(), 4);
        assert!(!ev.contains(r#""status":"error""#) && !ev.contains("abandoned"), "{ev}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
