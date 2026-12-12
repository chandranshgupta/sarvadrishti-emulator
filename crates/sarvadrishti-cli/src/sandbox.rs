//! Analysis mode me emulator process ko Windows job object ke andar rakhna.
//!
//! Kya karta hai: (1) process aur uske saare bachhe (adb wagairah) ek job me; job ka handle band
//! hote hi (process exit/crash) sab kill; (2) memory cap (runaway ya exploit ki memory-bomb rokne
//! ke liye); (3) UI limits: host clipboard padhna/likhna, global atoms, desktop badalna, display
//! settings, system parameters, Windows shutdown - sab band.
//!
//! Kya NAHI karta (jhooth nahi): file ya network access nahi rokta, aur low-integrity token nahi
//! lagata (Google ki graphics DLLs low integrity me chalengi ya nahi - UNVERIFIED). Ye ek
//! container-jaisi pehli deewar hai, poori sandbox nahi.

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    type Handle = *mut c_void;

    #[repr(C)]
    struct BasicLimit {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    struct IoCounters([u64; 6]);

    #[repr(C)]
    struct ExtendedLimit {
        basic: BasicLimit,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    #[repr(C)]
    struct UiLimit {
        class: u32,
    }

    const LIMIT_JOB_MEMORY: u32 = 0x200;
    const LIMIT_DIE_ON_UNHANDLED_EXCEPTION: u32 = 0x400;
    const LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const INFO_BASIC_UI: u32 = 4;
    const INFO_EXTENDED_LIMIT: u32 = 9;
    // READCLIPBOARD | WRITECLIPBOARD | SYSTEMPARAMETERS | DISPLAYSETTINGS | GLOBALATOMS | DESKTOP | EXITWINDOWS
    const UI_RESTRICTIONS: u32 = 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80;

    extern "system" {
        fn CreateJobObjectW(attrs: *const c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(job: Handle, class: u32, info: *const c_void, len: u32) -> i32;
        #[cfg(test)]
        fn QueryInformationJobObject(job: Handle, class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        // Baaki file ke saath same signature (isize), warna clashing-decl warning.
        fn GetCurrentProcess() -> isize;
        fn CloseHandle(h: isize) -> i32;
    }

    /// Job ka owner handle. Drop = job band = (KILL_ON_JOB_CLOSE) andar ke saare processes kill.
    pub struct Job(Handle);

    // SAFETY: job handle ek kernel object ka id hai; kisi bhi thread se use/close safe hai.
    unsafe impl Send for Job {}

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: handle humne banaya, ek hi baar close.
            unsafe {
                CloseHandle(self.0 as isize);
            }
        }
    }

    impl Job {
        /// Naya job: kill-on-close, memory cap `memory_limit_bytes`, UI restrictions.
        pub fn new(memory_limit_bytes: usize) -> Result<Job, String> {
            // SAFETY: plain Win32 calls; structs repr(C) aur size sahi; handle error par close.
            unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h.is_null() {
                    return Err(format!("CreateJobObject: {}", std::io::Error::last_os_error()));
                }
                let job = Job(h);
                let mut ext: ExtendedLimit = std::mem::zeroed();
                ext.basic.limit_flags = LIMIT_KILL_ON_JOB_CLOSE | LIMIT_DIE_ON_UNHANDLED_EXCEPTION | LIMIT_JOB_MEMORY;
                ext.job_memory_limit = memory_limit_bytes;
                if SetInformationJobObject(h, INFO_EXTENDED_LIMIT, &ext as *const _ as *const c_void, std::mem::size_of::<ExtendedLimit>() as u32) == 0 {
                    return Err(format!("limits: {}", std::io::Error::last_os_error()));
                }
                let ui = UiLimit { class: UI_RESTRICTIONS };
                if SetInformationJobObject(h, INFO_BASIC_UI, &ui as *const _ as *const c_void, std::mem::size_of::<UiLimit>() as u32) == 0 {
                    return Err(format!("ui limits: {}", std::io::Error::last_os_error()));
                }
                Ok(job)
            }
        }

        /// Ye process (aur uske aage ke bachhe) job me daalo.
        pub fn assign_current(&self) -> Result<(), String> {
            // SAFETY: GetCurrentProcess pseudo-handle hai, close nahi karna.
            let ok = unsafe { AssignProcessToJobObject(self.0, GetCurrentProcess() as Handle) };
            if ok == 0 {
                return Err(format!("AssignProcessToJobObject: {}", std::io::Error::last_os_error()));
            }
            Ok(())
        }

        /// Kisi aur process (raw handle) ko job me daalo (sirf tests me).
        #[cfg(test)]
        pub fn assign_raw(&self, process: *mut c_void) -> Result<(), String> {
            // SAFETY: caller valid process handle deta hai.
            let ok = unsafe { AssignProcessToJobObject(self.0, process) };
            if ok == 0 {
                return Err(format!("AssignProcessToJobObject: {}", std::io::Error::last_os_error()));
            }
            Ok(())
        }

        /// Job pe lagi (limit flags, memory limit, ui class) wapas padho (sirf tests me).
        #[cfg(test)]
        pub fn read_back(&self) -> Result<(u32, usize, u32), String> {
            // SAFETY: zeroed repr(C) structs; sahi sizes.
            unsafe {
                let mut ext: ExtendedLimit = std::mem::zeroed();
                let mut ret = 0u32;
                if QueryInformationJobObject(self.0, INFO_EXTENDED_LIMIT, &mut ext as *mut _ as *mut c_void, std::mem::size_of::<ExtendedLimit>() as u32, &mut ret) == 0 {
                    return Err(format!("query limits: {}", std::io::Error::last_os_error()));
                }
                let mut ui = UiLimit { class: 0 };
                if QueryInformationJobObject(self.0, INFO_BASIC_UI, &mut ui as *mut _ as *mut c_void, std::mem::size_of::<UiLimit>() as u32, &mut ret) == 0 {
                    return Err(format!("query ui: {}", std::io::Error::last_os_error()));
                }
                Ok((ext.basic.limit_flags, ext.job_memory_limit, ui.class))
            }
        }
    }

    #[cfg(test)]
    pub const EXPECTED_FLAGS: u32 = LIMIT_KILL_ON_JOB_CLOSE | LIMIT_DIE_ON_UNHANDLED_EXCEPTION | LIMIT_JOB_MEMORY;
    #[cfg(test)]
    pub const EXPECTED_UI: u32 = UI_RESTRICTIONS;
}

#[cfg(windows)]
pub use imp::Job;

/// Memory cap = guest RAM + 6 GiB (host-side graphics, overlay, buffers ke liye jagah).
pub fn memory_cap_bytes(guest_memory_mb: u64) -> usize {
    ((guest_memory_mb + 6 * 1024) * 1024 * 1024) as usize
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn job_has_the_limits_we_set() {
        let job = Job::new(memory_cap_bytes(2048)).unwrap();
        let (flags, mem, ui) = job.read_back().unwrap();
        assert_eq!(flags & imp::EXPECTED_FLAGS, imp::EXPECTED_FLAGS);
        assert_eq!(mem, memory_cap_bytes(2048));
        assert_eq!(ui & imp::EXPECTED_UI, imp::EXPECTED_UI);
    }

    #[test]
    fn closing_the_job_kills_the_process_inside_it() {
        // Alag lamba chalne wala child (poore test process ko job me nahi daalte).
        let mut child = Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let job = Job::new(memory_cap_bytes(2048)).unwrap();
        job.assign_raw(child.as_raw_handle()).unwrap();
        assert!(child.try_wait().unwrap().is_none(), "job me jaane ke baad bhi child chalta rehna chahiye");
        drop(job);
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(10) {
            if child.try_wait().unwrap().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        panic!("job band hone par child kill nahi hua");
    }
}
