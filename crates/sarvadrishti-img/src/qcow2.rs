//! qcow2 header reader.
//!
//! AVD me do layer hoti hain: `userdata-qemu.img` (base, khud bhi qcow2 v3) aur
//! `userdata-qemu.img.qcow2` (overlay jiska backing base hota hai). QEMU sirf
//! overlay kholta hai, isliye saare guest writes overlay me jaate hain.
//!
//! Header me backing name ke **do** fields hote hain — `backing_file_offset`
//! (u64 @8) aur `backing_file_size` (u32 @16). Size ko offset par padhna ek
//! classic bug hai (measured: offset 280 par size nahi, seedha naam hai).

use std::fmt;
use std::io::{Read, Seek, SeekFrom};

const MAGIC: [u8; 4] = [0x51, 0x46, 0x49, 0xfb];

#[derive(Debug)]
pub enum Qcow2Error {
    Io(std::io::Error),
    NotQcow2([u8; 4]),
    /// Spec 9..=21 bits allow karta hai.
    BadClusterBits(u32),
}

impl From<std::io::Error> for Qcow2Error {
    fn from(e: std::io::Error) -> Self {
        Qcow2Error::Io(e)
    }
}

impl fmt::Display for Qcow2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Qcow2Error::Io(e) => write!(f, "io error: {e}"),
            Qcow2Error::NotQcow2(m) => write!(f, "not qcow2 (magic {:02x?})", m),
            Qcow2Error::BadClusterBits(n) => write!(f, "bad qcow2 cluster_bits {n}"),
        }
    }
}

impl std::error::Error for Qcow2Error {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qcow2Header {
    pub version: u32,
    pub cluster_bits: u32,
    pub virtual_size: u64,
    pub backing_file: Option<String>,
    pub incompatible_features: u64,
}

impl Qcow2Header {
    pub fn cluster_size(&self) -> u64 {
        1u64 << self.cluster_bits
    }
}

fn u32be(s: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([s[i], s[i + 1], s[i + 2], s[i + 3]])
}

fn u64be(s: &[u8], i: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&s[i..i + 8]);
    u64::from_be_bytes(b)
}

pub fn read<R: Read + Seek>(r: &mut R) -> Result<Qcow2Header, Qcow2Error> {
    r.seek(SeekFrom::Start(0))?;
    let mut hdr = [0u8; 104];
    r.read_exact(&mut hdr)?;
    let magic = [hdr[0], hdr[1], hdr[2], hdr[3]];
    if magic != MAGIC {
        return Err(Qcow2Error::NotQcow2(magic));
    }
    let version = u32be(&hdr, 4);
    let backing_offset = u64be(&hdr, 8);
    let backing_size = u32be(&hdr, 16) as usize;
    let cluster_bits = u32be(&hdr, 20);
    // `cluster_size()` shift karta hai: bahar ki value yahin reject.
    if !(9..=21).contains(&cluster_bits) {
        return Err(Qcow2Error::BadClusterBits(cluster_bits));
    }
    let virtual_size = u64be(&hdr, 24);
    let incompatible_features = u64be(&hdr, 72);

    let backing_file = if backing_offset != 0 && backing_size != 0 {
        // Sanity bound: backing name kabhi 4 KiB se lamba nahi hona chahiye.
        if backing_size > 4096 {
            None
        } else {
            r.seek(SeekFrom::Start(backing_offset))?;
            let mut name = vec![0u8; backing_size];
            r.read_exact(&mut name)?;
            Some(
                String::from_utf8_lossy(&name)
                    .trim_end_matches('\0')
                    .to_string(),
            )
        }
    } else {
        None
    };

    Ok(Qcow2Header {
        version,
        cluster_bits,
        virtual_size,
        backing_file,
        incompatible_features,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Measured layout: backing_file_offset=280, backing_file_size=17.
    fn synthetic(name: &str, offset: usize) -> Vec<u8> {
        let mut img = vec![0u8; 4096];
        img[0..4].copy_from_slice(&MAGIC);
        img[4..8].copy_from_slice(&3u32.to_be_bytes());
        img[8..16].copy_from_slice(&(offset as u64).to_be_bytes());
        img[16..20].copy_from_slice(&(name.len() as u32).to_be_bytes());
        img[20..24].copy_from_slice(&16u32.to_be_bytes());
        img[24..32].copy_from_slice(&(16u64 * 1024 * 1024 * 1024).to_be_bytes());
        if offset != 0 {
            img[offset..offset + name.len()].copy_from_slice(name.as_bytes());
        }
        img
    }

    #[test]
    fn reads_version3_header_with_backing_file() {
        let h = read(&mut Cursor::new(synthetic("userdata-qemu.img", 280))).unwrap();
        assert_eq!(h.version, 3);
        assert_eq!(h.cluster_size(), 65536);
        assert_eq!(h.virtual_size, 16 * 1024 * 1024 * 1024);
        assert_eq!(h.backing_file.as_deref(), Some("userdata-qemu.img"));
    }

    #[test]
    fn base_layer_has_no_backing_file() {
        let h = read(&mut Cursor::new(synthetic("ignored", 0))).unwrap();
        assert_eq!(h.backing_file, None);
    }

    #[test]
    fn rejects_raw_image() {
        assert!(matches!(
            read(&mut Cursor::new(vec![0u8; 104])),
            Err(Qcow2Error::NotQcow2(_))
        ));
    }
}
