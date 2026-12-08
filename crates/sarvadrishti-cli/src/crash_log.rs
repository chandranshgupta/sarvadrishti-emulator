//! Native crash diagnostics: pehla hardware exception (access violation waghera) uske code,
//! address aur DLL ke naam ke saath stderr par likho.
//!
//! Kyun: window callback ke andar crash Windows `0xC000041D` (fatal user callback exception)
//! me badal deta hai aur asli exception chhup jaata hai. Vectored handler sabse pehle chalta
//! hai, isliye asli wajah dikhti hai. Ye sirf log karta hai (`EXCEPTION_CONTINUE_SEARCH`),
//! behaviour nahi badalta. C++ exceptions (0xE06D7363) aur debug-print exceptions normal hain,
//! unhe skip karte hain. Zyada se zyada `MAX_LOGS` entries.

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering};

    const MAX_LOGS: u32 = 8;
    static LOGGED: AtomicU32 = AtomicU32::new(0);

    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        record: *mut ExceptionRecord,
        address: *mut c_void,
        nparams: u32,
        info: [usize; 15],
    }
    #[repr(C)]
    struct ExceptionPointers {
        record: *mut ExceptionRecord,
        context: *mut c_void,
    }

    extern "system" {
        fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*mut ExceptionPointers) -> i32) -> *mut c_void;
        fn GetModuleHandleExW(flags: u32, addr: *const u16, module: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
        fn RtlCaptureStackBackTrace(skip: u32, count: u32, frames: *mut *mut c_void, hash: *mut u32) -> u16;
    }
    const GET_MODULE_FROM_ADDRESS: u32 = 0x4;
    const GET_MODULE_UNCHANGED_REFCOUNT: u32 = 0x2;
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

    /// Sirf hardware/fatal codes jo crash ki asli wajah hote hain.
    pub(super) fn is_interesting(code: u32) -> bool {
        matches!(
            code,
            0xC000_0005 // access violation
                | 0xC000_001D // illegal instruction
                | 0xC000_0094 // integer divide by zero
                | 0xC000_00FD // stack overflow
                | 0xC000_0409 // stack buffer overrun / fast fail
                | 0xC000_0374 // heap corruption
                | 0xC000_0096 // privileged instruction
        )
    }

    unsafe extern "system" fn handler(p: *mut ExceptionPointers) -> i32 {
        // SAFETY: OS valid pointers deta hai.
        let rec = unsafe { &*(*p).record };
        if !is_interesting(rec.code) || LOGGED.fetch_add(1, Ordering::Relaxed) >= MAX_LOGS {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let mut module: *mut c_void = std::ptr::null_mut();
        let mut name = [0u16; 260];
        let (mut base, mut path) = (0usize, String::from("<unknown module>"));
        // SAFETY: address sirf lookup ke liye; refcount nahi badalta.
        unsafe {
            if GetModuleHandleExW(GET_MODULE_FROM_ADDRESS | GET_MODULE_UNCHANGED_REFCOUNT, rec.address as *const u16, &mut module) != 0 {
                base = module as usize;
                let n = GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) as usize;
                path = String::from_utf16_lossy(&name[..n]);
            }
        }
        let offset = (rec.address as usize).wrapping_sub(base);
        let detail = if rec.code == 0xC000_0005 && rec.nparams >= 2 {
            let kind = match rec.info[0] {
                0 => "read",
                1 => "write",
                8 => "execute",
                _ => "access",
            };
            format!(" ({kind} at {:#x})", rec.info[1])
        } else {
            String::new()
        };
        let thread = std::thread::current();
        // Recording: crash run ke events.jsonl me bhi (try_lock — handler me deadlock nahi).
        if let Some(r) = crate::record::current() {
            r.try_event(
                "crash",
                "native_exception",
                &[
                    ("code", sarvadrishti_trace::V::from(format!("{:#010x}", rec.code))),
                    ("module", sarvadrishti_trace::V::from(path.as_str())),
                    ("offset", sarvadrishti_trace::V::from(format!("{offset:#x}"))),
                    ("detail", sarvadrishti_trace::V::from(detail.as_str())),
                ],
            );
        }
        eprintln!(
            "native exception       : {:#010x}{detail} in {} +{offset:#x} (thread {})",
            rec.code,
            path,
            thread.name().unwrap_or("unnamed")
        );
        // Call stack: kaun sa code (hamara ya DLL ka) yahan tak laaya. Dispatcher frames ke
        // neeche faulting frames aate hain; har frame module+offset ke roop me.
        let mut frames = [std::ptr::null_mut::<c_void>(); 48];
        // SAFETY: buffer 48 entries ka hai.
        let n = unsafe { RtlCaptureStackBackTrace(0, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
        for (i, f) in frames[..n].iter().enumerate() {
            let (m, off) = module_of(*f);
            eprintln!("  #{i:<2} {m} +{off:#x}");
        }
        EXCEPTION_CONTINUE_SEARCH
    }

    /// Address -> (module file name, offset). Lookup only.
    fn module_of(addr: *mut c_void) -> (String, usize) {
        let mut module: *mut c_void = std::ptr::null_mut();
        let mut name = [0u16; 260];
        // SAFETY: lookup only, refcount unchanged.
        unsafe {
            if GetModuleHandleExW(GET_MODULE_FROM_ADDRESS | GET_MODULE_UNCHANGED_REFCOUNT, addr as *const u16, &mut module) != 0 {
                let n = GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) as usize;
                let full = String::from_utf16_lossy(&name[..n]);
                let short = full.rsplit('\\').next().unwrap_or(&full).to_string();
                return (short, (addr as usize).wrapping_sub(module as usize));
            }
        }
        ("?".into(), addr as usize)
    }

    pub fn install() {
        // SAFETY: handler 'static hai aur process bhar valid rehta hai.
        unsafe {
            AddVectoredExceptionHandler(1, handler);
        }
    }
}

#[cfg(windows)]
pub use imp::install;

#[cfg(not(windows))]
pub fn install() {}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn only_fatal_codes_are_logged() {
        assert!(super::imp::is_interesting(0xC000_0005));
        assert!(super::imp::is_interesting(0xC000_0374));
        // C++ throw aur OutputDebugString normal hain
        assert!(!super::imp::is_interesting(0xE06D_7363));
        assert!(!super::imp::is_interesting(0x4001_0006));
    }
}
