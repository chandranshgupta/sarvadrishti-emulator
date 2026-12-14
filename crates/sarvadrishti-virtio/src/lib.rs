//! sarvadrishti-virtio — virtio-mmio transport + virtio-blk, guest memory ke upar.
//!
//! Emulator ka pehla real device: block storage. Android ka `/data`,
//! `/system` sab yahin se aata hai, isliye virtio-blk pehla target hai.
//!
//! Ye module **pure state machine** hai: guest memory ek `&mut [u8]` slice hai,
//! koi MMIO trap plumbing andar nahi hai. Isse device ko bina hypervisor ke
//! test kiya ja sakta hai (niche tests wahi karte hain).
//!
//! Protocol: virtio 1.x split virtqueue, virtio-mmio version 2 ke saath.

use std::fmt;
use std::io::{Read, Seek, SeekFrom, Write};

pub mod at_modem;
pub mod disk_layer;
pub mod nat;
pub mod net_host;
pub mod pcap_writer;
pub mod pci;
pub mod virtio_console;
pub mod virtio_gpu;
pub mod virtio_input;
pub mod virtio_net;
pub mod virtio_vsock;

/// virtio-mmio `MagicValue` register.
pub const MAGIC_VALUE: u32 = 0x7472_6976;
/// virtio-mmio `Version` register (modern, non-legacy).
pub const VERSION: u32 = 2;
/// DeviceID 2 = block device.
pub const DEVICE_ID_BLK: u32 = 2;
pub const SECTOR_SIZE: u32 = 512;

/// virtio-mmio register offsets (v2).
pub mod mmio {
    pub const MAGIC: u64 = 0x000;
    pub const VERSION: u64 = 0x004;
    pub const DEVICE_ID: u64 = 0x008;
    pub const VENDOR_ID: u64 = 0x00c;
    pub const DEVICE_FEATURES: u64 = 0x010;
    pub const DEVICE_FEATURES_SEL: u64 = 0x014;
    pub const DRIVER_FEATURES: u64 = 0x020;
    pub const DRIVER_FEATURES_SEL: u64 = 0x024;
    pub const QUEUE_SEL: u64 = 0x030;
    pub const QUEUE_NUM_MAX: u64 = 0x034;
    pub const QUEUE_NUM: u64 = 0x038;
    pub const QUEUE_READY: u64 = 0x044;
    pub const QUEUE_NOTIFY: u64 = 0x050;
    pub const INTERRUPT_STATUS: u64 = 0x060;
    pub const INTERRUPT_ACK: u64 = 0x064;
    pub const STATUS: u64 = 0x070;
    pub const QUEUE_DESC_LOW: u64 = 0x080;
    pub const QUEUE_DESC_HIGH: u64 = 0x084;
    pub const DRIVER_DESC_LOW: u64 = 0x090;
    pub const DRIVER_DESC_HIGH: u64 = 0x094;
    pub const DEVICE_DESC_LOW: u64 = 0x0a0;
    pub const DEVICE_DESC_HIGH: u64 = 0x0a4;
    pub const CONFIG_GENERATION: u64 = 0x0fc;
    /// virtio-mmio window size.
    pub const WINDOW: u64 = 0x200;
}

/// Descriptor flags.
pub const DESC_F_NEXT: u16 = 0x1;
pub const DESC_F_WRITE: u16 = 0x2;

/// virtio-blk request types.
pub const BLK_T_IN: u32 = 0;
pub const BLK_T_OUT: u32 = 1;
pub const BLK_T_FLUSH: u32 = 4;

pub const S_OK: u8 = 0;
pub const S_IOERR: u8 = 1;
pub const S_UNSUPP: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Descriptor {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

impl Descriptor {
    pub const SIZE: usize = 16;

    pub fn parse(b: &[u8]) -> Descriptor {
        Descriptor {
            addr: u64::from_le_bytes(b[0..8].try_into().unwrap()),
            len: u32::from_le_bytes(b[8..12].try_into().unwrap()),
            flags: u16::from_le_bytes(b[12..14].try_into().unwrap()),
            next: u16::from_le_bytes(b[14..16].try_into().unwrap()),
        }
    }

    pub fn has_next(&self) -> bool {
        self.flags & DESC_F_NEXT != 0
    }

    pub fn is_device_writable(&self) -> bool {
        self.flags & DESC_F_WRITE != 0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Queue {
    pub num: u16,
    pub desc_addr: u64,
    pub avail_addr: u64,
    pub used_addr: u64,
    /// Guest ne ab tak avail ring me kitne entries publish kiye.
    pub last_avail: u16,
    /// Device ne ab tak used ring me kitne entries likhe.
    pub used_idx: u16,
}

#[derive(Debug)]
pub enum VirtioError {
    /// Guest ne queue configure hi nahi ki (`num == 0` ya addresses 0).
    QueueNotReady,
    /// Descriptor address guest memory ke bahar.
    DescriptorOutOfRange { addr: u64, len: u64, mem: u64 },
    /// Descriptor chain me loop ya bahut lambi chain.
    BadChain,
    /// Request header 16 B se chhota hai.
    ShortHeader(u32),
    Io(std::io::Error),
}

impl From<std::io::Error> for VirtioError {
    fn from(e: std::io::Error) -> Self {
        VirtioError::Io(e)
    }
}

impl fmt::Display for VirtioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VirtioError::QueueNotReady => write!(f, "virtqueue is not configured by the guest"),
            VirtioError::DescriptorOutOfRange { addr, len, mem } => write!(
                f,
                "descriptor [{addr:#x}, +{len:#x}) is outside guest memory ({mem:#x})"
            ),
            VirtioError::BadChain => write!(f, "malformed descriptor chain (loop or too long)"),
            VirtioError::ShortHeader(n) => write!(f, "blk request header is {n} B, need 16"),
            VirtioError::Io(e) => write!(f, "disk i/o: {e}"),
        }
    }
}

impl std::error::Error for VirtioError {}

/// Guest-programmed `addr..addr+len` RAM ke andar ho to start offset. Saari arithmetic
/// checked: hostile ring/descriptor addresses kabhi wrap ya panic nahi karte.
fn fits(addr: u64, len: usize, mem_len: usize) -> Option<usize> {
    let start = usize::try_from(addr).ok()?;
    (start.checked_add(len)? <= mem_len).then_some(start)
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn guest(mem: &mut [u8], addr: u64, len: usize) -> Result<&mut [u8], VirtioError> {
    guest_slice_mut(mem, addr, len)
}

pub fn guest_slice(mem: &[u8], addr: u64, len: usize) -> Result<&[u8], VirtioError> {
    let start = addr as usize;
    let end = start.checked_add(len).ok_or(VirtioError::DescriptorOutOfRange {
        addr,
        len: len as u64,
        mem: mem.len() as u64,
    })?;
    if end > mem.len() {
        return Err(VirtioError::DescriptorOutOfRange {
            addr,
            len: len as u64,
            mem: mem.len() as u64,
        });
    }
    Ok(&mem[start..end])
}

pub fn guest_slice_mut(mem: &mut [u8], addr: u64, len: usize) -> Result<&mut [u8], VirtioError> {
    let start = addr as usize;
    let end = start.checked_add(len).ok_or(VirtioError::DescriptorOutOfRange {
        addr,
        len: len as u64,
        mem: mem.len() as u64,
    })?;
    if end > mem.len() {
        return Err(VirtioError::DescriptorOutOfRange {
            addr,
            len: len as u64,
            mem: mem.len() as u64,
        });
    }
    Ok(&mut mem[start..end])
}

impl Queue {
    pub fn is_ready(&self, mem_len: usize) -> bool {
        self.num > 0
            && self.desc_addr != 0
            && self.avail_addr != 0
            && fits(self.avail_addr, 4, mem_len).is_some()
    }

    /// Agla pending `head` descriptor index return karta hai (agar avail ring me hai).
    pub fn next_avail(&self, mem: &[u8]) -> Result<Option<u16>, VirtioError> {
        if !self.is_ready(mem.len()) {
            return Err(VirtioError::QueueNotReady);
        }
        let avail = fits(self.avail_addr, 4, mem.len()).ok_or(VirtioError::QueueNotReady)?;
        let avail_idx = u16_at(mem, avail + 2);
        if self.last_avail == avail_idx {
            return Ok(None);
        }
        let slot = (self.last_avail as usize) % (self.num as usize);
        let ring = avail + 4 + slot * 2;
        if ring + 2 > mem.len() {
            return Ok(None);
        }
        Ok(Some(u16_at(mem, ring)))
    }

    pub fn advance_avail(&mut self) {
        self.last_avail = self.last_avail.wrapping_add(1);
    }

    pub fn read_chain(&self, mem: &[u8], head: u16) -> Result<Vec<Descriptor>, VirtioError> {
        let mut chain = Vec::new();
        let mut idx = head;
        for _ in 0..self.num {
            if idx >= self.num {
                return Err(VirtioError::BadChain);
            }
            let start = self
                .desc_addr
                .checked_add(idx as u64 * Descriptor::SIZE as u64)
                .and_then(|off| fits(off, Descriptor::SIZE, mem.len()))
                .ok_or(VirtioError::BadChain)?;
            let d = Descriptor::parse(&mem[start..start + Descriptor::SIZE]);
            let has_next = d.has_next();
            let next = d.next;
            chain.push(d);
            if !has_next {
                return Ok(chain);
            }
            idx = next;
        }
        Err(VirtioError::BadChain)
    }

    pub fn push_used(&mut self, mem: &mut [u8], id: u16, len: u32) -> Result<(), VirtioError> {
        if self.num == 0 {
            return Err(VirtioError::QueueNotReady);
        }
        let used = fits(self.used_addr, 4, mem.len()).ok_or(VirtioError::QueueNotReady)?;
        let slot = (self.used_idx as usize) % self.num as usize;
        let off = used + 4 + slot * 8;
        if off + 8 > mem.len() {
            return Err(VirtioError::QueueNotReady);
        }
        mem[off..off + 4].copy_from_slice(&(id as u32).to_le_bytes());
        mem[off + 4..off + 8].copy_from_slice(&len.to_le_bytes());
        self.used_idx = self.used_idx.wrapping_add(1);
        mem[used + 2..used + 4].copy_from_slice(&self.used_idx.to_le_bytes());
        Ok(())
    }
}

/// Generic `virtio-mmio` v2 register bank (blk, net, gpu sabke liye common).
#[derive(Debug, Clone)]
pub struct MmioTransport {
    pub device_id: u32,
    pub status: u32,
    pub device_features_sel: u32,
    pub driver_features_sel: u32,
    pub driver_features: u64,
    pub queue_sel: usize,
    pub interrupt_status: u32,
    pub queues: Vec<Queue>,
}

impl MmioTransport {
    pub fn new(device_id: u32, num_queues: usize) -> Self {
        Self {
            device_id,
            status: 0,
            device_features_sel: 0,
            driver_features_sel: 0,
            driver_features: 0,
            queue_sel: 0,
            interrupt_status: 0,
            queues: vec![Queue::default(); num_queues],
        }
    }

    pub fn read(&self, offset: u64) -> u32 {
        match offset {
            mmio::MAGIC => MAGIC_VALUE,
            mmio::VERSION => VERSION,
            mmio::DEVICE_ID => self.device_id,
            mmio::VENDOR_ID => 0x554D_5152, // 'RQMU'
            mmio::DEVICE_FEATURES => {
                // Bit 32 = VIRTIO_F_VERSION_1 (sel == 1)
                if self.device_features_sel == 1 {
                    1
                } else {
                    0
                }
            }
            mmio::QUEUE_NUM_MAX => 256,
            mmio::QUEUE_READY => {
                if self.queues.get(self.queue_sel).is_some_and(|q| q.num > 0) {
                    1
                } else {
                    0
                }
            }
            mmio::INTERRUPT_STATUS => self.interrupt_status,
            mmio::STATUS => self.status,
            mmio::CONFIG_GENERATION => 0,
            _ => 0,
        }
    }

    /// Register write; agar `QUEUE_NOTIFY` hua to `Some(queue_index)` return karta hai.
    pub fn write(&mut self, offset: u64, val: u32) -> Option<usize> {
        match offset {
            mmio::DEVICE_FEATURES_SEL => self.device_features_sel = val,
            mmio::DRIVER_FEATURES => {
                if self.driver_features_sel == 0 {
                    self.driver_features = (self.driver_features & 0xFFFF_FFFF_0000_0000) | (val as u64);
                } else if self.driver_features_sel == 1 {
                    self.driver_features =
                        (self.driver_features & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            mmio::DRIVER_FEATURES_SEL => self.driver_features_sel = val,
            mmio::QUEUE_SEL => self.queue_sel = val as usize,
            mmio::QUEUE_NUM => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.num = val as u16;
                }
            }
            mmio::QUEUE_NOTIFY => return Some(val as usize),
            mmio::INTERRUPT_ACK => self.interrupt_status &= !val,
            mmio::STATUS => {
                self.status = val;
                if val == 0 {
                    for q in &mut self.queues {
                        *q = Queue::default();
                    }
                    self.interrupt_status = 0;
                }
            }
            mmio::QUEUE_DESC_LOW => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.desc_addr = (q.desc_addr & 0xFFFF_FFFF_0000_0000) | (val as u64);
                }
            }
            mmio::QUEUE_DESC_HIGH => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.desc_addr = (q.desc_addr & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            mmio::DRIVER_DESC_LOW => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.avail_addr = (q.avail_addr & 0xFFFF_FFFF_0000_0000) | (val as u64);
                }
            }
            mmio::DRIVER_DESC_HIGH => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.avail_addr = (q.avail_addr & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            mmio::DEVICE_DESC_LOW => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.used_addr = (q.used_addr & 0xFFFF_FFFF_0000_0000) | (val as u64);
                }
            }
            mmio::DEVICE_DESC_HIGH => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.used_addr = (q.used_addr & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            _ => {}
        }
        None
    }
}

/// virtio-blk device: ek split virtqueue + ek disk.
pub struct Blk<D> {
    pub disk: D,
    pub capacity_sectors: u64,
    pub queue: Queue,
    /// Guest ne `QUEUE_NOTIFY` kitni baar likha (diagnostics).
    pub kicks: u64,
    /// Recording layer ke counters: guest ne kitne bytes padhe/likhe, kitne flush.
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub flushes: u64,
}

impl<D: Read + Write + Seek> Blk<D> {
    pub fn new(disk: D, capacity_sectors: u64) -> Self {
        Blk {
            disk,
            capacity_sectors,
            queue: Queue::default(),
            kicks: 0,
            bytes_read: 0,
            bytes_written: 0,
            flushes: 0,
        }
    }

    /// `QUEUE_NOTIFY` par call karo: jitne naye chains pending hain, sab process.
    /// Return: process kiye gaye requests.
    pub fn notify(&mut self, mem: &mut [u8]) -> Result<usize, VirtioError> {
        self.kicks += 1;
        if self.queue.num == 0 || self.queue.desc_addr == 0 || self.queue.avail_addr == 0 {
            return Err(VirtioError::QueueNotReady);
        }
        // Guest address hai: checked math, wrap hua to error (panic=abort se VMM mar jata).
        let avail = fits(self.queue.avail_addr, 4, mem.len()).ok_or(VirtioError::QueueNotReady)?;
        let avail_idx = u16_at(mem, avail + 2);
        let mut done = 0;
        while self.queue.last_avail != avail_idx {
            let slot = (self.queue.last_avail as usize) % self.queue.num as usize;
            let ring = avail + 4 + slot * 2;
            if ring + 2 > mem.len() {
                break;
            }
            let head = u16_at(mem, ring);
            let written = self.process_chain(mem, head)?;
            self.push_used(mem, head, written)?;
            self.queue.last_avail = self.queue.last_avail.wrapping_add(1);
            done += 1;
        }
        Ok(done)
    }

    fn desc(&self, mem: &[u8], index: u16) -> Result<Descriptor, VirtioError> {
        if index >= self.queue.num {
            return Err(VirtioError::BadChain);
        }
        let start = self
            .queue
            .desc_addr
            .checked_add(index as u64 * Descriptor::SIZE as u64)
            .and_then(|off| fits(off, Descriptor::SIZE, mem.len()))
            .ok_or(VirtioError::BadChain)?;
        Ok(Descriptor::parse(&mem[start..start + Descriptor::SIZE]))
    }

    /// Ek chain: header (device read) -> data (read ya write) -> status (write).
    fn process_chain(&mut self, mem: &mut [u8], head: u16) -> Result<u32, VirtioError> {
        let hdr_desc = self.desc(mem, head)?;
        if hdr_desc.len < 16 {
            // Status byte bhi nahi mila; guest ka bug — chain drop karo.
            return Err(VirtioError::ShortHeader(hdr_desc.len));
        }
        let hdr = guest(mem, hdr_desc.addr, 16)?;
        let req_type = u32_at(hdr, 0);
        let sector = u64_at(hdr, 8);

        // Data descriptor chain (multiple buffers allowed).
        let mut data_len: u32 = 0;
        let mut next = if hdr_desc.has_next() {
            hdr_desc.next
        } else {
            return Ok(0);
        };
        let mut chain = Vec::new();
        for _ in 0..self.queue.num {
            let d = self.desc(mem, next)?;
            chain.push(d);
            if !d.has_next() {
                break;
            }
            next = d.next;
        }
        let Some(status_desc) = chain.pop() else {
            return Ok(0);
        };

        let mut status = S_OK;
        match req_type {
            BLK_T_IN => {
                for d in &chain {
                    if !d.is_device_writable() {
                        status = S_IOERR;
                        break;
                    }
                    let buf = guest(mem, d.addr, d.len as usize)?;
                    let off = sector
                        .checked_mul(SECTOR_SIZE as u64)
                        .and_then(|o| o.checked_add(data_len as u64))
                        .ok_or(VirtioError::BadChain)?;
                    if off / SECTOR_SIZE as u64 >= self.capacity_sectors {
                        status = S_IOERR;
                        break;
                    }
                    self.disk.seek(SeekFrom::Start(off))?;
                    self.disk.read_exact(buf)?;
                    data_len = data_len.checked_add(d.len).ok_or(VirtioError::BadChain)?;
                    self.bytes_read += d.len as u64;
                }
            }
            BLK_T_OUT => {
                for d in &chain {
                    if d.is_device_writable() {
                        status = S_IOERR;
                        break;
                    }
                    let buf = guest(mem, d.addr, d.len as usize)?;
                    let off = sector
                        .checked_mul(SECTOR_SIZE as u64)
                        .and_then(|o| o.checked_add(data_len as u64))
                        .ok_or(VirtioError::BadChain)?;
                    if off / SECTOR_SIZE as u64 >= self.capacity_sectors {
                        status = S_IOERR;
                        break;
                    }
                    self.disk.seek(SeekFrom::Start(off))?;
                    self.disk.write_all(buf)?;
                    data_len = data_len.checked_add(d.len).ok_or(VirtioError::BadChain)?;
                    self.bytes_written += d.len as u64;
                }
                // Durability guest ke FLUSH (VIRTIO_BLK_F_FLUSH) par; har write par sync nahi.
            }
            BLK_T_FLUSH => {
                self.disk.flush()?;
                self.flushes += 1;
            }
            _ => status = S_UNSUPP,
        }

        if status_desc.len >= 1 {
            let st = guest(mem, status_desc.addr, 1)?;
            st[0] = status;
        }
        Ok(data_len)
    }

    fn push_used(&mut self, mem: &mut [u8], id: u16, len: u32) -> Result<(), VirtioError> {
        if self.queue.num == 0 {
            return Err(VirtioError::QueueNotReady);
        }
        let used = fits(self.queue.used_addr, 4, mem.len()).ok_or(VirtioError::QueueNotReady)?;
        let slot = (self.queue.used_idx as usize) % self.queue.num as usize;
        let off = used + 4 + slot * 8;
        if off + 8 > mem.len() {
            return Err(VirtioError::QueueNotReady);
        }
        mem[off..off + 4].copy_from_slice(&(id as u32).to_le_bytes());
        mem[off + 4..off + 8].copy_from_slice(&len.to_le_bytes());
        self.queue.used_idx = self.queue.used_idx.wrapping_add(1);
        mem[used + 2..used + 4].copy_from_slice(&self.queue.used_idx.to_le_bytes());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blk ka apna notify/desc path bhi hostile address par error de, panic nahi.
    #[test]
    fn blk_rejects_wrapping_queue_addresses() {
        for (desc_addr, avail_addr) in [(DESC, u64::MAX - 1), (u64::MAX - 8, AVAIL)] {
            let mut mem = vec![0u8; 0x8000];
            setup_chain(&mut mem, BLK_T_IN, 0, 512);
            let mut b = device(vec![0u8; 4 * 512]);
            b.queue.desc_addr = desc_addr;
            b.queue.avail_addr = avail_addr;
            assert!(b.notify(&mut mem).is_err());
        }
    }

    /// Hostile ring addresses near u64::MAX: errors, never wrap or panic.
    #[test]
    fn hostile_queue_addresses_error_instead_of_panicking() {
        let mut mem = vec![0u8; 0x1000];
        for base in [u64::MAX - 1, u64::MAX - 15, (usize::MAX as u64) - 3, 0x0FFE] {
            let mut q = Queue { num: 8, desc_addr: base, avail_addr: base, used_addr: base, ..Default::default() };
            assert!(!q.is_ready(mem.len()) || base == 0x0FFE);
            assert!(q.next_avail(&mem).is_err() || base == 0x0FFE);
            assert!(q.read_chain(&mem, 0).is_err());
            assert!(q.push_used(&mut mem, 0, 0).is_err());
        }
        // Descriptor index arithmetic overflow.
        let q = Queue { num: 8, desc_addr: u64::MAX - 8, avail_addr: 0x100, used_addr: 0x200, ..Default::default() };
        assert!(q.read_chain(&mem, 7).is_err());
    }
    use std::io::Cursor;

    const DESC: u64 = 0x1000;
    const AVAIL: u64 = 0x2000;
    const USED: u64 = 0x3000;
    const HDR: u64 = 0x4000;
    const DATA: u64 = 0x5000;
    const STATUS: u64 = 0x6000;

    fn put_desc(mem: &mut [u8], i: usize, addr: u64, len: u32, flags: u16, next: u16) {
        let o = DESC as usize + i * 16;
        mem[o..o + 8].copy_from_slice(&addr.to_le_bytes());
        mem[o + 8..o + 12].copy_from_slice(&len.to_le_bytes());
        mem[o + 12..o + 14].copy_from_slice(&flags.to_le_bytes());
        mem[o + 14..o + 16].copy_from_slice(&next.to_le_bytes());
    }

    fn setup_chain(mem: &mut [u8], req_type: u32, sector: u64, data_len: u32) {
        // header (device reads)
        let h = HDR as usize;
        mem[h..h + 4].copy_from_slice(&req_type.to_le_bytes());
        mem[h + 8..h + 16].copy_from_slice(&sector.to_le_bytes());
        // chain: 0 -> 1 -> 2
        put_desc(mem, 0, HDR, 16, DESC_F_NEXT, 1);
        let data_flags = if req_type == BLK_T_IN {
            DESC_F_NEXT | DESC_F_WRITE
        } else {
            DESC_F_NEXT
        };
        put_desc(mem, 1, DATA, data_len, data_flags, 2);
        put_desc(mem, 2, STATUS, 1, DESC_F_WRITE, 0);
        // avail ring: idx = 1, ring[0] = 0
        let a = AVAIL as usize;
        mem[a..a + 2].copy_from_slice(&0u16.to_le_bytes()); // flags
        mem[a + 2..a + 4].copy_from_slice(&1u16.to_le_bytes()); // idx
        mem[a + 4..a + 6].copy_from_slice(&0u16.to_le_bytes()); // ring[0] = head 0
    }

    fn device(disk: Vec<u8>) -> Blk<Cursor<Vec<u8>>> {
        let mut b = Blk::new(Cursor::new(disk), 4);
        b.queue = Queue {
            num: 8,
            desc_addr: DESC,
            avail_addr: AVAIL,
            used_addr: USED,
            last_avail: 0,
            used_idx: 0,
        };
        b
    }

    #[test]
    fn reads_a_sector_into_guest_memory() {
        let mut mem = vec![0u8; 0x8000];
        setup_chain(&mut mem, BLK_T_IN, 0, 512);
        let mut dev = device(vec![0xab; 2048]);
        assert_eq!(dev.notify(&mut mem).unwrap(), 1);
        assert_eq!(mem[DATA as usize], 0xab);
        assert_eq!(mem[DATA as usize + 511], 0xab);
        assert_eq!(mem[STATUS as usize], S_OK);
        // used ring me ek entry
        let used = USED as usize;
        assert_eq!(u16_at(&mem, used + 2), 1);
        assert_eq!(u32_at(&mem, used + 4), 0); // id
        assert_eq!(u32_at(&mem, used + 8), 512); // len
    }

    #[test]
    fn writes_a_sector_to_disk() {
        let mut mem = vec![0u8; 0x8000];
        setup_chain(&mut mem, BLK_T_OUT, 2, 512);
        for i in 0..512 {
            mem[DATA as usize + i] = 0x5a;
        }
        let mut dev = device(vec![0u8; 4096]);
        assert_eq!(dev.notify(&mut mem).unwrap(), 1);
        assert_eq!(mem[STATUS as usize], S_OK);
        let disk = dev.disk.into_inner();
        assert_eq!(&disk[1024..1536], &[0x5a; 512][..]);
        // sector 0/1 untouched
        assert!(disk[0..1024].iter().all(|&b| b == 0));
    }

    #[test]
    fn rejects_out_of_range_sector() {
        let mut mem = vec![0u8; 0x8000];
        setup_chain(&mut mem, BLK_T_IN, 99, 512);
        let mut dev = device(vec![0u8; 2048]);
        dev.notify(&mut mem).unwrap();
        assert_eq!(mem[STATUS as usize], S_IOERR);
    }

    #[test]
    fn unknown_request_type_is_unsupported() {
        let mut mem = vec![0u8; 0x8000];
        setup_chain(&mut mem, 0xdead, 0, 512);
        let mut dev = device(vec![0u8; 2048]);
        dev.notify(&mut mem).unwrap();
        assert_eq!(mem[STATUS as usize], S_UNSUPP);
    }

    #[test]
    fn unconfigured_queue_is_an_error() {
        let mut mem = vec![0u8; 0x8000];
        let mut dev = Blk::new(Cursor::new(vec![0u8; 512]), 1);
        assert!(matches!(
            dev.notify(&mut mem),
            Err(VirtioError::QueueNotReady)
        ));
    }

    #[test]
    fn descriptor_outside_memory_is_an_error() {
        let mut mem = vec![0u8; 0x8000];
        setup_chain(&mut mem, BLK_T_IN, 0, 512);
        put_desc(&mut mem, 1, 0x9000_0000, 512, DESC_F_NEXT | DESC_F_WRITE, 2);
        let mut dev = device(vec![0u8; 2048]);
        assert!(matches!(
            dev.notify(&mut mem),
            Err(VirtioError::DescriptorOutOfRange { .. })
        ));
    }

    #[test]
    fn mmio_identity_registers() {
        assert_eq!(MAGIC_VALUE, 0x7472_6976);
        assert_eq!(VERSION, 2);
        assert_eq!(DEVICE_ID_BLK, 2);
        assert_eq!(mmio::WINDOW, 0x200);
    }
}
