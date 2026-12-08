//! Copy-on-write `DiskLayer` (`sarvadrishti-virtio::Blk<D>` ke liye).
//!
//! Read-only base image (`system.img`, `userdata-qemu.img`) ko kabhi modify kiye bina
//! sab writes 4 KiB overlay blocks me rakhta hai — har APK run ke baad `reset()` se
//! zero-cost clean rollback milta hai.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};

pub const BLOCK_SIZE: usize = 4096;

/// Read-only base + in-memory 4 KiB copy-on-write overlay (`Read + Write + Seek`).
pub struct DiskLayer<B> {
    base: B,
    size: u64,
    cursor: u64,
    overlay: BTreeMap<u64, [u8; BLOCK_SIZE]>,
}

impl<B: Read + Seek> DiskLayer<B> {
    pub fn new(mut base: B) -> io::Result<Self> {
        let size = base.seek(SeekFrom::End(0))?;
        base.seek(SeekFrom::Start(0))?;
        Ok(Self {
            base,
            size,
            cursor: 0,
            overlay: BTreeMap::new(),
        })
    }

    pub fn len(&self) -> u64 {
        self.size
    }

    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    pub fn dirty_blocks(&self) -> usize {
        self.overlay.len()
    }

    /// Overlay saaf karke base state par wapas le aata hai (forensic reset).
    pub fn reset(&mut self) {
        self.overlay.clear();
        self.cursor = 0;
    }

    fn read_base_block(&mut self, block_idx: u64) -> io::Result<[u8; BLOCK_SIZE]> {
        let mut buf = [0u8; BLOCK_SIZE];
        let off = block_idx * (BLOCK_SIZE as u64);
        if off >= self.size {
            return Ok(buf);
        }
        self.base.seek(SeekFrom::Start(off))?;
        let avail = ((self.size - off) as usize).min(BLOCK_SIZE);
        self.base.read_exact(&mut buf[..avail])?;
        Ok(buf)
    }
}

impl<B: Read + Seek> Read for DiskLayer<B> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cursor >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let max_read = ((self.size - self.cursor) as usize).min(buf.len());
        let mut done = 0usize;
        while done < max_read {
            let pos = self.cursor + (done as u64);
            let blk_idx = pos / (BLOCK_SIZE as u64);
            let blk_off = (pos % (BLOCK_SIZE as u64)) as usize;
            let take = (BLOCK_SIZE - blk_off).min(max_read - done);

            if let Some(blk) = self.overlay.get(&blk_idx) {
                buf[done..done + take].copy_from_slice(&blk[blk_off..blk_off + take]);
            } else {
                let off = pos;
                self.base.seek(SeekFrom::Start(off))?;
                self.base.read_exact(&mut buf[done..done + take])?;
            }
            done += take;
        }
        self.cursor += done as u64;
        Ok(done)
    }
}

impl<B: Read + Seek> Write for DiskLayer<B> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.cursor >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let max_write = ((self.size - self.cursor) as usize).min(buf.len());
        let mut done = 0usize;
        while done < max_write {
            let pos = self.cursor + (done as u64);
            let blk_idx = pos / (BLOCK_SIZE as u64);
            let blk_off = (pos % (BLOCK_SIZE as u64)) as usize;
            let take = (BLOCK_SIZE - blk_off).min(max_write - done);

            if !self.overlay.contains_key(&blk_idx) {
                let base_blk = self.read_base_block(blk_idx)?;
                self.overlay.insert(blk_idx, base_blk);
            }
            let blk = self.overlay.get_mut(&blk_idx).unwrap();
            blk[blk_off..blk_off + take].copy_from_slice(&buf[done..done + take]);
            done += take;
        }
        self.cursor += done as u64;
        Ok(done)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<B: Read + Seek> Seek for DiskLayer<B> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next: i64 = match pos {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::End(d) => (self.size as i64) + d,
            SeekFrom::Current(d) => (self.cursor as i64) + d,
        };
        if next < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "negative seek before start of disk",
            ));
        }
        self.cursor = next as u64;
        Ok(self.cursor)
    }
}

/// Guest disk backing: copy-on-write in memory (analysis; kuch persist nahi hota) ya
/// write-through file (daily use; `/data` reboot ke baad bhi rehta hai).
pub enum Disk {
    /// Base file read-only; writes memory overlay me, VM band hote hi gayab.
    Cow(DiskLayer<std::fs::File>),
    /// Writes seedha file me (OS cache -> process crash safe). `flush()` = `sync_data`
    /// (guest ka `fsync` / virtio `FLUSH`), host power-loss ke against durable.
    Persistent { file: std::fs::File, size: u64, cursor: u64 },
}

impl Disk {
    pub fn cow(path: &std::path::Path) -> io::Result<Self> {
        Ok(Self::Cow(DiskLayer::new(std::fs::File::open(path)?)?))
    }

    pub fn persistent(path: &std::path::Path) -> io::Result<Self> {
        let mut file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        let size = file.seek(SeekFrom::End(0))?;
        Ok(Self::Persistent { file, size, cursor: 0 })
    }

    pub fn len(&self) -> u64 {
        match self {
            Self::Cow(l) => l.len(),
            Self::Persistent { size, .. } => *size,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_persistent(&self) -> bool {
        matches!(self, Self::Persistent { .. })
    }

    /// Bytes jo is session me likhe gaye par discard honge (sirf COW).
    pub fn discarded_bytes(&self) -> u64 {
        match self {
            Self::Cow(l) => (l.dirty_blocks() * BLOCK_SIZE) as u64,
            Self::Persistent { .. } => 0,
        }
    }
}

impl Read for Disk {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Cow(l) => l.read(buf),
            Self::Persistent { file, size, cursor } => {
                if *cursor >= *size || buf.is_empty() {
                    return Ok(0);
                }
                let n = ((*size - *cursor) as usize).min(buf.len());
                file.seek(SeekFrom::Start(*cursor))?;
                let got = file.read(&mut buf[..n])?;
                *cursor += got as u64;
                Ok(got)
            }
        }
    }
}

impl Write for Disk {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Cow(l) => l.write(buf),
            Self::Persistent { file, size, cursor } => {
                // Disk ka size fix hai: end ke bahar likhna file grow nahi karna chahiye.
                if *cursor >= *size || buf.is_empty() {
                    return Ok(0);
                }
                let n = ((*size - *cursor) as usize).min(buf.len());
                file.seek(SeekFrom::Start(*cursor))?;
                let put = file.write(&buf[..n])?;
                *cursor += put as u64;
                Ok(put)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Cow(_) => Ok(()),
            Self::Persistent { file, .. } => file.sync_data(),
        }
    }
}

impl Seek for Disk {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Cow(l) => l.seek(pos),
            Self::Persistent { size, cursor, .. } => {
                let next: i64 = match pos {
                    SeekFrom::Start(n) => n as i64,
                    SeekFrom::End(d) => (*size as i64) + d,
                    SeekFrom::Current(d) => (*cursor as i64) + d,
                };
                if next < 0 {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
                }
                *cursor = next as u64;
                Ok(*cursor)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn temp_file(tag: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("sarvadrishti-disk-{tag}-{}", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn persistent_disk_writes_survive_reopen_and_never_grow() {
        let p = temp_file("rw", &[0u8; 8192]);
        {
            let mut d = Disk::persistent(&p).unwrap();
            d.seek(SeekFrom::Start(4100)).unwrap();
            d.write_all(b"KEEP").unwrap();
            d.flush().unwrap();
            // Writing past the end is clipped, file size stays fixed.
            d.seek(SeekFrom::Start(8190)).unwrap();
            assert_eq!(d.write(b"XYZW").unwrap(), 2);
            assert_eq!(d.write(b"Q").unwrap(), 0);
        }
        let mut d = Disk::persistent(&p).unwrap();
        let mut out = [0u8; 4];
        d.seek(SeekFrom::Start(4100)).unwrap();
        d.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"KEEP");
        assert_eq!(std::fs::metadata(&p).unwrap().len(), 8192);
        drop(d);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn cow_disk_leaves_file_untouched() {
        let p = temp_file("cow", &[0xAAu8; 8192]);
        {
            let mut d = Disk::cow(&p).unwrap();
            d.seek(SeekFrom::Start(0)).unwrap();
            d.write_all(b"GONE").unwrap();
            d.flush().unwrap();
            assert_eq!(d.discarded_bytes(), BLOCK_SIZE as u64);
        }
        assert_eq!(&std::fs::read(&p).unwrap()[..4], &[0xAA; 4]);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn cow_writes_do_not_mutate_base_and_reset_restores() {
        let base_data = vec![0xAAu8; 8192];
        let mut layer = DiskLayer::new(Cursor::new(base_data.clone())).unwrap();

        layer.seek(SeekFrom::Start(4100)).unwrap();
        layer.write_all(b"MALWARE").unwrap();
        assert_eq!(layer.dirty_blocks(), 1);

        let mut out = [0u8; 7];
        layer.seek(SeekFrom::Start(4100)).unwrap();
        layer.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"MALWARE");

        // Unmodified block abhi bhi base se aata hai
        let mut first = [0u8; 4];
        layer.seek(SeekFrom::Start(0)).unwrap();
        layer.read_exact(&mut first).unwrap();
        assert_eq!(first, [0xAA; 4]);

        // Reset se base wapas
        layer.reset();
        assert_eq!(layer.dirty_blocks(), 0);
        layer.seek(SeekFrom::Start(4100)).unwrap();
        layer.read_exact(&mut out).unwrap();
        assert_eq!(out, [0xAA; 7]);
    }
}
