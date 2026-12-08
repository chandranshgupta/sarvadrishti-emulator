//! Minimal IO-APIC MMIO model (`0xFEC0_0000`, 24 redirection entries).
//!
//! `sarvadrishti-loader::acpi::madt_with_ioapic` ke saath symmetric I/O mode me IRQs route karta hai.

pub const IOAPIC_GPA: u64 = 0xFEC0_0000;
pub const IOAPIC_SIZE: u64 = 0x1000;
pub const IOAPIC_PINS: usize = 24;

/// Ek IO-APIC pin ka delivery target (redirection entry se).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IrqRoute {
    pub vector: u8,
    /// Physical mode me APIC id; logical mode me CPUs ka bitmask (flat).
    pub dest: u8,
    /// Redirection entry bit 11 (DESTMOD).
    pub logical: bool,
}

const REG_IOREGSEL: u64 = 0x00;
const REG_IOWIN: u64 = 0x10;

#[derive(Debug, Clone)]
pub struct IoApic {
    ioregsel: u32,
    id: u32,
    /// 24 redirection entries (each 64-bit). Bit 16 = masked (default 1).
    redtbl: [u64; IOAPIC_PINS],
}

impl Default for IoApic {
    fn default() -> Self {
        Self::new()
    }
}

impl IoApic {
    pub fn new() -> Self {
        Self {
            ioregsel: 0,
            id: 0,
            redtbl: [1 << 16; IOAPIC_PINS],
        }
    }

    pub fn handles(gpa: u64) -> bool {
        (IOAPIC_GPA..IOAPIC_GPA + IOAPIC_SIZE).contains(&gpa)
    }

    pub fn read(&self, gpa: u64) -> u32 {
        match gpa.saturating_sub(IOAPIC_GPA) {
            REG_IOREGSEL => self.ioregsel,
            REG_IOWIN => self.read_reg(self.ioregsel),
            _ => 0,
        }
    }

    pub fn write(&mut self, gpa: u64, val: u32) {
        match gpa.saturating_sub(IOAPIC_GPA) {
            REG_IOREGSEL => self.ioregsel = val,
            REG_IOWIN => self.write_reg(self.ioregsel, val),
            _ => {}
        }
    }

    fn read_reg(&self, reg: u32) -> u32 {
        match reg {
            0x00 => (self.id & 0x0F) << 24,
            0x01 => (((IOAPIC_PINS as u32) - 1) << 16) | 0x11, // version 0x11, max_redir = 23
            0x02 => 0,                                         // arbitration ID
            r if (0x10..0x10 + (IOAPIC_PINS as u32) * 2).contains(&r) => {
                let pin = ((r - 0x10) / 2) as usize;
                if (r & 1) == 0 {
                    self.redtbl[pin] as u32
                } else {
                    (self.redtbl[pin] >> 32) as u32
                }
            }
            _ => 0,
        }
    }

    fn write_reg(&mut self, reg: u32, val: u32) {
        match reg {
            0x00 => self.id = (val >> 24) & 0x0F,
            r if (0x10..0x10 + (IOAPIC_PINS as u32) * 2).contains(&r) => {
                let pin = ((r - 0x10) / 2) as usize;
                if (r & 1) == 0 {
                    self.redtbl[pin] = (self.redtbl[pin] & 0xFFFF_FFFF_0000_0000) | (val as u64);
                } else {
                    self.redtbl[pin] =
                        (self.redtbl[pin] & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            _ => {}
        }
    }

    /// Poora route: vector + destination + mode. SMP me interrupt usi CPU (ya logical set) par
    /// bhejna zaroori hai jo kernel ne redirection entry me likha hai.
    pub fn route(&self, pin: usize) -> Option<IrqRoute> {
        let entry = *self.redtbl.get(pin)?;
        if (entry & (1 << 16)) != 0 {
            return None; // masked
        }
        Some(IrqRoute {
            vector: (entry & 0xFF) as u8,
            dest: ((entry >> 56) & 0xFF) as u8,
            logical: (entry & (1 << 11)) != 0,
        })
    }

    /// Agar `pin` unmasked hai to `(vector, dest_apic_id)` return karta hai.
    pub fn route_irq(&self, pin: usize) -> Option<(u8, u8)> {
        let entry = *self.redtbl.get(pin)?;
        let masked = (entry & (1 << 16)) != 0;
        if masked {
            return None;
        }
        let vector = (entry & 0xFF) as u8;
        let dest = ((entry >> 56) & 0xFF) as u8;
        Some((vector, dest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_reports_destination_and_mode() {
        let mut io = IoApic::new();
        let base = 0xfec0_0000u64;
        // pin 5: vector 0x34, logical (bit 11), dest bitmask 0b10 (CPU 1)
        io.write(base, 0x10 + 5 * 2);
        io.write(base + 0x10, 0x0000_0834);
        io.write(base, 0x10 + 5 * 2 + 1);
        io.write(base + 0x10, 0x0200_0000);
        assert_eq!(io.route(5), Some(IrqRoute { vector: 0x34, dest: 2, logical: true }));
        // masked pin: koi route nahi
        assert_eq!(io.route(6), None);
    }

    #[test]
    fn ioapic_version_and_redirection_routing() {
        let mut ioapic = IoApic::new();
        ioapic.write(IOAPIC_GPA + REG_IOREGSEL, 0x01);
        assert_eq!(ioapic.read(IOAPIC_GPA + REG_IOWIN), (23 << 16) | 0x11);

        // Pin 2 ko vector 0x30, dest 0, unmasked par set karo
        ioapic.write(IOAPIC_GPA + REG_IOREGSEL, 0x10 + 4);
        ioapic.write(IOAPIC_GPA + REG_IOWIN, 0x30);
        ioapic.write(IOAPIC_GPA + REG_IOREGSEL, 0x10 + 5);
        ioapic.write(IOAPIC_GPA + REG_IOWIN, 0);
        assert_eq!(ioapic.route_irq(2), Some((0x30, 0)));
    }
}
