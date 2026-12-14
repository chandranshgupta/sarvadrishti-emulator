//! App Focus: ek Android app chuno aur poora run usi par kendrit karo.
//!
//! - Network: guest firewall (`iptables -m owner`) baaki saare apps (uid 10000-19999) ka traffic
//!   rokta hai; focused app ke har socket ko `/proc/net/*` se uske uid ke saath attribute karte
//!   hain, aur unfocus par `net.pcap` se sirf usi app ke packets `net-<pkg>.pcap` me.
//! - Resources: background apps band (`am kill-all`), focused app ke processes ko CPU priority.
//! - Live: har second app ke processes, CPU %, RSS, naye connections — sab events me.
//! - Memory: `dump` par app ke main process ki private memory (heap, stack, anon, ashmem,
//!   /data mappings) region-wise, aur har region ki strings asli virtual address ke saath.
//!
//! Guest-assisted (adb root, userdebug image): commands ek alag worker thread me chalte hain,
//! VM loop kabhi block nahi hota. Parsers pure hain aur bina phone ke test hote hain.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;
use sarvadrishti_trace::{Recorder, V};

/// Android package name: `a.b_c.D9` jaisa, 1..=200 chars, kam se kam ek dot. Shell me jaata hai,
/// isliye sirf yahi characters (injection ka rasta nahi).
pub fn valid_package(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.contains('.')
        && !s.starts_with('.')
        && !s.ends_with('.')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
}

/// `/proc/<pid>/stat` -> utime + stime (clock ticks). `comm` me space/paren ho sakte hain,
/// isliye aakhri `)` ke baad se fields gino.
pub fn parse_stat_ticks(text: &str) -> Option<u64> {
    let rest = &text[text.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    // rest[0] = state (field 3); utime = field 14, stime = field 15.
    Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
}

/// `/proc/<pid>/status` -> VmRSS kB.
pub fn parse_rss_kb(text: &str) -> Option<u64> {
    text.lines().find(|l| l.starts_with("VmRSS:"))?.split_whitespace().nth(1)?.parse().ok()
}

/// `/proc/<pid>/maps` ki ek mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub start: u64,
    pub end: u64,
    pub perms: String,
    pub name: String,
}

pub fn parse_maps(text: &str) -> Vec<Region> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut it = line.splitn(6, char::is_whitespace);
        let (Some(range), Some(perms)) = (it.next(), it.next()) else { continue };
        let name = it.nth(3).unwrap_or("").trim().to_string();
        let Some((a, b)) = range.split_once('-') else { continue };
        let (Ok(start), Ok(end)) = (u64::from_str_radix(a, 16), u64::from_str_radix(b, 16)) else { continue };
        if end > start {
            out.push(Region { start, end, perms: perms.to_string(), name });
        }
    }
    out
}

/// Kaunsi regions dump hongi: sirf app ki apni memory. OS ki shared code files (/system, /apex,
/// /vendor, ...) har app me same hain — skip (reason ke saath). Har skip gina jaata hai.
pub fn dump_plan(regions: &[Region], max_region: u64, max_total: u64) -> (Vec<Region>, BTreeMap<&'static str, u64>) {
    let mut keep = Vec::new();
    let mut skipped: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut total = 0u64;
    for r in regions {
        let len = r.end - r.start;
        let n = r.name.as_str();
        let reason = if !r.perms.starts_with('r') {
            Some("not_readable")
        } else if n == "[vvar]" || n == "[vsyscall]" || n == "[vectors]" {
            Some("kernel_page")
        } else if ["/system/", "/apex/", "/vendor/", "/product/", "/system_ext/", "/odm/"].iter().any(|p| n.starts_with(p)) {
            Some("shared_os_file")
        } else if n.starts_with("/dev/") && !n.starts_with("/dev/ashmem") {
            Some("device_mapping")
        } else if len > max_region {
            Some("region_too_large")
        } else if total + len > max_total {
            Some("total_cap")
        } else {
            None
        };
        match reason {
            Some(why) => *skipped.entry(why).or_default() += 1,
            None => {
                total += len;
                keep.push(r.clone());
            }
        }
    }
    (keep, skipped)
}

/// Guest IP (sarvadrishti NAT): 10.0.2.15.
pub const GUEST_IP: [u8; 4] = [10, 0, 2, 15];

/// Focused app ke packets par guest firewall yeh DSCP lagata hai (mangle OUTPUT, owner match).
/// Host pcap/NAT me har packet par yeh dikhta hai — polling nahi, har chhota connection pakda
/// jaata hai. 41 = asli apps me kam dikhne wala value.
pub const FOCUS_DSCP: u8 = 41;

/// Ek IPv4 TCP/UDP frame ka flow: guest side ka (proto, port) aur remote (ip, port).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Flow {
    pub proto: u8,
    pub guest_port: u16,
    pub remote_ip: [u8; 4],
    pub remote_port: u16,
}

/// Frame ko parse karo: (flow, guest ne bheja?, DSCP). Sirf IPv4 TCP/UDP (sarvadrishti NAT IPv4 hai).
pub fn parse_flow(frame: &[u8]) -> Option<(Flow, bool, u8)> {
    if frame.len() < 14 + 20 || frame[12..14] != [0x08, 0x00] {
        return None;
    }
    let ip = &frame[14..];
    let ihl = ((ip[0] & 0x0f) as usize) * 4;
    let proto = ip[9];
    if ihl < 20 || (proto != 6 && proto != 17) || ip.len() < ihl + 4 {
        return None;
    }
    let l4 = &ip[ihl..];
    let (sp, dp) = (u16::from_be_bytes([l4[0], l4[1]]), u16::from_be_bytes([l4[2], l4[3]]));
    let dscp = ip[1] >> 2;
    if ip[12..16] == GUEST_IP {
        Some((Flow { proto, guest_port: sp, remote_ip: ip[16..20].try_into().ok()?, remote_port: dp }, true, dscp))
    } else if ip[16..20] == GUEST_IP {
        Some((Flow { proto, guest_port: dp, remote_ip: ip[12..16].try_into().ok()?, remote_port: sp }, false, dscp))
    } else {
        None
    }
}

/// `net.pcap` (classic LE, microseconds) se sirf focused app ka traffic: guest ke bheje packets
/// jin par `FOCUS_DSCP` laga hai, aur unke flows ke jawab (RX). Do pass: pehle marked flows
/// ikatthe, phir un flows ke saare packets (dono taraf) rakho.
pub fn filter_pcap(pcap: &[u8]) -> Result<(Vec<u8>, u64, u64), String> {
    if pcap.len() < 24 || pcap[..4] != 0xA1B2_C3D4u32.to_le_bytes() {
        return Err("not a little-endian microsecond pcap".into());
    }
    let records = |f: &mut dyn FnMut(&[u8], &[u8])| {
        let mut off = 24;
        while off + 16 <= pcap.len() {
            let incl = u32::from_le_bytes(pcap[off + 8..off + 12].try_into().unwrap()) as usize;
            let end = off + 16 + incl;
            if end > pcap.len() {
                break; // aakhri packet aadha likha (run chal raha) — chhod do
            }
            f(&pcap[off..end], &pcap[off + 16..end]);
            off = end;
        }
    };
    let mut flows: HashSet<Flow> = HashSet::new();
    records(&mut |_, frame| {
        if let Some((f, tx, dscp)) = parse_flow(frame) {
            if tx && dscp == FOCUS_DSCP {
                flows.insert(f);
            }
        }
    });
    let mut out = pcap[..24].to_vec();
    let (mut kept, mut total) = (0u64, 0u64);
    records(&mut |rec, frame| {
        total += 1;
        if parse_flow(frame).is_some_and(|(f, _, _)| flows.contains(&f)) {
            out.extend_from_slice(rec);
            kept += 1;
        }
    });
    Ok((out, kept, total))
}

/// Live tap: VM loop har guest TX frame yahan dikhata hai. Focus band ho to ek atomic load.
static TAP_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TAP_FLOWS: std::sync::Mutex<BTreeMap<Flow, (u64, u64)>> = std::sync::Mutex::new(BTreeMap::new());

fn tap_reset(on: bool) {
    if let Ok(mut f) = TAP_FLOWS.lock() {
        f.clear();
    }
    TAP_ON.store(on, std::sync::atomic::Ordering::SeqCst);
}

fn tap_flow_count() -> u64 {
    TAP_FLOWS.lock().map(|f| f.len() as u64).unwrap_or(0)
}

/// VM loop ke guest-TX path se call hota hai. Marked packet ka naya flow ho to `focus_conn` event.
pub fn observe_tx(rec: &Recorder, frame: &[u8]) {
    if !TAP_ON.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Some((flow, true, FOCUS_DSCP)) = parse_flow(frame) else { return };
    let Ok(mut flows) = TAP_FLOWS.lock() else { return };
    let e = flows.entry(flow).or_insert((0, 0));
    let first = e.0 == 0;
    e.0 += 1;
    e.1 += frame.len() as u64;
    if first {
        let ip = flow.remote_ip;
        rec.event(
            "focus_conn",
            "flow",
            &[
                ("proto", V::from(if flow.proto == 6 { "tcp" } else { "udp" })),
                ("local_port", V::U(flow.guest_port as u64)),
                ("remote", V::from(format!("{}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], flow.remote_port))),
            ],
        );
    }
}

/// `strings` output ke offsets ko region ke virtual address se jodo.
pub fn rebase_strings(text: &str, base: u64) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for line in text.lines() {
        let mut p = line.splitn(3, '\t');
        match (p.next(), p.next(), p.next()) {
            (Some(tag), Some(off), Some(rest)) => match u64::from_str_radix(off.trim_start_matches("0x"), 16) {
                Ok(o) => out.push_str(&format!("{tag}\t{:#014x}\t{rest}\n", base + o)),
                Err(_) => {
                    out.push_str(line);
                    out.push('\n');
                }
            },
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// Firewall: filter chain `sarvadrishti_focus` — focused uid allow, baaki saare app uids reject (system
/// uid < 10000: DNS resolver, netd, system_server chalta rehta hai taaki app ka DNS kaam kare).
/// Mangle chain `sarvadrishti_mark` — focused uid ke packets par `FOCUS_DSCP`; host pcap me attribution.
pub fn firewall_on_script(uid: u32) -> String {
    let mut s = String::new();
    for ipt in ["iptables", "ip6tables"] {
        s.push_str(&format!(
            "while {ipt} -D OUTPUT -j sarvadrishti_focus 2>/dev/null; do :; done; {ipt} -F sarvadrishti_focus 2>/dev/null; {ipt} -X sarvadrishti_focus 2>/dev/null; \
             {ipt} -N sarvadrishti_focus && {ipt} -A sarvadrishti_focus -m owner --uid-owner {uid} -j RETURN && \
             {ipt} -A sarvadrishti_focus -m owner --uid-owner 10000-19999 -j REJECT && {ipt} -I OUTPUT 1 -j sarvadrishti_focus && "
        ));
    }
    // IPv4 marking (sarvadrishti NAT IPv4 hai); v6 par fail ho to bhi focus chalta rahe.
    s.push_str(&format!(
        "while iptables -t mangle -D OUTPUT -j sarvadrishti_mark 2>/dev/null; do :; done; iptables -t mangle -F sarvadrishti_mark 2>/dev/null; iptables -t mangle -X sarvadrishti_mark 2>/dev/null; \
         iptables -t mangle -N sarvadrishti_mark && iptables -t mangle -A sarvadrishti_mark -m owner --uid-owner {uid} -j DSCP --set-dscp {FOCUS_DSCP} && \
         iptables -t mangle -I OUTPUT 1 -j sarvadrishti_mark && echo MARK_OK; "
    ));
    s.push_str("echo FW_OK");
    s
}

pub fn firewall_off_script() -> String {
    let mut s: String = ["iptables", "ip6tables"]
        .iter()
        .map(|i| format!("while {i} -D OUTPUT -j sarvadrishti_focus 2>/dev/null; do :; done; {i} -F sarvadrishti_focus 2>/dev/null; {i} -X sarvadrishti_focus 2>/dev/null; "))
        .collect();
    s.push_str("while iptables -t mangle -D OUTPUT -j sarvadrishti_mark 2>/dev/null; do :; done; iptables -t mangle -F sarvadrishti_mark 2>/dev/null; iptables -t mangle -X sarvadrishti_mark 2>/dev/null; ");
    s.push_str("echo FW_OFF");
    s
}

/// `dumpsys package packages` se sabse naya install/update kiya hua package (APK focus ke liye).
pub fn newest_package(dumpsys: &str) -> Option<String> {
    let mut cur: Option<String> = None;
    let mut best: Option<(String, String)> = None;
    for line in dumpsys.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Package [") {
            cur = rest.split(']').next().map(String::from);
        } else if let (Some(p), Some(ts)) = (&cur, t.strip_prefix("lastUpdateTime=")) {
            // `2026-12-02 00:30:01` — lexicographic order = time order.
            if best.as_ref().map_or(true, |(_, b)| ts > b.as_str()) {
                best = Some((p.clone(), ts.to_string()));
            }
        }
    }
    best.map(|(p, _)| p)
}

/// Worker ke commands (live channel / CLI se).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusCmd {
    Focus(String),
    FocusApk(PathBuf),
    Unfocus,
    Dump,
    /// Baseline se ab tak badli files ki list likho (`files-changed.txt`).
    FileDiff,
}

struct Active {
    pkg: String,
    uid: u32,
    since_ms: u64,
    last_ticks: Option<(u64, std::time::Instant)>,
    dumps: u32,
    /// Cached process list (poora /proc scan har 15 s me ek baar — 1-vCPU phone par mehenga hai).
    pids: Vec<u32>,
    pids_at: Option<std::time::Instant>,
    last_sample: Option<std::time::Instant>,
}

pub(crate) struct Adb {
    exe: PathBuf,
    serial: String,
    /// VM band hone par true: ab koi adb call nahi (bridge mar chuka hai, call atakti).
    guest_down: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Child ko `secs` tak chalne do; tab tak na nikle to maar do. Stdout/stderr alag threads se
/// padhe jaate hain taaki bada output child ko atka na de. `input` stdin me likha jaata hai.
pub(crate) fn run_with_timeout(mut cmd: Command, input: Option<Vec<u8>>, secs: u64) -> Result<std::process::Output, String> {
    use std::io::{Read, Write};
    let mut child = cmd
        .stdin(if input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("adb: {e}"))?;
    let (mut so, mut se) = (child.stdout.take().ok_or("no stdout")?, child.stderr.take().ok_or("no stderr")?);
    let t_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let t_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(30)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("adb timed out after {secs} s"));
            }
            Err(e) => return Err(format!("adb: {e}")),
        }
    };
    Ok(std::process::Output { status, stdout: t_out.join().unwrap_or_default(), stderr: t_err.join().unwrap_or_default() })
}

impl Adb {
    pub(crate) fn new(exe: PathBuf, serial: String) -> Adb {
        Adb { exe, serial, guest_down: Default::default() }
    }
    fn down(&self) -> bool {
        self.guest_down.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn exec(&self, args: &[&str], input: Option<Vec<u8>>, secs: u64) -> Result<String, String> {
        if self.down() {
            return Err("guest is down".into());
        }
        let mut c = Command::new(&self.exe);
        c.args(["-s", &self.serial]).args(args);
        let out = run_with_timeout(c, input, secs)?;
        if !out.status.success() {
            return Err(format!("adb {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).replace('\r', ""))
    }
    pub(crate) fn run(&self, args: &[&str]) -> Result<String, String> {
        self.exec(args, None, 30)
    }
    pub(crate) fn run_secs(&self, args: &[&str], secs: u64) -> Result<String, String> {
        self.exec(args, None, secs)
    }
    /// Focus ko root chahiye (iptables, /proc/<pid>/mem). Phone haath se boot hua ho to bhi chalega.
    fn ensure_root(&self, rec: &Recorder) {
        if self.sh("id -u").map(|u| u.trim() == "0").unwrap_or(false) {
            return;
        }
        rec.event("focus", "adb_root", &[]);
        let _ = self.run(&["root"]);
        std::thread::sleep(Duration::from_secs(3));
        self.connect();
    }
    pub(crate) fn connect(&self) {
        if self.down() {
            return;
        }
        let mut c = Command::new(&self.exe);
        c.args(["connect", &self.serial]);
        let _ = run_with_timeout(c, None, 10);
    }
    pub(crate) fn sh(&self, script: &str) -> Result<String, String> {
        self.run(&["shell", script])
    }
    /// Lambi scripts (hazaaron `dd`) stdin se: Windows command line 32k par tooti hai.
    pub(crate) fn sh_stdin(&self, script: &str) -> Result<String, String> {
        self.exec(&["shell", "sh"], Some(format!("{script}\nexit\n").into_bytes()), 300)
    }
}

/// Chalta hua worker. `finish()` (VM band hone par): focus hatao — guest ab nahi hai, isliye
/// adb nahi, sirf app ka pcap likho — aur thread ka intezaar.
pub struct FocusWorker {
    tx: Sender<FocusCmd>,
    join: Option<std::thread::JoinHandle<()>>,
    guest_down: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl FocusWorker {
    pub fn send(&self, c: FocusCmd) {
        let _ = self.tx.send(c);
    }
    pub fn finish(mut self) {
        self.guest_down.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(self.tx);
        if let Some(j) = self.join.take() {
            // Worker ab sirf pcap likhta hai; phir bhi 10 s se zyada intezaar nahi.
            let end = std::time::Instant::now() + Duration::from_secs(10);
            while !j.is_finished() && std::time::Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
            if j.is_finished() {
                let _ = j.join();
            }
        }
    }
}

/// Worker thread start karo. `initial` = boot par `--focus` / `--focus-apk`.
pub fn spawn(rec: Recorder, adb_exe: PathBuf, port: u16, initial: Option<FocusCmd>, decoy_seed: Option<u64>) -> FocusWorker {
    let (tx, rx) = std::sync::mpsc::channel();
    let guest_down = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let adb = Adb { exe: adb_exe, serial: format!("127.0.0.1:{port}"), guest_down: guest_down.clone() };
    let r = rec.clone();
    let join = match std::thread::Builder::new().name("app-focus".into()).spawn(move || worker(r, adb, rx, initial, decoy_seed)) {
        Ok(j) => Some(j),
        Err(e) => {
            rec.event("error", "focus_thread", &[("error", V::from(e.to_string()))]);
            None
        }
    };
    FocusWorker { tx, join, guest_down }
}

fn worker(rec: Recorder, adb: Adb, rx: Receiver<FocusCmd>, initial: Option<FocusCmd>, mut decoy_seed: Option<u64>) {
    let mut active: Option<Active> = None;
    let mut pending = initial;
    let mut booted = false;
    let mut decoy_checked = false;
    loop {
        // Boot complete hone tak initial command roko (adb tab tak tayyar nahi).
        if pending.is_some() && !booted {
            adb.connect();
            booted = adb.sh("getprop sys.boot_completed").map(|s| s.trim() == "1").unwrap_or(false);
            if booted {
                let _ = adb.run(&["root"]);
                std::thread::sleep(Duration::from_secs(3));
                adb.connect();
            }
        }
        // Decoy persona: boot complete + root ke baad ek hi baar (settle wait decoy::apply ke andar).
        if decoy_seed.is_some() && !decoy_checked {
            adb.connect();
            if adb.sh("getprop sys.boot_completed").map(|s| s.trim() == "1").unwrap_or(false) {
                decoy_checked = true;
                adb.ensure_root(&rec);
                if let Some(seed) = decoy_seed.take() {
                    crate::decoy::apply(&rec, &adb, seed);
                }
            }
        }
        let cmd = if booted { pending.take() } else { None };
        let cmd = match cmd {
            Some(c) => Some(c),
            None => match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    // VM band: guest gaya, firewall bhi uske saath gaya (iptables memory me tha).
                    if let Some(a) = active.take() {
                        stop_focus(&rec, &adb, a, false);
                    }
                    return;
                }
            },
        };
        if let Some(c) = cmd {
            adb.connect();
            adb.ensure_root(&rec);
            match c {
                FocusCmd::Focus(pkg) => {
                    if let Some(a) = active.take() {
                        stop_focus(&rec, &adb, a, true);
                    }
                    active = start_focus(&rec, &adb, &pkg);
                }
                FocusCmd::FocusApk(path) => {
                    if let Some(a) = active.take() {
                        stop_focus(&rec, &adb, a, true);
                    }
                    match install_apk(&rec, &adb, &path) {
                        Ok(pkg) => active = start_focus(&rec, &adb, &pkg),
                        Err(e) => rec.event("error", "focus_apk", &[("error", V::from(e))]),
                    }
                }
                FocusCmd::Unfocus => match active.take() {
                    Some(a) => stop_focus(&rec, &adb, a, true),
                    None => rec.event("focus", "not_active", &[]),
                },
                FocusCmd::FileDiff => crate::decoy::file_diff(&rec, &adb),
                FocusCmd::Dump => match active.as_mut() {
                    Some(a) => dump_app(&rec, &adb, a),
                    None => rec.event("focus", "dump_without_focus", &[]),
                },
            }
        }
        if let Some(a) = active.as_mut() {
            sample(&rec, &adb, a);
        }
    }
}

fn install_apk(rec: &Recorder, adb: &Adb, path: &Path) -> Result<String, String> {
    let mut sp = rec.span("focus.install_apk");
    // Absolute path: '-' se shuru hone wali file adb ka option na ban jaye.
    let abs = std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let ps = abs.to_str().ok_or("APK path is not UTF-8")?;
    if !path.is_file() {
        let e = format!("not a file: {ps}");
        sp.fail(&e);
        return Err(e);
    }
    let out = sp.check(adb.run_secs(&["install", "-r", ps], 300))?;
    if !out.contains("Success") {
        let e = format!("install failed: {}", out.trim());
        sp.fail(&e);
        return Err(e);
    }
    let dump = sp.check(adb.sh("dumpsys package packages"))?;
    let pkg = newest_package(&dump).ok_or("installed, but could not tell which package it was")?;
    sp.set("package", pkg.as_str());
    sp.end();
    Ok(pkg)
}

fn start_focus(rec: &Recorder, adb: &Adb, pkg: &str) -> Option<Active> {
    let mut sp = rec.span("focus.start");
    sp.set("package", pkg);
    if !valid_package(pkg) {
        sp.fail("invalid package name");
        return None;
    }
    let list = match sp.check(adb.sh(&format!("pm list packages -U {pkg}"))) {
        Ok(l) => l,
        Err(_) => return None,
    };
    let uid = list
        .lines()
        .filter_map(|l| l.strip_prefix("package:"))
        .find_map(|l| l.split_once(" uid:").filter(|(p, _)| *p == pkg).and_then(|(_, u)| u.trim().parse::<u32>().ok()));
    let Some(uid) = uid else {
        sp.fail("package not installed");
        return None;
    };
    sp.set("uid", uid);
    if uid < 10000 {
        // System app (jaise Settings uid 1000): firewall se baaki system tod denge — sirf observe.
        rec.event("focus", "system_app_no_firewall", &[("uid", V::U(uid as u64))]);
    } else {
        match adb.sh(&firewall_on_script(uid)) {
            Ok(o) if o.contains("FW_OK") => rec.event("focus", "firewall_on", &[("allowed_uid", V::U(uid as u64))]),
            Ok(o) => rec.event("error", "firewall_on", &[("output", V::from(o.trim()))]),
            Err(e) => rec.event("error", "firewall_on", &[("error", V::from(e))]),
        }
    }
    // Boot ke baad pehle ~90 s Android khud bhari hai (gms, dexopt). Usi waqt kill-all/launch
    // chalane se system_server bhukha reh kar ANR deta tha — isliye uptime 90 s hone tak ruko.
    if let Some(up) = adb.sh("cat /proc/uptime").ok().and_then(|u| u.split_whitespace().next().and_then(|x| x.parse::<f64>().ok())) {
        if up < 90.0 {
            rec.event("focus", "waiting_for_android_to_settle", &[("uptime_s", V::F(up))]);
            std::thread::sleep(Duration::from_secs_f64(90.0 - up));
        }
    }
    // Background apps band (sirf cached/killable — foreground/system nahi), phir app kholo.
    let _ = adb.sh("am kill-all");
    if let Err(e) = adb.sh(&format!("monkey -p {pkg} -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1")) {
        rec.event("error", "focus_launch", &[("error", V::from(e))]);
    }
    std::thread::sleep(Duration::from_secs(2));
    // Ek hi grep saare processes par (har process ke liye stat chalana ~6 s leta tha).
    let pids = adb
        .sh(&format!(
            "for s in $(grep -lE \"^Uid:[[:space:]]+{uid}\" /proc/[0-9]*/status 2>/dev/null); do p=${{s#/proc/}}; p=${{p%/status}}; renice -n -10 -p $p >/dev/null 2>&1 && echo $p; done"
        ))
        .unwrap_or_default();
    sp.set("prioritized_pids", pids.split_whitespace().count() as u64);
    sp.end();
    tap_reset(uid >= 10000);
    Some(Active {
        pkg: pkg.to_string(),
        uid,
        since_ms: sarvadrishti_trace::runid::unix_ms(),
        last_ticks: None,
        dumps: 0,
        pids: Vec::new(),
        pids_at: None,
        last_sample: None,
    })
}

/// Har second: app ke processes ka CPU % aur RSS.
fn sample(rec: &Recorder, adb: &Adb, a: &mut Active) {
    // Har 3 s me ek baar (guest 1 vCPU ka ho sakta hai) — aur poora scan 15 s me ek baar.
    if a.last_sample.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
        return;
    }
    a.last_sample = Some(std::time::Instant::now());
    let uid = a.uid;
    let rescan = a.pids.is_empty() || a.pids_at.map_or(true, |t| t.elapsed() > Duration::from_secs(15));
    let script = if rescan {
        format!(
            "for s in $(grep -lE \"^Uid:[[:space:]]+{uid}\" /proc/[0-9]*/status 2>/dev/null); do d=${{s%/status}}; \
             echo \"P ${{d#/proc/}} $(cat $d/stat 2>/dev/null)\"; echo \"R $(grep VmRSS $s 2>/dev/null)\"; done"
        )
    } else {
        let list: Vec<String> = a.pids.iter().map(|p| p.to_string()).collect();
        format!(
            "for p in {}; do echo \"P $p $(cat /proc/$p/stat 2>/dev/null)\"; echo \"R $(grep VmRSS /proc/$p/status 2>/dev/null)\"; done",
            list.join(" ")
        )
    };
    let Ok(out) = adb.sh(&script) else {
        rec.event("error", "focus_sample", &[("package", V::from(a.pkg.as_str()))]);
        return;
    };
    let (mut pids, mut ticks, mut rss) = (0u64, 0u64, 0u64);
    let mut found: Vec<u32> = Vec::new();
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("P ") {
            pids += 1;
            ticks += parse_stat_ticks(rest).unwrap_or(0);
            if let Some(p) = rest.split_whitespace().next().and_then(|p| p.parse().ok()) {
                found.push(p);
            }
        } else if let Some(rest) = line.strip_prefix("R ") {
            rss += parse_rss_kb(rest).unwrap_or(0);
        }
    }
    if rescan {
        a.pids = found;
        a.pids_at = Some(std::time::Instant::now());
    }
    let now = std::time::Instant::now();
    // /proc stat ticks = USER_HZ (100).
    let cpu_pct = a.last_ticks.map(|(t0, i0)| {
        let dt = now.duration_since(i0).as_secs_f64();
        ((ticks.saturating_sub(t0)) as f64 / 100.0 / dt * 1000.0).round() / 10.0
    });
    a.last_ticks = Some((ticks, now));
    let mut f = vec![("package", V::from(a.pkg.as_str())), ("pids", V::U(pids)), ("rss_kb", V::U(rss)), ("connections", V::U(tap_flow_count()))];
    if let Some(c) = cpu_pct {
        f.push(("cpu_pct", V::F(c)));
    }
    rec.event("focus_stats", "app", &f);
}

fn stop_focus(rec: &Recorder, adb: &Adb, a: Active, guest_up: bool) {
    let mut sp = rec.span("focus.stop");
    TAP_ON.store(false, std::sync::atomic::Ordering::SeqCst);
    sp.set("package", a.pkg.as_str());
    sp.set("guest_up", guest_up);
    if a.uid >= 10000 && guest_up {
        match adb.sh(&firewall_off_script()) {
            Ok(o) if o.contains("FW_OFF") => rec.event("focus", "firewall_off", &[]),
            other => rec.event("error", "firewall_off", &[("detail", V::from(format!("{other:?}")))]),
        }
    }
    sp.set("connections", tap_flow_count());
    sp.set("focused_ms", sarvadrishti_trace::runid::unix_ms().saturating_sub(a.since_ms));
    match std::fs::read(rec.path("net.pcap")) {
        Ok(p) => match filter_pcap(&p) {
            Ok((out, kept, total)) => {
                let path = rec.path(&format!("net-{}.pcap", a.pkg));
                match std::fs::write(&path, &out) {
                    Ok(()) => {
                        sp.set("pcap_packets", kept);
                        sp.set("pcap_total_packets", total);
                        rec.touch("file", &path.display().to_string(), "write", out.len() as u64);
                    }
                    Err(e) => sp.fail(format!("write app pcap: {e}")),
                }
            }
            Err(e) => sp.fail(format!("filter pcap: {e}")),
        },
        Err(e) => rec.event("skip", "app_pcap", &[("reason", V::from(format!("net.pcap: {e}")))]),
    }
    sp.end();
    rec.flush();
}

fn dump_app(rec: &Recorder, adb: &Adb, a: &mut Active) {
    a.dumps += 1;
    let tag = format!("{}-{}", a.pkg, a.dumps);
    let mut sp = rec.span("focus.app_dump");
    sp.set("package", a.pkg.as_str());
    let pid = match adb.sh(&format!("pidof {}", a.pkg)) {
        Ok(p) => match p.split_whitespace().next().and_then(|s| s.parse::<u32>().ok()) {
            Some(n) => n,
            None => {
                sp.fail("app process not running");
                return;
            }
        },
        Err(e) => {
            sp.fail(e);
            return;
        }
    };
    sp.set("pid", pid);
    let maps = match adb.sh(&format!("cat /proc/{pid}/maps")) {
        Ok(m) => m,
        Err(e) => {
            sp.fail(e);
            return;
        }
    };
    let regions = parse_maps(&maps);
    let (keep, skipped) = dump_plan(&regions, 512 << 20, 2 << 30);
    for (why, n) in &skipped {
        sp.set(&format!("skipped_{why}"), *n);
    }
    let dir = rec.path(&format!("appmem-{tag}"));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        sp.fail(format!("create {}: {e}", dir.display()));
        return;
    }
    let _ = std::fs::write(dir.join("maps.txt"), &maps);
    // Guest me ek baar likho, ek baar pull karo (per-region adb call bahut slow).
    let gdir = "/data/local/tmp/sarvadrishti-appmem";
    let mut script = format!("rm -rf {gdir}; mkdir -p {gdir}; ");
    for r in &keep {
        script.push_str(&format!(
            "dd if=/proc/{pid}/mem of={gdir}/{:x}-{:x}.bin bs=4096 skip={} count={} 2>/dev/null; ",
            r.start,
            r.end,
            r.start / 4096,
            (r.end - r.start) / 4096
        ));
    }
    script.push_str("echo DONE");
    match adb.sh_stdin(&script) {
        Ok(o) if o.contains("DONE") => {}
        other => {
            sp.fail(format!("guest dump: {other:?}"));
            return;
        }
    }
    let pulled = adb.run_secs(&["pull", &format!("{gdir}/."), &dir.display().to_string()], 600);
    let _ = adb.sh(&format!("rm -rf {gdir}"));
    if let Err(e) = pulled {
        sp.fail(format!("pull: {e}"));
        return;
    }
    // Har region ki strings, asli virtual address par rebased.
    let mut all = String::new();
    let (mut bytes, mut files) = (0u64, 0u64);
    for r in &keep {
        let f = dir.join(format!("{:x}-{:x}.bin", r.start, r.end));
        let Ok(data) = std::fs::read(&f) else { continue };
        files += 1;
        bytes += data.len() as u64;
        let mut s = Vec::new();
        if sarvadrishti_hv::mem_carve::write_all_strings(&data, 6, 4096, &mut s).is_ok() {
            all.push_str(&rebase_strings(&String::from_utf8_lossy(&s), r.start));
        }
    }
    let sp_path = rec.path(&format!("appstrings-{tag}.txt"));
    match std::fs::write(&sp_path, &all) {
        Ok(()) => rec.touch("file", &sp_path.display().to_string(), "write", all.len() as u64),
        Err(e) => sp.fail(format!("strings: {e}")),
    }
    sp.set("regions_dumped", files);
    sp.set("bytes", bytes);
    sp.set("strings", all.lines().count() as u64);
    sp.end();
    rec.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_are_validated_before_reaching_a_shell() {
        assert!(valid_package("com.nekki.shadowfight"));
        assert!(valid_package("a.b_c.D9"));
        for bad in ["", "noDot", "com.x; rm -rf /", "com.x$(id)", ".com.x", "com.x.", "com.x y"] {
            assert!(!valid_package(bad), "{bad}");
        }
    }

    #[test]
    fn stat_and_status_parse_even_with_odd_process_names() {
        let stat = "1234 (my (odd) app) S 1 1 1 0 -1 0 0 0 0 0 250 50 0 0 20 0 30 0";
        assert_eq!(parse_stat_ticks(stat), Some(300));
        assert_eq!(parse_rss_kb("Name:\tx\nVmRSS:\t  123456 kB\n"), Some(123456));
    }

    #[test]
    fn dump_plan_keeps_app_memory_and_counts_every_skip() {
        let maps = "\
12c00000-13000000 rw-p 00000000 00:00 0                                  [anon:dalvik-main space]\n\
70000000-70100000 r-xp 00000000 fe:00 12   /system/lib64/libc.so\n\
7f000000-7f001000 rw-p 00000000 00:00 0                                  [stack]\n\
7f100000-7f101000 ---p 00000000 00:00 0\n\
7f200000-7f201000 r--p 00000000 00:00 0                                  [vvar]\n\
7f300000-7f400000 rw-s 00000000 00:05 9   /dev/ashmem/dalvik-data (deleted)\n\
7f500000-7f501000 rw-s 00000000 00:05 9   /dev/kgsl-3d0\n\
7f600000-7f700000 r--p 00000000 fe:10 77   /data/app/~~x/com.a.b-1/base.apk\n";
        let r = parse_maps(maps);
        assert_eq!(r.len(), 8);
        let (keep, skipped) = dump_plan(&r, 1 << 30, 1 << 40);
        let names: Vec<&str> = keep.iter().map(|k| k.name.as_str()).collect();
        assert_eq!(names, ["[anon:dalvik-main space]", "[stack]", "/dev/ashmem/dalvik-data (deleted)", "/data/app/~~x/com.a.b-1/base.apk"]);
        assert_eq!(skipped.get("shared_os_file"), Some(&1));
        assert_eq!(skipped.get("not_readable"), Some(&1));
        assert_eq!(skipped.get("kernel_page"), Some(&1));
        assert_eq!(skipped.get("device_mapping"), Some(&1));
        let (_, capped) = dump_plan(&r, 1 << 30, 0x1000);
        assert!(capped.get("total_cap").is_some());
    }

    /// Ethernet+IPv4+L4 frame; `dscp` IP header ke TOS byte me (dscp << 2).
    fn frame(src: [u8; 4], dst: [u8; 4], proto: u8, sp: u16, dp: u16, dscp: u8) -> Vec<u8> {
        let mut f = vec![0u8; 14];
        f[12] = 0x08;
        let mut ip = vec![0x45, dscp << 2, 0, 40, 0, 0, 0, 0, 64, proto, 0, 0];
        ip.extend_from_slice(&src);
        ip.extend_from_slice(&dst);
        f.extend_from_slice(&ip);
        f.extend_from_slice(&sp.to_be_bytes());
        f.extend_from_slice(&dp.to_be_bytes());
        f.extend_from_slice(&[0u8; 16]);
        f
    }

    fn pcap_of(pkts: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let mut w = sarvadrishti_virtio::pcap_writer::PcapWriter::new(Vec::new(), 65535).unwrap();
        for (ms, f) in pkts {
            w.write_packet(Duration::from_millis(*ms), f).unwrap();
        }
        w.into_inner()
    }

    #[test]
    fn pcap_filter_keeps_marked_flows_and_their_replies_only() {
        let g = GUEST_IP;
        let srv = [93, 184, 216, 34];
        let pkts = vec![
            (1, frame(g, srv, 6, 50000, 443, FOCUS_DSCP)), // focused app: out (marked)
            (2, frame(srv, g, 6, 443, 50000, 0)),          // uska jawab (unmarked, flow match)
            (3, frame(g, srv, 6, 50001, 443, 0)),          // doosra app (unmarked)
            (4, frame(srv, g, 6, 443, 50001, 0)),          // doosre app ka jawab
            (5, frame(g, [8, 8, 8, 8], 17, 40000, 53, 0)), // system DNS (unmarked)
            (6, frame(g, srv, 6, 50002, 443, 5)),          // koi aur DSCP — focus mark nahi
            (7, frame(g, srv, 6, 50000, 443, FOCUS_DSCP)), // focused app: dobara
        ];
        let (out, kept, total) = filter_pcap(&pcap_of(&pkts)).unwrap();
        assert_eq!((kept, total), (3, 7));
        let want: usize = [0usize, 1, 6].iter().map(|&i| 16 + pkts[i].1.len()).sum();
        assert_eq!(out.len(), 24 + want);
        assert!(filter_pcap(b"junk").is_err());
        // Aadha likha aakhri record (run chal raha ho) chhoda jaata hai, crash nahi.
        let mut cut = pcap_of(&pkts);
        cut.truncate(cut.len() - 10);
        assert_eq!(filter_pcap(&cut).unwrap().2, 6);
    }

    #[test]
    fn frames_are_parsed_into_flows_with_direction_and_dscp() {
        let srv = [1, 1, 1, 1];
        let (f, tx, d) = parse_flow(&frame(GUEST_IP, srv, 17, 4000, 53, FOCUS_DSCP)).unwrap();
        assert_eq!((f.proto, f.guest_port, f.remote_ip, f.remote_port, tx, d), (17, 4000, srv, 53, true, FOCUS_DSCP));
        let (r, tx, _) = parse_flow(&frame(srv, GUEST_IP, 17, 53, 4000, 0)).unwrap();
        assert!(!tx && r == f, "reply maps to the same flow");
        assert!(parse_flow(&[0u8; 10]).is_none());
        assert!(parse_flow(&frame([9, 9, 9, 9], srv, 6, 1, 2, 0)).is_none(), "not our guest");
    }

    #[test]
    fn strings_are_rebased_to_virtual_addresses() {
        let s = rebase_strings("A\t0x00000010\thello world\nU\t0x00000020\tx\n", 0x7f00_0000);
        assert_eq!(s, "A\t0x00007f000010\thello world\nU\t0x00007f000020\tx\n");
    }

    #[test]
    fn firewall_allows_the_app_and_rejects_other_apps_on_v4_and_v6() {
        let on = firewall_on_script(10145);
        for ipt in ["iptables", "ip6tables"] {
            assert!(on.contains(&format!("{ipt} -A sarvadrishti_focus -m owner --uid-owner 10145 -j RETURN")));
            assert!(on.contains(&format!("{ipt} -A sarvadrishti_focus -m owner --uid-owner 10000-19999 -j REJECT")));
        }
        assert!(on.find("10145 -j RETURN").unwrap() < on.find("10000-19999 -j REJECT").unwrap(), "allow before reject");
        assert!(on.contains(&format!("-j DSCP --set-dscp {FOCUS_DSCP}")), "focused uid ke packets mark hote hain");
        assert!(on.contains("while iptables -D OUTPUT -j sarvadrishti_focus"), "duplicate rules bhi hatate hain");
        assert!(firewall_off_script().contains("ip6tables -X sarvadrishti_focus"));
        assert!(firewall_off_script().contains("iptables -t mangle -X sarvadrishti_mark"));
    }

    #[test]
    fn newest_install_is_found_from_dumpsys() {
        let d = "Packages:\n  Package [com.old.app] (1):\n    lastUpdateTime=2026-11-01 10:00:00\n  Package [com.new.app] (2):\n    lastUpdateTime=2026-12-02 00:30:01\n";
        assert_eq!(newest_package(d).as_deref(), Some("com.new.app"));
    }
}
