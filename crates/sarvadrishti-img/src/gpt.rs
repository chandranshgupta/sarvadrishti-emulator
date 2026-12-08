//! GPT partition table reader.
//!
//! Reality check jo teardown me nikla: `system.img` raw ext4 **nahi** hai —
//! wo ek poora GPT disk hai (protective MBR + `vbmeta` + `super`). Isliye
//! ext4 tak pahunchne se pehle partition table padhna zaroori hai.

use std::fmt;
use std::io::{Read, Seek, SeekFrom};

#[derive(Debug)]
pub enum GptError {
    Io(std::io::Error),
    /// `EFI PART` signature nahi mila.
    NoGpt,
    /// Header/entry table size ajeeb hai — corrupted ya garbage.
    Malformed,
}

impl From<std::io::Error> for GptError {
    fn from(e: std::io::Error) -> Self {
        GptError::Io(e)
    }
}

impl fmt::Display for GptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GptError::Io(e) => write!(f, "io error: {e}"),
            GptError::NoGpt => write!(f, "no GPT signature at LBA 1"),
            GptError::Malformed => write!(f, "malformed GPT header or entry table"),
        }
    }
}

impl std::error::Error for GptError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    pub name: String,
    pub first_lba: u64,
    pub last_lba: u64,
}

impl Partition {
    /// Inclusive LBA range se byte size (512-byte sectors).
    pub fn size_bytes(&self) -> u64 {
        (self.last_lba + 1 - self.first_lba) * 512
    }

    pub fn offset_bytes(&self) -> u64 {
        self.first_lba * 512
    }
}

fn u16le(s: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([s[i], s[i + 1]])
}

fn u32le(s: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([s[i], s[i + 1], s[i + 2], s[i + 3]])
}

fn u64le(s: &[u8], i: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&s[i..i + 8]);
    u64::from_le_bytes(b)
}

/// Header LBA 1 (offset 512) se partition entries padho.
pub fn read_partitions<R: Read + Seek>(r: &mut R) -> Result<Vec<Partition>, GptError> {
    r.seek(SeekFrom::Start(512))?;
    let mut hdr = [0u8; 92];
    r.read_exact(&mut hdr)?;
    if &hdr[0..8] != b"EFI PART" {
        return Err(GptError::NoGpt);
    }
    let entries_lba = u64le(&hdr, 72);
    let count = u32le(&hdr, 80);
    let entry_size = u32le(&hdr, 84);
    // entry_size ka valid window 128..=4096 hai (GPT spec ka minimum 128).
    if count == 0 || count > 512 || !(128..=4096).contains(&entry_size) {
        return Err(GptError::Malformed);
    }

    r.seek(SeekFrom::Start(entries_lba * 512))?;
    let total = count as usize * entry_size as usize;
    let mut buf = vec![0u8; total];
    r.read_exact(&mut buf)?;

    let mut out = Vec::new();
    for idx in 0..count as usize {
        let e = &buf[idx * entry_size as usize..(idx + 1) * entry_size as usize];
        // Type GUID all-zero = unused slot.
        if e[0..16].iter().all(|&b| b == 0) {
            continue;
        }
        let units: Vec<u16> = (0..36).map(|k| u16le(e, 56 + k * 2)).collect();
        let name = String::from_utf16_lossy(&units)
            .trim_end_matches('\0')
            .to_string();
        out.push(Partition {
            name,
            first_lba: u64le(e, 32),
            last_lba: u64le(e, 40),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Do partitions wala minimal GPT banao, taaki parser real layout par test ho.
    fn synthetic_gpt() -> Vec<u8> {
        let entry_size = 128u32;
        let count = 4u32;
        let mut img = vec![0u8; 512 * 40];

        // GPT header at LBA 1
        let h = 512;
        img[h..h + 8].copy_from_slice(b"EFI PART");
        img[h + 72..h + 80].copy_from_slice(&2u64.to_le_bytes()); // entries at LBA 2
        img[h + 80..h + 84].copy_from_slice(&count.to_le_bytes());
        img[h + 84..h + 88].copy_from_slice(&entry_size.to_le_bytes());

        let entry = |img: &mut Vec<u8>, slot: usize, name: &str, first: u64, last: u64| {
            let o = 512 * 2 + slot * entry_size as usize;
            img[o] = 0x28; // non-zero type GUID
            img[o + 32..o + 40].copy_from_slice(&first.to_le_bytes());
            img[o + 40..o + 48].copy_from_slice(&last.to_le_bytes());
            for (k, ch) in name.encode_utf16().enumerate() {
                let b = ch.to_le_bytes();
                img[o + 56 + k * 2] = b[0];
                img[o + 57 + k * 2] = b[1];
            }
        };
        entry(&mut img, 0, "vbmeta", 2048, 4095);
        entry(&mut img, 1, "super", 4096, 16797695);
        img
    }

    #[test]
    fn reads_named_partitions() {
        let img = synthetic_gpt();
        let parts = read_partitions(&mut Cursor::new(img)).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].name, "vbmeta");
        assert_eq!(parts[0].size_bytes(), 1024 * 1024);
        assert_eq!(parts[1].name, "super");
        assert_eq!(parts[1].offset_bytes(), 4096 * 512);
    }

    #[test]
    fn rejects_blank_image() {
        let img = vec![0u8; 4096];
        assert!(matches!(
            read_partitions(&mut Cursor::new(img)),
            Err(GptError::NoGpt)
        ));
    }
}
