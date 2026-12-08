//! `sarvadrishti smp-probe`: kya WHPX (Hyper-V ka in-platform xAPIC) dusre vCPU ko
//! INIT/SIPI se khud start karta hai? Chhota test, Android nahi.
//!
//! Layout (sab identity-mapped, paging off):
//! - vCPU 0 (BSP), 32-bit protected mode, code 0x1000: LAPIC enable karta hai, APIC id 1 ko
//!   INIT + 2x SIPI (vector 0x08 => AP 0x8000 par real mode me start) bhejta hai, phir
//!   0x9000 par marker ka wait karke `out 0xE9, 0x42` aur `hlt`.
//! - vCPU 1 (AP), code 0x8000: `out 0xE9, 0xAB`, marker 0x9000 = 0xAB, `hlt`.
//!
//! Har vCPU apne thread me chalta hai; ek watchdog 5 s baad dono ko cancel karta hai taaki
//! kuch bhi atke to probe khud band ho jaye (PC hang na ho).

#[cfg(windows)]
pub fn cmd_smp_probe(_args: &[String]) -> Result<(), String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use sarvadrishti_hv::{attr, reg, Exit, GuestMemory, Partition};

    const BSP_CODE: usize = 0x1000;
    const AP_CODE: usize = 0x8000;
    const MARKER: usize = 0x9000;

    // BSP: 32-bit flat code. Absolute addresses disp32 se (paging off, koi sign-extension issue nahi).
    #[rustfmt::skip]
    let bsp: Vec<u8> = vec![
        0xC7, 0x05, 0xF0, 0x00, 0xE0, 0xFE, 0xFF, 0x01, 0x00, 0x00, // SVR = 0x1FF (APIC software enable)
        0xC7, 0x05, 0x10, 0x03, 0xE0, 0xFE, 0x00, 0x00, 0x00, 0x01, // ICR high: dest APIC id 1
        0xC7, 0x05, 0x00, 0x03, 0xE0, 0xFE, 0x00, 0x45, 0x00, 0x00, // ICR low: INIT, assert, level
        0xB9, 0x00, 0x00, 0x10, 0x00, 0xE2, 0xFE,                   // chhota delay
        0xC7, 0x05, 0x00, 0x03, 0xE0, 0xFE, 0x08, 0x46, 0x00, 0x00, // SIPI vector 0x08 => 0x8000
        0xB9, 0x00, 0x00, 0x10, 0x00, 0xE2, 0xFE,                   // delay
        0xC7, 0x05, 0x00, 0x03, 0xE0, 0xFE, 0x08, 0x46, 0x00, 0x00, // dusra SIPI (spec ke hisaab se)
        0x80, 0x3D, 0x00, 0x90, 0x00, 0x00, 0xAB,                   // cmp byte [0x9000], 0xAB
        0x75, 0xF7,                                                 // jne cmp (AP ka wait)
        0xB0, 0x42, 0xE6, 0xE9,                                     // out 0xE9, 0x42: BSP ne AP dekha
        0xF4,                                                       // hlt
    ];
    // AP: real mode (CS=0x0800, IP=0, DS=0 after INIT).
    #[rustfmt::skip]
    let ap: Vec<u8> = vec![
        0xB0, 0xAB, 0xE6, 0xE9,             // out 0xE9, 0xAB: AP chal raha hai
        0xC6, 0x06, 0x00, 0x90, 0xAB,       // mov byte [0x9000], 0xAB
        0xF4, 0xEB, 0xFD,                   // hlt; jmp hlt
    ];

    let mut mem = GuestMemory::new(16 * 1024 * 1024);
    {
        let m = mem.as_mut_slice();
        m[BSP_CODE..BSP_CODE + bsp.len()].copy_from_slice(&bsp);
        m[AP_CODE..AP_CODE + ap.len()].copy_from_slice(&ap);
    }

    let part = Partition::new(2).map_err(|e| e.to_string())?;
    println!("partition vcpus        : {}", part.processor_count().map_err(|e| e.to_string())?);
    part.map_memory(&mem, 0).map_err(|e| e.to_string())?;
    part.create_vp(0).map_err(|e| e.to_string())?;
    part.create_vp(1).map_err(|e| e.to_string())?;

    // Sirf BSP ka state set karte hain; AP ko jaan-boojh kar chhoda hai: Hyper-V use
    // wait-for-SIPI me rakhe, yahi to test karna hai.
    let flat = |sel: u16, a: u16| sarvadrishti_hv::segment(0, 0xffff_ffff, sel, a);
    part.set_regs(
        0,
        &[
            (reg::CR0, 0x11), // PE | ET, paging off
            (reg::CS, flat(0x08, attr::CS32)),
            (reg::DS, flat(0x10, attr::DS32)),
            (reg::ES, flat(0x10, attr::DS32)),
            (reg::SS, flat(0x10, attr::DS32)),
            (reg::RIP, BSP_CODE as u128),
            (reg::RSP, 0x7000),
            (reg::RFLAGS, 2),
        ],
    )
    .map_err(|e| e.to_string())?;

    let handle = part.handle();
    let done = AtomicBool::new(false);
    let t0 = Instant::now();
    let results: Vec<(u32, Vec<String>)> = std::thread::scope(|s| {
        // Watchdog: 5 s me khatam na ho to dono vCPU cancel.
        s.spawn(|| {
            while t0.elapsed() < Duration::from_secs(5) && !done.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
            }
            done.store(true, Ordering::Relaxed);
            for vp in 0..2 {
                let _ = sarvadrishti_hv::cancel_run(handle, vp);
            }
        });
        let run = |vp: u32| {
            let part = &part;
            let done = &done;
            move || {
                let mut log = Vec::new();
                for _ in 0..1000 {
                    let r = part.run(vp);
                    let ms = t0.elapsed().as_millis();
                    match r {
                        Ok(Exit::IoPort { port, rax, instr_len, .. }) => {
                            log.push(format!("{ms:>5} ms io port 0x{port:x} value 0x{:02x}", rax as u8));
                            let _ = part.advance_rip(vp, instr_len);
                        }
                        Ok(Exit::Halt) => {
                            log.push(format!("{ms:>5} ms halt"));
                            if vp == 0 {
                                done.store(true, Ordering::Relaxed);
                                let _ = sarvadrishti_hv::cancel_run(part.handle(), 1);
                            }
                            // AP hlt ke baad bhi chal sakta hai; cancel aane tak wait.
                            if done.load(Ordering::Relaxed) {
                                break;
                            }
                        }
                        Ok(Exit::Canceled) => {
                            log.push(format!("{ms:>5} ms canceled"));
                            if done.load(Ordering::Relaxed) {
                                break;
                            }
                        }
                        Ok(other) => {
                            log.push(format!("{ms:>5} ms exit {other:?}"));
                            break;
                        }
                        Err(e) => {
                            log.push(format!("{ms:>5} ms error {e}"));
                            break;
                        }
                    }
                }
                (vp, log)
            }
        };
        let a = s.spawn(run(0));
        let b = s.spawn(run(1));
        vec![a.join().unwrap_or((0, vec!["thread panic".into()])), b.join().unwrap_or((1, vec!["thread panic".into()]))]
    });

    for (vp, log) in &results {
        println!("--- vCPU {vp}");
        for l in log {
            println!("  {l}");
        }
    }
    let marker = mem.as_slice()[MARKER];
    let ok = marker == 0xAB;
    println!("AP marker at 0x9000    : 0x{marker:02x}");
    println!("result                 : {}", if ok { "PASS: Hyper-V started vCPU 1 via INIT/SIPI" } else { "FAIL: vCPU 1 never ran the SIPI code" });
    if ok { Ok(()) } else { Err("smp probe failed".into()) }
}

#[cfg(not(windows))]
pub fn cmd_smp_probe(_args: &[String]) -> Result<(), String> {
    Err("smp-probe needs Windows (WHPX)".into())
}

/// `sarvadrishti apic-probe`: Hyper-V ke emulated LAPIC timer ki asli frequency naapo, aur guest ko
/// dikhne wale timer CPUID bits (leaf 1 ECX: TSC-deadline bit 24, leaf 0x15 crystal) print karo.
/// LAPIC count aur TSC dono guest ke andar back-to-back padhe jaate hain, isliye exit latency
/// ratio ko kharab nahi karti. lapic_hz = tsc_hz * dCount / dTsc.
#[cfg(windows)]
pub fn cmd_apic_probe(_args: &[String]) -> Result<(), String> {
    use std::time::Instant;
    use sarvadrishti_hv::{attr, reg, Exit, GuestMemory, Partition};

    #[rustfmt::skip]
    let code: Vec<u8> = vec![
        0xC7, 0x05, 0xF0, 0x00, 0xE0, 0xFE, 0xFF, 0x01, 0x00, 0x00, // SVR = 0x1FF
        0xB8, 0x01, 0x00, 0x00, 0x00, 0x0F, 0xA2,                   // cpuid(1)
        0x89, 0xC8, 0xE7, 0xEA,                                     // out 0xEA, ecx
        0xB8, 0x15, 0x00, 0x00, 0x00, 0x0F, 0xA2,                   // cpuid(0x15)
        0xE7, 0xEB, 0x89, 0xD8, 0xE7, 0xEC, 0x89, 0xC8, 0xE7, 0xED, // out eax, ebx, ecx
        0xC7, 0x05, 0xE0, 0x03, 0xE0, 0xFE, 0x0B, 0x00, 0x00, 0x00, // divide config = /1
        0xC7, 0x05, 0x20, 0x03, 0xE0, 0xFE, 0x20, 0x00, 0x01, 0x00, // LVT timer masked, one-shot
        0xC7, 0x05, 0x80, 0x03, 0xE0, 0xFE, 0xFF, 0xFF, 0xFF, 0xFF, // initial count
        0xB9, 0x06, 0x00, 0x00, 0x00,                               // 6 samples
        // L:
        0xA1, 0x90, 0x03, 0xE0, 0xFE,                               // eax = current count
        0xE7, 0xEE,                                                 // out 0xEE, eax
        0x0F, 0x31, 0xE7, 0xE8,                                     // rdtsc; out 0xE8, eax (low)
        0x51, 0xB9, 0x00, 0x00, 0x00, 0x01, 0xE2, 0xFE, 0x59,       // spin
        0xE2, 0xEA,                                                 // loop L
        0xE7, 0xEF,                                                 // out 0xEF: done
        0xF4,
    ];
    let mut mem = GuestMemory::new(16 * 1024 * 1024);
    mem.as_mut_slice()[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let part = Partition::new(1).map_err(|e| e.to_string())?;
    for (name, code) in [("ProcessorClockFrequency", 0x1007u32), ("InterruptClockFrequency", 0x1008)] {
        match part.property_u64(code) {
            Ok(v) => println!("{name:<23}: {v} Hz"),
            Err(e) => println!("{name:<23}: unavailable ({e})"),
        }
    }
    part.map_memory(&mem, 0).map_err(|e| e.to_string())?;
    part.create_vp(0).map_err(|e| e.to_string())?;
    let flat = |sel: u16, a: u16| sarvadrishti_hv::segment(0, 0xffff_ffff, sel, a);
    part.set_regs(
        0,
        &[
            (reg::CR0, 0x11),
            (reg::CS, flat(0x08, attr::CS32)),
            (reg::DS, flat(0x10, attr::DS32)),
            (reg::ES, flat(0x10, attr::DS32)),
            (reg::SS, flat(0x10, attr::DS32)),
            (reg::RIP, 0x1000),
            (reg::RSP, 0x7000),
            (reg::RFLAGS, 2),
        ],
    )
    .map_err(|e| e.to_string())?;

    let t0 = Instant::now();
    let mut counts: Vec<(u32, f64)> = Vec::new(); // (lapic count, host seconds)
    let mut tscs: Vec<u32> = Vec::new();
    for _ in 0..200 {
        match part.run(0).map_err(|e| e.to_string())? {
            Exit::IoPort { port, rax, instr_len, .. } => {
                let v = rax as u32;
                match port {
                    0xEA => println!("cpuid(1).ecx           : {v:#010x} (tsc-deadline bit24 = {}, x2apic bit21 = {})", (v >> 24) & 1, (v >> 21) & 1),
                    0xEB => println!("cpuid(0x15).eax        : {v}"),
                    0xEC => println!("cpuid(0x15).ebx        : {v}"),
                    0xED => println!("cpuid(0x15).ecx (Hz)   : {v}"),
                    0xEE => counts.push((v, t0.elapsed().as_secs_f64())),
                    0xE8 => tscs.push(v),
                    _ => {}
                }
                part.advance_rip(0, instr_len).map_err(|e| e.to_string())?;
                if port == 0xEF {
                    break;
                }
            }
            other => {
                println!("exit {other:?}");
                break;
            }
        }
    }
    // Host TSC frequency: Windows QPC ke against nahi, guest ke rdtsc ko host wall time se.
    let mut ratios = Vec::new();
    for w in 1..counts.len().min(tscs.len()) {
        let dc = counts[w - 1].0.wrapping_sub(counts[w].0) as f64; // count neeche jaata hai
        let dt = tscs[w].wrapping_sub(tscs[w - 1]) as f64;
        let dh = counts[w].1 - counts[w - 1].1;
        if dt > 0.0 && dh > 0.0 {
            println!("sample {w}: dCount {dc:>12.0}  dTsc {dt:>12.0}  host {:.3} ms  lapic/tsc {:.6}  lapic(host) {:.1} MHz", dh * 1e3, dc / dt, dc / dh / 1e6);
            ratios.push(dc / dt);
        }
    }
    if ratios.is_empty() {
        return Err("no LAPIC timer samples".into());
    }
    ratios.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!("median lapic/tsc ratio : {:.6}", ratios[ratios.len() / 2]);
    Ok(())
}

#[cfg(not(windows))]
pub fn cmd_apic_probe(_args: &[String]) -> Result<(), String> {
    Err("apic-probe needs Windows (WHPX)".into())
}
