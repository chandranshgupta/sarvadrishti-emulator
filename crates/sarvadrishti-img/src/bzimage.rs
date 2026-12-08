//! x86 `bzImage` boot header reader (`kernel-ranchu`).
//!
//! Emulator me **koi bootloader nahi** hota: QEMU/WHV seedha kernel ko load
//! karke jump karta hai. Isliye kernel ka format hi boot contract hai.
//!
//! `setup_header` `boot_params` ke andar offset `0x1f1` par shuru hota hai;
//! niche wahi offsets hain jo `arch/x86/include/uapi/asm/bootparam.h` me hain
//! (Windows/SDK se nahi, Linux UAPI se — ye guest ka contract hai).

use std::fmt;

#[derive(Debug, PartialEq, Eq)]
pub enum KernelError {
    /// `0xAA55` boot flag nahi mila.
    NotBootable,
    /// `HdrS` signature nahi mila — purana unformatted kernel ho sakta hai.
    NoHeader,
    TooShort,
    /// Protocol 2.00 se purana: boot_params ke modern fields available nahi.
    OldProtocol(u16),
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KernelError::NotBootable => write!(f, "missing 0xAA55 boot flag (not a bzImage)"),
            KernelError::NoHeader => write!(f, "missing HdrS signature at 0x202"),
            KernelError::TooShort => write!(f, "file shorter than 0x210 bytes"),
            KernelError::OldProtocol(v) => {
                write!(f, "protocol {v:#06x} is older than 2.00; 32-bit entry unavailable")
            }
        }
    }
}

impl std::error::Error for KernelError {}

/// `setup_header` ke wo fields jo load + jump ke liye actually chahiye.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupHeader {
    /// Boot sector me kitne 512-byte setup sectors hain (`0` = purana `4`).
    pub setup_sects: u8,
    pub protocol_version: u16,
    /// Bit 0 = `LOADED_HIGH` (protected-mode entry available).
    pub loadflags: u8,
    pub type_of_loader: u8,
    /// Protected-mode entry point; normally `0x100000`.
    pub code32_start: u32,
    pub ramdisk_image: u32,
    pub ramdisk_size: u32,
    pub cmd_line_ptr: u32,
    pub initrd_addr_max: u32,
    pub kernel_alignment: u32,
    pub relocatable: bool,
    pub min_alignment: u8,
    pub cmdline_size: u32,
    pub payload_offset: u32,
    pub payload_length: u32,
    pub pref_address: u64,
    /// Decompressor ko chahiye kitni RAM (protected-mode image ke upar).
    pub init_size: u32,
    pub handover_offset: u32,
}

impl SetupHeader {
    /// `setup_sects == 0` ka matlab 4 (purana convention).
    pub fn setup_sectors(&self) -> usize {
        if self.setup_sects == 0 {
            4
        } else {
            self.setup_sects as usize
        }
    }

    /// Compressed protected-mode payload file me kahan se shuru hota hai.
    pub fn payload_file_offset(&self) -> usize {
        (self.setup_sectors() + 1) * 512
    }

    pub fn has_32bit_entry(&self) -> bool {
        self.loadflags & 0x01 != 0
    }

    /// `KEEP_SEGMENTS`: bootloader ne segment registers already set kar diye.
    pub fn keeps_segments(&self) -> bool {
        self.loadflags & 0x40 != 0
    }
}

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64le(b: &[u8], o: usize) -> u64 {
    let mut t = [0u8; 8];
    t.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(t)
}

/// `boot_params` ke pehle 0x270 bytes se `setup_header` padho.
pub fn header(bytes: &[u8]) -> Result<SetupHeader, KernelError> {
    if bytes.len() < 0x268 {
        return Err(KernelError::TooShort);
    }
    if bytes[0x1fe] != 0x55 || bytes[0x1ff] != 0xaa {
        return Err(KernelError::NotBootable);
    }
    if &bytes[0x202..0x206] != b"HdrS" {
        return Err(KernelError::NoHeader);
    }
    let protocol_version = u16le(bytes, 0x206);
    Ok(SetupHeader {
        setup_sects: bytes[0x1f1],
        protocol_version,
        loadflags: bytes[0x211],
        type_of_loader: bytes[0x210],
        code32_start: u32le(bytes, 0x214),
        ramdisk_image: u32le(bytes, 0x218),
        ramdisk_size: u32le(bytes, 0x21c),
        cmd_line_ptr: u32le(bytes, 0x228),
        initrd_addr_max: u32le(bytes, 0x22c),
        kernel_alignment: u32le(bytes, 0x230),
        relocatable: bytes[0x234] != 0,
        min_alignment: bytes[0x235],
        cmdline_size: u32le(bytes, 0x238),
        payload_offset: u32le(bytes, 0x248),
        payload_length: u32le(bytes, 0x24c),
        pref_address: u64le(bytes, 0x258),
        init_size: u32le(bytes, 0x260),
        handover_offset: u32le(bytes, 0x264),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BzImage {
    /// `protocol_version` header field (0x206).
    pub protocol_version: u16,
    /// 32-bit boot protocol supported (bit 0 of loadflags).
    pub has_32bit_entry: bool,
    /// Kernel compressed hai (bit 0 of 0x236 usually set).
    pub compressed_tail: Vec<u8>,
}

/// Purana API — sirf signature/protocol dekhna ho to ye kaafi hai.
pub fn parse(bytes: &[u8]) -> Result<BzImage, KernelError> {
    if bytes.len() < 0x210 {
        return Err(KernelError::TooShort);
    }
    if bytes[0x1fe] != 0x55 || bytes[0x1ff] != 0xaa {
        return Err(KernelError::NotBootable);
    }
    if &bytes[0x202..0x206] != b"HdrS" {
        return Err(KernelError::NoHeader);
    }
    let protocol_version = u16le(bytes, 0x206);
    let loadflags = bytes[0x211];
    Ok(BzImage {
        protocol_version,
        has_32bit_entry: loadflags & 0x01 != 0,
        compressed_tail: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic(pv: u16, flag: u8) -> Vec<u8> {
        let mut v = vec![0u8; 0x300];
        v[0x1fe] = 0x55;
        v[0x1ff] = 0xaa;
        v[0x202..0x206].copy_from_slice(b"HdrS");
        v[0x206..0x208].copy_from_slice(&pv.to_le_bytes());
        v[0x211] = flag;
        v
    }

    #[test]
    fn parses_protocol_2_15() {
        let k = parse(&synthetic(0x020f, 0x01)).unwrap();
        assert_eq!(k.protocol_version, 0x020f);
        assert!(k.has_32bit_entry);
    }

    #[test]
    fn rejects_missing_signature() {
        let mut v = synthetic(0x020f, 1);
        v[0x203] = b'X';
        assert_eq!(parse(&v), Err(KernelError::NoHeader));
    }

    #[test]
    fn header_reads_load_fields() {
        let mut v = synthetic(0x020f, 0xc1);
        v[0x1f1] = 0x1f; // setup_sects = 31
        v[0x214..0x218].copy_from_slice(&0x0010_0000u32.to_le_bytes());
        v[0x230..0x234].copy_from_slice(&0x0020_0000u32.to_le_bytes());
        v[0x234] = 1;
        v[0x260..0x264].copy_from_slice(&0x0400_0000u32.to_le_bytes());
        let h = header(&v).unwrap();
        assert_eq!(h.setup_sectors(), 31);
        assert_eq!(h.payload_file_offset(), 32 * 512);
        assert_eq!(h.code32_start, 0x10_0000);
        assert_eq!(h.kernel_alignment, 0x20_0000);
        assert!(h.relocatable);
        assert_eq!(h.init_size, 0x0400_0000);
        assert!(h.keeps_segments());
    }

    #[test]
    fn zero_setup_sects_means_four() {
        let v = synthetic(0x020f, 0x01);
        let h = header(&v).unwrap();
        assert_eq!(h.setup_sections_len_for_test(), 5 * 512);
    }

    impl SetupHeader {
        fn setup_sections_len_for_test(&self) -> usize {
            self.payload_file_offset()
        }
    }
}
