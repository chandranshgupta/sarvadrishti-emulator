//! Memory diet: emulator apne hi working set ko Windows ko wapas deta hai.
//!
//! Naapa gaya (2026-12-12, ek laptop): guest ki RAM ke pages emulator ke working set me rehte hain
//! (2 GB phone ~2.7 GB, 3 GB phone ~3.6 GB), par WHPX pages ko pin nahi karta - `EmptyWorkingSet`
//! se working set 2796 MB -> 11 MB hua aur PC ki available memory ~1.6 GB badhi; idle phone har 10 s
//! me sirf ~80-150 MB dobara touch karta hai. Trim kiye pages standby/pagefile me jaate hain aur
//! zaroorat par wapas aate hain (soft/hard fault).
//!
//! Dhyan: ye working set ghatata hai, commit charge nahi (guest RAM commit rehti hai), aur dirty pages
//! pagefile me likhe jaate hain (pehle trim par ~1.4 GB tak). Isliye `auto` sirf tab trim karta hai
//! jab PC par memory kam ho.

use std::time::Duration;

/// `auto`: PC par memory kam ho tab; `always`: hamesha; `off`: kabhi nahi.
pub const MODES: [&str; 3] = ["auto", "always", "off"];

/// Trim kab karna hai. `auto` me threshold: available < max(6 GB, aadhi RAM).
pub fn should_trim(mode: &str, avail_mb: u64, total_mb: u64) -> bool {
    match mode {
        "always" => true,
        "auto" => total_mb > 0 && avail_mb < (total_mb / 2).max(6144),
        _ => false,
    }
}

/// Do trims ke beech ka gap: busy PC (kam available) par jaldi-jaldi, warna 15 s.
pub fn interval(avail_mb: u64) -> Duration {
    if avail_mb < 1536 { Duration::from_secs(5) } else { Duration::from_secs(15) }
}

#[cfg(windows)]
mod os {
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
        fn GetCurrentProcess() -> isize;
        fn K32EmptyWorkingSet(h: isize) -> i32;
    }

    /// (total_mb, avail_mb) PC ki physical memory.
    pub fn ram_mb() -> (u64, u64) {
        let mut s = Status { len: std::mem::size_of::<Status>() as u32, ..Default::default() };
        // SAFETY: len field set hai.
        if unsafe { GlobalMemoryStatusEx(&mut s) } == 0 {
            (0, 0)
        } else {
            (s.total_phys / (1 << 20), s.avail_phys / (1 << 20))
        }
    }

    pub fn trim_self() -> bool {
        // SAFETY: pseudo-handle apna process; call safe hai.
        unsafe { K32EmptyWorkingSet(GetCurrentProcess()) != 0 }
    }
}

#[cfg(not(windows))]
mod os {
    pub fn ram_mb() -> (u64, u64) {
        (0, 0)
    }
    pub fn trim_self() -> bool {
        false
    }
}

/// Background thread: mode ke hisaab se working set trim karta rehta hai. `off` me thread hi nahi.
pub fn spawn(rec: sarvadrishti_trace::Recorder, mode: String) {
    use sarvadrishti_trace::V;
    if mode == "off" {
        return;
    }
    let _ = std::thread::Builder::new().name("memory-diet".into()).spawn(move || {
        // Boot ke dauran guest bahut pages touch karta hai; trim karne se wahi turant dobara fault
        // hote hain aur boot dheera hota hai (ANR dikha). Isliye Android ready + 10 s tak intezaar.
        while !crate::record::android_ready() {
            std::thread::sleep(Duration::from_secs(1));
        }
        std::thread::sleep(Duration::from_secs(10));
        let (mut trimmed, mut active) = (0u64, false);
        loop {
            let (total, avail) = os::ram_mb();
            let want = should_trim(&mode, avail, total);
            if want != active {
                active = want;
                rec.event("memdiet", if want { "start" } else { "stop" }, &[("avail_mb", V::U(avail)), ("total_mb", V::U(total)), ("trims_so_far", V::U(trimmed))]);
            }
            if want {
                if os::trim_self() {
                    trimmed += 1;
                } else {
                    rec.event("error", "memdiet_trim_failed", &[]);
                }
            }
            std::thread::sleep(interval(avail));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_trims_only_when_the_pc_is_short_of_memory() {
        // 16 GB PC: threshold max(6144, 8192) = 8192.
        assert!(should_trim("auto", 3000, 16_384));
        assert!(should_trim("auto", 8000, 16_384));
        assert!(!should_trim("auto", 9000, 16_384));
        // 8 GB PC: threshold max(6144, 4096) = 6144.
        assert!(should_trim("auto", 5000, 8192));
        assert!(!should_trim("auto", 7000, 8192));
        // RAM padh nahi paye (0) to auto kuch nahi karta.
        assert!(!should_trim("auto", 0, 0));
    }

    #[test]
    fn always_and_off_ignore_memory() {
        assert!(should_trim("always", 60_000, 64_000));
        assert!(!should_trim("off", 100, 16_384));
        assert!(!should_trim("bogus", 100, 16_384));
    }

    #[test]
    fn busy_pc_trims_more_often() {
        assert!(interval(1000) < interval(5000));
    }

    #[test]
    fn this_machine_reports_ram_and_trim_works() {
        #[cfg(windows)]
        {
            let (t, a) = os::ram_mb();
            assert!(t >= 1024 && a <= t);
            assert!(os::trim_self());
        }
    }
}
