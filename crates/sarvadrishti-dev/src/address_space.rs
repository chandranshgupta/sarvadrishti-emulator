//! Goldfish address-space PCI device (`goldfish_address_space.ko`, PCI `607D:F153`).
//!
//! Register layout guest ke `goldfish_address_space.ko` (5.15.119-android13) ke disassembly se
//! verify kiya gaya hai:
//!
//! | off  | reg                      | use                                              |
//! |------|--------------------------|--------------------------------------------------|
//! | 0x00 | COMMAND                  | 1 alloc block, 2 free block, 3 gen handle,       |
//! |      |                          | 4 destroy handle, 5 tell ping-info addr          |
//! | 0x04 | STATUS                   | 0 = ok, warna positive errno (driver negate karta)|
//! | 0x08 | GUEST_PAGE_SIZE          | probe par 0x1000                                 |
//! | 0x0c/0x10 | BLOCK_SIZE lo/hi    | alloc size (in), rounded size (out)              |
//! | 0x14/0x18 | BLOCK_OFFSET lo/hi  | alloc offset (out), free offset (in)             |
//! | 0x1c | PING                     | handle likho -> us handle ka ping page process   |
//! | 0x20/0x24 | PING_INFO_ADDR lo/hi| ping page GPA; driver read-back verify karta hai |
//! | 0x28 | HANDLE                   | gen (out) / destroy, tell-ping (in)              |
//! | 0x2c/0x30 | PHYS_START lo/hi    | area BAR ka GPA (probe par driver likhta hai)    |
//! | 0x34 | PING_WITH_DATA           | PING jaisa, ping page ke baad inline data        |
//!
//! Ping page (`struct goldfish_address_space_ping`, driver `offset` ko area GPA me badal
//! deta hai): `phys u64 @0, size u64 @8, metadata u64 @16, version u32 @24, wait_fd @28,
//! wait_flags @32, direction @36, data_size u64 @40`.
//!
//! Har handle ka pehla ping subdevice type chunta hai (`metadata`). Sirf
//! `HostMemoryAllocator` (5) implement hai: `Allocate` (1) us GPA par asli page-aligned host
//! memory map karta hai (VMM `AsMemOp::MapHost` apply karta hai), `Unallocate` (2) hata deta
//! hai. Baaki types ka har ping `metadata = u64::MAX` (failure) lautata hai — kabhi fake
//! success nahi.

use std::collections::{BTreeMap, HashMap};

pub const AS_PCI_VENDOR: u16 = 0x607D;
pub const AS_PCI_DEVICE: u16 = 0xF153;
pub const AS_CONTROL_SIZE: u64 = 0x1000;

pub const REG_COMMAND: u64 = 0x00;
pub const REG_STATUS: u64 = 0x04;
pub const REG_GUEST_PAGE_SIZE: u64 = 0x08;
pub const REG_BLOCK_SIZE_LO: u64 = 0x0c;
pub const REG_BLOCK_SIZE_HI: u64 = 0x10;
pub const REG_BLOCK_OFFSET_LO: u64 = 0x14;
pub const REG_BLOCK_OFFSET_HI: u64 = 0x18;
pub const REG_PING: u64 = 0x1c;
pub const REG_PING_INFO_ADDR_LO: u64 = 0x20;
pub const REG_PING_INFO_ADDR_HI: u64 = 0x24;
pub const REG_HANDLE: u64 = 0x28;
pub const REG_PHYS_START_LO: u64 = 0x2c;
pub const REG_PHYS_START_HI: u64 = 0x30;
pub const REG_PING_WITH_DATA: u64 = 0x34;

pub const CMD_ALLOCATE_BLOCK: u32 = 1;
pub const CMD_DEALLOCATE_BLOCK: u32 = 2;
pub const CMD_GEN_HANDLE: u32 = 3;
pub const CMD_DESTROY_HANDLE: u32 = 4;
pub const CMD_TELL_PING_INFO_ADDR: u32 = 5;

pub const SUBDEVICE_HOST_MEMORY_ALLOCATOR: u64 = 5;
pub const HMA_ALLOCATE: u64 = 1;
pub const HMA_UNALLOCATE: u64 = 2;

const EINVAL: u32 = 22;
const ENOMEM: u32 = 12;
const PING_INFO_LEN: usize = 48;
const FAIL: u64 = u64::MAX;

/// Guest-physical memory change the VMM must apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsMemOp {
    /// Back `gpa..gpa+len` with fresh zeroed host memory.
    MapHost { gpa: u64, len: u64 },
    Unmap { gpa: u64, len: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subdevice {
    HostMemoryAllocator,
    /// Requested but not implemented here (graphics ASG, media, shared slots, ...).
    Unsupported(u64),
}

#[derive(Debug, Clone, Default)]
struct HandleState {
    ping_gpa: u64,
    subdevice: Option<Subdevice>,
    /// `gpa -> len` host allocations owned by this handle.
    host_allocs: BTreeMap<u64, u64>,
}

#[derive(Debug, Clone, Default)]
pub struct AsStats {
    pub handles: u64,
    pub blocks: u64,
    pub pings: u64,
    pub host_allocs: u64,
    pub unsupported_pings: u64,
}

#[derive(Debug, Clone)]
pub struct AddressSpace {
    area_size: u64,
    status: u32,
    guest_page_size: u32,
    block_size: u64,
    block_offset: u64,
    ping_info_addr: u64,
    handle: u32,
    phys_start: u64,
    next_handle: u32,
    handles: HashMap<u32, HandleState>,
    /// Allocated area blocks: `offset -> size`.
    blocks: BTreeMap<u64, u64>,
    ops: Vec<AsMemOp>,
    pub stats: AsStats,
}

fn page_up(v: u64) -> Option<u64> {
    v.checked_add(0xFFF).map(|x| x & !0xFFF)
}

impl AddressSpace {
    pub fn new(area_size: u64) -> Self {
        Self {
            area_size,
            status: 0,
            guest_page_size: 0,
            block_size: 0,
            block_offset: 0,
            ping_info_addr: 0,
            handle: 0,
            phys_start: 0,
            next_handle: 1,
            handles: HashMap::new(),
            blocks: BTreeMap::new(),
            ops: Vec::new(),
            stats: AsStats::default(),
        }
    }

    pub fn take_ops(&mut self) -> Vec<AsMemOp> {
        std::mem::take(&mut self.ops)
    }

    pub fn read(&self, off: u64) -> u32 {
        match off {
            REG_STATUS => self.status,
            REG_GUEST_PAGE_SIZE => self.guest_page_size,
            REG_BLOCK_SIZE_LO => self.block_size as u32,
            REG_BLOCK_SIZE_HI => (self.block_size >> 32) as u32,
            REG_BLOCK_OFFSET_LO => self.block_offset as u32,
            REG_BLOCK_OFFSET_HI => (self.block_offset >> 32) as u32,
            REG_PING_INFO_ADDR_LO => self.ping_info_addr as u32,
            REG_PING_INFO_ADDR_HI => (self.ping_info_addr >> 32) as u32,
            REG_HANDLE => self.handle,
            REG_PHYS_START_LO => self.phys_start as u32,
            REG_PHYS_START_HI => (self.phys_start >> 32) as u32,
            _ => 0,
        }
    }

    /// Control-BAR write. `mem` = guest RAM (ping pages isi me hote hain).
    pub fn write(&mut self, off: u64, val: u32, mem: &mut [u8]) {
        let lo = |cur: u64| (cur & !0xFFFF_FFFF) | val as u64;
        let hi = |cur: u64| (cur & 0xFFFF_FFFF) | ((val as u64) << 32);
        match off {
            REG_COMMAND => self.command(val),
            REG_GUEST_PAGE_SIZE => self.guest_page_size = val,
            REG_BLOCK_SIZE_LO => self.block_size = lo(self.block_size),
            REG_BLOCK_SIZE_HI => self.block_size = hi(self.block_size),
            REG_BLOCK_OFFSET_LO => self.block_offset = lo(self.block_offset),
            REG_BLOCK_OFFSET_HI => self.block_offset = hi(self.block_offset),
            REG_PING_INFO_ADDR_LO => self.ping_info_addr = lo(self.ping_info_addr),
            REG_PING_INFO_ADDR_HI => self.ping_info_addr = hi(self.ping_info_addr),
            REG_HANDLE => self.handle = val,
            REG_PHYS_START_LO => self.phys_start = lo(self.phys_start),
            REG_PHYS_START_HI => self.phys_start = hi(self.phys_start),
            REG_PING | REG_PING_WITH_DATA => self.ping(val, mem),
            _ => {}
        }
    }

    fn command(&mut self, cmd: u32) {
        self.status = match cmd {
            CMD_ALLOCATE_BLOCK => self.allocate_block(),
            CMD_DEALLOCATE_BLOCK => self.deallocate_block(),
            CMD_GEN_HANDLE => {
                let h = self.next_handle;
                self.next_handle = self.next_handle.wrapping_add(1).max(1);
                self.handles.insert(h, HandleState::default());
                self.handle = h;
                self.stats.handles += 1;
                0
            }
            CMD_DESTROY_HANDLE => match self.handles.remove(&self.handle) {
                Some(st) => {
                    for (gpa, len) in st.host_allocs {
                        self.ops.push(AsMemOp::Unmap { gpa, len });
                    }
                    0
                }
                None => EINVAL,
            },
            CMD_TELL_PING_INFO_ADDR => match self.handles.get_mut(&self.handle) {
                Some(st) => {
                    st.ping_gpa = self.ping_info_addr;
                    0
                }
                None => EINVAL,
            },
            _ => EINVAL,
        };
    }

    fn allocate_block(&mut self) -> u32 {
        let Some(size) = page_up(self.block_size).filter(|s| *s > 0) else {
            return EINVAL;
        };
        // First fit over sorted blocks.
        let mut cursor = 0u64;
        for (&off, &len) in &self.blocks {
            if off - cursor >= size {
                break;
            }
            cursor = off + len;
        }
        if cursor.checked_add(size).map_or(true, |end| end > self.area_size) {
            return ENOMEM;
        }
        self.blocks.insert(cursor, size);
        self.block_offset = cursor;
        self.block_size = size;
        self.stats.blocks += 1;
        0
    }

    fn deallocate_block(&mut self) -> u32 {
        let off = self.block_offset;
        let Some(len) = self.blocks.remove(&off) else {
            return EINVAL;
        };
        // Is block ke andar bachi hui host allocations bhi hatao.
        // phys_start guest register se aata hai: wrap ho to kuch match mat karo (range panic nahi).
        let Some((start, end)) = self
            .phys_start
            .checked_add(off)
            .and_then(|s| s.checked_add(len).map(|e| (s, e)))
        else {
            return 0;
        };
        for st in self.handles.values_mut() {
            let inside: Vec<u64> = st.host_allocs.range(start..end).map(|(g, _)| *g).collect();
            for gpa in inside {
                if let Some(l) = st.host_allocs.remove(&gpa) {
                    self.ops.push(AsMemOp::Unmap { gpa, len: l });
                }
            }
        }
        0
    }

    fn ping(&mut self, handle: u32, mem: &mut [u8]) {
        self.stats.pings += 1;
        let Some(st) = self.handles.get(&handle) else {
            return;
        };
        let pa = st.ping_gpa as usize;
        let Some(page) = pa.checked_add(PING_INFO_LEN).and_then(|end| mem.get(pa..end)) else {
            return;
        };
        let rd = |o: usize| u64::from_le_bytes(page[o..o + 8].try_into().unwrap());
        let (phys, size, metadata) = (rd(0), rd(8), rd(16));

        let result = match st.subdevice {
            None => {
                let sub = if metadata == SUBDEVICE_HOST_MEMORY_ALLOCATOR {
                    Subdevice::HostMemoryAllocator
                } else {
                    Subdevice::Unsupported(metadata)
                };
                if let Some(st) = self.handles.get_mut(&handle) {
                    st.subdevice = Some(sub);
                }
                if matches!(sub, Subdevice::Unsupported(_)) {
                    self.stats.unsupported_pings += 1;
                    FAIL
                } else {
                    0
                }
            }
            Some(Subdevice::HostMemoryAllocator) => match metadata {
                HMA_ALLOCATE => self.hma_allocate(handle, phys, size),
                HMA_UNALLOCATE => self.hma_unallocate(handle, phys),
                _ => FAIL,
            },
            Some(Subdevice::Unsupported(_)) => {
                self.stats.unsupported_pings += 1;
                FAIL
            }
        };
        mem[pa + 16..pa + 24].copy_from_slice(&result.to_le_bytes());
    }

    /// GPA ek allocated area block ke andar hona chahiye.
    fn in_block(&self, gpa: u64, len: u64) -> bool {
        let Some(off) = gpa.checked_sub(self.phys_start) else {
            return false;
        };
        self.blocks
            .range(..=off)
            .next_back()
            .is_some_and(|(&b, &blen)| off.checked_add(len).is_some_and(|e| e <= b + blen))
    }

    fn hma_allocate(&mut self, handle: u32, gpa: u64, size: u64) -> u64 {
        let Some(len) = page_up(size).filter(|l| *l > 0) else {
            return FAIL;
        };
        if gpa & 0xFFF != 0 || !self.in_block(gpa, len) {
            return FAIL;
        }
        let Some(end) = gpa.checked_add(len) else {
            return FAIL;
        };
        let overlaps = self.handles.values().any(|st| {
            st.host_allocs.range(..end).next_back().is_some_and(|(&g, &l)| g.saturating_add(l) > gpa)
        });
        if overlaps {
            return FAIL;
        }
        if let Some(st) = self.handles.get_mut(&handle) {
            st.host_allocs.insert(gpa, len);
        }
        self.ops.push(AsMemOp::MapHost { gpa, len });
        self.stats.host_allocs += 1;
        0
    }

    fn hma_unallocate(&mut self, handle: u32, gpa: u64) -> u64 {
        match self.handles.get_mut(&handle).and_then(|st| st.host_allocs.remove(&gpa)) {
            Some(len) => {
                self.ops.push(AsMemOp::Unmap { gpa, len });
                0
            }
            None => FAIL,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: u64 = 0x9_0000_0000;

    fn setup() -> (AddressSpace, Vec<u8>) {
        let mut d = AddressSpace::new(1 << 30);
        let mut mem = vec![0u8; 0x10000];
        d.write(REG_GUEST_PAGE_SIZE, 0x1000, &mut mem);
        d.write(REG_PHYS_START_LO, AREA as u32, &mut mem);
        d.write(REG_PHYS_START_HI, (AREA >> 32) as u32, &mut mem);
        (d, mem)
    }

    /// as_open: GEN_HANDLE + TELL_PING_INFO_ADDR with read-back check.
    fn open(d: &mut AddressSpace, mem: &mut [u8], ping_gpa: u64) -> u32 {
        d.write(REG_COMMAND, CMD_GEN_HANDLE, mem);
        assert_eq!(d.read(REG_STATUS), 0);
        let h = d.read(REG_HANDLE);
        d.write(REG_HANDLE, h, mem);
        d.write(REG_PING_INFO_ADDR_LO, ping_gpa as u32, mem);
        d.write(REG_PING_INFO_ADDR_HI, (ping_gpa >> 32) as u32, mem);
        d.write(REG_COMMAND, CMD_TELL_PING_INFO_ADDR, mem);
        assert_eq!(d.read(REG_STATUS), 0);
        let back = d.read(REG_PING_INFO_ADDR_LO) as u64 | ((d.read(REG_PING_INFO_ADDR_HI) as u64) << 32);
        assert_eq!(back, ping_gpa);
        h
    }

    fn ping(d: &mut AddressSpace, mem: &mut [u8], h: u32, pa: usize, phys: u64, size: u64, md: u64) -> u64 {
        mem[pa..pa + 8].copy_from_slice(&phys.to_le_bytes());
        mem[pa + 8..pa + 16].copy_from_slice(&size.to_le_bytes());
        mem[pa + 16..pa + 24].copy_from_slice(&md.to_le_bytes());
        d.write(REG_PING, h, mem);
        u64::from_le_bytes(mem[pa + 16..pa + 24].try_into().unwrap())
    }

    fn alloc_block(d: &mut AddressSpace, mem: &mut [u8], size: u64) -> (u32, u64, u64) {
        d.write(REG_BLOCK_SIZE_LO, size as u32, mem);
        d.write(REG_BLOCK_SIZE_HI, (size >> 32) as u32, mem);
        d.write(REG_COMMAND, CMD_ALLOCATE_BLOCK, mem);
        let off = d.read(REG_BLOCK_OFFSET_LO) as u64 | ((d.read(REG_BLOCK_OFFSET_HI) as u64) << 32);
        let sz = d.read(REG_BLOCK_SIZE_LO) as u64 | ((d.read(REG_BLOCK_SIZE_HI) as u64) << 32);
        (d.read(REG_STATUS), off, sz)
    }

    #[test]
    fn mapper_init_sequence_host_malloc_and_free() {
        let (mut d, mut mem) = setup();
        let h = open(&mut d, &mut mem, 0x1000);
        // set_address_space_subdevice_type(HostMemoryAllocator)
        assert_eq!(ping(&mut d, &mut mem, h, 0x1000, AREA, 0, SUBDEVICE_HOST_MEMORY_ALLOCATOR), 0);
        // hostMalloc(256): block, then Allocate ping on its phys
        let (st, off, sz) = alloc_block(&mut d, &mut mem, 256);
        assert_eq!((st, off, sz), (0, 0, 0x1000));
        assert_eq!(ping(&mut d, &mut mem, h, 0x1000, AREA + off, 256, HMA_ALLOCATE), 0);
        assert_eq!(d.take_ops(), vec![AsMemOp::MapHost { gpa: AREA, len: 0x1000 }]);
        // hostFree
        assert_eq!(ping(&mut d, &mut mem, h, 0x1000, AREA + off, 0, HMA_UNALLOCATE), 0);
        assert_eq!(d.take_ops(), vec![AsMemOp::Unmap { gpa: AREA, len: 0x1000 }]);
        d.write(REG_BLOCK_OFFSET_LO, off as u32, &mut mem);
        d.write(REG_BLOCK_OFFSET_HI, 0, &mut mem);
        d.write(REG_COMMAND, CMD_DEALLOCATE_BLOCK, &mut mem);
        assert_eq!(d.read(REG_STATUS), 0);
        // double free
        d.write(REG_COMMAND, CMD_DEALLOCATE_BLOCK, &mut mem);
        assert_eq!(d.read(REG_STATUS), EINVAL);
    }

    #[test]
    fn blocks_first_fit_and_out_of_space() {
        let mut d = AddressSpace::new(0x4000);
        let mut mem = vec![0u8; 0x100];
        let (_, a, _) = alloc_block(&mut d, &mut mem, 0x1000);
        let (_, b, _) = alloc_block(&mut d, &mut mem, 0x2000);
        assert_eq!((a, b), (0, 0x1000));
        d.write(REG_BLOCK_OFFSET_LO, 0, &mut mem);
        d.write(REG_COMMAND, CMD_DEALLOCATE_BLOCK, &mut mem);
        let (_, c, _) = alloc_block(&mut d, &mut mem, 0x1000);
        assert_eq!(c, 0); // reuses hole
        let (st, _, _) = alloc_block(&mut d, &mut mem, 0x2000);
        assert_eq!(st, ENOMEM);
    }

    #[test]
    fn unsupported_subdevice_fails_every_ping() {
        let (mut d, mut mem) = setup();
        let h = open(&mut d, &mut mem, 0x2000);
        assert_eq!(ping(&mut d, &mut mem, h, 0x2000, 0, 0, 0), FAIL); // Graphics
        assert_eq!(ping(&mut d, &mut mem, h, 0x2000, 0, 0, HMA_ALLOCATE), FAIL);
        assert!(d.take_ops().is_empty());
        assert_eq!(d.stats.unsupported_pings, 2);
    }

    #[test]
    fn host_alloc_must_be_inside_a_block_and_not_overlap() {
        let (mut d, mut mem) = setup();
        let h = open(&mut d, &mut mem, 0x1000);
        ping(&mut d, &mut mem, h, 0x1000, 0, 0, SUBDEVICE_HOST_MEMORY_ALLOCATOR);
        // No block yet.
        assert_eq!(ping(&mut d, &mut mem, h, 0x1000, AREA, 0x1000, HMA_ALLOCATE), FAIL);
        let (_, off, _) = alloc_block(&mut d, &mut mem, 0x2000);
        assert_eq!(ping(&mut d, &mut mem, h, 0x1000, AREA + off, 0x1000, HMA_ALLOCATE), 0);
        assert_eq!(ping(&mut d, &mut mem, h, 0x1000, AREA + off, 0x1000, HMA_ALLOCATE), FAIL);
        // Spills past the block.
        assert_eq!(ping(&mut d, &mut mem, h, 0x1000, AREA + off + 0x1000, 0x2000, HMA_ALLOCATE), FAIL);
        // Destroying the handle unmaps what it owned.
        d.take_ops();
        d.write(REG_HANDLE, h, &mut mem);
        d.write(REG_COMMAND, CMD_DESTROY_HANDLE, &mut mem);
        assert_eq!(d.take_ops(), vec![AsMemOp::Unmap { gpa: AREA + off, len: 0x1000 }]);
    }
}
