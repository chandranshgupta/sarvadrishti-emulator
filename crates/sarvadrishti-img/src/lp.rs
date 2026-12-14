//! liblp `super` metadata parser (Android dynamic partitions).
//!
//! Layout jo real image par verify hua:
//! ```text
//! super + 0x0000            GPT ke andar ka raw area
//! super + 0x1000            geometry   (magic 0x616c4467, struct_size 52)
//! super + 0x2000            geometry ki second copy
//! super + 0x3000            metadata header (magic 0x414c5030, v10.0, hdr 128 B)
//! super + 0x3000 + 128      tables: partitions, extents, groups, block_devices
//! ```
//! Table offsets **tables blob ke shuru se** relative hote hain, header se nahi.
//! Ye galti karne par 5*52 + 5*24 + 2*48 + 1*64 = 540 = `tables_size` arithmetic
//! galat aa jaati hai — isliye test me wahi arithmetic assert kiya gaya hai.

use std::fmt;
use std::io::{Read, Seek, SeekFrom};

const GEOMETRY_MAGIC: u32 = 0x616c_4467;
const HEADER_MAGIC: u32 = 0x414c_5030;
const GEOMETRY_OFFSET: u64 = 4096;
const HEADER_OFFSET: u64 = 4096 + 2 * 4096;

#[derive(Debug)]
pub enum LpError {
    Io(std::io::Error),
    BadGeometryMagic(u32),
    BadHeaderMagic(u32),
    Malformed(&'static str),
}

impl From<std::io::Error> for LpError {
    fn from(e: std::io::Error) -> Self {
        LpError::Io(e)
    }
}

impl fmt::Display for LpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LpError::Io(e) => write!(f, "io error: {e}"),
            LpError::BadGeometryMagic(m) => write!(f, "bad LP geometry magic 0x{m:08x}"),
            LpError::BadHeaderMagic(m) => write!(f, "bad LP header magic 0x{m:08x}"),
            LpError::Malformed(what) => write!(f, "malformed LP metadata: {what}"),
        }
    }
}

impl std::error::Error for LpError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    pub num_sectors: u64,
    pub target_type: u32,
    pub target_data: u64,
    pub target_source: u32,
}

impl Extent {
    pub fn size_bytes(&self) -> u64 {
        self.num_sectors * 512
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalPartition {
    pub name: String,
    pub attributes: u32,
    pub group_index: u32,
    pub extents: Vec<Extent>,
}

impl LogicalPartition {
    pub fn size_bytes(&self) -> u64 {
        self.extents.iter().map(|e| e.size_bytes()).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionGroup {
    pub name: String,
    pub flags: u32,
    pub maximum_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuperLayout {
    pub logical_block_size: u32,
    pub metadata_slots: u32,
    pub partitions: Vec<LogicalPartition>,
    pub groups: Vec<PartitionGroup>,
    pub tables_size: u32,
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

fn name36(s: &[u8]) -> String {
    String::from_utf8_lossy(&s[..36])
        .trim_end_matches('\0')
        .to_string()
}

/// Asli super images ki tables kuch KiB hoti hain.
const MAX_TABLE_BYTES: u64 = 16 << 20;

struct TableDesc {
    offset: u32,
    num_entries: u32,
    entry_size: u32,
}

fn desc(hdr: &[u8], idx: usize) -> TableDesc {
    let base = 80 + idx * 12;
    TableDesc {
        offset: u32le(hdr, base),
        num_entries: u32le(hdr, base + 4),
        entry_size: u32le(hdr, base + 8),
    }
}

/// `super_offset` = `super` partition ka byte offset host file me.
pub fn parse<R: Read + Seek>(r: &mut R, super_offset: u64) -> Result<SuperLayout, LpError> {
    r.seek(SeekFrom::Start(super_offset + GEOMETRY_OFFSET))?;
    let mut geo = [0u8; 52];
    r.read_exact(&mut geo)?;
    let gm = u32le(&geo, 0);
    if gm != GEOMETRY_MAGIC {
        return Err(LpError::BadGeometryMagic(gm));
    }
    let metadata_max_size = u32le(&geo, 40);
    let metadata_slots = u32le(&geo, 44);
    let logical_block_size = u32le(&geo, 48);

    r.seek(SeekFrom::Start(super_offset + HEADER_OFFSET))?;
    let mut hdr = [0u8; 128];
    r.read_exact(&mut hdr)?;
    let hm = u32le(&hdr, 0);
    if hm != HEADER_MAGIC {
        return Err(LpError::BadHeaderMagic(hm));
    }
    let _major = u16le(&hdr, 4);
    let header_size = u32le(&hdr, 8);
    let tables_size = u32le(&hdr, 44);
    if header_size < 128 || tables_size as usize > metadata_max_size as usize {
        return Err(LpError::Malformed("header/tables size out of range"));
    }

    let tables_base = super_offset + HEADER_OFFSET + header_size as u64;
    // Count aur entry size file se aate hain: allocate / slice karne se pehle check.
    let read_table = |r: &mut R, d: &TableDesc, min_entry: u32| -> Result<Vec<u8>, LpError> {
        let len = d.num_entries as u64 * d.entry_size as u64;
        if (d.num_entries != 0 && d.entry_size < min_entry) || len > MAX_TABLE_BYTES {
            return Err(LpError::Malformed("table entry count or size out of range"));
        }
        let mut buf = vec![0u8; len as usize];
        r.seek(SeekFrom::Start(tables_base + d.offset as u64))?;
        r.read_exact(&mut buf)?;
        Ok(buf)
    };

    let part_desc = desc(&hdr, 0);
    let ext_desc = desc(&hdr, 1);
    let group_desc = desc(&hdr, 2);

    let part_blob = read_table(r, &part_desc, 52)?;
    let ext_blob = read_table(r, &ext_desc, 24)?;
    let group_blob = read_table(r, &group_desc, 48)?;

    let mut extents = Vec::with_capacity(ext_desc.num_entries as usize);
    for i in 0..ext_desc.num_entries as usize {
        let e = &ext_blob[i * ext_desc.entry_size as usize..(i + 1) * ext_desc.entry_size as usize];
        extents.push(Extent {
            num_sectors: u64le(e, 0),
            target_type: u32le(e, 8),
            target_data: u64le(e, 12),
            target_source: u32le(e, 20),
        });
    }

    let mut groups = Vec::with_capacity(group_desc.num_entries as usize);
    for i in 0..group_desc.num_entries as usize {
        let g = &group_blob[i * group_desc.entry_size as usize..(i + 1) * group_desc.entry_size as usize];
        groups.push(PartitionGroup {
            name: name36(g),
            flags: u32le(g, 36),
            maximum_size: u64le(g, 40),
        });
    }

    let mut partitions = Vec::with_capacity(part_desc.num_entries as usize);
    for i in 0..part_desc.num_entries as usize {
        let p = &part_blob[i * part_desc.entry_size as usize..(i + 1) * part_desc.entry_size as usize];
        let attributes = u32le(p, 36);
        let first = u32le(p, 40) as usize;
        let num = u32le(p, 44) as usize;
        let group_index = u32le(p, 48);
        if first + num > extents.len() {
            return Err(LpError::Malformed("partition extent range out of table"));
        }
        partitions.push(LogicalPartition {
            name: name36(p),
            attributes,
            group_index,
            extents: extents[first..first + num].to_vec(),
        });
    }

    Ok(SuperLayout {
        logical_block_size,
        metadata_slots,
        partitions,
        groups,
        tables_size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Wahi shape banao jo real image me thi: 5 partitions / 5 extents /
    /// 2 groups / 1 block device, tables_size 540.
    fn synthetic_super() -> Vec<u8> {
        let mut img = vec![0u8; 4096 * 16];

        // geometry at 4096
        let g = 4096;
        img[g..g + 4].copy_from_slice(&GEOMETRY_MAGIC.to_le_bytes());
        img[g + 4..g + 8].copy_from_slice(&52u32.to_le_bytes());
        img[g + 40..g + 44].copy_from_slice(&65536u32.to_le_bytes());
        img[g + 44..g + 48].copy_from_slice(&2u32.to_le_bytes());
        img[g + 48..g + 52].copy_from_slice(&4096u32.to_le_bytes());

        // header at 12288
        let h = 12288usize;
        img[h..h + 4].copy_from_slice(&HEADER_MAGIC.to_le_bytes());
        img[h + 4..h + 6].copy_from_slice(&10u16.to_le_bytes());
        img[h + 8..h + 12].copy_from_slice(&128u32.to_le_bytes());
        let tables_size = 5 * 52 + 5 * 24 + 2 * 48 + 64;
        img[h + 44..h + 48].copy_from_slice(&(tables_size as u32).to_le_bytes());
        for (i, (off, num, sz)) in [(0u32, 5u32, 52u32), (260, 5, 24), (380, 2, 48), (476, 1, 64)]
            .iter()
            .enumerate()
        {
            let b = h + 80 + i * 12;
            img[b..b + 4].copy_from_slice(&off.to_le_bytes());
            img[b + 4..b + 8].copy_from_slice(&num.to_le_bytes());
            img[b + 8..b + 12].copy_from_slice(&sz.to_le_bytes());
        }

        let base = h + 128;
        // extents
        for i in 0..5 {
            let o = base + 260 + i * 24;
            img[o..o + 8].copy_from_slice(&(1000u64 * (i as u64 + 1)).to_le_bytes());
            img[o + 8..o + 12].copy_from_slice(&0u32.to_le_bytes());
            img[o + 12..o + 20].copy_from_slice(&(2048u64 * (i as u64 + 1)).to_le_bytes());
            img[o + 20..o + 24].copy_from_slice(&0u32.to_le_bytes());
        }
        // partitions
        for (i, name) in ["system", "system_dlkm", "system_ext", "product", "vendor"]
            .iter()
            .enumerate()
        {
            let o = base + i * 52;
            img[o..o + name.len()].copy_from_slice(name.as_bytes());
            img[o + 40..o + 44].copy_from_slice(&(i as u32).to_le_bytes()); // first extent
            img[o + 44..o + 48].copy_from_slice(&1u32.to_le_bytes()); // one extent
        }
        // groups
        let gname = b"emulator_dynamic_partitions";
        img[base + 380..base + 380 + gname.len()].copy_from_slice(gname);
        img
    }

    #[test]
    fn parses_partitions_and_extents() {
        let img = synthetic_super();
        let layout = parse(&mut Cursor::new(img), 0).unwrap();
        assert_eq!(layout.logical_block_size, 4096);
        assert_eq!(layout.metadata_slots, 2);
        assert_eq!(layout.partitions.len(), 5);
        assert_eq!(layout.partitions[0].name, "system");
        assert_eq!(layout.partitions[0].size_bytes(), 1000 * 512);
        assert_eq!(layout.partitions[4].extents[0].target_data, 2048 * 5);
        assert_eq!(layout.groups[0].name, "emulator_dynamic_partitions");
        assert_eq!(layout.tables_size as usize, 5 * 52 + 5 * 24 + 2 * 48 + 64);
    }

    #[test]
    fn rejects_wrong_magic() {
        let img = vec![0u8; 4096 * 16];
        assert!(matches!(
            parse(&mut Cursor::new(img), 0),
            Err(LpError::BadGeometryMagic(_))
        ));
    }
}
