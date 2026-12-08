//! `newc` cpio parser (Android ramdisk archive format).
//!
//! Header 110 bytes ka hota hai: 6-byte magic (`070701`) + 13 fields of 8 hex
//! digits. Name aur data dono 4-byte aligned hote hain. `TRAILER!!!` par khatam.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub mode: u32,
    pub size: u64,
    /// `blob[data_start .. data_start + size]`
    pub data_start: usize,
}

impl Entry {
    /// File type bits se directory check (Unix mode `S_IFDIR`).
    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }

    pub fn is_symlink(&self) -> bool {
        self.mode & 0o170000 == 0o120000
    }

    pub fn is_executable(&self) -> bool {
        self.mode & 0o111 != 0
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CpioError {
    NoEntries,
}

impl fmt::Display for CpioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no cpio entries found")
    }
}

impl std::error::Error for CpioError {}

fn hex8(s: &[u8]) -> Option<u32> {
    if s.len() != 8 {
        return None;
    }
    let mut v = 0u32;
    for &b in s {
        let d = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        v = v.checked_mul(16)?.checked_add(d as u32)?;
    }
    Some(v)
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// Cpio archive ke saare entries lauta do. Non-cpio junk skip hota hai,
/// kyunki boot images me kabhi kabhi padding hoti hai.
pub fn parse(blob: &[u8]) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 110 <= blob.len() {
        let magic = &blob[i..i + 6];
        if magic != b"070701" && magic != b"070702" {
            match find_next_magic(blob, i) {
                Some(next) => {
                    i = next;
                    continue;
                }
                None => break,
            }
        }
        let mut fields = [0u32; 13];
        let mut ok = true;
        for (k, slot) in fields.iter_mut().enumerate() {
            match hex8(&blob[i + 6 + 8 * k..i + 14 + 8 * k]) {
                Some(v) => *slot = v,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            break;
        }
        let mode = fields[1];
        let size = fields[6] as u64;
        let namesize = fields[11] as usize;
        let name_start = i + 110;
        if namesize == 0 || name_start + namesize > blob.len() {
            break;
        }
        let raw_name = &blob[name_start..name_start + namesize];
        let name = String::from_utf8_lossy(raw_name)
            .trim_end_matches('\0')
            .to_string();
        let data_start = align4(name_start + namesize);
        if name == "TRAILER!!!" {
            break;
        }
        if (data_start as u64) + size > blob.len() as u64 {
            break;
        }
        out.push(Entry {
            name,
            mode,
            size,
            data_start,
        });
        i = align4(data_start + size as usize);
    }
    out
}

fn find_next_magic(blob: &[u8], from: usize) -> Option<usize> {
    let mut i = from + 1;
    while i + 6 <= blob.len() {
        if &blob[i..i + 6] == b"070701" || &blob[i..i + 6] == b"070702" {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(name: &str, mode: u32, size: u32) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(b"070701");
        for v in [
            0u32, mode, 0, 0, 1, 0, size, 0, 0, 0, 0, (name.len() as u32) + 1, 0,
        ] {
            h.extend_from_slice(format!("{:08x}", v).as_bytes());
        }
        h.extend_from_slice(name.as_bytes());
        h.push(0);
        while h.len() % 4 != 0 {
            h.push(0);
        }
        h
    }

    #[test]
    fn parses_one_file() {
        let mut blob = header("init", 0o100750, 3);
        blob.extend_from_slice(b"abc");
        blob.extend_from_slice(&[0, 0, 0]); // pad to 4
        blob.extend_from_slice(&header("TRAILER!!!", 0, 0));

        let entries = parse(&blob);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "init");
        assert!(entries[0].is_executable());
        assert!(!entries[0].is_dir());
        assert_eq!(&blob[entries[0].data_start..entries[0].data_start + 3], b"abc");
    }

    #[test]
    fn detects_directory() {
        let blob = header("lib", 0o040755, 0);
        let entries = parse(&blob);
        assert!(entries[0].is_dir());
    }
}
