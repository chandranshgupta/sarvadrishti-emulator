//! sarvadrishti-hv — WHPX partition, virtual processor aur guest memory.
//!
//! Yahi emulator ka **asli CPU** hai: WHPX (Windows Hypervisor Platform) se
//! hum ek partition banate hain, usme RAM map karte hain, aur ek vCPU ko
//! registers dekar chalate hain. Har exit hamein wapas milta hai (I/O port,
//! CPUID, MSR, HLT...), aur wahi emulated devices ka hook hai.
//!
//! Sab kuch `WinHvPlatform.dll` se **dynamically** load hota hai
//! (`LoadLibraryA` + `GetProcAddress`), taaki build ko `WinHvPlatform.lib`
//! ya SDK include path ki zaroorat na pade.
//!
//! ABI yahan Windows SDK `WinHvPlatformDefs.h` (10.0.26100.0) se liya gaya hai,
//! memory se nahi — `WHV_RUN_VP_EXIT_CONTEXT` ka size 224 B hai aur uska
//! payload union offset 48 par shuru hota hai.

use std::fmt;

pub mod mem_carve;
pub mod mmio_decode;

/// `WHV_RUN_VP_EXIT_CONTEXT` size on AMD64 (`C_ASSERT` in the SDK header).
pub const EXIT_CONTEXT_SIZE: usize = 224;
/// Exit reason ke baad `WHV_VP_EXIT_CONTEXT` (40 B) aata hai.
const EXIT_UNION_OFF: usize = 48;

/// Register names (`WHV_REGISTER_NAME`).
pub mod reg {
    pub const RAX: u32 = 0x0000;
    pub const RCX: u32 = 0x0001;
    pub const RDX: u32 = 0x0002;
    pub const RBX: u32 = 0x0003;
    pub const RSP: u32 = 0x0004;
    pub const RBP: u32 = 0x0005;
    pub const RSI: u32 = 0x0006;
    pub const RDI: u32 = 0x0007;
    pub const R8: u32 = 0x0008;
    pub const R12: u32 = 0x000c;
    pub const R15: u32 = 0x000f;
    pub const RIP: u32 = 0x0010;
    pub const RFLAGS: u32 = 0x0011;
    pub const ES: u32 = 0x0012;
    pub const CS: u32 = 0x0013;
    pub const SS: u32 = 0x0014;
    pub const DS: u32 = 0x0015;
    pub const FS: u32 = 0x0016;
    pub const GS: u32 = 0x0017;
    pub const GDTR: u32 = 0x001b;
    pub const IDTR: u32 = 0x001a;
    pub const CR0: u32 = 0x001c;
    pub const CR3: u32 = 0x001e;
    pub const CR4: u32 = 0x001f;
    pub const EFER: u32 = 0x2001;
    pub const PAT: u32 = 0x2004;
}

/// `WHV_X64_SEGMENT_REGISTER` ko 128-bit register value me pack karo.
/// Layout: Base u64 @0, Limit u32 @8, Selector u16 @12, Attributes u16 @14.
pub fn segment(base: u64, limit: u32, selector: u16, attributes: u16) -> u128 {
    (base as u128) | ((limit as u128) << 64) | ((selector as u128) << 96) | ((attributes as u128) << 112)
}

/// `WHV_X64_TABLE_REGISTER`: Pad[3] u16, Limit u16 @6, Base u64 @8.
pub fn table(limit: u16, base: u64) -> u128 {
    ((limit as u128) << 48) | ((base as u128) << 64)
}

/// Segment attribute bits (`WHV_X64_SEGMENT_REGISTER` ka `Attributes`).
pub mod attr {
    /// Present
    pub const P: u16 = 0x80;
    /// Non-system (code/data) segment
    pub const S: u16 = 0x10;
    /// 64-bit code segment (`Long`)
    pub const L: u16 = 0x20_00;
    /// Default operand size / 32-bit data (`Default`)
    pub const DB: u16 = 0x40_00;
    /// Page granularity (`Granularity`)
    pub const G: u16 = 0x80_00;
    /// Code: execute/read, accessed
    pub const CODE_RX: u16 = 0x0b;
    /// Data: read/write, accessed
    pub const DATA_RW: u16 = 0x03;

    /// Long-mode 64-bit code segment (`0xA09B`).
    pub const CS64: u16 = P | S | L | G | CODE_RX;
    /// Long-mode 32-bit code segment (no `L`), 4 GiB limit.
    pub const CS32: u16 = P | S | DB | G | CODE_RX;
    /// Long/legacy data segment, 4 GiB limit.
    pub const DS32: u16 = P | S | DB | G | DATA_RW;
}

#[derive(Debug)]
pub struct HvError {
    pub op: &'static str,
    pub code: i32,
}

impl HvError {
    fn new(op: &'static str, code: i32) -> Self {
        HvError { op, code }
    }
}

impl fmt::Display for HvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // HRESULT ko unsigned hex me dikhana readable hota hai.
        write!(f, "{} failed: HRESULT {:#010x}", self.op, self.code as u32)
    }
}

impl std::error::Error for HvError {}

/// Guest memory: page-aligned, zeroed, host-owned.
pub struct GuestMemory {
    ptr: *mut u8,
    len: usize,
}

impl GuestMemory {
    /// `len` bytes ki page-aligned zeroed memory.
    pub fn new(len: usize) -> Self {
        let layout = std::alloc::Layout::from_size_align(len, 4096).expect("layout");
        // SAFETY: layout ka size non-zero hai (caller 0 nahi bhejta).
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        assert!(!ptr.is_null(), "guest memory allocation failed");
        GuestMemory { ptr, len }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: ptr `len` bytes ka valid allocation hai, aur &self ke liye
        // koi mutable alias nahi banaya gaya.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: upar wala hi reason, yahan &mut self exclusive hai.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    fn as_ptr(&self) -> *mut std::ffi::c_void {
        self.ptr as *mut std::ffi::c_void
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        let layout = std::alloc::Layout::from_size_align(self.len, 4096).expect("layout");
        // SAFETY: wahi layout jo allocation me use hua.
        unsafe { std::alloc::dealloc(self.ptr, layout) };
    }
}

/// `WHvRunVirtualProcessor` ka decoded result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    /// Guest ne `hlt` kiya.
    Halt,
    IoPort {
        port: u16,
        size: u8,
        is_write: bool,
        rax: u64,
        /// WHPX RIP ko khud advance nahi karta — caller ko `RIP += len` karna
        /// padta hai, warna wahi instruction hamesha re-execute hoti hai.
        instr_len: u8,
    },
    Memory {
        gpa: u64,
        gva: u64,
        is_write: bool,
    },
    Cpuid {
        rax: u64,
        rcx: u64,
        /// WHPX ke defaults jo guest ko wapas dene hain,
        /// register order me: `[rax, rbx, rcx, rdx]`.
        default: [u64; 4],
    },
    Msr {
        msr: u32,
        is_write: bool,
        rax: u64,
    },
    /// `WHvRunVpExitReasonX64InterruptWindow` — interrupts deliver ho sakte hain.
    InterruptWindow,
    /// Kisi dusre thread ne `WHvCancelRunVirtualProcessor` bulaya (watchdog).
    Canceled,
    Unsupported(u32),
    Other(u32),
}

impl Exit {
    fn from_raw(raw: &[u8]) -> Exit {
        let reason = u32_at(raw, 0);
        let u = EXIT_UNION_OFF;
        match reason {
            0x0000_0008 => Exit::Halt,
            0x0000_0007 => Exit::InterruptWindow,
            0x0000_2001 => Exit::Canceled,
            0x0000_0002 => {
                let info = u32_at(raw, u + 20);
                let port = u16_at(raw, u + 24);
                // WHV_X64_IO_PORT_ACCESS_INFO: bit 0=IsWrite, bits 1..3=AccessSize (literal 1/2/4 bytes).
                let size_code = ((info >> 1) & 0x7) as u8;
                Exit::IoPort {
                    port,
                    size: size_code.max(1),
                    is_write: info & 1 != 0,
                    rax: u64_at(raw, u + 32),
                    // VpContext.InstructionLength byte 10 ke low 4 bits me hai;
                    // high 4 bits Cr8 hain (`raw[10] & 0x0f`).
                    instr_len: raw[10] & 0x0f,
                }
            }
            0x0000_0001 => {
                let info = u32_at(raw, u + 20);
                Exit::Memory {
                    gpa: u64_at(raw, u + 24),
                    gva: u64_at(raw, u + 32),
                    is_write: info & 1 != 0,
                }
            }
            0x0000_1001 => Exit::Cpuid {
                rax: u64_at(raw, u),
                rcx: u64_at(raw, u + 8),
                // SDK layout: Rax, Rcx, Rdx, Rbx, DefaultRax, DefaultRcx,
                // DefaultRdx, DefaultRbx — isliye reorder zaroori hai.
                default: [
                    u64_at(raw, u + 32), // rax
                    u64_at(raw, u + 56), // rbx
                    u64_at(raw, u + 40), // rcx
                    u64_at(raw, u + 48), // rdx
                ],
            },
            0x0000_1000 => Exit::Msr {
                is_write: u32_at(raw, u) & 1 != 0,
                msr: u32_at(raw, u + 4),
                rax: u64_at(raw, u + 8),
            },
            0x0000_0006 => Exit::Unsupported(u32_at(raw, u)),
            other => Exit::Other(other),
        }
    }
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut t = [0u8; 8];
    t.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(t)
}

/// Exit decoding ko ABI ke bina test karne ke liye raw buffer banao.
#[doc(hidden)]
pub fn encode_exit_for_test(reason: u32, union: &[u8]) -> Vec<u8> {
    let mut v = vec![0u8; EXIT_CONTEXT_SIZE];
    v[0..4].copy_from_slice(&reason.to_le_bytes());
    let n = union.len().min(EXIT_CONTEXT_SIZE - EXIT_UNION_OFF);
    v[EXIT_UNION_OFF..EXIT_UNION_OFF + n].copy_from_slice(&union[..n]);
    v
}

/// Raw buffer se `Exit` decode karo (tests + boot loop dono ke liye).
pub fn decode_exit(raw: &[u8]) -> Exit {
    Exit::from_raw(raw)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::sync::OnceLock;

    type Hresult = i32;

    type FnGetCapability = unsafe extern "system" fn(u32, *mut c_void, u32, *mut u32) -> Hresult;
    type FnCreatePartition = unsafe extern "system" fn(*mut u64) -> Hresult;
    type FnSetupPartition = unsafe extern "system" fn(u64) -> Hresult;
    type FnDeletePartition = unsafe extern "system" fn(u64) -> Hresult;
    type FnSetPartitionProperty =
        unsafe extern "system" fn(u64, u32, *const c_void, u32) -> Hresult;
    type FnGetPartitionProperty =
        unsafe extern "system" fn(u64, u32, *mut c_void, u32, *mut u32) -> Hresult;
    type FnMapGpaRange = unsafe extern "system" fn(u64, *mut c_void, u64, u64, u32) -> Hresult;
    type FnUnmapGpaRange = unsafe extern "system" fn(u64, u64, u64) -> Hresult;
    type FnCreateVp = unsafe extern "system" fn(u64, u32, u32) -> Hresult;
    type FnDeleteVp = unsafe extern "system" fn(u64, u32) -> Hresult;
    type FnRunVp = unsafe extern "system" fn(u64, u32, *mut c_void, u32) -> Hresult;
    type FnCancelVp = unsafe extern "system" fn(u64, u32, u32) -> Hresult;
    type FnRequestInterrupt = unsafe extern "system" fn(u64, *const c_void, u32) -> Hresult;
    type FnGetRegs = unsafe extern "system" fn(u64, u32, *const u32, u32, *mut u128) -> Hresult;
    type FnSetRegs = unsafe extern "system" fn(u64, u32, *const u32, u32, *const u128) -> Hresult;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExA(name: *const u8, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }

    pub struct Api {
        pub get_capability: FnGetCapability,
        pub create_partition: FnCreatePartition,
        pub setup_partition: FnSetupPartition,
        pub delete_partition: FnDeletePartition,
        pub set_partition_property: FnSetPartitionProperty,
        pub get_partition_property: FnGetPartitionProperty,
        pub map_gpa_range: FnMapGpaRange,
        pub unmap_gpa_range: FnUnmapGpaRange,
        pub create_vp: FnCreateVp,
        pub delete_vp: FnDeleteVp,
        pub run_vp: FnRunVp,
        pub cancel_vp: FnCancelVp,
        pub request_interrupt: FnRequestInterrupt,
        pub get_regs: FnGetRegs,
        pub set_regs: FnSetRegs,
    }

    fn sym(module: *mut c_void, name: &[u8]) -> Result<*mut c_void, HvError> {
        // SAFETY: module valid DLL handle hai, name NUL-terminated hai.
        let p = unsafe { GetProcAddress(module, name.as_ptr()) };
        if p.is_null() {
            Err(HvError::new("GetProcAddress", -1))
        } else {
            Ok(p)
        }
    }

    fn load() -> Result<Api, HvError> {
        let dll = b"WinHvPlatform.dll\0";
        // SAFETY: string NUL-terminated hai.
        // 0x800 = LOAD_LIBRARY_SEARCH_SYSTEM32: exe folder me rakhi DLL load na ho.
        let module = unsafe { LoadLibraryExA(dll.as_ptr(), std::ptr::null_mut(), 0x800) };
        if module.is_null() {
            return Err(HvError::new("LoadLibraryA(WinHvPlatform.dll)", -1));
        }
        // SAFETY: har symbol ka signature WinHvPlatform.h se match karta hai.
        unsafe {
            Ok(Api {
                get_capability: std::mem::transmute::<*mut c_void, FnGetCapability>(sym(
                    module,
                    b"WHvGetCapability\0",
                )?),
                create_partition: std::mem::transmute::<*mut c_void, FnCreatePartition>(sym(
                    module,
                    b"WHvCreatePartition\0",
                )?),
                setup_partition: std::mem::transmute::<*mut c_void, FnSetupPartition>(sym(
                    module,
                    b"WHvSetupPartition\0",
                )?),
                delete_partition: std::mem::transmute::<*mut c_void, FnDeletePartition>(sym(
                    module,
                    b"WHvDeletePartition\0",
                )?),
                set_partition_property: std::mem::transmute::<*mut c_void, FnSetPartitionProperty>(
                    sym(module, b"WHvSetPartitionProperty\0")?,
                ),
                get_partition_property: std::mem::transmute::<*mut c_void, FnGetPartitionProperty>(
                    sym(module, b"WHvGetPartitionProperty\0")?,
                ),
                map_gpa_range: std::mem::transmute::<*mut c_void, FnMapGpaRange>(sym(
                    module,
                    b"WHvMapGpaRange\0",
                )?),
                unmap_gpa_range: std::mem::transmute::<*mut c_void, FnUnmapGpaRange>(sym(
                    module,
                    b"WHvUnmapGpaRange\0",
                )?),
                create_vp: std::mem::transmute::<*mut c_void, FnCreateVp>(sym(
                    module,
                    b"WHvCreateVirtualProcessor\0",
                )?),
                delete_vp: std::mem::transmute::<*mut c_void, FnDeleteVp>(sym(
                    module,
                    b"WHvDeleteVirtualProcessor\0",
                )?),
                run_vp: std::mem::transmute::<*mut c_void, FnRunVp>(sym(
                    module,
                    b"WHvRunVirtualProcessor\0",
                )?),
                cancel_vp: std::mem::transmute::<*mut c_void, FnCancelVp>(sym(
                    module,
                    b"WHvCancelRunVirtualProcessor\0",
                )?),
                request_interrupt: std::mem::transmute::<*mut c_void, FnRequestInterrupt>(sym(
                    module,
                    b"WHvRequestInterrupt\0",
                )?),
                get_regs: std::mem::transmute::<*mut c_void, FnGetRegs>(sym(
                    module,
                    b"WHvGetVirtualProcessorRegisters\0",
                )?),
                set_regs: std::mem::transmute::<*mut c_void, FnSetRegs>(sym(
                    module,
                    b"WHvSetVirtualProcessorRegisters\0",
                )?),
            })
        }
    }

    static API: OnceLock<Api> = OnceLock::new();

    pub fn api() -> Result<&'static Api, HvError> {
        if let Some(a) = API.get() {
            return Ok(a);
        }
        let a = load()?;
        Ok(API.get_or_init(|| a))
    }

    fn check(op: &'static str, hr: Hresult) -> Result<(), HvError> {
        if hr < 0 {
            Err(HvError::new(op, hr))
        } else {
            Ok(())
        }
    }

    /// WHPX HypervisorPresent capability.
    pub fn hypervisor_present() -> Result<bool, HvError> {
        let a = api()?;
        let mut buf = [0u8; 16];
        let mut written = 0u32;
        // WHvCapabilityCodeHypervisorPresent = 0x00000000
        // SAFETY: buffer 16 B ka hai, jo WHV_CAPABILITY union se bada hai.
        let hr = unsafe { (a.get_capability)(0, buf.as_mut_ptr() as *mut c_void, 16, &mut written) };
        check("WHvGetCapability", hr)?;
        Ok(i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) != 0)
    }

    /// Physical address width (bits) — guest RAM planning ke liye.
    pub fn physical_address_width() -> Result<u32, HvError> {
        let a = api()?;
        let mut buf = [0u8; 16];
        let mut written = 0u32;
        // WHvCapabilityCodePhysicalAddressWidth = 0x0000100A
        // SAFETY: same as above.
        let hr = unsafe {
            (a.get_capability)(0x100a, buf.as_mut_ptr() as *mut c_void, 16, &mut written)
        };
        check("WHvGetCapability(PhysicalAddressWidth)", hr)?;
        Ok(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
    }

    pub struct Partition {
        handle: u64,
        vp_count: u32,
    }

    impl Partition {
        /// Partition banao aur setup karo (`ProcessorCount` ke saath).
        pub fn new(vp_count: u32) -> Result<Self, HvError> {
            Self::new_with_cpuid(vp_count, &[])
        }

        /// `new` jaisa, par setup se pehle CPUID results override karo
        /// (`WHvPartitionPropertyCodeCpuidResultList` = 0x1004; docs ke hisaab se processor
        /// properties sirf `WHvSetupPartition` se pehle set hoti hain).
        pub fn new_with_cpuid(vp_count: u32, cpuid: &[CpuidOverride]) -> Result<Self, HvError> {
            let a = api()?;
            let mut handle: u64 = 0;
            // SAFETY: out-pointer valid hai.
            check("WHvCreatePartition", unsafe { (a.create_partition)(&mut handle) })?;

            let count = vp_count.max(1);
            // WHvPartitionPropertyCodeProcessorCount = 0x00001fff
            // SAFETY: value 4-byte u32 hai jaisa property expect karti hai.
            let hr = unsafe {
                (a.set_partition_property)(
                    handle,
                    0x1fff,
                    &count as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                )
            };
            if hr < 0 {
                // SAFETY: handle valid hai.
                unsafe { (a.delete_partition)(handle) };
                return Err(HvError::new("WHvSetPartitionProperty(ProcessorCount)", hr));
            }
            // Local APIC emulation XApic: iske bina `WHvRequestInterrupt`
            // ERROR_HV_OPERATION_DENIED (0xC0350008) deta hai — measured.
            // WHvPartitionPropertyCodeLocalApicEmulationMode = 0x00001005,
            // WHvX64LocalApicEmulationModeXApic = 1.
            let apic_mode: u32 = 1;
            // SAFETY: value 4-byte u32 hai jaisa property expect karti hai.
            let hr = unsafe {
                (a.set_partition_property)(
                    handle,
                    0x1005,
                    &apic_mode as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                )
            };
            if hr < 0 {
                // SAFETY: handle valid hai.
                unsafe { (a.delete_partition)(handle) };
                return Err(HvError::new(
                    "WHvSetPartitionProperty(LocalApicEmulationMode)",
                    hr,
                ));
            }

            if !cpuid.is_empty() {
                let buf = encode_cpuid_results(cpuid);
                // SAFETY: buf CPUID_RESULT_SIZE * n bytes ka hai, WHV_X64_CPUID_RESULT array jaisa.
                let hr = unsafe {
                    (a.set_partition_property)(handle, 0x1004, buf.as_ptr() as *const c_void, buf.len() as u32)
                };
                if hr < 0 {
                    // SAFETY: handle valid hai.
                    unsafe { (a.delete_partition)(handle) };
                    return Err(HvError::new("WHvSetPartitionProperty(CpuidResultList)", hr));
                }
            }

            if let Err(e) = check("WHvSetupPartition", unsafe { (a.setup_partition)(handle) }) {
                // SAFETY: handle valid hai.
                unsafe { (a.delete_partition)(handle) };
                return Err(e);
            }
            Ok(Partition {
                handle,
                vp_count: count,
            })
        }

        pub fn vp_count(&self) -> u32 {
            self.vp_count
        }

        /// Raw partition handle — watchdog thread ko sirf ye number chahiye.
        /// Handle khud `u64` hai (opaque), isliye Send hai; `Partition` zinda
        /// rehna chahiye jab tak cancel use karta hai.
        pub fn handle(&self) -> u64 {
            self.handle
        }

        /// 64-bit partition property padho (jaise 0x1007 ProcessorClockFrequency,
        /// 0x1008 InterruptClockFrequency = LAPIC timer Hz).
        pub fn property_u64(&self, code: u32) -> Result<u64, HvError> {
            let a = api()?;
            let mut buf = [0u8; 8];
            let mut written = 0u32;
            // SAFETY: 8-byte buffer UINT64 property ke liye kaafi hai.
            let hr = unsafe {
                (a.get_partition_property)(self.handle, code, buf.as_mut_ptr() as *mut c_void, 8, &mut written)
            };
            check("WHvGetPartitionProperty(u64)", hr)?;
            Ok(u64::from_le_bytes(buf))
        }

        /// `ProcessorCount` property wapas padho (setup ke baad verify karne ke liye).
        pub fn processor_count(&self) -> Result<u32, HvError> {
            let a = api()?;
            let mut buf = [0u8; 4];
            let mut written = 0u32;
            // SAFETY: 4-byte buffer property ke size ke barabar hai.
            let hr = unsafe {
                (a.get_partition_property)(self.handle, 0x1fff, buf.as_mut_ptr() as *mut c_void, 4, &mut written)
            };
            check("WHvGetPartitionProperty(ProcessorCount)", hr)?;
            Ok(u32::from_le_bytes(buf))
        }

        /// Guest memory ko GPA par map karo (`Read|Write|Execute`).
        pub fn map_memory(&self, mem: &GuestMemory, gpa: u64) -> Result<(), HvError> {
            let a = api()?;
            // SAFETY: mem ka allocation page-aligned aur `len` bytes ka hai.
            let hr = unsafe {
                (a.map_gpa_range)(
                    self.handle,
                    mem.as_ptr(),
                    gpa,
                    mem.len() as u64,
                    0x1 | 0x2 | 0x4,
                )
            };
            check("WHvMapGpaRange", hr)
        }

        /// Kisi bhi host allocation (jaise gfxstream blob) ko GPA par map karo.
        ///
        /// # Safety
        /// `host` page-aligned hona chahiye, `len` bytes tak valid rehna chahiye jab tak
        /// `unmap_range(gpa, len)` call na ho, aur `gpa`/`len` 4 KiB aligned hone chahiye.
        pub unsafe fn map_host_range(
            &self,
            host: *mut c_void,
            gpa: u64,
            len: u64,
            writable: bool,
        ) -> Result<(), HvError> {
            let a = api()?;
            let flags = 0x1 | if writable { 0x2 } else { 0 };
            check("WHvMapGpaRange(host)", (a.map_gpa_range)(self.handle, host, gpa, len, flags))
        }

        /// `WHvUnmapGpaRange`: `gpa..gpa+len` ka mapping hatao.
        pub fn unmap_range(&self, gpa: u64, len: u64) -> Result<(), HvError> {
            let a = api()?;
            // SAFETY: partition handle valid hai; galat range par WHPX error HRESULT deta hai.
            check("WHvUnmapGpaRange", unsafe { (a.unmap_gpa_range)(self.handle, gpa, len) })
        }

        pub fn create_vp(&self, index: u32) -> Result<(), HvError> {
            let a = api()?;
            // SAFETY: partition handle valid hai.
            check("WHvCreateVirtualProcessor", unsafe {
                (a.create_vp)(self.handle, index, 0)
            })
        }

        pub fn set_regs(&self, vp: u32, regs: &[(u32, u128)]) -> Result<(), HvError> {
            let a = api()?;
            let names: Vec<u32> = regs.iter().map(|(n, _)| *n).collect();
            let values: Vec<u128> = regs.iter().map(|(_, v)| *v).collect();
            // SAFETY: dono arrays `regs.len()` elements ke hain.
            let hr = unsafe {
                (a.set_regs)(
                    self.handle,
                    vp,
                    names.as_ptr(),
                    names.len() as u32,
                    values.as_ptr(),
                )
            };
            check("WHvSetVirtualProcessorRegisters", hr)
        }

        pub fn get_regs(&self, vp: u32, names: &[u32]) -> Result<Vec<u128>, HvError> {
            let a = api()?;
            let mut values = vec![0u128; names.len()];
            // SAFETY: values ka length names ke barabar hai.
            let hr = unsafe {
                (a.get_regs)(
                    self.handle,
                    vp,
                    names.as_ptr(),
                    names.len() as u32,
                    values.as_mut_ptr(),
                )
            };
            check("WHvGetVirtualProcessorRegisters", hr)?;
            Ok(values)
        }

        /// vCPU ko chalao; ek exit tak wait karo.
        pub fn run(&self, vp: u32) -> Result<Exit, HvError> {
            let (exit, _) = self.run_raw(vp)?;
            Ok(exit)
        }

        /// Guest ko ek external interrupt do (vector 0..255).
        /// Physical destination, edge-triggered, fixed type — 8259 virtual-wire
        /// mode ke liye yahi chahiye.
        pub fn request_interrupt(&self, vp: u32, vector: u8) -> Result<(), HvError> {
            self.request_interrupt_to(vp, false, vector)
        }

        /// Fixed, edge interrupt ko guest ke APIC destination par bhejo. `logical = true` par
        /// `dest` logical APIC id bitmask hai (Linux flat mode), warna physical APIC id.
        /// IO-APIC entry jo destination batati hai wahi yahan do: SMP me vector usi CPU par
        /// registered hota hai, galat CPU par "No irq handler for vector" aata hai.
        pub fn request_interrupt_to(&self, dest: u32, logical: bool, vector: u8) -> Result<(), HvError> {
            let a = api()?;
            let buf = encode_interrupt_control(dest, logical, vector);
            // SAFETY: 16-byte buffer control struct ke size ke barabar hai.
            check("WHvRequestInterrupt", unsafe {
                (a.request_interrupt)(self.handle, buf.as_ptr() as *const c_void, 16)
            })
        }

        /// I/O exit ke baad RIP ko instruction ke aage badhao.
        /// WHPX ye khud nahi karta (measured), warna exit loop ban jata hai.
        pub fn advance_rip(&self, vp: u32, len: u8) -> Result<(), HvError> {
            let rip = self.get_regs(vp, &[reg::RIP])?[0] as u64;
            self.set_regs(vp, &[(reg::RIP, (rip + len as u64) as u128)])
        }

        /// `run` + poora raw exit context (ABI debugging ke liye).
        pub fn run_raw(&self, vp: u32) -> Result<(Exit, Vec<u8>), HvError> {
            let a = api()?;
            let mut raw = [0u8; EXIT_CONTEXT_SIZE];
            // SAFETY: buffer ka size API ke expected size ke barabar hai.
            let hr = unsafe {
                (a.run_vp)(
                    self.handle,
                    vp,
                    raw.as_mut_ptr() as *mut c_void,
                    EXIT_CONTEXT_SIZE as u32,
                )
            };
            check("WHvRunVirtualProcessor", hr)?;
            let exit = Exit::from_raw(&raw);
            Ok((exit, raw.to_vec()))
        }
    }

    /// Watchdog: kisi dusre thread se chal raha vCPU rok do. Iske baad
    /// `run` `Exit::Canceled` ke saath wapas aata hai.
    pub fn cancel_run(handle: u64, vp: u32) -> Result<(), HvError> {
        let a = api()?;
        // SAFETY: handle us partition ka hai jo caller ke paas zinda hai.
        check("WHvCancelRunVirtualProcessor", unsafe {
            (a.cancel_vp)(handle, vp, 0)
        })
    }

    impl Drop for Partition {
        fn drop(&mut self) {
            if let Ok(a) = api() {
                for vp in 0..self.vp_count {
                    // SAFETY: vp index wahi hai jo create kiya tha.
                    unsafe { (a.delete_vp)(self.handle, vp) };
                }
                // SAFETY: handle valid hai aur ab koi use nahi karega.
                unsafe { (a.delete_partition)(self.handle) };
            }
        }
    }
}

#[cfg(windows)]
pub use imp::{cancel_run, hypervisor_present, physical_address_width, Partition};

/// Non-Windows builds: wahi API, par har call `Unsupported` deta hai. Isse
/// workspace Linux/macOS par bhi compile (aur unit-test) hota rehta hai.
#[cfg(not(windows))]
mod imp_stub {
    use super::*;

    fn unsupported() -> HvError {
        HvError::new("WHPX", -1)
    }

    pub fn unsupported_pub() -> HvError {
        unsupported()
    }

    pub fn hypervisor_present() -> Result<bool, HvError> {
        Ok(false)
    }

    pub fn physical_address_width() -> Result<u32, HvError> {
        Err(unsupported())
    }

    pub struct Partition;

    impl Partition {
        pub fn new(_vp_count: u32) -> Result<Self, HvError> {
            Err(unsupported())
        }
        pub fn new_with_cpuid(_vp_count: u32, _cpuid: &[crate::CpuidOverride]) -> Result<Self, HvError> {
            Err(unsupported())
        }
        pub fn property_u64(&self, _code: u32) -> Result<u64, HvError> {
            Err(unsupported())
        }
        pub fn vp_count(&self) -> u32 {
            0
        }
        pub fn handle(&self) -> u64 {
            0
        }
        pub fn processor_count(&self) -> Result<u32, HvError> {
            Err(unsupported())
        }
        pub fn map_memory(&self, _mem: &GuestMemory, _gpa: u64) -> Result<(), HvError> {
            Err(unsupported())
        }
        /// # Safety
        /// Stub; kabhi map nahi karta.
        pub unsafe fn map_host_range(
            &self,
            _host: *mut std::ffi::c_void,
            _gpa: u64,
            _len: u64,
            _writable: bool,
        ) -> Result<(), HvError> {
            Err(unsupported())
        }
        pub fn unmap_range(&self, _gpa: u64, _len: u64) -> Result<(), HvError> {
            Err(unsupported())
        }
        pub fn create_vp(&self, _index: u32) -> Result<(), HvError> {
            Err(unsupported())
        }
        pub fn set_regs(&self, _vp: u32, _regs: &[(u32, u128)]) -> Result<(), HvError> {
            Err(unsupported())
        }
        pub fn get_regs(&self, _vp: u32, _names: &[u32]) -> Result<Vec<u128>, HvError> {
            Err(unsupported())
        }
        pub fn run(&self, _vp: u32) -> Result<Exit, HvError> {
            Err(unsupported())
        }
        pub fn run_raw(&self, _vp: u32) -> Result<(Exit, Vec<u8>), HvError> {
            Err(unsupported())
        }
        pub fn advance_rip(&self, _vp: u32, _len: u8) -> Result<(), HvError> {
            Err(unsupported())
        }
        pub fn request_interrupt_to(&self, _dest: u32, _logical: bool, _vector: u8) -> Result<(), HvError> {
            Err(unsupported())
        }
        pub fn request_interrupt(&self, _vp: u32, _vector: u8) -> Result<(), HvError> {
            Err(unsupported())
        }
    }
}

#[cfg(not(windows))]
pub use imp_stub::{hypervisor_present, physical_address_width, Partition};

/// Ek CPUID leaf ka fixed jawab jo guest ko dikhana hai (`WHV_X64_CPUID_RESULT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuidOverride {
    pub function: u32,
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

/// `WHV_INTERRUPT_CONTROL` (x64, 16 B): u64 bitfield [Type:8 (Fixed=0), DestinationMode:4
/// (Physical=0, Logical=1), TriggerMode:4 (Edge=0), TargetVtl:8, Reserved:40], phir u32
/// Destination, u32 Vector.
pub fn encode_interrupt_control(dest: u32, logical: bool, vector: u8) -> [u8; 16] {
    let mut buf = [0u8; 16];
    let bits: u64 = (logical as u64) << 8;
    buf[0..8].copy_from_slice(&bits.to_le_bytes());
    buf[8..12].copy_from_slice(&dest.to_le_bytes());
    buf[12..16].copy_from_slice(&(vector as u32).to_le_bytes());
    buf
}

/// Ek `WHV_X64_CPUID_RESULT` ka size: Function + Reserved[3] + Eax/Ebx/Ecx/Edx = 8 x UINT32.
pub const CPUID_RESULT_SIZE: usize = 32;

/// `WHV_X64_CPUID_RESULT` array encode karo (little-endian, Reserved = 0).
pub fn encode_cpuid_results(list: &[CpuidOverride]) -> Vec<u8> {
    let mut b = Vec::with_capacity(list.len() * CPUID_RESULT_SIZE);
    for c in list {
        for v in [c.function, 0, 0, 0, c.eax, c.ebx, c.ecx, c.edx] {
            b.extend_from_slice(&v.to_le_bytes());
        }
    }
    b
}

#[cfg(not(windows))]
pub fn cancel_run(_handle: u64, _vp: u32) -> Result<(), HvError> {
    Err(imp_stub::unsupported_pub())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupt_control_encodes_mode_destination_and_vector() {
        let p = encode_interrupt_control(0, false, 0x30);
        assert_eq!(u64::from_le_bytes(p[0..8].try_into().unwrap()), 0); // Fixed, Physical, Edge
        assert_eq!(&p[8..16], &[0, 0, 0, 0, 0x30, 0, 0, 0]);
        let l = encode_interrupt_control(0b10, true, 0x34);
        assert_eq!(u64::from_le_bytes(l[0..8].try_into().unwrap()), 1 << 8); // Logical
        assert_eq!(&l[8..16], &[2, 0, 0, 0, 0x34, 0, 0, 0]);
    }

    #[test]
    fn cpuid_result_encoding_matches_whv_layout() {
        let b = encode_cpuid_results(&[
            CpuidOverride { function: 0x15, eax: 1, ebx: 2, ecx: 3, edx: 4 },
            CpuidOverride { function: 0x16, eax: 5, ebx: 6, ecx: 7, edx: 8 },
        ]);
        assert_eq!(b.len(), 2 * CPUID_RESULT_SIZE);
        let w = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        // Function, Reserved[3], Eax, Ebx, Ecx, Edx
        assert_eq!([w(0), w(1), w(2), w(3), w(4), w(5), w(6), w(7)], [0x15, 0, 0, 0, 1, 2, 3, 4]);
        assert_eq!([w(8), w(12), w(13), w(14), w(15)], [0x16, 5, 6, 7, 8]);
    }

    #[test]
    fn segment_packing_matches_sdk_layout() {
        // CS64 = 0xA09B, base 0, 4 GiB limit.
        let v = segment(0, 0xffff_ffff, 0x08, attr::CS64);
        let bytes = v.to_le_bytes();
        assert_eq!(bytes[8..12], 0xffff_ffffu32.to_le_bytes());
        assert_eq!(bytes[12..14], 0x08u16.to_le_bytes());
        assert_eq!(bytes[14..16], 0xa09bu16.to_le_bytes());
        assert_eq!(attr::CS64, 0xa09b);
        // 0xC09B: G|DB|P|S|RX; reserved bits (8..12) zero rehne chahiye.
        assert_eq!(attr::CS32, 0xc09b);
        assert_eq!(attr::DS32, 0xc093);
    }

    #[test]
    fn table_packing_matches_sdk_layout() {
        let v = table(0x0fff, 0x0000_8000);
        let b = v.to_le_bytes();
        assert_eq!(b[6..8], 0x0fffu16.to_le_bytes());
        assert_eq!(b[8..16], 0x0000_8000u64.to_le_bytes());
    }

    #[test]
    fn decodes_io_port_exit() {
        let mut u = vec![0u8; 176];
        // InstructionByteCount, then InstructionBytes[16]
        u[0] = 1;
        u[4] = 0xee;
        // AccessInfo: IsWrite=1, AccessSize=0 (1 byte)
        u[20..24].copy_from_slice(&1u32.to_le_bytes());
        u[24..26].copy_from_slice(&0x3f8u16.to_le_bytes());
        u[32..40].copy_from_slice(&0x41u64.to_le_bytes());
        let mut raw = encode_exit_for_test(0x0000_0002, &u);
        // VpContext.InstructionLength @10 (measured on this WHPX build).
        raw[10] = 1;
        assert_eq!(
            decode_exit(&raw),
            Exit::IoPort {
                port: 0x3f8,
                size: 1,
                is_write: true,
                rax: 0x41,
                instr_len: 1,
            }
        );
    }

    #[test]
    fn decodes_cpuid_exit() {
        let mut u = vec![0u8; 176];
        u[0..8].copy_from_slice(&0u64.to_le_bytes()); // rax = leaf 0
        u[56..64].copy_from_slice(&0x0bu64.to_le_bytes()); // DefaultResultRbx
        let raw = encode_exit_for_test(0x0000_1001, &u);
        match decode_exit(&raw) {
            Exit::Cpuid { rax, default, .. } => {
                assert_eq!(rax, 0);
                assert_eq!(default[1], 0x0b);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn decodes_halt_and_memory() {
        assert_eq!(decode_exit(&encode_exit_for_test(0x0000_0008, &[])), Exit::Halt);
        let mut u = vec![0u8; 176];
        u[20..24].copy_from_slice(&0u32.to_le_bytes()); // read
        u[24..32].copy_from_slice(&0x4000_0000u64.to_le_bytes());
        let raw = encode_exit_for_test(0x0000_0001, &u);
        assert_eq!(
            decode_exit(&raw),
            Exit::Memory {
                gpa: 0x4000_0000,
                gva: 0,
                is_write: false
            }
        );
    }

    #[test]
    fn guest_memory_is_zeroed_and_page_aligned() {
        let m = GuestMemory::new(0x3000);
        assert_eq!(m.len(), 0x3000);
        assert_eq!(m.as_slice()[0x2fff], 0);
        assert_eq!(m.ptr as usize % 4096, 0);
    }
}
