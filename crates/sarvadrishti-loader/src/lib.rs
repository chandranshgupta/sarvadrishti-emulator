//! sarvadrishti-loader — guest physical layout + `boot_params` + page tables.
//!
//! Ye crate **emulate nahi karta**; ye sirf wo memory taiyaar karta hai jise
//! vCPU boot ke pehle instruction par expect karta hai:
//!
//! ```text
//! 0x0000_8000  PML4          (identity map, 1 GiB)
//! 0x0000_9000  PDPT
//! 0x0000_A000  PD            (512 x 2 MiB pages)
//! 0x0001_0000  probe code    (sirf smoke test me)
//! 0x0002_0000  kernel cmdline
//! 0x0008_0000  stack top
//! 0x0009_0000  boot_params   (zero page, 4096 B)
//! 0x0010_0000  protected-mode kernel payload
//! 0x0400_0000  initrd / ramdisk
//! ```
//!
//! Sab offsets guest physical addresses hain (GPA), host pointers nahi.

use std::fmt;

use sarvadrishti_img::bzimage::{self, KernelError, SetupHeader};

pub mod acpi;
pub mod bootconfig;

/// Guest RAM jo emulator attach karta hai (1 GiB = exactly 512 x 2 MiB pages).
pub const RAM_SIZE: u64 = 1 << 30;

pub const PML4_GPA: u64 = 0x0000_8000;
pub const PDPT_GPA: u64 = 0x0000_9000;
pub const PD_GPA: u64 = 0x0000_A000;
pub const PROBE_CODE_GPA: u64 = 0x0001_0000;
pub const CMDLINE_GPA: u64 = 0x0002_0000;
pub const STACK_TOP_GPA: u64 = 0x0008_0000;
pub const BOOT_PARAMS_GPA: u64 = 0x0009_0000;
pub const KERNEL_GPA: u64 = 0x0010_0000;
pub const INITRD_GPA: u64 = 0x0800_0000;
/// Local APIC ka MMIO page (4 KiB). Kernel ise boot ke shuru me padhta hai.
pub const LAPIC_GPA: u64 = 0xfee0_0000;
/// ACPI tables (RSDP/XSDT/MADT) ka GPA. 1 GiB RAM ke andar, initrd ke baad.
pub const ACPI_GPA: u64 = 0x0700_0000;
/// ACPI region ka size jo e820 me reserve hota hai.
pub const ACPI_SIZE: u64 = 0x1000;

/// Minimal LAPIC page: sirf wo registers jo kernel boot me maangta hai.
/// Asli interrupt delivery abhi implement nahi hui — ye page exist karta hai
/// taaki reads/writes unmapped-GPA par crash na karein.
pub fn lapic_page() -> [u8; 4096] {
    let mut p = [0u8; 4096];
    let w = |p: &mut [u8; 4096], off: usize, v: u32| {
        p[off..off + 4].copy_from_slice(&v.to_le_bytes());
    };
    w(&mut p, 0x20, 0); // APIC ID 0 (BSP)
    w(&mut p, 0x30, 0x0005_0014); // version: integrated APIC, v1.4
    w(&mut p, 0x80, 0); // TPR
    w(&mut p, 0x90, 0); // APR
    w(&mut p, 0xa0, 0); // PPR
    w(&mut p, 0xd0, 0x1); // LDR
    w(&mut p, 0x320, 0x0001_0000); // LVT timer: masked
    w(&mut p, 0x340, 0x0001_0000); // LVT perf: masked
    w(&mut p, 0x350, 0x0001_0000); // LVT LINT0: masked
    w(&mut p, 0x360, 0x0001_0000); // LVT LINT1: masked
    w(&mut p, 0x370, 0x0001_0000); // LVT error: masked
    w(&mut p, 0x3e0, 0x1); // timer divide config /1
    p
}

/// `boot_params` me fixed offsets (Linux UAPI).
mod bp {
    pub const E820_ENTRIES: usize = 0x1e8;
    pub const E820_TABLE: usize = 0x2d0;
    pub const SETUP_SECTS: usize = 0x1f1;
    pub const BOOT_FLAG: usize = 0x1fe;
    pub const HEADER_MAGIC: usize = 0x202;
    pub const VERSION: usize = 0x206;
    pub const TYPE_OF_LOADER: usize = 0x210;
    pub const LOADFLAGS: usize = 0x211;
    pub const CODE32_START: usize = 0x214;
    pub const RAMDISK_IMAGE: usize = 0x218;
    pub const RAMDISK_SIZE: usize = 0x21c;
    pub const CMD_LINE_PTR: usize = 0x228;
    pub const INITRD_ADDR_MAX: usize = 0x22c;
    /// `struct boot_params.acpi_rsdp_addr` (u64).
    pub const ACPI_RSDP_ADDR: usize = 0x070;
    pub const KERNEL_ALIGNMENT: usize = 0x230;
    pub const RELOCATABLE: usize = 0x234;
    pub const CMDLINE_SIZE: usize = 0x238;
    pub const INIT_SIZE: usize = 0x260;
    pub const E820_ENTRY_SIZE: usize = 20;
}

pub const E820_USABLE: u32 = 1;
pub const E820_RESERVED: u32 = 2;
pub const E820_ACPI: u32 = 3;

/// `LOADED_HIGH | KEEP_SEGMENTS | CAN_USE_HEAP`
pub const LOADFLAGS_HIGH: u8 = 0x01 | 0x40 | 0x80;

#[derive(Debug)]
pub enum LoadError {
    Kernel(KernelError),
    /// Guest memory slice kaafi choti hai.
    MemoryTooSmall { need: u64, have: u64 },
    /// Kernel payload file me nahi hai.
    NoPayload { offset: usize, file_len: usize },
    CmdlineTooLong { len: usize, max: usize },
    /// Initrd RAM ke andar fit nahi hota.
    InitrdTooLarge { gpa: u64, len: u64, ram_end: u64 },
    /// Kernel ne 32-bit entry advertise nahi ki.
    NoProtectedModeEntry,
}

impl From<KernelError> for LoadError {
    fn from(e: KernelError) -> Self {
        LoadError::Kernel(e)
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Kernel(e) => write!(f, "kernel: {e}"),
            LoadError::MemoryTooSmall { need, have } => {
                write!(f, "guest memory too small: need {need} B, have {have} B")
            }
            LoadError::NoPayload { offset, file_len } => write!(
                f,
                "payload offset {offset} is past end of file ({file_len} B)"
            ),
            LoadError::CmdlineTooLong { len, max } => {
                write!(f, "cmdline {len} B exceeds limit {max} B")
            }
            LoadError::InitrdTooLarge { gpa, len, ram_end } => write!(
                f,
                "initrd [{gpa:#x}, +{len:#x}) does not fit below RAM end {ram_end:#x}"
            ),
            LoadError::NoProtectedModeEntry => {
                write!(f, "kernel has no 32-bit protected-mode entry (loadflags bit 0 clear)")
            }
        }
    }
}

impl std::error::Error for LoadError {}

fn w16(m: &mut [u8], o: usize, v: u16) {
    m[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

fn w32(m: &mut [u8], o: usize, v: u32) {
    m[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn w64(m: &mut [u8], o: usize, v: u64) {
    m[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// Guest memory ke andar absolute GPA par bytes likho.
pub fn write_bytes(mem: &mut [u8], gpa: u64, data: &[u8]) -> Result<(), LoadError> {
    let start = gpa as usize;
    let end = start + data.len();
    if end > mem.len() {
        return Err(LoadError::MemoryTooSmall {
            need: end as u64,
            have: mem.len() as u64,
        });
    }
    mem[start..end].copy_from_slice(data);
    Ok(())
}

/// `boot_params` (zero page) ke liye input.
pub struct BootSpec<'a> {
    pub cmdline: &'a str,
    /// `(gpa, len)` — None ho to koi initrd nahi.
    pub initrd: Option<(u64, u64)>,
    pub kernel_gpa: u64,
    pub init_size: u32,
    pub kernel_alignment: u32,
    pub cmdline_size: u32,
    pub ram_end: u64,
    /// Kernel ka `setup_sects` wahi rehna chahiye jo header me tha.
    pub setup_sects: u8,
    /// ACPI RSDP ka GPA — kernel ise `boot_params.acpi_rsdp_addr` se padhta hai.
    pub acpi_rsdp: Option<u64>,
}

/// Zero page + e820 map + cmdline likho. Return: e820 entries count.
pub fn write_boot_params(mem: &mut [u8], spec: &BootSpec<'_>) -> Result<u8, LoadError> {
    if mem.len() < (BOOT_PARAMS_GPA + 4096) as usize {
        return Err(LoadError::MemoryTooSmall {
            need: BOOT_PARAMS_GPA + 4096,
            have: mem.len() as u64,
        });
    }
    let max_cmdline = if spec.cmdline_size == 0 {
        2048
    } else {
        spec.cmdline_size as usize
    };
    let cmd = spec.cmdline.as_bytes();
    if cmd.len() + 1 > max_cmdline {
        return Err(LoadError::CmdlineTooLong {
            len: cmd.len() + 1,
            max: max_cmdline,
        });
    }

    // cmdline alag GPA par rehta hai, boot_params me sirf pointer jata hai.
    let mut line = Vec::with_capacity(cmd.len() + 1);
    line.extend_from_slice(cmd);
    line.push(0);
    write_bytes(mem, CMDLINE_GPA, &line)?;

    let bp = BOOT_PARAMS_GPA as usize;
    mem[bp..bp + 4096].fill(0);

    // Header fields — kernel inhi par bharosa karta hai.
    mem[bp + bp::SETUP_SECTS] = spec.setup_sects;
    w16(mem, bp + bp::BOOT_FLAG, 0xaa55);
    mem[bp + bp::HEADER_MAGIC..bp + bp::HEADER_MAGIC + 4].copy_from_slice(b"HdrS");
    w16(mem, bp + bp::VERSION, 0x020f);
    mem[bp + bp::TYPE_OF_LOADER] = 0xff; // undefined bootloader
    mem[bp + bp::LOADFLAGS] = LOADFLAGS_HIGH;
    w32(mem, bp + bp::CODE32_START, spec.kernel_gpa as u32);
    w32(mem, bp + bp::CMDLINE_SIZE, max_cmdline as u32);
    w32(mem, bp + bp::CMD_LINE_PTR, CMDLINE_GPA as u32);
    w32(mem, bp + bp::INITRD_ADDR_MAX, 0x37ff_ffff);
    w32(mem, bp + bp::KERNEL_ALIGNMENT, spec.kernel_alignment.max(4096));
    mem[bp + bp::RELOCATABLE] = 0;
    w32(mem, bp + bp::INIT_SIZE, spec.init_size);
    if let Some(rsdp) = spec.acpi_rsdp {
        w64(mem, bp + bp::ACPI_RSDP_ADDR, rsdp);
    }
    if let Some((gpa, len)) = spec.initrd {
        w32(mem, bp + bp::RAMDISK_IMAGE, gpa as u32);
        w32(mem, bp + bp::RAMDISK_SIZE, len as u32);
    }

    // e820: usable RAM ke beech initrd ko reserved mark karna zaroori hai,
    // warna kernel decompress karte waqt usko overwrite kar sakta hai.
    let mut map: Vec<(u64, u64, u32)> = vec![
        (0x0, 0x9f000, E820_USABLE),
        (0x9f000, 0x100000 - 0x9f000, E820_RESERVED),
    ];
    // ACPI tables ko ACPI-reclaimable mark karna zaroori hai, warna kernel
    // unhe free RAM maan kar overwrite kar sakta hai.
    let acpi = spec.acpi_rsdp.map(|_| (ACPI_GPA, ACPI_SIZE));
    let tail_start = match spec.initrd {
        Some((gpa, len)) => {
            if gpa + len > spec.ram_end {
                return Err(LoadError::InitrdTooLarge {
                    gpa,
                    len,
                    ram_end: spec.ram_end,
                });
            }
            map.push((KERNEL_GPA, gpa - KERNEL_GPA, E820_USABLE));
            map.push((gpa, len, E820_RESERVED));
            gpa + len
        }
        None => KERNEL_GPA,
    };
    match acpi {
        Some((gpa, len)) if gpa > tail_start => {
            map.push((tail_start, gpa - tail_start, E820_USABLE));
            map.push((gpa, len, E820_ACPI));
            map.push((gpa + len, spec.ram_end - (gpa + len), E820_USABLE));
        }
        _ => map.push((tail_start, spec.ram_end - tail_start, E820_USABLE)),
    }
    let n = map.len().min(255) as u8;
    mem[bp + bp::E820_ENTRIES] = n;
    for (i, (addr, size, kind)) in map.iter().take(n as usize).enumerate() {
        let o = bp + bp::E820_TABLE + i * bp::E820_ENTRY_SIZE;
        w64(mem, o, *addr);
        w64(mem, o + 8, *size);
        w32(mem, o + 16, *kind);
    }
    Ok(n)
}

/// 1 GiB identity map banao (512 x 2 MiB pages) aur CR3 return karo.
///
/// Kernel long mode khud enable karta hai, lekin `startup_32` ke baad wahi
/// page tables use karta hai jo usne banayi — hamari tables sirf probe ke liye
/// hain. Isliye 1 GiB hi kaafi hai.
pub fn map_identity_1g(mem: &mut [u8]) -> u64 {
    let pml4 = PML4_GPA as usize;
    let pdpt = PDPT_GPA as usize;
    let pd = PD_GPA as usize;
    mem[pml4..pml4 + 4096].fill(0);
    mem[pdpt..pdpt + 4096].fill(0);
    mem[pd..pd + 4096].fill(0);

    for i in 0..512u64 {
        let entry = (i * 0x20_0000) | 0x83; // present | writable | 2 MiB page
        w64(mem, pd + (i as usize) * 8, entry);
    }
    w64(mem, pdpt, PD_GPA | 0x03); // present | writable
    w64(mem, pml4, PDPT_GPA | 0x03);
    PML4_GPA
}

/// Kernel payload ko guest RAM me copy karo. Return: `(gpa, len, header)`.
pub fn load_kernel(
    mem: &mut [u8],
    image: &[u8],
    gpa: u64,
) -> Result<(u64, usize, SetupHeader), LoadError> {
    let hdr = bzimage::header(image)?;
    if !hdr.has_32bit_entry() {
        return Err(LoadError::NoProtectedModeEntry);
    }
    let off = hdr.payload_file_offset();
    if off >= image.len() {
        return Err(LoadError::NoPayload {
            offset: off,
            file_len: image.len(),
        });
    }
    let payload = &image[off..];
    write_bytes(mem, gpa, payload)?;
    Ok((gpa, payload.len(), hdr))
}

/// Smoke-test guest: serial par `RAM\n` likhta hai, `cpuid` leaf 0 karta hai,
/// phir `hlt`. Ye **hand-assembled** hai (no toolchain dependency).
///
/// Note: 64-bit mode me `BA` = `mov r32, imm32` — 4-byte immediate chahiye.
/// Pehle `BA F8 03` likha tha (16-bit `mov dx`), jisse `mov edx, 0x52B003F8`
/// ban jata tha aur `al` kabhi set nahi hota tha. Isi bug ne serial par
/// NUL bheja; WHPX ne sahi exit report kiya tha.
pub fn probe_code() -> Vec<u8> {
    vec![
        0xba, 0xf8, 0x03, 0x00, 0x00, // mov edx, 0x000003F8 (COM1 THR)
        0xb0, 0x52, // mov al, 'R'
        0xee, // out dx, al
        0xb0, 0x41, // 'A'
        0xee, 0xb0, 0x4d, // 'M'
        0xee, 0xb0, 0x0a, // '\n'
        0xee, 0x31, 0xc0, // xor eax, eax
        0x0f, 0xa2, // cpuid
        0xf4, // hlt
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(m: &[u8], o: usize) -> u32 {
        u32::from_le_bytes([m[o], m[o + 1], m[o + 2], m[o + 3]])
    }

    #[test]
    fn identity_map_covers_one_gib() {
        let mut mem = vec![0u8; 0x1_0000];
        let cr3 = map_identity_1g(&mut mem);
        assert_eq!(cr3, PML4_GPA);
        let pd = PD_GPA as usize;
        for i in [0usize, 1, 511] {
            let e = u64::from_le_bytes(mem[pd + i * 8..pd + i * 8 + 8].try_into().unwrap());
            assert_eq!(e, ((i as u64) * 0x20_0000) | 0x83);
        }
        assert_eq!(
            u64::from_le_bytes(mem[PML4_GPA as usize..PML4_GPA as usize + 8].try_into().unwrap()),
            PDPT_GPA | 3
        );
    }

    #[test]
    fn boot_params_roundtrip() {
        let mut mem = vec![0u8; 0x20_0000];
        let spec = BootSpec {
            cmdline: "console=ttyS0 earlyprintk=serial",
            initrd: Some((INITRD_GPA, 0x10_0000)),
            kernel_gpa: KERNEL_GPA,
            init_size: 0x0400_0000,
            kernel_alignment: 0x20_0000,
            cmdline_size: 2048,
            ram_end: RAM_SIZE,
            setup_sects: 0x1f,
            acpi_rsdp: None,
        };
        let n = write_boot_params(&mut mem, &spec).unwrap();
        let bp = BOOT_PARAMS_GPA as usize;
        assert_eq!(mem[bp + 0x1fe], 0x55);
        assert_eq!(mem[bp + 0x1ff], 0xaa);
        assert_eq!(&mem[bp + 0x202..bp + 0x206], b"HdrS");
        assert_eq!(u32_at(&mem, bp + 0x214), KERNEL_GPA as u32);
        assert_eq!(u32_at(&mem, bp + 0x228), CMDLINE_GPA as u32);
        assert_eq!(u32_at(&mem, bp + 0x21c), 0x10_0000);
        assert_eq!(n, 5);
        // initrd reserved entry
        let e = bp + 0x2d0 + 3 * 20;
        assert_eq!(
            u64::from_le_bytes(mem[e..e + 8].try_into().unwrap()),
            INITRD_GPA
        );
        assert_eq!(u32_at(&mem, e + 16), E820_RESERVED);
        // cmdline NUL-terminated
        let c = CMDLINE_GPA as usize;
        assert_eq!(mem[c + spec.cmdline.len()], 0);
    }

    #[test]
    fn probe_code_is_well_formed() {
        let c = probe_code();
        assert_eq!(c.len(), 22);
        // `mov r32, imm32` ka poora immediate mojood hona chahiye.
        assert_eq!(&c[0..5], &[0xba, 0xf8, 0x03, 0x00, 0x00]);
        assert_eq!(c[c.len() - 1], 0xf4);
        // cpuid opcode
        assert!(c.windows(2).any(|w| w == [0x0f, 0xa2]));
    }

    #[test]
    fn rejects_too_long_cmdline() {
        let mut mem = vec![0u8; 0x20_0000];
        let long = "x".repeat(300);
        let spec = BootSpec {
            cmdline: &long,
            initrd: None,
            kernel_gpa: KERNEL_GPA,
            init_size: 0,
            kernel_alignment: 4096,
            cmdline_size: 128,
            ram_end: RAM_SIZE,
            setup_sects: 4,
            acpi_rsdp: None,
        };
        assert!(matches!(
            write_boot_params(&mut mem, &spec),
            Err(LoadError::CmdlineTooLong { .. })
        ));
    }
}
