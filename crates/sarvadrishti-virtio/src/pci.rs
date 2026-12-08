//! Minimal PCI Type 1 bus + VirtIO 1.0 Modern PCI transport (`sarvadrishti-virtio` ke liye).
//!
//! `kernel-ranchu` (Android 13 x86_64) `virtio_pci_modern_dev.ko` + `virtio_pci.ko`
//! use karta hai. Ye module `0xCF8`/`0xCFC` config space aur BAR0 MMIO capabilities
//! (`COMMON_CFG`, `NOTIFY_CFG`, `ISR_CFG`, `DEVICE_CFG`) provide karta hai.

use crate::Queue;

const VENDOR_VIRTIO: u16 = 0x1AF4;
const VENDOR_INTEL: u16 = 0x8086;

/// PCI device ka static/dynamic 256-byte config space.
#[derive(Debug, Clone)]
pub struct PciFunction {
    pub cfg: [u8; 256],
    pub bar0_base: u32,
    pub bar0_size: u32,
    /// Ek 64-bit prefetchable memory BAR (virtio shared memory / goldfish area); size 0 = absent.
    pub bar64_base: u64,
    pub bar64_size: u64,
    /// Config-space offset of the BAR's low dword (0x14 = BAR1, 0x18 = BAR2, ...).
    pub bar64_reg: usize,
}

/// `VIRTIO_PCI_CAP_SHARED_MEMORY_CFG` (virtio 1.2 §4.1.4.7).
pub const VIRTIO_PCI_CAP_SHARED_MEMORY_CFG: u8 = 8;
/// BAR flags: memory, 64-bit (type 0b10), prefetchable.
const BAR_MEM64_PREFETCH: u32 = 0x4 | 0x8;

impl PciFunction {
    pub fn host_bridge() -> Self {
        let mut cfg = [0u8; 256];
        write_u16(&mut cfg, 0x00, VENDOR_INTEL);
        write_u16(&mut cfg, 0x02, 0x1237); // i440FX host bridge
        write_u16(&mut cfg, 0x04, 0x0007);
        cfg[0x0A] = 0x00;
        cfg[0x0B] = 0x06; // Host bridge
        Self {
            cfg,
            bar0_base: 0,
            bar0_size: 0,
            bar64_base: 0,
            bar64_size: 0,
            bar64_reg: 0,
        }
    }

    /// Generic (non-virtio) endpoint: BAR0 = 32-bit MMIO `bar0_size` bytes, koi interrupt pin nahi.
    pub fn generic(
        vendor: u16,
        device: u16,
        revision: u8,
        class_code: u8,
        subclass: u8,
        bar0_base: u32,
        bar0_size: u32,
    ) -> Self {
        assert!(bar0_size.is_power_of_two() && bar0_size >= 0x1000);
        let mut cfg = [0u8; 256];
        write_u16(&mut cfg, 0x00, vendor);
        write_u16(&mut cfg, 0x02, device);
        write_u16(&mut cfg, 0x04, 0x0002); // Memory Space Enable
        cfg[0x08] = revision;
        cfg[0x0A] = subclass;
        cfg[0x0B] = class_code;
        write_u32(&mut cfg, 0x10, bar0_base);
        write_u16(&mut cfg, 0x2C, vendor);
        write_u16(&mut cfg, 0x2E, device);
        Self {
            cfg,
            bar0_base,
            bar0_size,
            bar64_base: 0,
            bar64_size: 0,
            bar64_reg: 0,
        }
    }

    /// BAR `index` (1..=4, aur `index+1` bhi khali hona chahiye) ko 64-bit prefetchable memory
    /// BAR banao. `size` power of two >= 4 KiB, `gpa` us size par aligned.
    pub fn with_bar64(mut self, index: usize, gpa: u64, size: u64) -> Self {
        assert!((1..=4).contains(&index), "64-bit BAR index must be 1..=4");
        assert!(size.is_power_of_two() && size >= 0x1000, "BAR size must be a power of two >= 4 KiB");
        assert_eq!(gpa & (size - 1), 0, "BAR base must be size-aligned");
        let reg = 0x10 + 4 * index;
        self.bar64_base = gpa;
        self.bar64_size = size;
        self.bar64_reg = reg;
        write_u32(&mut self.cfg, reg, (gpa as u32) | BAR_MEM64_PREFETCH);
        write_u32(&mut self.cfg, reg + 4, (gpa >> 32) as u32);
        self
    }

    pub fn virtio_modern(
        virtio_id: u16,
        class_code: u8,
        subclass: u8,
        bar0_base: u32,
        irq_line: u8,
    ) -> Self {
        let mut cfg = [0u8; 256];
        write_u16(&mut cfg, 0x00, VENDOR_VIRTIO);
        write_u16(&mut cfg, 0x02, 0x1040 + virtio_id);
        write_u16(&mut cfg, 0x04, 0x0002); // Memory Space Enable
        write_u16(&mut cfg, 0x06, 0x0010); // Status: Capabilities List
        cfg[0x08] = 0x01; // Revision 1 (VirtIO 1.0)
        cfg[0x0A] = subclass;
        cfg[0x0B] = class_code;
        write_u32(&mut cfg, 0x10, bar0_base); // BAR0: 32-bit non-prefetchable MMIO
        write_u16(&mut cfg, 0x2C, VENDOR_VIRTIO);
        write_u16(&mut cfg, 0x2E, virtio_id);
        cfg[0x34] = 0x40; // Capabilities pointer
        cfg[0x3C] = irq_line;
        cfg[0x3D] = 1; // INTA#

        // VirtIO PCI Capabilities: COMMON(1)@0x40, NOTIFY(2)@0x50, ISR(3)@0x64, DEVICE(4)@0x74
        write_virtio_cap(&mut cfg, 0x40, 0x50, 16, 1, 0, 0x000, 0x100);
        write_virtio_cap(&mut cfg, 0x50, 0x64, 20, 2, 0, 0x100, 0x100);
        write_u32(&mut cfg, 0x60, 4); // notify_off_multiplier = 4
        write_virtio_cap(&mut cfg, 0x64, 0x74, 16, 3, 0, 0x200, 0x100);
        write_virtio_cap(&mut cfg, 0x74, 0x00, 16, 4, 0, 0x300, 0x100);

        Self {
            cfg,
            bar0_base,
            bar0_size: 0x1000,
            bar64_base: 0,
            bar64_size: 0,
            bar64_reg: 0,
        }
    }

    /// 64-bit prefetchable BAR2 + `SHARED_MEMORY_CFG` capability (`virtio_pci_cap64`, 24 B @0x84)
    /// jo poore BAR2 ko shared-memory region `shm_id` ke roop me describe karta hai.
    /// `size` power of two aur >= 4 KiB hona chahiye; `gpa` us size par aligned.
    pub fn with_shared_memory(self, shm_id: u8, gpa: u64, size: u64) -> Self {
        let mut s = self.with_bar64(2, gpa, size);
        s.add_shm_cap(shm_id, size);
        s
    }

    fn add_shm_cap(&mut self, shm_id: u8, size: u64) {
        // DEVICE_CFG cap (0x74) ka next -> 0x84
        self.cfg[0x75] = 0x84;
        let off = 0x84;
        self.cfg[off] = 0x09; // PCI_CAP_ID_VNDR
        self.cfg[off + 1] = 0x00;
        self.cfg[off + 2] = 24; // sizeof(virtio_pci_cap64)
        self.cfg[off + 3] = VIRTIO_PCI_CAP_SHARED_MEMORY_CFG;
        self.cfg[off + 4] = 2; // bar
        self.cfg[off + 5] = shm_id;
        write_u32(&mut self.cfg, off + 8, 0); // offset lo
        write_u32(&mut self.cfg, off + 12, size as u32); // length lo
        write_u32(&mut self.cfg, off + 16, 0); // offset hi
        write_u32(&mut self.cfg, off + 20, (size >> 32) as u32); // length hi
    }

    fn read_u32(&self, reg: usize) -> u32 {
        let off = reg & !3;
        if off + 4 > 256 {
            return 0xFFFF_FFFF;
        }
        u32::from_le_bytes(self.cfg[off..off + 4].try_into().unwrap())
    }

    fn write_u32(&mut self, reg: usize, val: u32) {
        let off = reg & !3;
        if off == 0x10 && self.bar0_size > 0 {
            if val == 0xFFFF_FFFF {
                let mask = !(self.bar0_size - 1);
                write_u32(&mut self.cfg, 0x10, mask);
            } else {
                let base = val & !(self.bar0_size - 1);
                self.bar0_base = base;
                write_u32(&mut self.cfg, 0x10, base);
            }
        } else if self.bar64_size > 0 && off == self.bar64_reg {
            let mask = !(self.bar64_size - 1);
            let lo = if val == 0xFFFF_FFFF {
                mask as u32
            } else {
                let lo = val & (mask as u32);
                self.bar64_base = (self.bar64_base & !0xFFFF_FFFF) | lo as u64;
                lo
            };
            write_u32(&mut self.cfg, off, (lo & !0xF) | BAR_MEM64_PREFETCH);
        } else if self.bar64_size > 0 && off == self.bar64_reg + 4 {
            let mask_hi = (!(self.bar64_size - 1) >> 32) as u32;
            let hi = if val == 0xFFFF_FFFF {
                mask_hi
            } else {
                let hi = val & mask_hi;
                self.bar64_base = (self.bar64_base & 0xFFFF_FFFF) | ((hi as u64) << 32);
                hi
            };
            write_u32(&mut self.cfg, off, hi);
        } else if off == 0x04 {
            // Command writable, Status RO
            let cur_status = u16::from_le_bytes([self.cfg[0x06], self.cfg[0x07]]);
            write_u16(&mut self.cfg, 0x04, val as u16);
            write_u16(&mut self.cfg, 0x06, cur_status);
        } else if off == 0x3C {
            self.cfg[0x3C] = val as u8;
        }
    }
}

/// PCI Type 1 config space (`0xCF8` / `0xCFC..0xCFF`).
#[derive(Debug, Clone)]
pub struct PciBus {
    config_addr: u32,
    /// Bus 0 devices indexed by devfn (`dev << 3 | fn`).
    devices: [Option<PciFunction>; 32],
}

impl Default for PciBus {
    fn default() -> Self {
        Self::new()
    }
}

impl PciBus {
    pub fn new() -> Self {
        Self {
            config_addr: 0,
            devices: std::array::from_fn(|_| None),
        }
    }

    pub fn handles(port: u16) -> bool {
        (0x0CF8..=0x0CFF).contains(&port)
    }

    pub fn attach(&mut self, dev: usize, func: PciFunction) {
        if dev < self.devices.len() {
            self.devices[dev] = Some(func);
        }
    }

    pub fn bar0(&self, dev: usize) -> Option<u64> {
        self.devices
            .get(dev)
            .and_then(|d| d.as_ref())
            .map(|f| f.bar0_base as u64)
    }

    /// Device ke 64-bit BAR ki current guest-physical base (agar hai).
    pub fn bar64(&self, dev: usize) -> Option<u64> {
        self.devices
            .get(dev)
            .and_then(|d| d.as_ref())
            .filter(|f| f.bar64_size > 0)
            .map(|f| f.bar64_base)
    }

    pub fn io_read(&self, port: u16, size: u8) -> u32 {
        if port == 0x0CF8 {
            return self.config_addr;
        }
        if !(0x0CFC..=0x0CFF).contains(&port) {
            return 0xFFFF_FFFF;
        }
        if (self.config_addr & 0x8000_0000) == 0 {
            return 0xFFFF_FFFF;
        }
        let bus = (self.config_addr >> 16) & 0xFF;
        let dev = ((self.config_addr >> 11) & 0x1F) as usize;
        let fun = (self.config_addr >> 8) & 0x07;
        let reg = (self.config_addr & 0xFC) as usize;
        if bus != 0 || fun != 0 {
            return 0xFFFF_FFFF;
        }
        let Some(f) = self.devices.get(dev).and_then(|d| d.as_ref()) else {
            return 0xFFFF_FFFF;
        };
        let dword = f.read_u32(reg);
        let shift = ((port - 0x0CFC) * 8) as u32;
        let mask = match size {
            1 => 0xFF,
            2 => 0xFFFF,
            _ => 0xFFFF_FFFF,
        };
        (dword >> shift) & mask
    }

    pub fn io_write(&mut self, port: u16, size: u8, val: u32) {
        if port == 0x0CF8 {
            if size == 4 {
                self.config_addr = val;
            }
            return;
        }
        if !(0x0CFC..=0x0CFF).contains(&port) || (self.config_addr & 0x8000_0000) == 0 {
            return;
        }
        let bus = (self.config_addr >> 16) & 0xFF;
        let dev = ((self.config_addr >> 11) & 0x1F) as usize;
        let fun = (self.config_addr >> 8) & 0x07;
        let reg = (self.config_addr & 0xFC) as usize;
        if bus != 0 || fun != 0 {
            return;
        }
        let Some(f) = self.devices.get_mut(dev).and_then(|d| d.as_mut()) else {
            return;
        };
        if size == 4 && port == 0x0CFC {
            f.write_u32(reg, val);
        } else {
            let cur = f.read_u32(reg);
            let shift = ((port - 0x0CFC) * 8) as u32;
            let mask = match size {
                1 => 0xFFu32,
                2 => 0xFFFFu32,
                _ => 0xFFFF_FFFFu32,
            };
            let merged = (cur & !(mask << shift)) | ((val & mask) << shift);
            f.write_u32(reg, merged);
        }
    }
}

/// VirtIO 1.0 Modern PCI BAR0 MMIO state.
#[derive(Debug, Clone)]
pub struct VirtioPci {
    pub queues: Vec<Queue>,
    pub queue_enabled: Vec<bool>,
    pub device_features: u64,
    pub driver_features: u64,
    pub device_feature_select: u32,
    pub driver_feature_select: u32,
    pub queue_select: u16,
    pub status: u8,
    pub interrupt_status: u8,
    pub device_cfg: Vec<u8>,
    /// `true` = guest `DEVICE_CFG` me likh sakta hai (virtio-input `select`/`subsel`).
    pub writable_cfg: bool,
    /// Last write ke baad set; device model config regenerate karke clear karta hai.
    pub cfg_written: bool,
}

impl VirtioPci {
    /// Guest-writable `DEVICE_CFG` ke saath (dekho `writable_cfg`).
    pub fn with_writable_cfg(mut self) -> Self {
        self.writable_cfg = true;
        self
    }

    pub fn new(num_queues: usize, device_features: u64, device_cfg: Vec<u8>) -> Self {
        Self {
            queues: vec![Queue::default(); num_queues],
            queue_enabled: vec![false; num_queues],
            device_features: device_features | (1u64 << 32), // VIRTIO_F_VERSION_1
            driver_features: 0,
            device_feature_select: 0,
            driver_feature_select: 0,
            queue_select: 0,
            status: 0,
            interrupt_status: 0,
            device_cfg,
            writable_cfg: false,
            cfg_written: false,
        }
    }

    pub fn read(&mut self, off: u64, size: u8) -> u64 {
        let mask = match size {
            1 => 0xFF,
            2 => 0xFFFF,
            4 => 0xFFFF_FFFF,
            _ => u64::MAX,
        };
        let val = match off {
            0x000..=0x0FF => self.read_common(off),
            0x200..=0x2FF => {
                // ISR_CFG: read returns interrupt_status and clears it
                let isr = self.interrupt_status as u64;
                self.interrupt_status = 0;
                isr
            }
            0x300..=0x3FF => {
                let idx = (off - 0x300) as usize;
                let mut out = 0u64;
                for i in 0..(size as usize).min(8) {
                    if let Some(&b) = self.device_cfg.get(idx + i) {
                        out |= (b as u64) << (i * 8);
                    }
                }
                out
            }
            _ => 0,
        };
        val & mask
    }

    /// BAR0 MMIO write. Agar `NOTIFY_CFG` par likha gaya ho to `Some(queue_idx)` return karta hai.
    pub fn write(&mut self, off: u64, size: u8, val: u64) -> Option<u16> {
        match off {
            0x000..=0x0FF => {
                self.write_common(off, size, val);
                None
            }
            0x100..=0x1FF => {
                let q = ((off - 0x100) / 4) as u16;
                Some(q)
            }
            0x300..=0x3FF if self.writable_cfg => {
                let idx = (off - 0x300) as usize;
                for i in 0..(size as usize).min(8) {
                    if let Some(b) = self.device_cfg.get_mut(idx + i) {
                        *b = (val >> (i * 8)) as u8;
                    }
                }
                self.cfg_written = true;
                None
            }
            _ => None,
        }
    }

    fn read_common(&self, off: u64) -> u64 {
        let q = self.queues.get(self.queue_select as usize);
        match off {
            0x00 => self.device_feature_select as u64,
            0x04 => {
                if self.device_feature_select == 0 {
                    self.device_features & 0xFFFF_FFFF
                } else if self.device_feature_select == 1 {
                    self.device_features >> 32
                } else {
                    0
                }
            }
            0x08 => self.driver_feature_select as u64,
            0x0C => {
                if self.driver_feature_select == 0 {
                    self.driver_features & 0xFFFF_FFFF
                } else if self.driver_feature_select == 1 {
                    self.driver_features >> 32
                } else {
                    0
                }
            }
            0x10 => 0xFFFF, // msix_config = NO_VECTOR
            0x12 => self.queues.len() as u64,
            0x14 => self.status as u64,
            0x15 => 0, // config_generation
            0x16 => self.queue_select as u64,
            0x18 => q.map(|x| if x.num == 0 { 128 } else { x.num as u64 }).unwrap_or(0),
            0x1A => 0xFFFF, // queue_msix_vector = NO_VECTOR
            0x1C => self
                .queue_enabled
                .get(self.queue_select as usize)
                .copied()
                .unwrap_or(false) as u64,
            0x1E => self.queue_select as u64, // queue_notify_off
            0x20 => q.map(|x| x.desc_addr).unwrap_or(0),
            0x24 => q.map(|x| x.desc_addr >> 32).unwrap_or(0),
            0x28 => q.map(|x| x.avail_addr).unwrap_or(0),
            0x2C => q.map(|x| x.avail_addr >> 32).unwrap_or(0),
            0x30 => q.map(|x| x.used_addr).unwrap_or(0),
            0x34 => q.map(|x| x.used_addr >> 32).unwrap_or(0),
            _ => 0,
        }
    }

    fn write_common(&mut self, off: u64, size: u8, val: u64) {
        match off {
            0x00 => self.device_feature_select = val as u32,
            0x08 => self.driver_feature_select = val as u32,
            0x0C => {
                if self.driver_feature_select == 0 {
                    self.driver_features =
                        (self.driver_features & !0xFFFF_FFFF) | (val & 0xFFFF_FFFF);
                } else if self.driver_feature_select == 1 {
                    self.driver_features =
                        (self.driver_features & 0xFFFF_FFFF) | ((val & 0xFFFF_FFFF) << 32);
                }
            }
            0x14 => {
                self.status = val as u8;
                if self.status == 0 {
                    for q in &mut self.queues {
                        *q = Queue::default();
                    }
                    self.queue_enabled.fill(false);
                    self.interrupt_status = 0;
                }
            }
            0x16 => self.queue_select = val as u16,
            0x18 => {
                if let Some(q) = self.queues.get_mut(self.queue_select as usize) {
                    q.num = (val as u16).min(128);
                }
            }
            0x1C => {
                if let Some(en) = self.queue_enabled.get_mut(self.queue_select as usize) {
                    *en = (val & 1) != 0;
                }
            }
            0x20 => {
                if let Some(q) = self.queues.get_mut(self.queue_select as usize) {
                    q.desc_addr = if size >= 8 {
                        val
                    } else {
                        (q.desc_addr & !0xFFFF_FFFF) | (val & 0xFFFF_FFFF)
                    };
                }
            }
            0x24 => {
                if let Some(q) = self.queues.get_mut(self.queue_select as usize) {
                    q.desc_addr = (q.desc_addr & 0xFFFF_FFFF) | ((val & 0xFFFF_FFFF) << 32);
                }
            }
            0x28 => {
                if let Some(q) = self.queues.get_mut(self.queue_select as usize) {
                    q.avail_addr = if size >= 8 {
                        val
                    } else {
                        (q.avail_addr & !0xFFFF_FFFF) | (val & 0xFFFF_FFFF)
                    };
                }
            }
            0x2C => {
                if let Some(q) = self.queues.get_mut(self.queue_select as usize) {
                    q.avail_addr = (q.avail_addr & 0xFFFF_FFFF) | ((val & 0xFFFF_FFFF) << 32);
                }
            }
            0x30 => {
                if let Some(q) = self.queues.get_mut(self.queue_select as usize) {
                    q.used_addr = if size >= 8 {
                        val
                    } else {
                        (q.used_addr & !0xFFFF_FFFF) | (val & 0xFFFF_FFFF)
                    };
                }
            }
            0x34 => {
                if let Some(q) = self.queues.get_mut(self.queue_select as usize) {
                    q.used_addr = (q.used_addr & 0xFFFF_FFFF) | ((val & 0xFFFF_FFFF) << 32);
                }
            }
            _ => {}
        }
    }
}

fn write_u16(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

fn write_u32(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

#[allow(clippy::too_many_arguments)]
fn write_virtio_cap(
    cfg: &mut [u8],
    off: usize,
    next: u8,
    cap_len: u8,
    cfg_type: u8,
    bar: u8,
    bar_off: u32,
    len: u32,
) {
    cfg[off] = 0x09; // PCI_CAP_ID_VNDR
    cfg[off + 1] = next;
    cfg[off + 2] = cap_len;
    cfg[off + 3] = cfg_type;
    cfg[off + 4] = bar;
    write_u32(cfg, off + 8, bar_off);
    write_u32(cfg, off + 12, len);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pci_bus_enumerates_and_probes_bar0() {
        let mut bus = PciBus::new();
        bus.attach(0, PciFunction::host_bridge());
        bus.attach(1, PciFunction::virtio_modern(2, 0x01, 0x00, 0xD000_0000, 5));

        bus.io_write(0x0CF8, 4, 0x8000_0800);
        assert_eq!(bus.io_read(0x0CFC, 4), 0x1042_1AF4);

        // BAR0 size probe
        bus.io_write(0x0CF8, 4, 0x8000_0810);
        bus.io_write(0x0CFC, 4, 0xFFFF_FFFF);
        assert_eq!(bus.io_read(0x0CFC, 4), 0xFFFF_F000);

        // Restore BAR0
        bus.io_write(0x0CFC, 4, 0xD000_0000);
        assert_eq!(bus.bar0(1), Some(0xD000_0000));
    }

    #[test]
    fn shared_memory_bar2_cap_and_64bit_probe() {
        const GPA: u64 = 0x8_0000_0000;
        const SIZE: u64 = 1 << 30;
        let mut bus = PciBus::new();
        bus.attach(
            3,
            PciFunction::virtio_modern(16, 0x03, 0x00, 0xD000_2000, 7)
                .with_shared_memory(1, GPA, SIZE),
        );
        let rd = |bus: &mut PciBus, reg: u32| {
            bus.io_write(0x0CF8, 4, 0x8000_0000 | (3 << 11) | reg);
            bus.io_read(0x0CFC, 4)
        };
        let wr = |bus: &mut PciBus, reg: u32, v: u32| {
            bus.io_write(0x0CF8, 4, 0x8000_0000 | (3 << 11) | reg);
            bus.io_write(0x0CFC, 4, v);
        };
        assert_eq!(rd(&mut bus, 0x18), 0xC);
        assert_eq!(rd(&mut bus, 0x1C), 0x8);

        // Walk the capability list to the shared-memory cap.
        let mut ptr = rd(&mut bus, 0x34) & 0xFF;
        let mut found = None;
        while ptr != 0 {
            let w0 = rd(&mut bus, ptr);
            if (w0 >> 24) as u8 == VIRTIO_PCI_CAP_SHARED_MEMORY_CFG {
                found = Some(ptr);
            }
            ptr = (w0 >> 8) & 0xFF;
        }
        let cap = found.expect("shared memory cap linked into list");
        assert_eq!(rd(&mut bus, cap) & 0xFF, 0x09);
        assert_eq!((rd(&mut bus, cap) >> 16) & 0xFF, 24);
        assert_eq!(rd(&mut bus, cap + 4) & 0xFFFF, 0x0102); // bar=2, id=1
        assert_eq!(rd(&mut bus, cap + 12), SIZE as u32);
        assert_eq!(rd(&mut bus, cap + 20), (SIZE >> 32) as u32);

        // 64-bit size probe: lo then hi.
        wr(&mut bus, 0x18, 0xFFFF_FFFF);
        wr(&mut bus, 0x1C, 0xFFFF_FFFF);
        assert_eq!(rd(&mut bus, 0x18), 0xC000_000C);
        assert_eq!(rd(&mut bus, 0x1C), 0xFFFF_FFFF);
        // Guest reprograms to a new base.
        wr(&mut bus, 0x18, 0x4000_0000);
        wr(&mut bus, 0x1C, 0x10);
        assert_eq!(bus.bar64(3), Some(0x10_4000_0000));
        assert_eq!(rd(&mut bus, 0x18), 0x4000_000C);
        // BAR0 unaffected.
        assert_eq!(bus.bar0(3), Some(0xD000_2000));
        assert_eq!(bus.bar64(1), None);
    }

    #[test]
    fn device_cfg_writes_only_when_opted_in() {
        let mut ro = VirtioPci::new(1, 0, vec![0; 8]);
        ro.write(0x300, 1, 0x11);
        assert_eq!((ro.read(0x300, 1), ro.cfg_written), (0, false));

        let mut rw = VirtioPci::new(1, 0, vec![0; 8]).with_writable_cfg();
        rw.write(0x300, 2, 0x1211); // select=0x11, subsel=0x12
        assert_eq!(rw.read(0x300, 2), 0x1211);
        assert!(rw.cfg_written);
        rw.write(0x3F0, 1, 0xFF); // past the image: ignored, no panic
        assert_eq!(rw.device_cfg.len(), 8);
    }

    #[test]
    fn virtio_pci_common_and_isr_clear() {
        let mut dev = VirtioPci::new(1, 0, 1024u64.to_le_bytes().to_vec());
        dev.write(0x00, 4, 1); // select hi features
        assert_eq!(dev.read(0x04, 4), 1); // VIRTIO_F_VERSION_1
        assert_eq!(dev.read(0x300, 4), 1024);

        dev.interrupt_status = 1;
        assert_eq!(dev.read(0x200, 1), 1);
        assert_eq!(dev.read(0x200, 1), 0);
    }
}
