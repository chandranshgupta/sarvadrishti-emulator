//! Multi-vCPU (SMP) support: AP threads aur host safety caps.
//!
//! Model: har AP (vCPU 1..N) apne host thread me `WHvRunVirtualProcessor` chalata hai.
//! Guest code wahan seedha host core par chalta hai (yahi asli parallelism hai). Jab AP ko
//! device chahiye (I/O port, MMIO, MSR), uska thread exit ko main loop ko bhejta hai aur reply
//! ka wait karta hai. Isse saara device state ek hi thread me rehta hai (koi lock/race nahi),
//! aur purana single-CPU device code bina badle sab vCPUs ke liye kaam karta hai.
//!
//! Halt/Cancel/CPUID/interrupt-window AP thread khud handle karta hai (device state nahi chahiye).

/// Host ke logical CPUs (threads). Pata na chale to 1.
pub fn host_logical_cpus() -> u32 {
    std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1)
}

/// Is host par kitne vCPUs safe hain: host ke liye 2 logical CPUs chhodo, aur MADT cap.
pub fn max_safe_vcpus_for(host_logical: u32) -> u32 {
    host_logical.saturating_sub(2).clamp(1, sarvadrishti_loader::acpi::MAX_CPUS as u32)
}

pub fn max_safe_vcpus() -> u32 {
    max_safe_vcpus_for(host_logical_cpus())
}

/// CPUID leaf 0x15 (TSC/crystal ratio) jo guest kernel ko LAPIC timer ki frequency batata hai.
///
/// Kyun: Hyper-V ka emulated LAPIC timer chalta hai (200 MHz, `sarvadrishti apic-probe` se measured),
/// par leaf 0x15 khaali hai aur TSC-deadline nahi hai, isliye Linux timer ko calibrate karke
/// "verification failure" par band kar deta hai. SMP me har CPU ko apna timer chahiye, warna
/// boot atak jaata hai. Leaf 0x15 bharne par Linux `lapic_timer_period = crystal_khz*1000/HZ`
/// seedha set karta hai aur calibration chhod deta hai.
///
/// Linux 5.15 `native_calibrate_tsc`: tsc_khz = crystal_khz * ebx / eax, `unsigned int` me.
/// Isliye `crystal_khz * ebx` 32-bit me fit hona chahiye: hum us limit ke andar sabse
/// kareeb fraction (continued-fraction convergents) chunte hain.
pub fn leaf15_for(tsc_hz: u64, lapic_hz: u64) -> Option<sarvadrishti_hv::CpuidOverride> {
    let crystal_khz = lapic_hz / 1000;
    if crystal_khz == 0 || tsc_hz < lapic_hz || lapic_hz > u32::MAX as u64 {
        return None;
    }
    let max_num = (u32::MAX as u64) / crystal_khz; // ebx ki upper limit (overflow se bachne ko)
    // tsc_khz / crystal_khz ka best rational approx, numerator <= max_num.
    let (target_n, target_d) = (tsc_hz / 1000, crystal_khz);
    let (mut p0, mut q0, mut p1, mut q1) = (0u64, 1u64, 1u64, 0u64);
    let (mut n, mut d) = (target_n, target_d);
    let (mut best_p, mut best_q) = (0u64, 1u64);
    while d != 0 {
        let a = n / d;
        let (p2, q2) = (a * p1 + p0, a * q1 + q0);
        if p2 > max_num || q2 > u32::MAX as u64 {
            break;
        }
        best_p = p2;
        best_q = q2;
        (p0, q0, p1, q1) = (p1, q1, p2, q2);
        (n, d) = (d, n % d);
    }
    if best_p == 0 {
        return None;
    }
    Some(sarvadrishti_hv::CpuidOverride {
        function: 0x15,
        eax: best_q as u32,   // denominator
        ebx: best_p as u32,   // numerator
        ecx: lapic_hz as u32, // crystal (= LAPIC timer) Hz
        edx: 0,
    })
}

/// Linux ka hi formula: is leaf se guest ko kaunsa TSC kHz dikhega (test aur log ke liye).
pub fn guest_tsc_khz(l: &sarvadrishti_hv::CpuidOverride) -> u32 {
    let crystal_khz = l.ecx / 1000;
    crystal_khz.wrapping_mul(l.ebx) / l.eax.max(1)
}

#[cfg(windows)]
pub use imp::*;

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
    use std::sync::Arc;
    use std::time::Duration;
    use sarvadrishti_hv::{reg, Exit, Partition};

    /// AP ka ek exit jo main loop ko handle karna hai. `reply` par `true` = chalte raho.
    pub struct ApExit {
        pub vp: u32,
        pub exit: Exit,
        pub reply: SyncSender<bool>,
    }

    /// Har AP ke counters: asli kaam hua ya nahi, ye isi se dikhta hai (fake nahi).
    #[derive(Default)]
    pub struct ApStats {
        pub runs: AtomicU64,
        pub forwarded: AtomicU64,
        pub local: AtomicU64,
        pub halts: AtomicU64,
    }

    pub struct Aps {
        pub rx: Receiver<ApExit>,
        pub stats: Vec<Arc<ApStats>>,
        stop: Arc<AtomicBool>,
        handles: Vec<std::thread::JoinHandle<()>>,
        part: Arc<Partition>,
    }

    impl Aps {
        /// vCPU 1..vcpus ke threads shuru karo. `vcpus == 1` par koi thread nahi.
        pub fn spawn(part: Arc<Partition>, vcpus: u32) -> Aps {
            // Queue chhoti: har AP ek time par ek hi exit bhejta hai aur reply ka wait karta hai.
            let (tx, rx) = sync_channel::<ApExit>(vcpus as usize);
            let stop = Arc::new(AtomicBool::new(false));
            let mut stats = Vec::new();
            let mut handles = Vec::new();
            for vp in 1..vcpus {
                let st = Arc::new(ApStats::default());
                stats.push(st.clone());
                let (p, tx, stop) = (part.clone(), tx.clone(), stop.clone());
                let h = std::thread::Builder::new()
                    .name(format!("sarvadrishti-vcpu{vp}"))
                    .spawn(move || ap_loop(&p, vp, &tx, &stop, &st))
                    .expect("spawn vCPU thread");
                handles.push(h);
            }
            Aps { rx, stats, stop, handles, part }
        }

        /// Sab APs roko aur join karo. Main loop khatam hone ke baad call karo.
        pub fn shutdown(self) {
            self.stop.store(true, Ordering::SeqCst);
            // Receiver drop se pending `send` fail hota hai; reply ka wait `stop` flag dekh kar chhutta
            // hai (`wait_reply`).
            drop(self.rx);
            let n = self.handles.len() as u32;
            // AP `run` ke andar ho sakta hai: jab tak sab band na ho, cancel dobara bhejte raho
            // (ek cancel run shuru hone se pehle aa gaya to kho sakta hai).
            while self.handles.iter().any(|h| !h.is_finished()) {
                for vp in 1..=n {
                    let _ = sarvadrishti_hv::cancel_run(self.part.handle(), vp);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            for h in self.handles {
                let _ = h.join();
            }
        }
    }

    /// Main loop ke reply ka intezaar. AP khud bhi ek reply sender rakhta hai, isliye channel
    /// kabhi disconnect nahi hota — sirf `recv()` karne se shutdown par process hamesha atakta tha
    /// (window do baar band karne par, 2+ vCPUs). Isliye beech-beech me `stop` dekho.
    pub(super) fn wait_reply(rrx: &Receiver<bool>, stop: &AtomicBool) -> bool {
        loop {
            match rrx.recv_timeout(Duration::from_millis(20)) {
                Ok(go) => return go,
                Err(RecvTimeoutError::Timeout) if !stop.load(Ordering::SeqCst) => {}
                Err(_) => return false,
            }
        }
    }

    fn ap_loop(part: &Partition, vp: u32, tx: &SyncSender<ApExit>, stop: &AtomicBool, st: &ApStats) {
        let (rtx, rrx) = sync_channel::<bool>(1);
        while !stop.load(Ordering::Relaxed) {
            st.runs.fetch_add(1, Ordering::Relaxed);
            let exit = match part.run(vp) {
                Ok(e) => e,
                Err(_) => break,
            };
            match exit {
                Exit::Canceled | Exit::InterruptWindow => {
                    st.local.fetch_add(1, Ordering::Relaxed);
                }
                Exit::Halt => {
                    // IF=0 hlt (CPU park/offline): busy loop se bachne ke liye thoda soyo.
                    st.halts.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(1));
                }
                Exit::Cpuid { default, .. } => {
                    st.local.fetch_add(1, Ordering::Relaxed);
                    let r = part.set_regs(
                        vp,
                        &[
                            (reg::RAX, default[0] as u128),
                            (reg::RBX, default[1] as u128),
                            (reg::RCX, default[2] as u128),
                            (reg::RDX, default[3] as u128),
                        ],
                    );
                    if r.is_err() {
                        break;
                    }
                }
                other => {
                    st.forwarded.fetch_add(1, Ordering::Relaxed);
                    if tx.send(ApExit { vp, exit: other, reply: rtx.clone() }).is_err() {
                        break;
                    }
                    // Main thread shayad vCPU 0 me block hai: use jaga do taaki jaldi serve kare.
                    let _ = sarvadrishti_hv::cancel_run(part.handle(), 0);
                    if !wait_reply(&rrx, stop) {
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_vcpu_waiting_for_a_reply_is_released_on_shutdown() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        // AP ki tarah apna sender zinda rakho: channel disconnect nahi hoga.
        let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);
        let stop = Arc::new(AtomicBool::new(false));
        tx.send(true).unwrap();
        assert!(imp::wait_reply(&rx, &stop), "a reply resumes the vCPU");
        let s2 = stop.clone();
        let t = std::thread::spawn(move || imp::wait_reply(&rx, &s2));
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert!(!t.is_finished(), "waits while running");
        stop.store(true, Ordering::SeqCst);
        assert!(!t.join().unwrap(), "stop releases it");
        drop(tx);
    }

    #[test]
    fn leaf15_matches_measured_host_without_u32_overflow() {
        // Is laptop par measured: LAPIC 200 MHz, guest ne TSC 2687.999 MHz refine kiya.
        let l = leaf15_for(2_687_999_000, 200_000_000).unwrap();
        assert_eq!(l.function, 0x15);
        assert_eq!(l.ecx, 200_000_000);
        // Linux ka multiply 32-bit me overflow na kare
        assert!((l.ecx as u64 / 1000) * l.ebx as u64 <= u32::MAX as u64);
        let khz = guest_tsc_khz(&l) as i64;
        assert!((khz - 2_687_999).abs() <= 3, "guest tsc {khz} kHz");
    }

    #[test]
    fn leaf15_handles_other_hosts() {
        for (tsc, lapic) in [(3_600_000_000u64, 200_000_000u64), (2_100_000_000, 100_000_000), (4_999_123_000, 25_000_000)] {
            let l = leaf15_for(tsc, lapic).unwrap();
            assert!((l.ecx as u64 / 1000) * l.ebx as u64 <= u32::MAX as u64);
            let err = (guest_tsc_khz(&l) as f64 - tsc as f64 / 1000.0).abs() / (tsc as f64 / 1000.0);
            assert!(err < 1e-5, "tsc {tsc} lapic {lapic} err {err}");
        }
    }

    #[test]
    fn leaf15_rejects_nonsense() {
        assert!(leaf15_for(0, 200_000_000).is_none());
        assert!(leaf15_for(2_000_000_000, 0).is_none());
    }

    #[test]
    fn safety_cap_leaves_two_host_threads_free() {
        assert_eq!(max_safe_vcpus_for(12), 10);
        assert_eq!(max_safe_vcpus_for(4), 2);
        // Chhote host par bhi kam se kam 1 vCPU
        assert_eq!(max_safe_vcpus_for(2), 1);
        assert_eq!(max_safe_vcpus_for(1), 1);
        // MADT cap se upar kabhi nahi
        assert_eq!(max_safe_vcpus_for(128), sarvadrishti_loader::acpi::MAX_CPUS as u32);
    }
}
