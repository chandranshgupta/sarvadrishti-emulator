//! Asli machine ke spec padhna (threads, khaali RAM, hardware GPU) aur `auto` resources resolve karna.
//!
//! Faisla `sarvadrishti_trace::settings::auto_pick` (pure, tested) karta hai; yahan sirf OS se padhna
//! hai. GPU: DXGI se adapters dekhte hain; software adapter (flag SOFTWARE ya Microsoft Basic Render,
//! vendor 0x1414) ko hardware nahi ginte. DXGI na mile to `false` (swiftshader, jo hamesha chalta hai).

use sarvadrishti_trace::settings::{auto_pick_limited, HostSpec, Settings};

/// (vcpus, memory_mb, gpu) jo is phone ko milega. `manual` me settings ki values; `auto` me host dekh kar.
pub fn resolve(s: &Settings, host: &HostSpec) -> (u32, u64, String) {
    if s.resources == "auto" {
        let p = auto_pick_limited(host, s.limit_vcpus, s.limit_memory_mb);
        (p.vcpus, p.memory_mb, p.gpu.to_string())
    } else {
        (s.vcpus, s.memory_mb, s.gpu.clone())
    }
}

pub fn detect() -> HostSpec {
    let (total, avail) = ram_bytes();
    HostSpec {
        threads: crate::smp::host_logical_cpus(),
        total_mb: total / (1024 * 1024),
        avail_mb: avail / (1024 * 1024),
        gpu_hardware: hardware_gpu(),
    }
}

#[cfg(windows)]
fn ram_bytes() -> (u64, u64) {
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
    // SAFETY: struct ka len field set hai.
    if unsafe { GlobalMemoryStatusEx(&mut s) } == 0 {
        (0, 0)
    } else {
        (s.total_phys, s.avail_phys)
    }
}

#[cfg(not(windows))]
fn ram_bytes() -> (u64, u64) {
    (0, 0)
}

#[cfg(windows)]
fn hardware_gpu() -> bool {
    use std::ffi::c_void;
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    #[repr(C)]
    struct AdapterDesc1 {
        description: [u16; 128],
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
        dedicated_video: usize,
        dedicated_system: usize,
        shared_system: usize,
        luid: [u32; 2],
        flags: u32,
    }
    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(m: *mut c_void, name: *const u8) -> *mut c_void;
        fn FreeLibrary(m: *mut c_void) -> i32;
    }
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut *mut *const usize) -> i32;
    // IID_IDXGIFactory1 = {770aae78-f26f-4dba-a829-253c83d1b387}
    let iid = Guid(0x770a_ae78, 0xf26f, 0x4dba, [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87]);
    let name: Vec<u16> = "dxgi.dll\0".encode_utf16().collect();
    // SAFETY: system DLL; COM vtable slots DXGI ke documented layout se (IDXGIFactory1::EnumAdapters1 = 12,
    // IDXGIAdapter1::GetDesc1 = 10, Release = 2). Har COM object release hota hai.
    unsafe {
        // 0x800 = LOAD_LIBRARY_SEARCH_SYSTEM32: exe folder me rakhi DLL load na ho.
        let m = LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), 0x800);
        if m.is_null() {
            return false;
        }
        let mut found = false;
        let p = GetProcAddress(m, b"CreateDXGIFactory1\0".as_ptr());
        if !p.is_null() {
            let create: CreateFactory = std::mem::transmute(p);
            let mut factory: *mut *const usize = std::ptr::null_mut();
            if create(&iid, &mut factory) >= 0 && !factory.is_null() {
                let fvt = *factory;
                let enum_adapters1: unsafe extern "system" fn(*mut c_void, u32, *mut *mut *const usize) -> i32 = std::mem::transmute(*fvt.add(12));
                let frelease: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*fvt.add(2));
                for i in 0..16u32 {
                    let mut adapter: *mut *const usize = std::ptr::null_mut();
                    if enum_adapters1(factory as *mut c_void, i, &mut adapter) < 0 || adapter.is_null() {
                        break;
                    }
                    let avt = *adapter;
                    let get_desc1: unsafe extern "system" fn(*mut c_void, *mut AdapterDesc1) -> i32 = std::mem::transmute(*avt.add(10));
                    let arelease: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*avt.add(2));
                    let mut d: AdapterDesc1 = std::mem::zeroed();
                    if get_desc1(adapter as *mut c_void, &mut d) >= 0 && is_hardware(d.flags, d.vendor_id) {
                        found = true;
                    }
                    arelease(adapter as *mut c_void);
                    if found {
                        break;
                    }
                }
                frelease(factory as *mut c_void);
            }
        }
        FreeLibrary(m);
        found
    }
}

#[cfg(not(windows))]
fn hardware_gpu() -> bool {
    false
}

/// DXGI_ADAPTER_FLAG_SOFTWARE = 2; 0x1414 = Microsoft (Basic Render Driver / WARP).
pub fn is_hardware(flags: u32, vendor_id: u32) -> bool {
    flags & 2 == 0 && vendor_id != 0x1414
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_and_microsoft_adapters_are_not_hardware() {
        assert!(is_hardware(0, 0x10DE)); // NVIDIA
        assert!(is_hardware(0, 0x1002)); // AMD
        assert!(is_hardware(0, 0x8086)); // Intel
        assert!(!is_hardware(2, 0x10DE));
        assert!(!is_hardware(0, 0x1414));
    }

    #[test]
    fn manual_uses_settings_and_auto_uses_the_host() {
        let host = HostSpec { threads: 12, total_mb: 16_384, avail_mb: 10_240, gpu_hardware: false };
        let manual = Settings { resources: "manual".into(), vcpus: 1, memory_mb: 2048, gpu: "angle".into(), ..Default::default() };
        assert_eq!(resolve(&manual, &host), (1, 2048, "angle".to_string()));
        let auto = Settings { resources: "auto".into(), ..manual };
        assert_eq!(resolve(&auto, &host), (4, 3072, "swiftshader".to_string()));
        let capped = Settings { limit_vcpus: 2, limit_memory_mb: 2048, ..auto };
        assert_eq!(resolve(&capped, &host), (2, 2048, "swiftshader".to_string()));
    }

    #[test]
    fn detect_reads_this_machine() {
        let h = detect();
        assert!(h.threads >= 1);
        #[cfg(windows)]
        {
            assert!(h.total_mb >= 1024 && h.avail_mb > 0 && h.avail_mb <= h.total_mb, "{h:?}");
        }
    }
}
