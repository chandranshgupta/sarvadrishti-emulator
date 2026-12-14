//! `sarvadrishti` — Android virtual-device image inspector.
//!
//! Ye CLI wahi kaam karta hai jo teardown me haath se kiya gaya tha, par
//! repeatable aur scriptable: AVD config resolve karna, GPT + super partitions
//! nikalna, ramdisk decode karna, qcow2 layer dikhana, aur device plan banana.
//!
//! Sab kuch read-only hai. Koi image modify nahi hoti.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use sarvadrishti_img::avd::Ini;
use sarvadrishti_img::{bzimage, cpio, gpt, lp, lz4, plan::DevicePlan, qcow2};
use sarvadrishti_loader as loader;

/// Discrete GPU request for hybrid-graphics drivers (exported via build.rs `/EXPORT`).
#[cfg(all(windows, target_env = "msvc"))]
#[no_mangle]
#[used]
pub static NvOptimusEnablement: u32 = 1;
#[cfg(all(windows, target_env = "msvc"))]
#[no_mangle]
#[used]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

// Recording layer glue + `say!` macro (pehle declare: baaki modules macro use kar sakein).
#[macro_use]
mod record;
#[cfg(windows)]
mod gfxstream;
mod crash_log;
mod focus;
mod launcher;
mod appwindow;
mod setup;
mod decoy;
mod exfil;
mod memdiet;
mod peer;
#[cfg(windows)]
mod gdip;
mod readywatch;
mod resources;
mod splash;
mod sandbox;
mod smp;
mod smp_probe;
use smp::{host_logical_cpus, max_safe_vcpus};
#[cfg(windows)]
mod window;

fn main() -> ExitCode {
    // Native crash ki asli wajah log karo (callback crashes 0xC000041D me chhup jaate hain).
    crash_log::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        return ExitCode::from(2);
    }
    let result = match args[0].as_str() {
        "avd" => cmd_avd(&args[1..]),
        "images" => cmd_images(&args[1..]),
        "ramdisk" => cmd_ramdisk(&args[1..]),
        "qcow2" => cmd_qcow2(&args[1..]),
        "plan" => cmd_plan(&args[1..]),
        "hv" => cmd_hv(&args[1..]),
        "smp-probe" => smp_probe::cmd_smp_probe(&args[1..]),
        "apic-probe" => smp_probe::cmd_apic_probe(&args[1..]),
        "boot" => cmd_boot(&args[1..]),
        "watch" => record::cmd_watch(&args[1..]),
        "focus" => record::cmd_focus(&args[1..]),
        "exfil" => exfil::cmd_exfil(&args[1..]),
        #[cfg(windows)]
        "gfx-probe" => gfxstream::cmd_gfx_probe(&args[1..]),
        "-h" | "--help" | "help" => {
            usage();
            Ok(())
        }
        other => match launcher::run(other, &args[1..]) {
            Some(r) => r,
            None => {
                eprintln!("unknown subcommand: {other}");
                usage();
                return ExitCode::from(2);
            }
        },
    };
    // Recording: run ka nateeja (ok ya error message) events.jsonl me.
    if let Some(r) = record::current() {
        let status = match &result {
            Ok(()) => sarvadrishti_trace::V::from("ok"),
            Err(e) => sarvadrishti_trace::V::from(format!("error: {e}")),
        };
        r.event("run_end", "boot", &[("status", status)]);
        r.flush();
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() {
    println!(
        "sarvadrishti — Android virtual-device image inspector (read-only)\n\n\
         USAGE:\n  \
         sarvadrishti avd <avd-dir>            resolve config.ini vs hardware-qemu.ini\n  \
         sarvadrishti plan <avd-dir>           derive the device plan\n  \
         sarvadrishti images <system.img>      GPT partitions + liblp super layout\n  \
         sarvadrishti ramdisk <ramdisk.img>    decode LZ4 + list cpio entries\n  \
         sarvadrishti qcow2 <image>            qcow2 header / backing layer\n  \
         sarvadrishti hv [--raw]               WHPX capability + real vCPU smoke test\n  \
         sarvadrishti boot <kernel> [ramdisk]  load a bzImage and run it on WHPX\n  \
           [--cmdline <s>] [--max-exits <n>] [--seconds <n>] [--probe]\n  \
           [--disk <path>] [--pcap <path>] [--adb-port <port>] [--bootconfig]\n  \
           [--carve-ram[=<path>]] [--screenshot <path>]"
    );
}

fn cmd_avd(args: &[String]) -> Result<(), String> {
    let dir = PathBuf::from(args.first().ok_or("usage: sarvadrishti avd <avd-dir>")?);
    let config = Ini::load(&dir.join("config.ini")).map_err(|e| format!("config.ini: {e}"))?;
    println!("config.ini (user input):");
    for key in [
        "hw.ramSize",
        "hw.cpu.ncore",
        "hw.gpu.mode",
        "disk.dataPartition.size",
        "image.sysdir.1",
    ] {
        println!("  {:<24} {}", key, config.get(key).unwrap_or("-"));
    }

    let hw_path = dir.join("hardware-qemu.ini");
    if hw_path.exists() {
        let hw = Ini::load(&hw_path).map_err(|e| format!("hardware-qemu.ini: {e}"))?;
        println!("\nhardware-qemu.ini (generated per launch):");
        for key in [
            "hw.ramSize",
            "hw.cpu.ncore",
            "hw.gpu.mode",
            "hw.gltransport",
            "disk.systemPartition.size",
            "kernel.path",
            "disk.ramdisk.path",
        ] {
            println!("  {:<24} {}", key, hw.get(key).unwrap_or("-"));
        }
        println!("\nresolution (user -> resolved):");
        for key in ["hw.gpu.mode", "vm.heapSize", "hw.ramSize"] {
            let a = config.get(key).unwrap_or("-");
            let b = hw.get(key).unwrap_or("-");
            let marker = if a != b { "  <-- overridden" } else { "" };
            println!("  {:<16} {} -> {}{}", key, a, b, marker);
        }
    }
    Ok(())
}

fn cmd_plan(args: &[String]) -> Result<(), String> {
    let dir = PathBuf::from(args.first().ok_or("usage: sarvadrishti plan <avd-dir>")?);
    let cfg = Ini::load(&dir.join("hardware-qemu.ini"))
        .or_else(|_| Ini::load(&dir.join("config.ini")))
        .map_err(|e| format!("config: {e}"))?;
    let plan = DevicePlan::derive(&cfg);
    println!("device plan (derived from measured QEMU argv):");
    println!("  ram            {} MiB", plan.ram_mib);
    println!("  vcpus          {}", plan.vcpus);
    println!("  block devices  {}:", plan.block_devices.len());
    for d in &plan.block_devices {
        println!(
            "    {}  {:?}{}",
            d.role.guest_name(),
            d.role,
            if d.read_only { " (read-only)" } else { "" }
        );
    }
    println!("  net            virtio-net={} virtio-wifi={}", plan.virtio_net, plan.virtio_wifi);
    println!("  vsock          {}", plan.virtio_vsock);
    println!("  console pairs  {}", plan.virtio_console_pairs);
    println!("  input          touch={} keyboard={}", plan.input_touch, plan.input_keyboard);
    println!("  audio          {}", plan.audio);
    for n in &plan.notes {
        println!("  note           {n}");
    }
    Ok(())
}

fn cmd_images(args: &[String]) -> Result<(), String> {
    let path = PathBuf::from(args.first().ok_or("usage: sarvadrishti images <system.img>")?);
    let mut file = std::fs::File::open(&path).map_err(|e| format!("open {}: {e}", path.display()))?;

    let parts = gpt::read_partitions(&mut file).map_err(|e| format!("gpt: {e}"))?;
    println!("{} — GPT:", path.display());
    for p in &parts {
        println!(
            "  {:<10} lba {:<10}- {:<10} {:>9.1} MiB  offset {}",
            p.name,
            p.first_lba,
            p.last_lba,
            p.size_bytes() as f64 / (1024.0 * 1024.0),
            p.offset_bytes()
        );
    }

    let Some(super_part) = parts.iter().find(|p| p.name == "super") else {
        println!("\nno `super` partition — not a dynamic-partition image");
        return Ok(());
    };

    let layout = lp::parse(&mut file, super_part.offset_bytes()).map_err(|e| format!("lp: {e}"))?;
    println!(
        "\nliblp super (block {} B, {} metadata slots, tables {} B):",
        layout.logical_block_size, layout.metadata_slots, layout.tables_size
    );
    for g in &layout.groups {
        println!(
            "  group {:<30} max {:>8.0} MiB",
            g.name,
            g.maximum_size as f64 / (1024.0 * 1024.0)
        );
    }
    for p in &layout.partitions {
        let first = p.extents.first().map(|e| e.target_data).unwrap_or(0);
        println!(
            "  {:<12} {:>8.1} MiB  extents={}  first_sector={}",
            p.name,
            p.size_bytes() as f64 / (1024.0 * 1024.0),
            p.extents.len(),
            first
        );
    }
    Ok(())
}

fn cmd_ramdisk(args: &[String]) -> Result<(), String> {
    let path = PathBuf::from(args.first().ok_or("usage: sarvadrishti ramdisk <ramdisk.img>")?);
    let raw = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let decoded = lz4::decompress_report(&raw).map_err(|e| format!("lz4: {e}"))?;
    if decoded.trailing_bytes > 0 {
        // Chupchaap ignore nahi karte — image ka tail junk hai to batao.
        println!(
            "note: {} trailing bytes after the last complete LZ4 block were not decoded",
            decoded.trailing_bytes
        );
    }
    let blob = decoded.data;
    let entries = cpio::parse(&blob);
    if entries.is_empty() {
        return Err("no cpio entries decoded".into());
    }
    let execs = entries.iter().filter(|e| e.is_executable()).count();
    println!(
        "{} — {} B compressed -> {} B cpio, {} entries ({} executable)",
        path.display(),
        raw.len(),
        blob.len(),
        entries.len(),
        execs
    );
    for e in &entries {
        let kind = if e.is_dir() {
            'd'
        } else if e.is_symlink() {
            'l'
        } else {
            '-'
        };
        println!("  {}{:04o} {:>9}  {}", kind, e.mode & 0o7777, e.size, e.name);
        // Magisk patching ka signature — boot path ka provenance check.
        if e.name.contains("magisk") || e.name.ends_with(".magisk") {
            println!("        ^ root-patch artefact");
        }
    }
    Ok(())
}

fn cmd_qcow2(args: &[String]) -> Result<(), String> {
    let path = PathBuf::from(args.first().ok_or("usage: sarvadrishti qcow2 <image>")?);
    let mut f = std::fs::File::open(&path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let h = qcow2::read(&mut f).map_err(|e| format!("qcow2: {e}"))?;
    println!("{} — qcow2 v{}", path.display(), h.version);
    println!("  cluster size   {} B", h.cluster_size());
    println!(
        "  virtual size   {:.2} GiB",
        h.virtual_size as f64 / (1024.0 * 1024.0 * 1024.0)
    );
    println!(
        "  backing file   {}",
        h.backing_file.as_deref().unwrap_or("-")
    );
    Ok(())
}

/// Kernel header bhi inspect ho sakta hai — `sarvadrishti images` se alag rakha gaya
/// taaki dono formats independently test ho sakein.
#[allow(dead_code)]
fn probe_kernel(path: &Path) -> Result<(), String> {
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    let k = bzimage::parse(&raw).map_err(|e| e.to_string())?;
    println!("bzImage protocol 0x{:04x}", k.protocol_version);
    Ok(())
}

/// COM1 ka minimal 16550 model: TX byte collect karo, status hamesha
/// "transmitter empty" batao. Android ka `earlyprintk=serial` isi par chalta hai.
struct Serial {
    out: Vec<u8>,
}

impl Serial {
    fn new() -> Self {
        Serial { out: Vec::new() }
    }

    fn is_serial(port: u16) -> bool {
        (0x3f8..=0x3ff).contains(&port)
    }

    fn write(&mut self, byte: u8) {
        self.out.push(byte);
    }

    /// Read side: LSR/MSR bhar ke do, warna 0.
    fn read(&self, port: u16) -> u64 {
        match port {
            0x3fd => 0x60, // LSR: THR empty | data ready
            0x3fe => 0xb0, // MSR: CTS | DSR | DCD
            0x3fa => 0x01, // IIR: no interrupt pending
            _ => 0,
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.out).into_owned()
    }
}

#[cfg(windows)]
fn cmd_hv(args: &[String]) -> Result<(), String> {
    use sarvadrishti_hv::{attr, reg, Exit, GuestMemory, Partition};

    // `--raw` exit ka poora ABI dump deta hai; default off kyunki 224 B ka
    // hex har baar print karna normal use me shor hai.
    let dump_raw = args.iter().any(|a| a == "--raw");

    let present = sarvadrishti_hv::hypervisor_present().map_err(|e| e.to_string())?;
    println!("WHPX hypervisor present : {present}");
    if !present {
        return Err("WHPX is not available (Hyper-V platform not enabled?)".into());
    }
    // PhysicalAddressWidth har Windows build par supported nahi hai
    // (0x80370300 = WHV_E_UNKNOWN_CAPABILITY); ye diagnostic-only hai.
    match sarvadrishti_hv::physical_address_width() {
        Ok(paw) => println!("physical address width  : {paw} bits"),
        Err(e) => println!("physical address width  : unavailable ({e})"),
    }

    // 16 MiB: code, stack, PML4/PDPT/PD — sab isme aa jata hai.
    let mut mem = GuestMemory::new(16 * 1024 * 1024);
    let cr3;
    {
        let m = mem.as_mut_slice();
        cr3 = loader::map_identity_1g(m);
        loader::write_bytes(m, loader::PROBE_CODE_GPA, &loader::probe_code())
            .map_err(|e| e.to_string())?;
    }

    let part = Partition::new(1).map_err(|e| e.to_string())?;
    println!("partition vcpus        : {}", part.processor_count().map_err(|e| e.to_string())?);
    part.map_memory(&mem, 0).map_err(|e| e.to_string())?;
    part.create_vp(0).map_err(|e| e.to_string())?;

    let vregs = vec![
        (reg::CR0, 0x8000_0001u128), // PG | PE
        (reg::CR4, 0x20),            // PAE
        (reg::EFER, 0x500),          // LME | LMA
        (reg::CR3, cr3 as u128),
        (reg::CS, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x08, attr::CS64)),
        (reg::DS, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x10, attr::DS32)),
        (reg::ES, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x10, attr::DS32)),
        (reg::SS, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x10, attr::DS32)),
        (reg::FS, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x10, attr::DS32)),
        (reg::GS, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x10, attr::DS32)),
        (reg::GDTR, sarvadrishti_hv::table(0, 0)),
        (reg::RIP, loader::PROBE_CODE_GPA as u128),
        (reg::RSP, 0x0000_7000),
        (reg::RFLAGS, 2),
        (reg::RAX, 0),
    ];
    part.set_regs(0, &vregs).map_err(|e| e.to_string())?;

    let mut serial = Serial::new();
    let mut exits = 0usize;
    let mut cpuid_exits = 0usize;
    let mut halted = false;
    let mut first_raw: Option<Vec<u8>> = None;
    for _ in 0..10_000 {
        let (exit, raw) = part.run_raw(0).map_err(|e| e.to_string())?;
        if dump_raw && first_raw.is_none() {
            first_raw = Some(raw);
        }
        match exit {
            Exit::Halt => {
                halted = true;
                break;
            }
            Exit::IoPort {
                port,
                size: _,
                is_write,
                rax,
                instr_len,
                ..
            } => {
                if Serial::is_serial(port) {
                    if is_write {
                        serial.write(rax as u8);
                    } else {
                        part.set_regs(0, &[(reg::RAX, serial.read(port) as u128)])
                            .map_err(|e| e.to_string())?;
                    }
                }
                part.advance_rip(0, instr_len).map_err(|e| e.to_string())?;
            }
            Exit::Cpuid { default, .. } => {
                cpuid_exits += 1;
                part.set_regs(
                    0,
                    &[
                        (reg::RAX, default[0] as u128),
                        (reg::RBX, default[1] as u128),
                        (reg::RCX, default[2] as u128),
                        (reg::RDX, default[3] as u128),
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
            Exit::Msr { .. } => {}
            other => {
                println!("unexpected exit: {other:?}");
                break;
            }
        }
        exits += 1;
        if exits >= 8 {
            break;
        }
    }

    if let Some(r) = &first_raw {
        let hex: Vec<String> = r
            .chunks(16)
            .enumerate()
            .map(|(i, c)| {
                format!(
                    "{i:04x}  {}",
                    c.iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                )
            })
            .collect();
        println!("first exit context ({} B):", r.len());
        for l in hex.iter() {
            println!("  {l}");
        }
        let rip = part.get_regs(0, &[reg::RIP]).map_err(|e| e.to_string())?[0] as u64;
        println!("rip now                : {rip:#x}");
    }

    println!("exits handled          : {exits} (cpuid {cpuid_exits})");
    println!("guest halted           : {halted}");
    let shown: String = serial
        .out
        .iter()
        .take(200)
        .map(|&b| {
            if b.is_ascii_graphic() || b == b'\n' {
                (b as char).to_string()
            } else {
                format!("\\x{b:02x}")
            }
        })
        .collect();
    println!("serial from guest      : {shown:?}");
    // Note: WHPX CPUID ko khud handle karta hai (defaults deta hai), isliye
    // cpuid exit zaroori nahi — proof guest ne code chalaya, serial hai.
    if serial.out != b"RAM\n" {
        return Err(format!(
            "guest serial mismatch: got {:?}, expected b\"RAM\\n\"",
            shown
        ));
    }
    println!("\nOK: real x86-64 instructions executed on WHPX, I/O exits round-tripped.");
    Ok(())
}

#[cfg(not(windows))]
fn cmd_hv(_args: &[String]) -> Result<(), String> {
    Err("WHPX backend is Windows-only".into())
}

#[cfg(windows)]
fn note_exit(q: &mut std::collections::VecDeque<String>, s: String) {
    if q.len() == 20 {
        q.pop_front();
    }
    q.push_back(s);
}


/// Guest RAM ki upper limit: 0xC000_0000 (32-bit PCI MMIO hole se neeche).
const MAX_MEMORY_MB: u64 = 3072;

#[cfg(windows)]
fn cmd_boot(args: &[String]) -> Result<(), String> {
    use std::time::{Duration, Instant};
    use sarvadrishti_hv::{attr, reg, Exit, GuestMemory, Partition};

    let mut positional: Vec<&String> = Vec::new();
    let mut cmdline = String::from("console=ttyS0,115200 earlyprintk=serial,ttyS0");
    let mut max_exits = 2_000_000usize;
    let mut watchdog_secs = 60u64;
    let mut probe = false;
    let mut modem_log = false;
    let mut dns_log_path: Option<String> = None;
    // `--net nat` (default): internet via host NAT. `--net sinkhole`: offline analysis mode.
    let mut net_nat = true;
    // `--net controlled`: NAT + rate limit + connection log (analysis, internet chahiye wale apps).
    let mut net_controlled = false;
    // `--analysis`: emulator process job object me (memory cap, clipboard/desktop limits, kill-on-close).
    let mut analysis = false;
    let mut decoy_seed: Option<u64> = None;
    let mut memory_diet_flag: Option<String> = None;
    // (path, persistent): `--disk` = copy-on-write (kuch save nahi), `--disk-rw` = write-through.
    let mut disk_paths: Vec<(String, bool)> = Vec::new();
    let mut pcap_path: Option<String> = None;
    let mut adb_port: Option<u16> = None;
    let mut with_bootconfig = false;
    let mut carve_ram = false;
    let mut carve_ram_out: Option<String> = None;
    let mut screenshot_path: Option<String> = None;
    let mut logcat_path: Option<String> = None;
    // `--gpu gfxstream` = 3D via libgfxstream_backend.dll; default 2D-only.
    let mut gpu_gfxstream = false;
    let mut gpu_gl = gfxstream::HostGl::SwiftShader;
    let mut gpu_lib_dir: Option<PathBuf> = None;
    let mut gpu_verbose = false;
    let mut gpu_allow_unsigned = false;
    let mut guest_api_level = gfxstream::DEFAULT_GUEST_API_LEVEL;
    let mut gltransport = String::from("virtio-gpu-pipe");
    let mut want_window = false;
    // Guest RAM (MiB). Max 3072: usse upar 32-bit MMIO hole se takrayega.
    // Defaults user settings (Control Center) se; flags unhe override karte hain.
    let settings = sarvadrishti_trace::settings::Settings::load();
    let mut memory_mb: u64 = settings.memory_mb;
    let mut vcpus: u32 = settings.vcpus.min(max_safe_vcpus());
    let mut window_scale = 0.6f32;
    // Recording (step 2): har run ka folder; runtime hamesha record karta hai.
    let mut runs_dir = settings.runs_dir();
    let mut record_level = sarvadrishti_trace::Level::Normal;
    let mut ram_dump_bin = true;
    // End-of-run par raw RAM `.bin` bhi likhna (default: sirf strings + DEX — shutdown tez rehta hai).
    let mut ram_dump_at_exit = false;
    // End par RAM se strings/DEX (~450 MB). Default band (lean); settings ya flag se chalu.
    let mut carve_at_exit = settings.carve_at_exit;
    // Runs folder ka cap (GB); purane khatam hue runs hatte hain. 0 = kabhi nahi hatana.
    let mut runs_max_gb = settings.max_runs_gb;
    // App Focus: boot hote hi is app/APK par focus.
    let mut focus_initial: Option<focus::FocusCmd> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--window" => want_window = true,
            "--memory-mb" => {
                i += 1;
                memory_mb = args
                    .get(i)
                    .ok_or("--memory-mb needs a value")?
                    .parse()
                    .map_err(|e| format!("--memory-mb: {e}"))?;
                if !(512..=MAX_MEMORY_MB).contains(&memory_mb) {
                    return Err(format!("--memory-mb must be 512..={MAX_MEMORY_MB} (RAM must stay below the 0xC000_0000 MMIO hole)"));
                }
            }
            "--vcpus" => {
                i += 1;
                vcpus = args
                    .get(i)
                    .ok_or("--vcpus needs a value")?
                    .parse()
                    .map_err(|e| format!("--vcpus: {e}"))?;
                // Safety cap: host ke liye kam se kam 2 logical CPUs chhodo taaki PC hang na ho.
                let cap = max_safe_vcpus();
                if vcpus == 0 || vcpus > cap {
                    return Err(format!("--vcpus must be 1..={cap} on this host (host keeps 2 logical CPUs free)"));
                }
            }
            "--window-scale" => {
                i += 1;
                window_scale = args
                    .get(i)
                    .ok_or("--window-scale needs a value")?
                    .parse()
                    .map_err(|e| format!("--window-scale: {e}"))?;
            }
            "--gpu" => {
                i += 1;
                match args.get(i).map(|s| s.as_str()).ok_or("--gpu needs a value")? {
                    "2d" => gpu_gfxstream = false,
                    "gfxstream" => gpu_gfxstream = true,
                    other => return Err(format!("--gpu: unknown mode '{other}' (2d|gfxstream)")),
                }
            }
            "--gpu-gl" => {
                i += 1;
                gpu_gl = gfxstream::HostGl::parse(args.get(i).ok_or("--gpu-gl needs a value")?)?;
                if gpu_gl == gfxstream::HostGl::Angle {
                    // Verified 2026-12-01 (emulator 37.1.11 DLL): init/probe OK on Intel aur NVIDIA,
                    // par guest boot ke ~12 s par gfxstream ke andar ACCESS_VIOLATION.
                    eprintln!(
                        "warning: --gpu-gl angle is experimental: the gfxstream ANGLE path currently \
                         crashes during Android boot; use the default (swiftshader) for real runs"
                    );
                }
            }
            "--gpu-lib-dir" => {
                i += 1;
                gpu_lib_dir = Some(PathBuf::from(args.get(i).ok_or("--gpu-lib-dir needs a path")?));
            }
            "--gpu-verbose" => gpu_verbose = true,
            "--gpu-allow-unsigned" => gpu_allow_unsigned = true,
            "--guest-api-level" => {
                i += 1;
                guest_api_level = gfxstream::parse_guest_api_level(args.get(i).ok_or("--guest-api-level needs a value")?)?;
            }
            "--gltransport" => {
                i += 1;
                gltransport = args.get(i).ok_or("--gltransport needs a value")?.clone();
            }
            "--cmdline" => {
                i += 1;
                cmdline = args.get(i).ok_or("--cmdline needs a value")?.clone();
            }
            "--max-exits" => {
                i += 1;
                max_exits = args
                    .get(i)
                    .ok_or("--max-exits needs a value")?
                    .parse()
                    .map_err(|e| format!("--max-exits: {e}"))?;
            }
            "--seconds" => {
                i += 1;
                watchdog_secs = args
                    .get(i)
                    .ok_or("--seconds needs a value")?
                    .parse()
                    .map_err(|e| format!("--seconds: {e}"))?;
            }
            "--disk" => {
                i += 1;
                disk_paths.push((args.get(i).ok_or("--disk needs a path")?.clone(), false));
            }
            "--disk-rw" => {
                i += 1;
                disk_paths.push((args.get(i).ok_or("--disk-rw needs a path")?.clone(), true));
            }
            "--pcap" => {
                i += 1;
                pcap_path = Some(args.get(i).ok_or("--pcap needs a path")?.clone());
            }
            "--adb-port" => {
                i += 1;
                adb_port = Some(
                    args.get(i)
                        .ok_or("--adb-port needs a port")?
                        .parse()
                        .map_err(|e| format!("--adb-port: {e}"))?,
                );
            }
            "--bootconfig" => with_bootconfig = true,
            "--carve-ram" => carve_ram = true,
            s if s.starts_with("--carve-ram=") => {
                carve_ram = true;
                carve_ram_out = Some(s["--carve-ram=".len()..].to_string());
            }
            "--screenshot" => {
                i += 1;
                screenshot_path = Some(args.get(i).ok_or("--screenshot needs a path")?.clone());
            }
            "--logcat" => {
                i += 1;
                logcat_path = Some(args.get(i).ok_or("--logcat needs a path")?.clone());
            }
            "--probe" => probe = true,
            "--runs-dir" => {
                i += 1;
                runs_dir = PathBuf::from(args.get(i).ok_or("--runs-dir needs a path")?);
            }
            "--record-level" => {
                i += 1;
                record_level = match args.get(i).map(|s| s.as_str()).ok_or("--record-level needs a value")? {
                    "normal" => sarvadrishti_trace::Level::Normal,
                    "trace" => sarvadrishti_trace::Level::Trace,
                    other => return Err(format!("--record-level: unknown level {other} (normal|trace)")),
                };
            }
            "--no-ram-dump" => ram_dump_bin = false,
            "--ram-dump-at-exit" => ram_dump_at_exit = true,
            "--carve-at-exit" => carve_at_exit = true,
            "--runs-max-gb" => {
                i += 1;
                runs_max_gb = args
                    .get(i)
                    .ok_or("--runs-max-gb needs a number (0 = never delete)")?
                    .parse()
                    .map_err(|e| format!("--runs-max-gb: {e}"))?;
            }
            "--focus" => {
                i += 1;
                let p = args.get(i).ok_or("--focus needs a package name")?;
                if !focus::valid_package(p) {
                    return Err(format!("--focus: not a valid package name: {p}"));
                }
                focus_initial = Some(focus::FocusCmd::Focus(p.clone()));
            }
            "--focus-apk" => {
                i += 1;
                let p = PathBuf::from(args.get(i).ok_or("--focus-apk needs a path")?);
                if !p.is_file() {
                    return Err(format!("--focus-apk: not a file: {}", p.display()));
                }
                focus_initial = Some(focus::FocusCmd::FocusApk(p));
            }
            "--modem-log" => modem_log = true,
            "--analysis" => analysis = true,
            "--memory-diet" => {
                i += 1;
                let m = args.get(i).ok_or("--memory-diet needs auto|always|off")?.clone();
                if !memdiet::MODES.contains(&m.as_str()) {
                    return Err(format!("--memory-diet: unknown mode {m} (auto|always|off)"));
                }
                memory_diet_flag = Some(m);
            }
            // `--decoy [seed]`: boot ke baad decoy persona (contacts/SMS/calls/bait files) lagao.
            "--decoy" => {
                let seed = args.get(i + 1).and_then(|s| s.parse::<u64>().ok());
                if seed.is_some() {
                    i += 1;
                }
                decoy_seed = Some(seed.unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1)));
            }
            "--dns-log" => {
                i += 1;
                dns_log_path = Some(args.get(i).ok_or("--dns-log needs a path")?.clone());
            }
            "--net" => {
                i += 1;
                net_nat = match args.get(i).map(|s| s.as_str()).ok_or("--net needs a value")? {
                    "nat" => true,
                    "sinkhole" => false,
                    "controlled" => {
                        net_controlled = true;
                        true
                    }
                    other => return Err(format!("--net: unknown mode {other} (nat|sinkhole|controlled)")),
                };
            }
            other if other.starts_with("--") => return Err(format!("unknown flag {other}")),
            _ => positional.push(&args[i]),
        }
        i += 1;
    }
    // Run folder + recorder. Default outputs (pcap, logcat, dns) isi folder me jaate hain jab tak
    // user ne alag path na diya ho. Live channel: `<run>/live.sock` (AF_UNIX, koi port nahi).
    let rec = sarvadrishti_trace::Recorder::create(&runs_dir, record_level)
        .map_err(|e| format!("create run folder under {}: {e}", runs_dir.display()))?;
    record::set_current(&rec);
    // Analysis: pehle hi containment lagao, taaki aage ke saare bachhe processes (adb) bhi andar hon.
    // Job handle poore run tak zinda rehna chahiye (drop = sab kill), isliye variable rakha hai.
    #[cfg(windows)]
    let _analysis_job = if analysis {
        let job = sandbox::Job::new(sandbox::memory_cap_bytes(memory_mb)).map_err(|e| format!("analysis containment: {e}"))?;
        job.assign_current().map_err(|e| format!("analysis containment: {e}"))?;
        say!(rec, "containment            : job object (kill-on-close, memory cap {} MiB, clipboard/desktop limits)", sandbox::memory_cap_bytes(memory_mb) / (1024 * 1024));
        Some(job)
    } else {
        None
    };
    let memory_diet = memory_diet_flag.unwrap_or_else(|| settings.memory_diet.clone());
    memdiet::spawn(rec.clone(), memory_diet.clone());
    say!(rec, "memory diet            : {memory_diet} (working set returned to Windows when memory is short; commit stays)");
    record::write_run_json(&rec, args);
    record::prune_runs(&rec, &runs_dir, runs_max_gb);
    let pcap_path = pcap_path.or_else(|| Some(rec.path("net.pcap").display().to_string()));
    let logcat_path = logcat_path.or_else(|| Some(rec.path("logcat.txt").display().to_string()));
    let dns_log_path = dns_log_path.or_else(|| Some(rec.path("dns.txt").display().to_string()));
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<sarvadrishti_trace::channel::Command>();
    let live = match sarvadrishti_trace::channel::LiveServer::start(&rec, cmd_tx) {
        Ok(s) => Some(s),
        Err(e) => {
            // Live channel na bane to bhi file recording chalti rahe — par saaf batao.
            eprintln!("warning: live channel not started: {e}");
            rec.event("error", "live_channel", &[("error", sarvadrishti_trace::V::from(e.to_string()))]);
            None
        }
    };
    say!(rec, "run                    : {} ({})", rec.run_id(), rec.dir().display());
    rec.event("run_start", "boot", &[("level", sarvadrishti_trace::V::from(format!("{record_level:?}")))]);

    // 3D GPU: guest ki goldfish-opengl stack ko virtio-gpu transport par bhejo.
    let sp = rec.span("boot.gpu_backend");
    let gfx_backend = if gpu_gfxstream {
        let dir = gpu_lib_dir
            .or_else(gfxstream::default_lib_dir)
            .ok_or("gfxstream not configured: emulator lib64 not found (use --gpu-lib-dir)")?;
        let b = gfxstream::GfxstreamBackend::new(&dir, gpu_gl, 720, 1280, gpu_verbose, gpu_allow_unsigned, guest_api_level)?;
        let caps: Vec<String> = b.capsets_summary();
        say!(rec, "gpu                    : gfxstream {gpu_gl:?} ({}), capsets [{}]", dir.display(), caps.join(", "));
        cmdline.push_str(&format!(
            " androidboot.qemu.gltransport={gltransport} androidboot.qemu.gltransport.drawFlushInterval=800"
        ));
        Some(std::sync::Arc::new(std::sync::Mutex::new(b)))
    } else {
        None
    };
    sp.end();
    let mut sp = rec.span("boot.load_kernel");
    let kernel_path = positional.first().ok_or("usage: sarvadrishti boot <kernel> [ramdisk]")?;
    let kernel = sp.check(std::fs::read(kernel_path).map_err(|e| format!("read {kernel_path}: {e}")))?;
    rec.touch("file", kernel_path, "read", kernel.len() as u64);
    let hdr = bzimage::header(&kernel).map_err(|e| format!("kernel header: {e}"))?;
    say!(rec, "kernel                 : {kernel_path} ({} B)", kernel.len());
    say!(rec, 
        "protocol {:#06x}, setup_sects {}, payload @ {} B, init_size {:.1} MiB, alignment {:.1} MiB, relocatable {}",
        hdr.protocol_version,
        hdr.setup_sectors(),
        hdr.payload_file_offset(),
        hdr.init_size as f64 / (1024.0 * 1024.0),
        hdr.kernel_alignment as f64 / (1024.0 * 1024.0),
        hdr.relocatable
    );

    sp.end();
    let sp = rec.span("boot.ramdisk");
    let ramdisk = match positional.get(1) {
        Some(p) => {
            let mut d = std::fs::read(p).map_err(|e| format!("read {p}: {e}"))?;
            if with_bootconfig {
                d = loader::bootconfig::append_to_initrd(
                    &d,
                    &[
                        "androidboot.hardware = ranchu",
                        "androidboot.selinux = permissive",
                        "androidboot.console = ttyS0",
                        "androidboot.opengles.version = 196609",
                        "androidboot.boot_devices = \"pci0000:00/0000:00:01.0\", \"pci0000:00/0000:00:06.0\", \"pci0000:00/0000:00:07.0\", \"pci0000:00/0000:00:08.0\"",
                    ],
                );
                if !cmdline.contains("bootconfig") {
                    cmdline.push_str(" bootconfig");
                }
            }
            say!(rec, "ramdisk                : {p} ({} B)", d.len());
            Some(d)
        }
        None => None,
    };

    sp.end();
    let sp = rec.span("boot.guest_memory_acpi");
    // RAM 0..ram_size identity-mapped; 32-bit MMIO hole 0xC000_0000 se upar (PCI BARs 0xD000_0000).
    let ram_size = memory_mb * 1024 * 1024;
    say!(rec, "memory                 : {memory_mb} MiB");
    let mut mem = GuestMemory::new(ram_size as usize);
    let initrd = ramdisk
        .as_ref()
        .map(|d| (loader::INITRD_GPA, d.len() as u64));
    {
        let m = mem.as_mut_slice();
        let (gpa, len, _) =
            loader::load_kernel(m, &kernel, loader::KERNEL_GPA).map_err(|e| e.to_string())?;
        say!(rec, "payload loaded         : {len} B at {gpa:#x}");
        if let Some(d) = &ramdisk {
            loader::write_bytes(m, loader::INITRD_GPA, d).map_err(|e| e.to_string())?;
            say!(rec, "initrd placed          : {:#x}", loader::INITRD_GPA);
        }
        // Full ACPI tables: RSDP -> XSDT -> MADT (+IO-APIC) + FADT + HPET.
        let tables = loader::acpi::build_full_smp(
            loader::ACPI_GPA,
            vcpus as u8,
            true,
            sarvadrishti_dev::hpet::HPET_GPA,
            0x608,
        );
        loader::write_bytes(m, loader::ACPI_GPA, &tables.blob).map_err(|e| e.to_string())?;
        say!(rec, 
            "acpi tables            : rsdp {:#x} -> xsdt {:#x} -> madt {:#x} (+fadt+hpet)",
            tables.rsdp_gpa, tables.xsdt_gpa, tables.madt_gpa
        );

        let spec = loader::BootSpec {
            cmdline: &cmdline,
            initrd,
            kernel_gpa: loader::KERNEL_GPA,
            init_size: hdr.init_size,
            kernel_alignment: hdr.kernel_alignment,
            cmdline_size: hdr.cmdline_size.max(2048),
            ram_end: ram_size,
            setup_sects: hdr.setup_sects,
            acpi_rsdp: Some(tables.rsdp_gpa),
        };
        let n = loader::write_boot_params(m, &spec).map_err(|e| e.to_string())?;
        say!(rec, "boot_params @ {:#x}  : e820 entries {n}", loader::BOOT_PARAMS_GPA);
        say!(rec, "cmdline                : {cmdline}");
    }

    sp.end();
    let sp = rec.span("boot.partition");
    // LAPIC page alag se map hota hai: kernel ise GPA 0xFEE00000 par padhta hai
    // aur ye 1 GiB RAM window ke bahar hai.
    let mut lapic = GuestMemory::new(4096);
    lapic.as_mut_slice().copy_from_slice(&loader::lapic_page());

    // Arc: AP threads ko bhi partition chahiye. Sab threads join hone ke baad hi drop hota hai.
    // SMP ke liye har CPU ka LAPIC timer chahiye: hypervisor se asli TSC aur LAPIC timer Hz
    // padh kar CPUID leaf 0x15 bharo (dekho `smp::leaf15_for`). 1 vCPU par purana behaviour.
    let mut cpuid_overrides = Vec::new();
    if vcpus > 1 {
        let probe_part = Partition::new(1).map_err(|e| e.to_string())?;
        let tsc_hz = probe_part.property_u64(0x1007).map_err(|e| e.to_string())?;
        let lapic_hz = probe_part.property_u64(0x1008).map_err(|e| e.to_string())?;
        drop(probe_part);
        let leaf = smp::leaf15_for(tsc_hz, lapic_hz)
            .ok_or_else(|| format!("cannot describe LAPIC timer to guest (tsc {tsc_hz} Hz, lapic {lapic_hz} Hz)"))?;
        say!(rec, 
            "lapic timer            : {lapic_hz} Hz, tsc {tsc_hz} Hz -> cpuid 0x15 = {}/{} (guest tsc {} kHz)",
            leaf.ebx,
            leaf.eax,
            smp::guest_tsc_khz(&leaf)
        );
        cpuid_overrides.push(leaf);
    }
    let part = std::sync::Arc::new(Partition::new_with_cpuid(vcpus, &cpuid_overrides).map_err(|e| e.to_string())?);
    part.map_memory(&mem, 0).map_err(|e| e.to_string())?;
    part.map_memory(&lapic, loader::LAPIC_GPA)
        .map_err(|e| e.to_string())?;
    for vp in 0..vcpus {
        // APs (1..) ka state set nahi karte: Hyper-V unhe wait-for-SIPI me rakhta hai aur
        // guest ka INIT/SIPI khud deliver karta hai (`sarvadrishti smp-probe` se measured).
        part.create_vp(vp).map_err(|e| e.to_string())?;
    }
    say!(rec, "vcpus                  : {vcpus} (host logical CPUs {}, cap {})", host_logical_cpus(), max_safe_vcpus());

    sp.end();
    let sp = rec.span("boot.devices");
    // Legacy devices: PIT (IRQ0) + PIC (vector). Kernel `APIC: Switch to
    // virtual wire mode` ke baad inhi par tick leta hai, isliye MMIO ki
    // zaroorat nahi — vector seedha inject hota hai.
    let mut dev = sarvadrishti_dev::Legacy::new();
    let mut cmos = sarvadrishti_dev::Cmos::new();
    let mut hpet = sarvadrishti_dev::Hpet::new();
    let mut ioapic = sarvadrishti_dev::IoApic::new();
    let mut goldfish_pipe = sarvadrishti_dev::GoldfishPipe::new();

    const VIRTIO_NET_GPA: u64 = 0xD000_1000;
    const VIRTIO_GPU_GPA: u64 = 0xD000_2000;
    // virtio-gpu BAR2 (blob mappings): RAM aur 32-bit MMIO hole dono se bahut upar, 32 GiB par.
    const VIRTIO_GPU_SHM_GPA: u64 = 0x8_0000_0000;
    // Host-visible blob window (ASG rings/buffers + gralloc host-coherent buffers).
    const GPU_SHM_SIZE: u64 = 4 << 30;
    // Goldfish address-space: PCI 00:0a.0, control BAR0 + 1 GiB 64-bit area BAR1 @ 36 GiB.
    const AS_PCI_SLOT: usize = 10;
    const AS_CTRL_GPA: u64 = 0xD000_A000;
    const AS_AREA_GPA: u64 = 0x9_0000_0000;
    const AS_AREA_SIZE: u64 = 1 << 30;
    const VIRTIO_INPUT_GPA: u64 = 0xD000_3000;
    const VIRTIO_CONSOLE_GPA: u64 = 0xD000_7000;
    const VIRTIO_VSOCK_GPA: u64 = 0xD000_8000;

    const DISK_SLOTS: [(usize, u64, u8); 4] = [
        (1, 0xD000_0000, 5),
        (6, 0xD000_4000, 11),
        (7, 0xD000_5000, 12),
        (8, 0xD000_6000, 13),
    ];
    let mut pci_bus = sarvadrishti_virtio::pci::PciBus::new();
    pci_bus.attach(0, sarvadrishti_virtio::pci::PciFunction::host_bridge());
    struct PciBlk {
        slot: usize,
        default_bar: u64,
        irq: usize,
        pci: sarvadrishti_virtio::pci::VirtioPci,
        blk: sarvadrishti_virtio::Blk<sarvadrishti_virtio::disk_layer::Disk>,
    }
    /// `VIRTIO_BLK_F_FLUSH`: guest ka fsync -> `BLK_T_FLUSH` -> host `sync_data`.
    const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
    let mut blk_devs: Vec<PciBlk> = Vec::new();
    for (idx, (p, persistent)) in disk_paths.iter().take(DISK_SLOTS.len()).enumerate() {
        let (slot, bar, irq) = DISK_SLOTS[idx];
        let path = Path::new(p);
        let layer = if *persistent {
            sarvadrishti_virtio::disk_layer::Disk::persistent(path)
        } else {
            sarvadrishti_virtio::disk_layer::Disk::cow(path)
        }
        .map_err(|e| format!("open disk {p}: {e}"))?;
        say!(rec, 
            "disk {idx}                 : {p} ({})",
            if *persistent { "persistent" } else { "copy-on-write, discarded at exit" }
        );
        let sectors = layer.len() / sarvadrishti_virtio::SECTOR_SIZE as u64;
        pci_bus.attach(
            slot,
            sarvadrishti_virtio::pci::PciFunction::virtio_modern(2, 0x01, 0x00, bar as u32, irq),
        );
        blk_devs.push(PciBlk {
            slot,
            default_bar: bar,
            irq: irq as usize,
            pci: sarvadrishti_virtio::pci::VirtioPci::new(1, VIRTIO_BLK_F_FLUSH, sectors.to_le_bytes().to_vec()),
            blk: sarvadrishti_virtio::Blk::new(layer, sectors),
        });
    }
    pci_bus.attach(
        2,
        sarvadrishti_virtio::pci::PciFunction::virtio_modern(1, 0x02, 0x00, VIRTIO_NET_GPA as u32, 6),
    );
    // GPU device pehle banao: BAR2 (host-visible shared memory) sirf tab jab 3D backend
    // blob mapping support kare (`shm_size > 0`). 2D-only mode me koi BAR2 / 3D feature nahi.
    let mut gpu_dev = sarvadrishti_virtio::virtio_gpu::VirtioGpu2d::new(720, 1280);
    if let Some(b) = &gfx_backend {
        gpu_dev = gpu_dev.with_backend(Box::new(gfxstream::SharedBackend(b.clone())), GPU_SHM_SIZE);
    }
    // Blob offset -> woh GPA jahan actually map hua.
    let mut gpu_shm_mapped = std::collections::HashMap::<u64, u64>::new();
    let mut gpu_mmio = sarvadrishti_virtio::virtio_gpu::VirtioGpuMmio::from_gpu(gpu_dev);
    let gpu_shm_size = gpu_mmio.gpu.shm_size();
    let mut gpu_fn =
        sarvadrishti_virtio::pci::PciFunction::virtio_modern(16, 0x03, 0x00, VIRTIO_GPU_GPA as u32, 7);
    if gpu_shm_size > 0 {
        gpu_fn = gpu_fn.with_shared_memory(
            sarvadrishti_virtio::virtio_gpu::SHM_ID_HOST_VISIBLE,
            VIRTIO_GPU_SHM_GPA,
            gpu_shm_size,
        );
    }
    pci_bus.attach(3, gpu_fn);
    pci_bus.attach(
        4,
        sarvadrishti_virtio::pci::PciFunction::virtio_modern(18, 0x09, 0x80, VIRTIO_INPUT_GPA as u32, 14),
    );
    pci_bus.attach(
        5,
        sarvadrishti_virtio::pci::PciFunction::virtio_modern(3, 0x07, 0x80, VIRTIO_CONSOLE_GPA as u32, 15),
    );
    pci_bus.attach(
        9,
        sarvadrishti_virtio::pci::PciFunction::virtio_modern(19, 0x02, 0x80, VIRTIO_VSOCK_GPA as u32, 16),
    );
    // Goldfish address-space (goldfish gralloc/mapper host-memory allocator).
    // Revision 1 zaroori hai (driver probe check karta hai); BAR1 = 64-bit area.
    pci_bus.attach(
        AS_PCI_SLOT,
        sarvadrishti_virtio::pci::PciFunction::generic(
            sarvadrishti_dev::address_space::AS_PCI_VENDOR,
            sarvadrishti_dev::address_space::AS_PCI_DEVICE,
            1,
            0xFF,
            0x00,
            AS_CTRL_GPA as u32,
            sarvadrishti_dev::address_space::AS_CONTROL_SIZE as u32,
        )
        .with_bar64(1, AS_AREA_GPA, AS_AREA_SIZE),
    );
    let mut address_space = sarvadrishti_dev::address_space::AddressSpace::new(AS_AREA_SIZE);
    // Host memory backing HostMemoryAllocator blocks: gpa -> allocation (WHPX me mapped).
    let mut as_host_mem: std::collections::HashMap<u64, GuestMemory> = std::collections::HashMap::new();
    let guest_mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    let pcap_writer = match &pcap_path {
        Some(p) => {
            let f = std::fs::File::create(p).map_err(|e| format!("create pcap {p}: {e}"))?;
            Some(
                sarvadrishti_virtio::pcap_writer::PcapWriter::new(f, 65535)
                    .map_err(|e| format!("pcap header: {e}"))?,
            )
        }
        None => None,
    };
    let mut net_mmio = sarvadrishti_virtio::virtio_net::VirtioNetMmio::new(guest_mac, pcap_writer);
    let mut net_pci = sarvadrishti_virtio::pci::VirtioPci::new(
        2,
        sarvadrishti_virtio::virtio_net::VIRTIO_NET_FEATURES,
        sarvadrishti_virtio::virtio_net::device_config(guest_mac, true),
    );
    let mut host_net = sarvadrishti_virtio::net_host::HostNet::new(
        guest_mac,
        sarvadrishti_virtio::net_host::DnsMode::Sinkhole,
    );
    if net_nat {
        if net_controlled {
            host_net.enable_controlled_nat();
            say!(rec, "network                : CONTROLLED (internet via host; private ranges blocked; rate limit 120 flows/min, 200 MiB; every attempt logged)");
        } else {
            host_net.enable_nat();
            say!(rec, "network                : NAT (internet via host; loopback and private ranges blocked)");
        }
    } else {
        say!(rec, "network                : sinkhole (offline; DNS -> 10.0.2.2, TCP RST)");
    }
    let mut gpu_pci = sarvadrishti_virtio::pci::VirtioPci::new(
        2,
        gpu_mmio.device_features(),
        gpu_mmio.config_bytes(),
    );
    let mut input_mmio = sarvadrishti_virtio::virtio_input::VirtioInputMmio::new();
    // Touchscreen (+ nav keys) jiski geometry GPU scanout se match karti hai.
    let input_cfg = sarvadrishti_virtio::virtio_input::InputConfig::touchscreen(720, 1280);
    let mut input_pci = sarvadrishti_virtio::pci::VirtioPci::new(2, 0, input_cfg.image(0, 0)).with_writable_cfg();
    // Host display window: gfxstream isme frames post karta hai; mouse/keys -> `ui_rx`.
    let ui_shared = std::sync::Arc::new(window::UiShared::default());
    let ui_rx = if want_window {
        let (tx, rx) = std::sync::mpsc::channel();
        let setup = gfx_backend.as_ref().and_then(|b| b.lock().ok().and_then(|b| b.setup_window_fn()));
        if setup.is_none() {
            say!(rec, "window                 : no gfxstream display hook (--gpu gfxstream needed); input only");
        }
        // APK install ke liye SDK ka adb (sirf jab adb bridge on ho).
        let adb = adb_port.and_then(|p| {
            gfxstream::default_lib_dir()
                .and_then(|d| d.parent().and_then(|e| e.parent()).map(|sdk| sdk.join("platform-tools").join("adb.exe")))
                .filter(|a| a.is_file())
                .map(|a| (a, p))
        });
        let client = window::spawn(
            window::UiConfig {
                title: launcher::WINDOW_TITLE.into(),
                fb: (720, 1280),
                scale: window_scale,
                setup,
                adb,
                shared: ui_shared.clone(),
            },
            tx,
        )?;
        say!(rec, "window                 : screen {}x{} px (More ⋯ > Keyboard shortcuts)", client.0, client.1);
        Some(rx)
    } else {
        None
    };
    let mut touch_id = 0i32;
    let mut close_requests = 0u32;
    let mut shutdown_deadline: Option<Instant> = None;
    let sdk_adb = adb_port.and_then(|p| gfxstream::sdk_adb_path().map(|a| (a, p)));
    // Boot overlay ko "home screen ready" ka signal (adb mile to launcher check, warna boot_completed kaafi).
    match &sdk_adb {
        Some((a, p)) => readywatch::spawn(rec.clone(), a.clone(), *p),
        None => record::set_launcher_ready(),
    }
    // App Focus worker (alag thread; adb se guest me kaam karta hai, VM loop block nahi).
    let focus_tx = match &sdk_adb {
        Some((a, p)) => Some(focus::spawn(rec.clone(), a.clone(), *p, focus_initial.take(), decoy_seed)),
        None => {
            if focus_initial.is_some() {
                return Err("--focus needs the adb bridge (--adb-port) and the SDK adb".into());
            }
            None
        }
    };
    let mut console_mmio = sarvadrishti_virtio::virtio_console::VirtioConsoleMmio::new();
    console_mmio.modem.log = modem_log;
    let mut console_pci = sarvadrishti_virtio::pci::VirtioPci::new(
        sarvadrishti_virtio::virtio_console::NUM_QUEUES,
        sarvadrishti_virtio::virtio_console::CONSOLE_FEATURES,
        console_mmio.config_bytes(),
    );
    let mut logcat_file = match &logcat_path {
        Some(p) => Some(std::fs::File::create(p).map_err(|e| format!("create logcat {p}: {e}"))?),
        None => None,
    };
    let mut vsock_mmio = sarvadrishti_virtio::virtio_vsock::VirtioVsockMmio::new();
    let mut vsock_pci = sarvadrishti_virtio::pci::VirtioPci::new(3, 0, vsock_mmio.config_bytes());
    let mut next_vsock_port: u32 = 10000;
    let adb_listener = match adb_port {
        Some(p) => {
            let l = std::net::TcpListener::bind(("127.0.0.1", p))
                .map_err(|e| format!("bind adb 127.0.0.1:{p}: {e}"))?;
            l.set_nonblocking(true).map_err(|e| e.to_string())?;
            say!(rec, "adb bridge             : 127.0.0.1:{p} -> vsock:5555 / 10.0.2.15:5555");
            Some(l)
        }
        None => None,
    };
    let mut adb_clients: Vec<AdbClient> = Vec::new();
    sp.end();

    // Tick thread: har 1 ms vCPU ko cancel karta hai. Isse hume timer
    // poll karne aur vector inject karne ka mauka milta hai; warna guest
    // bina kisi exit ke spin karta reh sakta hai.
    let handle = part.handle();
    let stop_ticks = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ticker_stop = stop_ticks.clone();
    std::thread::spawn(move || {
        #[cfg(windows)]
        {
            #[link(name = "winmm")]
            extern "system" {
                fn timeBeginPeriod(uPeriod: u32) -> u32;
            }
            extern "system" {
                fn GetCurrentThread() -> isize;
                fn SetThreadPriority(hThread: isize, nPriority: i32) -> i32;
            }
            unsafe {
                timeBeginPeriod(1);
                // THREAD_PRIORITY_TIME_CRITICAL (15): 1 host core par vCPU thread guest me spin
                // karta hai; same priority par ticker sirf quantum khatam hone par (~15-30 ms)
                // chalta tha, kernel ke check_timer window me kam ticks pahunchte aur boot har
                // baar panic karta tha. Ticker har wake par sirf ek cancel karta hai, isliye
                // high priority se host starve nahi hota.
                if SetThreadPriority(GetCurrentThread(), 15) == 0 {
                    eprintln!("warning: ticker thread priority not raised (1-core hosts may fail to boot)");
                }
            }
        }
        while !ticker_stop.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
            let _ = sarvadrishti_hv::cancel_run(handle, 0);
        }
    });

    // VirtIO-PCI devices ke pending interrupts IO-APIC ke through vCPU ko inject karo.
    // Ye Exit::Memory ke alawa Exit::Halt aur Exit::Canceled par bhi chalta hai
    // taaki IF=0 ke dauran miss hui ya idle CPU par aayi IRQ deliver ho sake.
    let inject_virtio_irqs = |part: &Partition,
                              ioapic: &sarvadrishti_dev::IoApic,
                              blk_devs: &[PciBlk],
                              net_pci: &sarvadrishti_virtio::pci::VirtioPci,
                              gpu_pci: &sarvadrishti_virtio::pci::VirtioPci,
                              input_pci: &sarvadrishti_virtio::pci::VirtioPci,
                              console_pci: &sarvadrishti_virtio::pci::VirtioPci,
                              vsock_pci: &sarvadrishti_virtio::pci::VirtioPci|
     -> bool {
        let mut any = false;
        for d in blk_devs {
            if d.pci.interrupt_status != 0 {
                if let Some(rt) = ioapic.route(d.irq) {
                    if part.request_interrupt_to(rt.dest as u32, rt.logical, rt.vector).is_ok() {
                        any = true;
                    }
                }
            }
        }
        for (pending, irq) in [
            (net_pci.interrupt_status != 0, 6usize),
            (gpu_pci.interrupt_status != 0, 7usize),
            (input_pci.interrupt_status != 0, 14usize),
            (console_pci.interrupt_status != 0, 15usize),
            (vsock_pci.interrupt_status != 0, 16usize),
        ] {
            if pending {
                if let Some(rt) = ioapic.route(irq) {
                    if part.request_interrupt_to(rt.dest as u32, rt.logical, rt.vector).is_ok() {
                        any = true;
                    }
                }
            }
        }
        any
    };

    // Tick + interrupt inject: agar IO-APIC pin 0 (ya pin 2) unmasked hai to
    // uska vector (`0x30` etc.) inject karo, warna legacy PIC (`0x20`).
    // Saath me pending VirtIO-PCI IRQs bhi poll karke inject karo.
    let tick_and_inject = |part: &Partition,
                           dev: &mut sarvadrishti_dev::Legacy,
                           hpet: &mut sarvadrishti_dev::Hpet,
                           ioapic: &sarvadrishti_dev::IoApic,
                           blk_devs: &[PciBlk],
                           net_pci: &sarvadrishti_virtio::pci::VirtioPci,
                           gpu_pci: &sarvadrishti_virtio::pci::VirtioPci,
                           input_pci: &sarvadrishti_virtio::pci::VirtioPci,
                           console_pci: &sarvadrishti_virtio::pci::VirtioPci,
                           vsock_pci: &sarvadrishti_virtio::pci::VirtioPci,
                           now: Instant|
     -> Result<bool, String> {
        let mut any = false;
        let prev_ticks = dev.irq0_ticks;
        dev.tick(now);
        let new_irq0 = dev.irq0_ticks > prev_ticks;
        if new_irq0 {
            if let Some(rt) = ioapic.route(0).or_else(|| ioapic.route(2)) {
                part.request_interrupt_to(rt.dest as u32, rt.logical, rt.vector).map_err(|e| e.to_string())?;
                any = true;
            }
        }
        if let Some(hpet_irq) = hpet.poll_irq(now) {
            if let Some(rt) = ioapic.route(hpet_irq as usize) {
                part.request_interrupt_to(rt.dest as u32, rt.logical, rt.vector).map_err(|e| e.to_string())?;
                any = true;
            }
        }
        if !any && dev.pending() {
            // Legacy 8259 (ExtINT) hamesha BSP (APIC id 0) par jaata hai.
            if let Some(v) = dev.take_vector() {
                part.request_interrupt(0, v).map_err(|e| e.to_string())?;
                any = true;
            }
        }
        if inject_virtio_irqs(
            part,
            ioapic,
            blk_devs,
            net_pci,
            gpu_pci,
            input_pci,
            console_pci,
            vsock_pci,
        ) {
            any = true;
        }
        Ok(any)
    };

    // 32-bit protected mode: Linux ka `startup_32` khud long mode enable karta hai.
    part.set_regs(
        0,
        &[
            (reg::CR0, 0x11), // PE | ET
            (reg::CR3, 0),
            (reg::CR4, 0),
            (reg::EFER, 0),
            (reg::CS, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x08, attr::CS32)),
            (reg::DS, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x10, attr::DS32)),
            (reg::ES, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x10, attr::DS32)),
            (reg::SS, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x10, attr::DS32)),
            (reg::FS, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x10, attr::DS32)),
            (reg::GS, sarvadrishti_hv::segment(0, 0xffff_ffff, 0x10, attr::DS32)),
            (reg::GDTR, sarvadrishti_hv::table(0, 0)),
            (reg::RIP, loader::KERNEL_GPA as u128),
            (reg::RSP, loader::STACK_TOP_GPA as u128),
            (reg::RSI, loader::BOOT_PARAMS_GPA as u128),
            (reg::RFLAGS, 2),
        ],
    )
    .map_err(|e| e.to_string())?;

    let mut serial = Serial::new();
    // Recording state: per-second counters, serial tap, exit kinds, host process metrics.
    let mut serial_tap = record::SerialTap::new(&rec);
    let mut exit_counts = record::ExitCounts::default();
    let mut last_counters = Instant::now();
    let mut last_cpu = record::process_metrics().map(|m| m.0).unwrap_or(0);
    let mut dns_seen = 0usize;
    let mut dumps = 0u32;
    // Background string-extraction jobs (on-demand dumps); exit par join.
    let mut extract_jobs: Vec<std::thread::JoinHandle<()>> = Vec::new();
    let mut milestone_input = false;
    let mut milestone_gfx = false;
    let trace_exits = rec.level() >= sarvadrishti_trace::Level::Trace;
    let run_sp = rec.span("vm.run");
    let mut exits = 0usize;
    let mut halt = false;
    let mut injected = 0usize;
    let mut probes = 0usize;
    let virt_base_min = 0xffff_ffff_8100_0000u64;
    let started = Instant::now();
    let mut io_other: std::collections::BTreeMap<u16, usize> = std::collections::BTreeMap::new();
    // `--probe` ke liye aakhri 20 exits — spin se pehle kya hua, wahi dikhata hai.
    let mut recent: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let mut kallsyms_tried = false;
    // APs (vCPU 1..) apne threads me; unke device exits isi loop me serve hote hain.
    let aps = smp::Aps::spawn(part.clone(), vcpus);
    let mut ap_reply: Option<std::sync::mpsc::SyncSender<bool>> = None;
    while exits < max_exits {
        // Pichle AP exit ka reply yahan bhejo: koi arm `continue` kare tab bhi AP atke nahi.
        if let Some(r) = ap_reply.take() {
            let _ = r.send(true);
        }
        if started.elapsed() > Duration::from_secs(watchdog_secs) {
            say!(rec, "wall-clock budget ({watchdog_secs} s) exhausted");
            break;
        }
        // Pehle kisi AP ka pending exit; warna vCPU 0 chalao (AP isse cancel karke jaga deta hai).
        let (vp, exit) = match aps.rx.try_recv() {
            Ok(a) => {
                ap_reply = Some(a.reply);
                (a.vp, a.exit)
            }
            Err(_) => (0u32, part.run(0).map_err(|e| e.to_string())?),
        };
        // --- Recording (step 2): har exit gino; har second counters + commands. ---
        exit_counts.bump(&exit);
        if trace_exits {
            rec.event("exit", record::EXIT_KINDS[record::exit_kind(&exit)], &[("vp", sarvadrishti_trace::V::U(vp as u64))]);
        }
        if last_counters.elapsed() >= Duration::from_secs(1) {
            use sarvadrishti_trace::V;
            let secs = last_counters.elapsed().as_secs_f64();
            last_counters = Instant::now();
            serial_tap.pump(&rec, &serial.out);
            let mut f: Vec<(String, V)> = vec![
                ("exits".into(), V::U(exits as u64)),
                ("injected".into(), V::U(injected as u64)),
                ("irq0_ticks".into(), V::U(dev.irq0_ticks as u64)),
                ("serial_bytes".into(), V::U(serial.out.len() as u64)),
            ];
            for (k, d) in record::EXIT_KINDS.iter().zip(exit_counts.take_delta()) {
                f.push((format!("exit_{k}_per_s"), V::F((d as f64 / secs * 10.0).round() / 10.0)));
            }
            for (n, st) in aps.stats.iter().enumerate() {
                use std::sync::atomic::Ordering::Relaxed;
                f.push((format!("vcpu{}_runs", n + 1), V::U(st.runs.load(Relaxed) as u64)));
                f.push((format!("vcpu{}_halts", n + 1), V::U(st.halts.load(Relaxed) as u64)));
                f.push((format!("vcpu{}_forwarded", n + 1), V::U(st.forwarded.load(Relaxed) as u64)));
            }
            for (n, d) in blk_devs.iter().enumerate() {
                f.push((format!("disk{n}_read"), V::U(d.blk.bytes_read)));
                f.push((format!("disk{n}_written"), V::U(d.blk.bytes_written)));
                f.push((format!("disk{n}_flushes"), V::U(d.blk.flushes)));
            }
            if let Some(n) = host_net.nat.as_ref() {
                let s = n.stats;
                f.push(("net_out".into(), V::U(s.bytes_out)));
                f.push(("net_in".into(), V::U(s.bytes_in)));
                f.push(("tcp_opened".into(), V::U(s.tcp_opened)));
                f.push(("udp_flows".into(), V::U(s.udp_flows)));
                f.push(("net_blocked".into(), V::U(s.blocked)));
            }
            if let Some(b) = &gfx_backend {
                if let Ok(b) = b.try_lock() {
                    f.push(("gpu_contexts".into(), V::U(b.stats.contexts as u64)));
                    f.push(("gpu_submits".into(), V::U(b.stats.submits as u64)));
                    f.push(("gpu_errors".into(), V::U(b.stats.errors as u64)));
                    if !milestone_gfx && b.stats.contexts > 0 {
                        milestone_gfx = true;
                        rec.event("milestone", "gpu_renderer_connected", &[]);
                    }
                }
            }
            f.push(("gpu_flushes".into(), V::U(gpu_mmio.gpu.flush_count as u64)));
            if let Some((cpu, ws)) = record::process_metrics() {
                // Host CPU: 100% = ek poora logical core.
                f.push(("host_cpu_pct".into(), V::F((((cpu - last_cpu) as f64 / 1e5 / secs) * 10.0).round() / 10.0)));
                f.push(("host_working_set".into(), V::U(ws)));
                last_cpu = cpu;
            }
            let refs: Vec<(&str, V)> = f.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
            rec.event("counters", "vm", &refs);
            if !milestone_input && input_pci.status & 4 != 0 {
                milestone_input = true;
                rec.event("milestone", "android_input_driver_ok", &[]);
            }
            for q in host_net.dns_queries.iter().skip(dns_seen) {
                rec.event("dns", "query", &[("domain", V::from(q))]);
            }
            dns_seen = host_net.dns_queries.len();
            while let Ok(c) = cmd_rx.try_recv() {
                match c {
                    sarvadrishti_trace::channel::Command::Ping => rec.event("pong", "channel", &[]),
                    sarvadrishti_trace::channel::Command::Focus(_)
                    | sarvadrishti_trace::channel::Command::FocusApk(_)
                    | sarvadrishti_trace::channel::Command::Unfocus
                    | sarvadrishti_trace::channel::Command::FocusDump
                    | sarvadrishti_trace::channel::Command::FileDiff => {
                        let fc = match c {
                            sarvadrishti_trace::channel::Command::Focus(p) => focus::FocusCmd::Focus(p),
                            sarvadrishti_trace::channel::Command::FocusApk(p) => focus::FocusCmd::FocusApk(PathBuf::from(p)),
                            sarvadrishti_trace::channel::Command::Unfocus => focus::FocusCmd::Unfocus,
                            sarvadrishti_trace::channel::Command::FileDiff => focus::FocusCmd::FileDiff,
                            _ => focus::FocusCmd::Dump,
                        };
                        match &focus_tx {
                            Some(w) => w.send(fc),
                            None => rec.event("error", "focus_unavailable", &[("reason", sarvadrishti_trace::V::from("no adb bridge"))]),
                        }
                    }
                    sarvadrishti_trace::channel::Command::Dump => {
                        dumps += 1;
                        // VM sirf snapshot (~3 s) tak rukta hai; strings background me.
                        if let Some(h) = record::ram_dump(&rec, mem.as_slice(), &dumps.to_string(), ram_dump_bin, true) {
                            extract_jobs.push(h);
                        }
                    }
                }
            }
            rec.flush();
        }
        match exit {
            Exit::Halt => {
                // Idle CPU: timer ya VirtIO IRQ due ho to inject karke wapas chalao, warna ruk jao.
                gpu_poll_fences(&mut gpu_mmio, &mut gpu_pci, mem.as_mut_slice());
                if let Some(rx) = &ui_rx {
                    let closes = pump_ui(
                        rx,
                        &input_cfg,
                        &mut input_mmio,
                        &mut input_pci,
                        &mut touch_id,
                        mem.as_mut_slice(),
                    );
                    update_ui_status(&ui_shared, &input_pci, gfx_backend.as_ref(), adb_clients.len());
                    if shutdown_step(closes, &mut close_requests, &mut shutdown_deadline, sdk_adb.as_ref()) {
                        break;
                    }
                }
                let now = Instant::now();
                if tick_and_inject(
                    &part,
                    &mut dev,
                    &mut hpet,
                    &ioapic,
                    &blk_devs,
                    &net_pci,
                    &gpu_pci,
                    &input_pci,
                    &console_pci,
                    &vsock_pci,
                    now,
                )? {
                    injected += 1;
                } else {
                    halt = true;
                    break;
                }
            }
            Exit::IoPort {
                port,
                size,
                is_write,
                rax,
                instr_len,
                ..
            } => {
                let now = Instant::now();
                if sarvadrishti_dev::Legacy::handles(port) {
                    if probe {
                        note_exit(
                            &mut recent,
                            format!(
                                "leg {:<3} 0x{port:04x} = {rax:#x} len={instr_len}",
                                if is_write { "out" } else { "in" }
                            ),
                        );
                    }
                    if is_write {
                        dev.io_write(port, rax as u8, now);
                    } else {
                        let v = dev.io_read(port, now).unwrap_or(0);
                        part.set_regs(vp, &[(reg::RAX, v as u128)])
                            .map_err(|e| e.to_string())?;
                    }
                } else if sarvadrishti_dev::Cmos::handles(port) {
                    if is_write {
                        cmos.write(port, rax as u8);
                    } else {
                        let v = cmos.read(port);
                        part.set_regs(vp, &[(reg::RAX, v as u128)])
                            .map_err(|e| e.to_string())?;
                    }
                } else if Serial::is_serial(port) {
                    if is_write {
                        serial.write(rax as u8);
                    } else {
                        part.set_regs(vp, &[(reg::RAX, serial.read(port) as u128)])
                            .map_err(|e| e.to_string())?;
                    }
                } else if sarvadrishti_virtio::pci::PciBus::handles(port) {
                    if is_write {
                        pci_bus.io_write(port, size, rax as u32);
                    } else {
                        let v = pci_bus.io_read(port, size);
                        part.set_regs(vp, &[(reg::RAX, v as u128)])
                            .map_err(|e| e.to_string())?;
                    }
                } else {
                    if port == loader::acpi::PM1A_CNT_PORT
                        && is_write
                        && loader::acpi::is_s5_request(rax as u16)
                    {
                        part.advance_rip(vp, instr_len).map_err(|e| e.to_string())?;
                        say!(rec, "guest powered off      : ACPI S5 (clean shutdown)");
                        break;
                    }
                    if port == 0x64 && is_write && (rax as u8) == 0xfe {
                        part.advance_rip(vp, instr_len).map_err(|e| e.to_string())?;
                        say!(rec, "guest requested reset (out 0x64, 0xfe)");
                        break;
                    }
                    *io_other.entry(port).or_insert(0) += 1;
                    // Unmapped I/O port reads (e.g. PCI 0xCFC..0xCFF) return all-1s (no device)
                    if !is_write {
                        part.set_regs(vp, &[(reg::RAX, 0xFFFF_FFFF)])
                            .map_err(|e| e.to_string())?;
                    }
                    if probe {
                        note_exit(
                            &mut recent,
                            format!(
                                "io  {:<3} 0x{port:04x} = {rax:#x}",
                                if is_write { "out" } else { "in" }
                            ),
                        );
                    }
                }
                part.advance_rip(vp, instr_len).map_err(|e| e.to_string())?;
            }
            Exit::Cpuid { default, .. } => {
                part.set_regs(
                    vp,
                    &[
                        (reg::RAX, default[0] as u128),
                        (reg::RBX, default[1] as u128),
                        (reg::RCX, default[2] as u128),
                        (reg::RDX, default[3] as u128),
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
            // Kernel apne MSRs khud set karta hai; unknown reads 0.
            Exit::Msr { msr, is_write, rax } => {
                if probe {
                    note_exit(
                        &mut recent,
                        format!(
                            "msr {:<3} 0x{msr:x} = {rax:#x}",
                            if is_write { "wr" } else { "rd" }
                        ),
                    );
                }
                if !is_write {
                    part.set_regs(vp, &[(reg::RAX, 0)]).map_err(|e| e.to_string())?;
                }
            }
            Exit::InterruptWindow => {}
            Exit::Canceled => {
                // Tick thread ne vCPU roka: timer + VirtIO IRQs poll karo aur vector inject.
                gpu_poll_fences(&mut gpu_mmio, &mut gpu_pci, mem.as_mut_slice());
                if let Some(rx) = &ui_rx {
                    let closes = pump_ui(
                        rx,
                        &input_cfg,
                        &mut input_mmio,
                        &mut input_pci,
                        &mut touch_id,
                        mem.as_mut_slice(),
                    );
                    update_ui_status(&ui_shared, &input_pci, gfx_backend.as_ref(), adb_clients.len());
                    if shutdown_step(closes, &mut close_requests, &mut shutdown_deadline, sdk_adb.as_ref()) {
                        break;
                    }
                }
                let now = Instant::now();
                if tick_and_inject(
                    &part,
                    &mut dev,
                    &mut hpet,
                    &ioapic,
                    &blk_devs,
                    &net_pci,
                    &gpu_pci,
                    &input_pci,
                    &console_pci,
                    &vsock_pci,
                    now,
                )? {
                    injected += 1;
                }
                // Host TCP (127.0.0.1:<adb_port>) <-> guest adbd (vsock:5555) bridge.
                if let Some(listener) = &adb_listener {
                    pump_adb(listener, &mut adb_clients, &mut vsock_mmio, &mut next_vsock_port);
                }
                // NAT host-side events -> guest RX (backlog 512 frames tak).
                {
                    let backlog = net_mmio.net.rx_backlog();
                    if backlog < 512 {
                        let frames = host_net.poll(512 - backlog);
                        if !frames.is_empty() {
                            for fr in &frames {
                                let _ = net_mmio.net.enqueue_rx(fr, record::wall_now());
                            }
                        }
                    }
                    if net_mmio.net.rx_backlog() > 0 && net_pci.status & 0x4 != 0 {
                        net_mmio.transport.queues[0] = net_pci.queues[0];
                        if net_mmio.deliver_rx(mem.as_mut_slice()).is_ok() {
                            net_pci.queues[0] = net_mmio.transport.queues[0];
                            if net_mmio.transport.interrupt_status != 0 {
                                net_pci.interrupt_status |= 1;
                                net_mmio.transport.interrupt_status = 0;
                                if let Some(rt) = ioapic.route(6) {
                                    let _ = part.request_interrupt_to(rt.dest as u32, rt.logical, rt.vector);
                                }
                            }
                        }
                    }
                }
                if adb_listener.is_some() {
                    vsock_mmio.transport.queues[0] = vsock_pci.queues[0];
                    if vsock_mmio.deliver_rx(mem.as_mut_slice()).is_ok() {
                        vsock_pci.queues[0] = vsock_mmio.transport.queues[0];
                        if vsock_mmio.transport.interrupt_status != 0 {
                            vsock_pci.interrupt_status |= 1;
                            vsock_mmio.transport.interrupt_status = 0;
                            if let Some(rt) = ioapic.route(16) {
                                let _ = part.request_interrupt_to(rt.dest as u32, rt.logical, rt.vector);
                            }
                        }
                    }
                }
                // Stall diagnostics sirf `--probe` par — normal boot output saaf
                // rehta hai. 5 s, 10 s, 15 s par guest kahan hai, batata hai.
                if probe
                    && probes < 3
                    && started.elapsed() > Duration::from_secs(5 * (probes as u64 + 1))
                {
                    let r = part
                        .get_regs(0, &[reg::RIP, reg::RFLAGS, reg::RBX, reg::RSP])
                        .map_err(|e| e.to_string())?;
                    say!(rec, 
                        "probe @{:>2}s           : rip {:#x} rflags {:#x} pic imr {:#04x} irr {:#04x} isr {:#04x} port61 {:#04x} x{}",
                        5 * (probes + 1),
                        r[0],
                        r[1],
                        dev.pic.master_imr(),
                        dev.pic.master_irr(),
                        dev.pic.master_isr(),
                        dev.port_b_last,
                        dev.port_b_reads
                    );
                    // Kernel text ka physical base 0x1000000 hai (decompressor
                    // ka `output:`). `nokaslr` ke saath virt - 0xffffffff81000000
                    // = phys offset, isliye loop ke bytes padhe ja sakte hain.
                    // Direct map base (nokaslr): 0xffff888000000000.
                    let rbx = r[2] as u64;
                    say!(rec, "  rbx {rbx:#x} rsp {:#x}", r[3]);
                    // Direct map (nokaslr) 0xffff888000000000, ya kernel image
                    // map 0xffffffff81000000 -> 0x1000000.
                    let gpa_opt = if (0xffff_8880_0000_0000..0xffff_8880_4000_0000).contains(&rbx) {
                        Some((rbx - 0xffff_8880_0000_0000) as usize)
                    } else if rbx >= virt_base_min {
                        Some(0x0100_0000 + (rbx - virt_base_min) as usize)
                    } else {
                        None
                    };
                    if let Some(gpa) = gpa_opt {
                        let hot = mem.as_slice()[gpa..gpa + 8].to_vec();
                        say!(rec, 
                            "  [rbx] @{gpa:#x}       : {:02x} {:02x} {:02x} {:02x} {:02x} {:02x} {:02x} {:02x}",
                            hot[0], hot[1], hot[2], hot[3], hot[4], hot[5], hot[6], hot[7]
                        );
                    }
                    let virt_base = 0xffff_ffff_8100_0000u64;
                    let rip_v = r[0] as u64;
                    if (virt_base..0xffff_ffff_c000_0000).contains(&rip_v) {
                        let gpa = 0x0100_0000u64 + (rip_v - virt_base);
                        let start = gpa as usize;
                        let from = start.saturating_sub(0x60);
                        for row in 0..0x60 / 16 {
                            let o = from + row * 16;
                            if let Some(chunk) = mem.as_slice().get(o..o + 16) {
                                let hex: Vec<String> =
                                    chunk.iter().map(|b| format!("{b:02x}")).collect();
                                say!(rec, "  code @{o:#09x}      : {}", hex.join(" "));
                            }
                        }
                        let sp = (r[3] as u64).saturating_sub(0xffff_ffff_8100_0000) as usize
                            + 0x0100_0000;
                        let words: Vec<String> = (0..8)
                            .filter_map(|k| {
                                let o = sp + k * 8;
                                mem.as_slice()
                                    .get(o..o + 8)
                                    .map(|b| format!("{:016x}", u64::from_le_bytes(b.try_into().unwrap())))
                            })
                            .collect();
                        say!(rec, "  stack            : {}", words.join(" "));
                    }

                    // kallsyms: decompressed kernel GPA 0x1000000 par hai. Uske
                    // 64 MiB window me tables dhoondo aur RIP/RBX/stack ko naam do.
                    if !kallsyms_tried {
                        kallsyms_tried = true;
                        let start = 0x0100_0000usize;
                        let end = (start + (64 << 20)).min(mem.as_slice().len());
                        let kallsyms =
                            sarvadrishti_img::kallsyms::Kallsyms::parse(&mem.as_slice()[start..end]);
                        say!(rec, 
                            "  kallsyms         : {}",
                            match &kallsyms {
                                Some(ks) => format!("{} symbols", ks.len()),
                                None => "tables not found".to_string(),
                            }
                        );
                        for (label, addr) in [("rip", r[0] as u64), ("rbx", r[2] as u64)] {
                            match kallsyms.as_ref().and_then(|ks| ks.lookup(addr)) {
                                Some((name, off)) => {
                                    say!(rec, "  symbol @{label:<8} : {name}+{off:#x}")
                                }
                                None => say!(rec, "  symbol @{label:<8} : <unresolved>"),
                            }
                        }
                        if r[0] as u64 >= virt_base {
                            let sp = (r[3] as u64).saturating_sub(0xffff_ffff_8100_0000) as usize + 0x0100_0000;
                            if let Some(ks) = &kallsyms {
                                for k in 0..32 {
                                    let o = sp + k * 8;
                                    if o + 8 <= mem.as_slice().len() {
                                        let w = u64::from_le_bytes(mem.as_slice()[o..o + 8].try_into().unwrap());
                                        if w >= 0xffff_ffff_8100_0000 {
                                            if let Some((name, off)) = ks.lookup(w) {
                                                say!(rec, "  stack[{k}]         : {name}+{off:#x} ({w:#x})");
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !recent.is_empty() {
                        say!(rec, "  last exits       :");
                        for line in &recent {
                            say!(rec, "    {line}");
                        }
                    }
                    probes += 1;
                }
                continue;
            }
            Exit::Memory { gpa, is_write, .. } => {
                let r = part.get_regs(vp, &[reg::RIP, reg::CR3]).map_err(|e| e.to_string())?;
                let rip = r[0] as u64;
                let cr3 = r[1] as u64;
                let mslice = mem.as_slice();
                let insn_gpa = translate_gva_to_gpa(mslice, cr3, rip).unwrap_or_else(|| {
                    if rip >= 0xffff_ffff_8100_0000 {
                        (0x0100_0000 + (rip - 0xffff_ffff_8100_0000)) as usize
                    } else if (0xffff_8880_0000_0000..0xffff_8880_4000_0000).contains(&rip) {
                        (rip - 0xffff_8880_0000_0000) as usize
                    } else {
                        rip as usize
                    }
                });
                let end = (insn_gpa + 15).min(mslice.len());
                let insn_bytes = if insn_gpa < mslice.len() {
                    &mslice[insn_gpa..end]
                } else {
                    &[]
                };
                let decoded = match sarvadrishti_hv::mmio_decode::decode_mmio(insn_bytes) {
                    Ok(d) => d,
                    Err(e) => {
                        say!(rec, 
                            "mmio decode failed     : gpa {gpa:#x} write={is_write} rip {rip:#x} err={e:?}"
                        );
                        break;
                    }
                };
                let now = Instant::now();
                let (write_val, op_size) = match decoded.op {
                    sarvadrishti_hv::mmio_decode::MmioOp::StoreReg { reg: r_idx, size } => {
                        let v = part.get_regs(vp, &[r_idx.0 as u32]).map_err(|e| e.to_string())?;
                        (Some(v[0] as u64), size)
                    }
                    sarvadrishti_hv::mmio_decode::MmioOp::StoreImm { imm, size } => (Some(imm), size),
                    sarvadrishti_hv::mmio_decode::MmioOp::Load { size, .. } => (None, size),
                };
                let net_base = pci_bus.bar0(2).unwrap_or(VIRTIO_NET_GPA);
                let gpu_base = pci_bus.bar0(3).unwrap_or(VIRTIO_GPU_GPA);
                let inp_base = pci_bus.bar0(4).unwrap_or(VIRTIO_INPUT_GPA);
                let con_base = pci_bus.bar0(5).unwrap_or(VIRTIO_CONSOLE_GPA);
                let vsock_base = pci_bus.bar0(9).unwrap_or(VIRTIO_VSOCK_GPA);
                let mut load_val = 0u64;
                if sarvadrishti_dev::hpet::Hpet::handles(gpa) {
                    if let Some(v) = write_val {
                        hpet.write(gpa, op_size, v, now);
                    } else {
                        load_val = hpet.read(gpa, op_size, now);
                    }
                } else if sarvadrishti_dev::ioapic::IoApic::handles(gpa) {
                    if let Some(v) = write_val {
                        ioapic.write(gpa, v as u32);
                    } else {
                        load_val = ioapic.read(gpa) as u64;
                    }
                } else if let Some(off) = pci_bus
                    .bar0(AS_PCI_SLOT)
                    .and_then(|b| gpa.checked_sub(b))
                    .filter(|o| *o < sarvadrishti_dev::address_space::AS_CONTROL_SIZE)
                {
                    if let Some(v) = write_val {
                        address_space.write(off, v as u32, mem.as_mut_slice());
                        apply_as_ops(&part, &mut address_space, &mut as_host_mem)?;
                    } else {
                        load_val = address_space.read(off) as u64;
                    }
                } else if sarvadrishti_dev::GoldfishPipe::handles(gpa) {
                    if let Some(v) = write_val {
                        let irq_pending = goldfish_pipe.write(gpa, v as u32, mem.as_mut_slice());
                        let route10 = ioapic.route(10);
                        if probe {
                            say!(rec, 
                                "goldfish_pipe wr {gpa:#x} sz={op_size} val={v:#x} irq_pending={irq_pending} route10={route10:?}"
                            );
                        }
                        if irq_pending {
                            if let Some(rt) = route10 {
                                let _ = part.request_interrupt_to(rt.dest as u32, rt.logical, rt.vector);
                            }
                        }
                    } else {
                        load_val = goldfish_pipe.read(gpa, mem.as_mut_slice()) as u64;
                        if probe {
                            say!(rec, "goldfish_pipe rd {gpa:#x} sz={op_size} val={load_val:#x}");
                        }
                    }
                } else if let Some(d) = blk_devs.iter_mut().find(|d| {
                    let b = pci_bus.bar0(d.slot).unwrap_or(d.default_bar);
                    (b..b + 0x1000).contains(&gpa)
                }) {
                    let b = pci_bus.bar0(d.slot).unwrap_or(d.default_bar);
                    let off = gpa - b;
                    if let Some(v) = write_val {
                        if d.pci.write(off, op_size, v).is_some() {
                            d.blk.queue = d.pci.queues[0];
                            let _ = d.blk.notify(mem.as_mut_slice());
                            d.pci.queues[0] = d.blk.queue;
                            d.pci.interrupt_status |= 1;
                        }
                    } else {
                        load_val = d.pci.read(off, op_size);
                    }
                } else if (net_base..net_base + 0x1000).contains(&gpa) {
                    let off = gpa - net_base;
                    if let Some(v) = write_val {
                        if let Some(q) = net_pci.write(off, op_size, v) {
                            net_mmio.transport.queues[0] = net_pci.queues[0];
                            net_mmio.transport.queues[1] = net_pci.queues[1];
                            if q == 1 {
                                if let Ok(frames) = net_mmio.notify_tx(mem.as_mut_slice(), record::wall_now()) {
                                    for frame in frames {
                                        // App Focus: marked packet ka flow live event (focus band ho to ek atomic load).
                                        focus::observe_tx(&rec, &frame);
                                        for reply in host_net.on_guest_frame(&frame) {
                                            let _ = net_mmio.net.enqueue_rx(&reply, record::wall_now());
                                        }
                                    }
                                    let _ = net_mmio.deliver_rx(mem.as_mut_slice());
                                }
                            } else if q == 0 {
                                let _ = net_mmio.deliver_rx(mem.as_mut_slice());
                            }
                            net_pci.queues[0] = net_mmio.transport.queues[0];
                            net_pci.queues[1] = net_mmio.transport.queues[1];
                            if net_mmio.transport.interrupt_status != 0 {
                                net_pci.interrupt_status |= 1;
                                net_mmio.transport.interrupt_status = 0;
                            }
                        }
                    } else {
                        load_val = net_pci.read(off, op_size);
                    }
                } else if (gpu_base..gpu_base + 0x1000).contains(&gpa) {
                    let off = gpa - gpu_base;
                    if let Some(v) = write_val {
                        if let Some(q) = gpu_pci.write(off, op_size, v) {
                            // Blob release wale command par queue rukti hai: ops lagao, phir aage badho.
                            loop {
                                gpu_notify(&mut gpu_mmio, &mut gpu_pci, q, mem.as_mut_slice());
                                let more = gpu_mmio.gpu.release_pending();
                                apply_gpu_shm_ops(&part, &pci_bus, &mut gpu_mmio, VIRTIO_GPU_SHM_GPA, &mut gpu_shm_mapped)?;
                                if !more {
                                    break;
                                }
                            }
                        }
                    } else {
                        load_val = gpu_pci.read(off, op_size);
                    }
                } else if (inp_base..inp_base + 0x1000).contains(&gpa) {
                    let off = gpa - inp_base;
                    if let Some(v) = write_val {
                        let notified = input_pci.write(off, op_size, v).is_some();
                        if input_pci.cfg_written {
                            // Guest ne select/subsel likha: us query ka config image do.
                            input_pci.cfg_written = false;
                            let (sel, sub) = (input_pci.device_cfg[0], input_pci.device_cfg[1]);
                            input_pci.device_cfg = input_cfg.image(sel, sub);
                        }
                        if notified {
                            input_mmio.transport.queues[0] = input_pci.queues[0];
                            let _ = input_mmio.deliver(mem.as_mut_slice());
                            input_pci.queues[0] = input_mmio.transport.queues[0];
                            if input_mmio.transport.interrupt_status != 0 {
                                input_pci.interrupt_status |= 1;
                                input_mmio.transport.interrupt_status = 0;
                            }
                        }
                    } else {
                        load_val = input_pci.read(off, op_size);
                    }
                } else if (con_base..con_base + 0x1000).contains(&gpa) {
                    let off = gpa - con_base;
                    if let Some(v) = write_val {
                        if let Some(q) = console_pci.write(off, op_size, v) {
                            for qi in 0..sarvadrishti_virtio::virtio_console::NUM_QUEUES {
                                console_mmio.transport.queues[qi] = console_pci.queues[qi];
                            }
                            let _ = console_mmio.notify_queue(mem.as_mut_slice(), q);
                            for qi in 0..sarvadrishti_virtio::virtio_console::NUM_QUEUES {
                                console_pci.queues[qi] = console_mmio.transport.queues[qi];
                            }
                            if console_mmio.transport.interrupt_status != 0 {
                                console_pci.interrupt_status |= 1;
                                console_mmio.transport.interrupt_status = 0;
                            }
                            for t in console_mmio.modem.take_transcript() {
                                say!(rec, "modem: {t}");
                            }
                            let lines = console_mmio.take_logcat_lines();
                            if !lines.is_empty() {
                                use std::io::Write;
                                if let Some(f) = logcat_file.as_mut() {
                                    for line in &lines {
                                        let _ = writeln!(f, "{line}");
                                    }
                                    let _ = f.flush();
                                } else if probe {
                                    for line in &lines {
                                        say!(rec, "[logcat] {line}");
                                    }
                                }
                            }
                        }
                    } else {
                        load_val = console_pci.read(off, op_size);
                    }
                } else if (vsock_base..vsock_base + 0x1000).contains(&gpa) {
                    let off = gpa - vsock_base;
                    if let Some(v) = write_val {
                        if let Some(q) = vsock_pci.write(off, op_size, v) {
                            for qi in 0..3 {
                                vsock_mmio.transport.queues[qi] = vsock_pci.queues[qi];
                            }
                            let _ = vsock_mmio.notify_queue(mem.as_mut_slice(), q);
                            for qi in 0..3 {
                                vsock_pci.queues[qi] = vsock_mmio.transport.queues[qi];
                            }
                            if vsock_mmio.transport.interrupt_status != 0 {
                                vsock_pci.interrupt_status |= 1;
                                vsock_mmio.transport.interrupt_status = 0;
                            }
                        }
                    } else {
                        load_val = vsock_pci.read(off, op_size);
                    }
                } else if probe {
                    note_exit(
                        &mut recent,
                        format!("mmio {} {gpa:#x} @rip {rip:#x}", if is_write { "wr" } else { "rd" }),
                    );
                }
                if let sarvadrishti_hv::mmio_decode::MmioOp::Load { reg: r_idx, size } = decoded.op {
                    let masked = match size {
                        1 => load_val & 0xFF,
                        2 => load_val & 0xFFFF,
                        4 => load_val & 0xFFFF_FFFF,
                        _ => load_val,
                    };
                    part.set_regs(vp, &[(r_idx.0 as u32, masked as u128)])
                        .map_err(|e| e.to_string())?;
                }
                part.advance_rip(vp, decoded.len).map_err(|e| e.to_string())?;
                // Virtio PCI IRQ inject (disks + net/gpu/input) jab interrupt pending ho.
                let _ = inject_virtio_irqs(
                    &part,
                    &ioapic,
                    &blk_devs,
                    &net_pci,
                    &gpu_pci,
                    &input_pci,
                    &console_pci,
                    &vsock_pci,
                );
            }
            other => {
                let r = part.get_regs(vp, &[reg::RIP]).map_err(|e| e.to_string())?;
                if probe {
                    note_exit(&mut recent, format!("other  {other:?} @rip {:#x}", r[0]));
                }
                say!(rec, "exit                   : {other:?} at rip {:#x}", r[0]);
                break;
            }
        }
        exits += 1;
    }

    stop_ticks.store(true, std::sync::atomic::Ordering::Relaxed);
    serial_tap.pump(&rec, &serial.out);
    // AP counters: har extra vCPU ne sach me guest code chalaya ya nahi (runs/exits proof).
    for (i, st) in aps.stats.iter().enumerate() {
        use std::sync::atomic::Ordering::Relaxed;
        say!(rec, 
            "vcpu{} runs / fwd / local / halts : {} / {} / {} / {}",
            i + 1,
            st.runs.load(Relaxed),
            st.forwarded.load(Relaxed),
            st.local.load(Relaxed),
            st.halts.load(Relaxed)
        );
    }
    drop(ap_reply.take());
    aps.shutdown();
    {
        let mut run_sp = run_sp;
        run_sp.set("exits", exits as u64);
        run_sp.set("seconds", started.elapsed().as_secs_f64());
        run_sp.end();
    }

    let text = serial.text();
    say!(rec, "\nexits                  : {exits}");
    say!(rec, "halted                 : {halt}");
    say!(rec, "serial bytes           : {}", serial.out.len());
    say!(rec, "irq0 ticks / injected  : {} / {injected}", dev.irq0_ticks);
    say!(rec, 
        "pit reload0 / vectors  : {:#x} / {}",
        dev.pit.reload0(),
        dev.pic.delivered
    );
    say!(rec, 
        "virtio-net             : status={:#x} q0_desc={:#x} q1_desc={:#x}",
        net_pci.status, net_pci.queues[0].desc_addr, net_pci.queues[1].desc_addr
    );
    if !io_other.is_empty() {
        say!(rec, "other io ports         : {io_other:?}");
    }
    say!(rec, "\n--- guest serial ---");
    if text.is_empty() {
        say!(rec, "(nothing)");
    } else {
        print!("{text}");
        if !text.ends_with('\n') {
            say!(rec);
        }
    }
    say!(rec, "--- end ---");

    if carve_ram {
        let report = run_ram_carve(mem.as_slice());
        say!(rec, 
            "ram carve              : {} dex headers, {} ascii strings (min_len=8)",
            report.dex_hits.len(),
            report.string_hits.len()
        );
        for d in report.dex_hits.iter().take(10) {
            say!(rec, "  dex @ {:#010x}     : {} bytes", d.offset, d.file_size);
        }
        for s in report.string_hits.iter().take(20) {
            say!(rec, "  str @ {:#010x}     : {}", s.offset, s.value);
        }
        if let Some(out_path) = &carve_ram_out {
            let body = format_ram_carve_report(&report);
            std::fs::write(out_path, body)
                .map_err(|e| format!("write carve-ram {out_path}: {e}"))?;
            say!(rec, "ram carve saved        : {out_path}");
        }
    }

    // Network summary: guest ne kin domains ko resolve kiya (analysis ke liye), NAT counters.
    {
        let mut uniq: Vec<&String> = host_net.dns_queries.iter().collect();
        uniq.sort();
        uniq.dedup();
        say!(rec, "dns queries            : {} ({} unique domains)", host_net.dns_queries.len(), uniq.len());
        if let Some(n) = host_net.nat.as_ref() {
            // Har connection attempt ka record run folder me (exfiltration dekhne ke liye).
            let tsv: String = n.conn_log().iter().map(|c| format!("{}\t{}\t{}.{}.{}.{}\t{}\t{}\n", c.ms, c.proto, c.dst[0], c.dst[1], c.dst[2], c.dst[3], c.dport, c.verdict)).collect();
            if let Err(e) = std::fs::write(rec.path("connections.tsv"), tsv) {
                say!(rec, "connections.tsv         : write failed: {e}");
            }
            let s = n.stats;
            say!(rec, 
                "nat                    : tcp opened {} refused {} | udp flows {} | blocked {} | out {} KiB in {} KiB",
                s.tcp_opened, s.tcp_refused, s.udp_flows, s.blocked, s.bytes_out / 1024, s.bytes_in / 1024
            );
        }
        if let Some(path) = &dns_log_path {
            let body: String = uniq.iter().map(|d| format!("{d}\n")).collect();
            match std::fs::write(path, body) {
                Ok(()) => say!(rec, "dns log                : {path}"),
                Err(e) => say!(rec, "dns log FAILED         : {path}: {e}"),
            }
        }
    }

    // Persistent disks: final fsync (copy-on-write disks ke writes yahin discard hote hain).
    for (i, d) in blk_devs.iter_mut().enumerate() {
        use std::io::Write;
        if d.blk.disk.is_persistent() {
            match d.blk.disk.flush() {
                Ok(()) => say!(rec, "disk {i} synced          : persistent"),
                Err(e) => say!(rec, "disk {i} sync FAILED     : {e}"),
            }
        } else if d.blk.disk.discarded_bytes() > 0 {
            say!(rec, "disk {i} discarded       : {} KiB of guest writes", d.blk.disk.discarded_bytes() / 1024);
        }
    }

    if let Some(b) = &gfx_backend {
        if let Ok(b) = b.lock() {
            let s = b.stats;
            say!(rec, 
                "gfxstream              : ctx {} res {} blobs {} submits {} ({} B) fences {} pending {} errors {} flushes {}",
                s.contexts, s.resources, s.blobs, s.submits, s.submit_bytes, s.fences,
                gpu_mmio.pending_fences(), s.errors, gpu_mmio.gpu.flush_count
            );
        }
    }

    if let Some(shot_path) = &screenshot_path {
        let (w, h, rgba) = snapshot_gpu_rgba(&gpu_mmio.gpu);
        write_screenshot(Path::new(shot_path), w, h, &rgba)?;
        say!(rec, 
            "screenshot             : {shot_path} ({w}x{h}, scanout_id={}, flushes={})",
            gpu_mmio.gpu.scanout_resource_id, gpu_mmio.gpu.flush_count
        );
    }

    // Run ke end me RAM ka final snapshot + strings (vCPUs ruk chuke: consistent).
    for h in extract_jobs {
        let _ = h.join();
    }
    // Focus worker: app ka pcap likh kar khatam (guest band hai, adb nahi).
    if let Some(w) = focus_tx {
        w.finish();
    }
    if carve_at_exit || ram_dump_at_exit {
        record::ram_final(&rec, mem.as_slice(), ram_dump_at_exit);
    }
    if let Some(l) = live {
        l.shutdown();
    }
    Ok(())
}

#[cfg(not(windows))]
fn cmd_boot(_args: &[String]) -> Result<(), String> {
    Err("WHPX backend is Windows-only".into())
}

/// 4-level x86-64 page walk (CR3 se kernel module / vmalloc / KASLR RIP ko GPA me badalta hai).
fn translate_gva_to_gpa(mem: &[u8], cr3: u64, vaddr: u64) -> Option<usize> {
    let read_u64 = |pa: usize| -> Option<u64> {
        let bytes: [u8; 8] = mem.get(pa..pa + 8)?.try_into().ok()?;
        Some(u64::from_le_bytes(bytes))
    };
    const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
    const PRESENT: u64 = 1;
    const PAGE_SIZE: u64 = 1 << 7;

    let pml4_base = (cr3 & ADDR_MASK) as usize;
    if pml4_base == 0 {
        return None;
    }
    let pml4e = read_u64(pml4_base + (((vaddr >> 39) & 0x1FF) as usize) * 8)?;
    if pml4e & PRESENT == 0 {
        return None;
    }
    let pdpt_base = (pml4e & ADDR_MASK) as usize;
    let pdpte = read_u64(pdpt_base + (((vaddr >> 30) & 0x1FF) as usize) * 8)?;
    if pdpte & PRESENT == 0 {
        return None;
    }
    if pdpte & PAGE_SIZE != 0 {
        return Some(((pdpte & 0x000F_FFFF_C000_0000) | (vaddr & 0x3FFF_FFFF)) as usize);
    }
    let pd_base = (pdpte & ADDR_MASK) as usize;
    let pde = read_u64(pd_base + (((vaddr >> 21) & 0x1FF) as usize) * 8)?;
    if pde & PRESENT == 0 {
        return None;
    }
    if pde & PAGE_SIZE != 0 {
        return Some(((pde & 0x000F_FFFF_FFE0_0000) | (vaddr & 0x1F_FFFF)) as usize);
    }
    let pt_base = (pde & ADDR_MASK) as usize;
    let pte = read_u64(pt_base + (((vaddr >> 12) & 0x1FF) as usize) * 8)?;
    if pte & PRESENT == 0 {
        return None;
    }
    Some(((pte & ADDR_MASK) | (vaddr & 0xFFF)) as usize)
}

struct RamCarveReport {
    dex_hits: Vec<sarvadrishti_hv::mem_carve::CarvedDex>,
    string_hits: Vec<sarvadrishti_hv::mem_carve::CarvedString>,
}

/// Guest RAM se DEX headers aur printable ASCII strings carve karta hai.
fn run_ram_carve(ram: &[u8]) -> RamCarveReport {
    RamCarveReport {
        dex_hits: sarvadrishti_hv::mem_carve::carve_dex_headers(ram, 256),
        string_hits: sarvadrishti_hv::mem_carve::carve_ascii_strings(ram, 8, 512),
    }
}

fn format_ram_carve_report(report: &RamCarveReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# RAM Carve Report: {} dex headers, {} ascii strings\n",
        report.dex_hits.len(),
        report.string_hits.len()
    ));
    for d in &report.dex_hits {
        out.push_str(&format!("DEX\t{:#010x}\t{}\n", d.offset, d.file_size));
    }
    for s in &report.string_hits {
        out.push_str(&format!("STR\t{:#010x}\t{}\n", s.offset, s.value));
    }
    out
}

/// Active scanout resource ka RGBA framebuffer nikalta hai (fallback: black frame).
/// Window status strip ke liye asli VMM signals:
/// phase 1 = guest ka virtio-input driver DRIVER_OK (Android userspace aa raha hai),
/// phase 2 = koi gfxstream context bana (SurfaceFlinger renderer se juda).
#[cfg(windows)]
fn update_ui_status(
    shared: &window::UiShared,
    input_pci: &sarvadrishti_virtio::pci::VirtioPci,
    gfx: Option<&std::sync::Arc<std::sync::Mutex<gfxstream::GfxstreamBackend>>>,
    adb_clients: usize,
) {
    use std::sync::atomic::Ordering;
    shared.adb_clients.store(adb_clients as u32, Ordering::Relaxed);
    let phase = shared.phase.load(Ordering::Relaxed);
    if phase >= 2 {
        return;
    }
    let renderer_up = gfx.and_then(|g| g.try_lock().ok().map(|b| b.stats.contexts > 0)).unwrap_or(false);
    let next = if renderer_up {
        2
    } else if input_pci.status & 0x4 != 0 {
        1
    } else {
        0
    };
    if next > phase {
        shared.phase.store(next, Ordering::Relaxed);
    }
}

/// Ek host adb TCP client jo guest adbd (vsock:5555) se juda hai.
#[cfg(windows)]
struct AdbClient {
    stream: std::net::TcpStream,
    port: u32,
    /// Guest -> host bytes jo socket ne abhi tak nahi liye (non-blocking `WouldBlock`).
    to_tcp: std::collections::VecDeque<u8>,
    opened: std::time::Instant,
}

/// Guest -> host backlog is se upar ho to host se aur nahi padhte (backpressure).
#[cfg(windows)]
const ADB_TCP_BACKLOG_MAX: usize = 4 << 20;
#[cfg(windows)]
const ADB_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Naye adb clients accept karo aur har client ke liye dono direction pump karo.
///
/// - vsock driver ready na ho to socket turant band: adb server retry karta hai (warna ek
///   kabhi-na-judne-wala socket device ko hamesha `offline` dikhata hai).
/// - host -> guest sirf guest ke vsock credit jitna padha jaata hai.
/// - guest -> host `WouldBlock` par buffer me rehta hai, connection nahi tootta.
#[cfg(windows)]
fn pump_adb(
    listener: &std::net::TcpListener,
    clients: &mut Vec<AdbClient>,
    vsock: &mut sarvadrishti_virtio::virtio_vsock::VirtioVsockMmio,
    next_port: &mut u32,
) {
    use std::io::{ErrorKind, Read, Write};
    while let Ok((stream, _)) = listener.accept() {
        if !vsock.driver_ready {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            continue;
        }
        // adbd guest me bina auth ke hai: sirf isi Windows user ke processes andar aayein.
        if !peer::client_is_same_user(&stream) {
            eprintln!("adb bridge: refused a connection from another user (or an unidentified process)");
            let _ = stream.shutdown(std::net::Shutdown::Both);
            continue;
        }
        let _ = stream.set_nonblocking(true);
        let _ = stream.set_nodelay(true);
        *next_port = next_port.wrapping_add(1).max(1024);
        vsock.open_host_conn(*next_port, 5555);
        clients.push(AdbClient {
            stream,
            port: *next_port,
            to_tcp: std::collections::VecDeque::new(),
            opened: std::time::Instant::now(),
        });
    }
    clients.retain_mut(|c| {
        let p = c.port;
        let drop_conn = |vsock: &mut sarvadrishti_virtio::virtio_vsock::VirtioVsockMmio, s: &std::net::TcpStream| {
            vsock.close_host_conn(p, 5555);
            let _ = s.shutdown(std::net::Shutdown::Both);
            false
        };
        if !vsock.is_connected(p, 5555) && !vsock.is_closed(p, 5555) {
            // Guest ne abhi RESPONSE nahi diya.
            if c.opened.elapsed() > ADB_CONNECT_TIMEOUT {
                return drop_conn(vsock, &c.stream);
            }
            return true;
        }
        // guest -> host
        c.to_tcp.extend(vsock.take_guest_data(p, 5555));
        while !c.to_tcp.is_empty() {
            let (head, _) = c.to_tcp.as_slices();
            match c.stream.write(head) {
                Ok(0) => return drop_conn(vsock, &c.stream),
                Ok(n) => {
                    c.to_tcp.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return drop_conn(vsock, &c.stream),
            }
        }
        if vsock.is_closed(p, 5555) {
            // Guest ne band kiya: bacha hua data flush hone tak rukho.
            return if c.to_tcp.is_empty() { drop_conn(vsock, &c.stream) } else { true };
        }
        // host -> guest, credit ke andar
        let mut buf = [0u8; 16 * 1024];
        while c.to_tcp.len() < ADB_TCP_BACKLOG_MAX {
            let want = vsock.host_credit(p, 5555).min(buf.len());
            if want == 0 {
                break;
            }
            match c.stream.read(&mut buf[..want]) {
                Ok(0) => return drop_conn(vsock, &c.stream),
                Ok(n) => vsock.send_host_data(p, 5555, &buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return drop_conn(vsock, &c.stream),
            }
        }
        true
    });
}

/// Window close ka graceful shutdown. `true` = run loop ab ruke.
/// - Pehla close: guest se `reboot -p` (adb) -> ACPI S5 par loop khud rukta hai; 20 s timeout.
/// - Doosra close ya timeout: force stop (persistent disks phir bhi sync hote hain).
#[cfg(windows)]
fn shutdown_step(
    closes: u32,
    close_requests: &mut u32,
    deadline: &mut Option<std::time::Instant>,
    adb: Option<&(PathBuf, u16)>,
) -> bool {
    *close_requests += closes;
    if *close_requests >= 2 {
        println!("window closed          : force stop");
        return true;
    }
    if *close_requests == 1 && deadline.is_none() {
        let Some((adb, port)) = adb.cloned() else {
            println!("window closed          : no adb for graceful shutdown, stopping");
            return true;
        };
        println!("window closed          : asking Android to power off (up to 20 s)");
        *deadline = Some(std::time::Instant::now() + std::time::Duration::from_secs(20));
        std::thread::spawn(move || {
            let serial = format!("127.0.0.1:{port}");
            let _ = std::process::Command::new(&adb).args(["connect", &serial]).output();
            let _ = std::process::Command::new(&adb).args(["-s", &serial, "shell", "reboot", "-p"]).output();
        });
    }
    if deadline.is_some_and(|d| std::time::Instant::now() > d) {
        println!("window closed          : guest did not power off in 20 s, stopping");
        return true;
    }
    false
}

/// Window ke UI events ko virtio-input events me badlo aur guest ki eventq me deliver karo.
/// `true` = window band ho gaya.
#[cfg(windows)]
fn pump_ui(
    rx: &std::sync::mpsc::Receiver<window::UiEvent>,
    cfg: &sarvadrishti_virtio::virtio_input::InputConfig,
    input: &mut sarvadrishti_virtio::virtio_input::VirtioInputMmio,
    pci: &mut sarvadrishti_virtio::pci::VirtioPci,
    touch_id: &mut i32,
    mem: &mut [u8],
) -> u32 {
    use window::UiEvent;
    let mut closes = 0u32;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            UiEvent::TouchDown { x, y } => {
                *touch_id = (*touch_id + 1) & 0xFFFF;
                input.touch(cfg, *touch_id, x, y, true);
            }
            UiEvent::TouchMove { x, y } => input.touch(cfg, *touch_id, x, y, false),
            UiEvent::TouchUp => input.touch_up(),
            UiEvent::Key { code, pressed } => input.push_key(code, pressed),
            UiEvent::Closed => closes += 1,
        }
    }
    // DRIVER_OK (status bit 2) ke baad hi eventq valid hai.
    if input.pending_len() > 0 && pci.status & 0x4 != 0 {
        input.transport.queues[0] = pci.queues[0];
        if let Ok(n) = input.deliver(mem) {
            pci.queues[0] = input.transport.queues[0];
            if n > 0 {
                pci.interrupt_status |= 1;
                input.transport.interrupt_status = 0;
            }
        }
    }
    closes
}

/// Address-space HostMemoryAllocator ke map/unmap requests: har allocation ke liye fresh
/// zeroed page-aligned host memory jo WHPX me us GPA par map hoti hai.
#[cfg(windows)]
fn apply_as_ops(
    part: &sarvadrishti_hv::Partition,
    dev: &mut sarvadrishti_dev::address_space::AddressSpace,
    host_mem: &mut std::collections::HashMap<u64, sarvadrishti_hv::GuestMemory>,
) -> Result<(), String> {
    use sarvadrishti_dev::address_space::AsMemOp;
    for op in dev.take_ops() {
        match op {
            AsMemOp::MapHost { gpa, len } => {
                let m = sarvadrishti_hv::GuestMemory::new(len as usize);
                part.map_memory(&m, gpa).map_err(|e| format!("address-space map @{gpa:#x}: {e}"))?;
                host_mem.insert(gpa, m);
            }
            AsMemOp::Unmap { gpa, len } => {
                part.unmap_range(gpa, len)
                    .map_err(|e| format!("address-space unmap @{gpa:#x}: {e}"))?;
                host_mem.remove(&gpa);
            }
        }
    }
    Ok(())
}

/// GPU queue notify: PCI transport ki queue state MMIO model me copy karo, process karo,
/// wapas copy karo aur ISR set karo. `q == 0` controlq, `q == 1` cursorq.
#[cfg(windows)]
fn gpu_notify(
    gpu: &mut sarvadrishti_virtio::virtio_gpu::VirtioGpuMmio,
    pci: &mut sarvadrishti_virtio::pci::VirtioPci,
    q: u16,
    mem: &mut [u8],
) {
    let qi = q as usize;
    if qi > 1 || qi >= pci.queues.len() {
        return;
    }
    gpu.transport.queues[qi] = pci.queues[qi];
    let _ = if qi == 0 { gpu.notify_ctrl(mem) } else { gpu.notify_cursor(mem) };
    pci.queues[qi] = gpu.transport.queues[qi];
    if gpu.transport.interrupt_status != 0 {
        pci.interrupt_status |= 1;
        gpu.transport.interrupt_status = 0;
    }
}

/// 3D backend ke retired fences par ruke hue controlq entries complete karo.
#[cfg(windows)]
fn gpu_poll_fences(
    gpu: &mut sarvadrishti_virtio::virtio_gpu::VirtioGpuMmio,
    pci: &mut sarvadrishti_virtio::pci::VirtioPci,
    mem: &mut [u8],
) {
    if gpu.pending_fences() == 0 {
        return;
    }
    gpu.transport.queues[0] = pci.queues[0];
    if let Ok(n) = gpu.poll_fences(mem) {
        pci.queues[0] = gpu.transport.queues[0];
        if n > 0 {
            pci.interrupt_status |= 1;
            gpu.transport.interrupt_status = 0;
        }
    }
}

/// `RESOURCE_MAP_BLOB` / `UNMAP_BLOB` se queue hue shared-memory changes WHPX par apply karo.
/// BAR2 base guest ki current programming se aata hai (default `default_base`).
#[cfg(windows)]
fn apply_gpu_shm_ops(
    part: &sarvadrishti_hv::Partition,
    pci_bus: &sarvadrishti_virtio::pci::PciBus,
    gpu: &mut sarvadrishti_virtio::virtio_gpu::VirtioGpuMmio,
    default_base: u64,
    mapped: &mut std::collections::HashMap<u64, u64>,
) -> Result<(), String> {
    use sarvadrishti_virtio::virtio_gpu::ShmOp;
    let ops = gpu.gpu.take_shm_ops();
    if ops.is_empty() {
        return Ok(());
    }
    let base = pci_bus.bar64(3).unwrap_or(default_base);
    // Ek op fail ho to bhi baaki unmaps zaroor lagao; pehla error aakhir me lautao.
    let mut first_error = None;
    let mut unmap_failed = false;
    for op in ops {
        match op {
            ShmOp::Map { offset, host_addr, len } => {
                // SAFETY: backend ne `host_addr..+len` ko page-aligned blob memory ke roop me
                // diya hai jo `UNMAP_BLOB`/`UNREF` (jo pehle `ShmOp::Unmap` queue karta hai) tak
                // valid rehta hai; device ne offset/len ko BAR2 size ke andar validate kiya hai.
                match unsafe {
                    part.map_host_range(host_addr as *mut std::ffi::c_void, base + offset, len, true)
                } {
                    Ok(()) => {
                        mapped.insert(offset, base + offset);
                    }
                    Err(e) => {
                        first_error.get_or_insert(format!("gpu blob map @{:#x}: {e}", base + offset));
                    }
                }
            }
            ShmOp::Unmap { offset, len } => {
                // Wahi GPA jahan map hua tha; guest ne baad me BAR2 hila diya ho to bhi.
                let Some(gpa) = mapped.remove(&offset) else {
                    continue;
                };
                if let Err(e) = part.unmap_range(gpa, len) {
                    unmap_failed = true;
                    first_error.get_or_insert(format!("gpu blob unmap @{gpa:#x}: {e}"));
                }
            }
            ShmOp::Release { resource_id, unref } => {
                // Unmap fail hua to memory free mat karo (leak use-after-free se behtar).
                if !unmap_failed {
                    gpu.gpu.release_blob(resource_id, unref);
                }
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn snapshot_gpu_rgba(gpu: &sarvadrishti_virtio::virtio_gpu::VirtioGpu2d) -> (u32, u32, Vec<u8>) {
    if let Some(frame) = gpu.framebuffer_rgba() {
        return frame;
    }
    let w = gpu.width.max(1);
    let h = gpu.height.max(1);
    (w, h, vec![0u8; (w as usize) * (h as usize) * 4])
}

/// Zero-dependency screenshot writer: `.ppm` ke liye P6, warna uncompressed PNG.
fn write_screenshot(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let bytes = if ext == "ppm" {
        encode_ppm_rgba(width, height, rgba)?
    } else {
        encode_png_rgba(width, height, rgba)?
    };
    std::fs::write(path, bytes).map_err(|e| format!("write {}: {e}", path.display()))
}

fn encode_ppm_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() < expected {
        return Err(format!("rgba buffer too small: {} < {expected}", rgba.len()));
    }
    let mut out = format!("P6\n{width} {height}\n255\n").into_bytes();
    for px in rgba[..expected].chunks_exact(4) {
        out.extend_from_slice(&px[..3]);
    }
    Ok(out)
}

/// Pure-Rust uncompressed RGBA PNG encoder (zlib stored blocks, zero external crates).
fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let w = width as usize;
    let h = height as usize;
    let expected = w * h * 4;
    if rgba.len() < expected {
        return Err(format!("rgba buffer too small: {} < {expected}", rgba.len()));
    }
    let mut raw = Vec::with_capacity(h * (1 + w * 4));
    for row in 0..h {
        raw.push(0); // filter type 0 (None)
        let start = row * w * 4;
        raw.extend_from_slice(&rgba[start..start + w * 4]);
    }

    // Zlib stream: CMF=0x78, FLG=0x01, stored deflate blocks (max 65535 B each), Adler-32.
    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);
    let chunks: Vec<&[u8]> = if raw.is_empty() {
        vec![&[]]
    } else {
        raw.chunks(65535).collect()
    };
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = if idx + 1 == chunks.len() { 1u8 } else { 0u8 };
        let len = chunk.len() as u16;
        zlib.push(is_last);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(64 + zlib.len());
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_buf = Vec::with_capacity(4 + data.len());
    crc_buf.extend_from_slice(kind);
    crc_buf.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_buf).to_be_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + byte as u32) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_and_ppm_encoders_emit_valid_headers() {
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255];
        let ppm = encode_ppm_rgba(2, 1, &rgba).unwrap();
        assert!(ppm.starts_with(b"P6\n2 1\n255\n"));
        assert_eq!(&ppm[ppm.len() - 6..], &[255, 0, 0, 0, 255, 0]);

        let png = encode_png_rgba(2, 1, &rgba).unwrap();
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn ram_carve_finds_dex_and_strings() {
        let mut ram = vec![0u8; 512];
        ram[32..54].copy_from_slice(b"http://10.0.2.2:5555/x");
        ram[200..208].copy_from_slice(b"dex\n039\0");
        ram[232..236].copy_from_slice(&2048u32.to_le_bytes());
        ram[236..240].copy_from_slice(&0x70u32.to_le_bytes());
        let report = run_ram_carve(&ram);
        assert_eq!(report.dex_hits.len(), 1);
        assert_eq!(report.string_hits.len(), 1);
        let text = format_ram_carve_report(&report);
        assert!(text.contains("http://10.0.2.2:5555/x"));
        assert!(text.contains("DEX\t"));
    }

    #[test]
    fn page_walk_translates_4k_and_2m_gvas() {
        let mut mem = vec![0u8; 0x8000];
        let cr3 = 0x1000u64;
        // PML4[511] -> PDPT @ 0x2000
        mem[0x1000 + 511 * 8..0x1000 + 511 * 8 + 8].copy_from_slice(&(0x2000u64 | 1).to_le_bytes());
        // PDPT[511] -> PD @ 0x3000
        mem[0x2000 + 511 * 8..0x2000 + 511 * 8 + 8].copy_from_slice(&(0x3000u64 | 1).to_le_bytes());
        // PD[0] -> PT @ 0x4000
        mem[0x3000..0x3008].copy_from_slice(&(0x4000u64 | 1).to_le_bytes());
        // PT[0x153] -> GPA 0x6000
        mem[0x4000 + 0x153 * 8..0x4000 + 0x153 * 8 + 8].copy_from_slice(&(0x6000u64 | 1).to_le_bytes());
        let gva = 0xffff_ffff_c015_3067u64;
        assert_eq!(translate_gva_to_gpa(&mem, cr3, gva), Some(0x6067));
    }
}
