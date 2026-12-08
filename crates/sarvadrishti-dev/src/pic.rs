//! 8259A PIC pair — legacy interrupt controller.
//!
//! Kernel yahan `APIC: Switch to virtual wire mode setup with no configuration`
//! ke baad aata hai: matlab IRQ0 (PIT) master PIC se vector `0x20` par aata hai.
//! Isliye PIT ka tick PIC me raise karke hum `WHvRequestInterrupt` se vector
//! inject karte hain — koi IO-APIC MMIO nahi chahiye.

/// Master PIC ke ports.
pub const MASTER_CMD: u16 = 0x20;
pub const MASTER_DATA: u16 = 0x21;
/// Slave PIC ke ports.
pub const SLAVE_CMD: u16 = 0xa0;
pub const SLAVE_DATA: u16 = 0xa1;
/// IRQ2 master ko slave se cascade karta hai.
pub const CASCADE_IRQ: u8 = 2;

#[derive(Debug, Clone, Default)]
struct Bank {
    /// Vector base, ICW2 se aata hai (master 0x20, slave 0x28).
    base: u8,
    /// Interrupt mask register — bit set = masked.
    imr: u8,
    /// Interrupt request register — pending.
    irr: u8,
    /// In-service register — abhi handle ho raha hai.
    isr: u8,
    /// ICW sequence me kitne words baaki hain.
    expect: u8,
    /// ICW4 chahiye ya nahi (ICW1 bit 0).
    needs_icw4: bool,
    /// OCW3 se read select: `true` = ISR, `false` = IRR.
    read_isr: bool,
}

impl Bank {
    fn new(base: u8) -> Self {
        Bank {
            base,
            imr: 0xff, // reset par sab masked
            ..Default::default()
        }
    }

    /// Sabse high-priority pending IRQ (0 = highest), masked aur in-service
    /// wale hata kar.
    fn pending(&self) -> Option<u8> {
        if self.isr != 0 {
            // Nested delivery PIC par priority se hoti hai; single-IRQ model me
            // jab tak EOI na aaye naya vector nahi dete.
            return None;
        }
        let ready = self.irr & !self.imr;
        if ready == 0 {
            None
        } else {
            Some(ready.trailing_zeros() as u8)
        }
    }

    fn ack(&mut self) -> Option<u8> {
        let irq = self.pending()?;
        self.irr &= !(1 << irq);
        self.isr |= 1 << irq;
        Some(self.base.wrapping_add(irq))
    }

    fn eoi(&mut self) {
        if self.isr != 0 {
            let irq = self.isr.trailing_zeros() as u8;
            self.isr &= !(1 << irq);
        }
    }
}

#[derive(Debug, Clone)]
pub struct Pic {
    master: Bank,
    slave: Bank,
    /// Kitne vectors inject hue (diagnostics).
    pub delivered: u64,
}

impl Default for Pic {
    fn default() -> Self {
        Pic::new()
    }
}

impl Pic {
    pub fn new() -> Self {
        Pic {
            master: Bank::new(0x20),
            slave: Bank::new(0x28),
            delivered: 0,
        }
    }

    pub fn handles(port: u16) -> bool {
        matches!(port, MASTER_CMD | MASTER_DATA | SLAVE_CMD | SLAVE_DATA)
    }

    pub fn write(&mut self, port: u16, value: u8) {
        let (is_master, is_cmd) = match port {
            MASTER_CMD => (true, true),
            MASTER_DATA => (true, false),
            SLAVE_CMD => (false, true),
            SLAVE_DATA => (false, false),
            _ => return,
        };
        let bank = if is_master {
            &mut self.master
        } else {
            &mut self.slave
        };

        if is_cmd {
            if value & 0x10 != 0 {
                // ICW1: init shuru.
                bank.expect = 1;
                bank.needs_icw4 = value & 0x01 != 0;
                bank.imr = 0;
                bank.irr = 0;
                bank.isr = 0;
                bank.read_isr = false;
            } else if value & 0x08 != 0 {
                // OCW3: read register select.
                bank.read_isr = value & 0x01 != 0;
            } else if value & 0x20 != 0 {
                // OCW2: EOI. Master ka EOI slave ko bhi clear karta hai.
                if is_master {
                    self.master.eoi();
                    self.slave.eoi();
                } else {
                    self.slave.eoi();
                }
            }
            return;
        }

        if bank.expect > 0 {
            match bank.expect {
                1 => bank.base = value & 0xf8, // ICW2: vector base
                2 => {}                        // ICW3: cascade wiring
                3 => {}                        // ICW4: 8086 mode
                _ => {}
            }
            // ICW4 ke baad ya bina-ICW4 wale ICW3 ke baad init khatam.
            if bank.expect == 3 || (bank.expect == 2 && !bank.needs_icw4) {
                bank.expect = 0;
            } else {
                bank.expect += 1;
            }
            return;
        }
        bank.imr = value; // OCW1
    }

    pub fn read(&mut self, port: u16) -> u8 {
        match port {
            MASTER_CMD => {
                if self.master.read_isr {
                    self.master.isr
                } else {
                    self.master.irr
                }
            }
            MASTER_DATA => self.master.imr,
            SLAVE_CMD => {
                if self.slave.read_isr {
                    self.slave.isr
                } else {
                    self.slave.irr
                }
            }
            SLAVE_DATA => self.slave.imr,
            _ => 0,
        }
    }

    /// Device ne IRQ raise kiya (edge-triggered).
    pub fn raise(&mut self, irq: u8) {
        if irq < 8 {
            self.master.irr |= 1 << irq;
        } else {
            // Slave: master ko cascade IRQ2 se batao.
            self.slave.irr |= 1 << (irq - 8);
            self.master.irr |= 1 << CASCADE_IRQ;
        }
    }

    /// Guest ne EOI diya (port 0x20 ya 0xA0).
    pub fn eoi(&mut self, port: u16) {
        match port {
            MASTER_CMD => {
                self.master.eoi();
                // Cascade: master ke EOI par slave bhi clear hota hai.
                self.slave.eoi();
            }
            SLAVE_CMD => self.slave.eoi(),
            _ => {}
        }
    }

    /// Guest ko jo vector dena hai (agar koi pending aur unmasked hai).
    pub fn take_vector(&mut self) -> Option<u8> {
        // Slave pehle: uska IRQ master ke IRQ2 par aata hai, isliye master me
        // bhi cascade line in-service mark karni padti hai.
        if let Some(v) = self.slave.ack() {
            self.master.isr |= 1 << CASCADE_IRQ;
            self.delivered += 1;
            return Some(v);
        }
        if let Some(v) = self.master.ack() {
            self.delivered += 1;
            return Some(v);
        }
        None
    }

    /// Koi interrupt pending hai (IF check caller karta hai).
    pub fn pending(&self) -> bool {
        self.master.pending().is_some() || self.slave.pending().is_some()
    }

    /// Diagnostics: master ka current IMR.
    pub fn master_imr(&self) -> u8 {
        self.master.imr
    }

    /// Diagnostics: master ke pending requests.
    pub fn master_irr(&self) -> u8 {
        self.master.irr
    }

    /// Diagnostics: master me in-service interrupts.
    pub fn master_isr(&self) -> u8 {
        self.master.isr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init(pic: &mut Pic) {
        // ICW1 (init + ICW4), ICW2 (0x20), ICW3 (cascade on IRQ2), ICW4 (8086).
        pic.write(MASTER_CMD, 0x11);
        pic.write(MASTER_DATA, 0x20);
        pic.write(MASTER_DATA, 0x04);
        pic.write(MASTER_DATA, 0x01);
        pic.write(SLAVE_CMD, 0x11);
        pic.write(SLAVE_DATA, 0x28);
        pic.write(SLAVE_DATA, 0x02);
        pic.write(SLAVE_DATA, 0x01);
    }

    #[test]
    fn init_sets_vector_base_and_unmasks() {
        let mut pic = Pic::new();
        assert_eq!(pic.master_imr(), 0xff, "reset par sab masked");
        init(&mut pic);
        assert_eq!(pic.master_imr(), 0x00);
        pic.raise(0);
        assert_eq!(pic.take_vector(), Some(0x20));
    }

    #[test]
    fn masked_irq_is_not_delivered() {
        let mut pic = Pic::new();
        init(&mut pic);
        pic.write(MASTER_DATA, 0x01); // IRQ0 mask
        pic.raise(0);
        assert!(!pic.pending());
        assert_eq!(pic.take_vector(), None);
    }

    #[test]
    fn eoi_allows_the_next_vector() {
        let mut pic = Pic::new();
        init(&mut pic);
        pic.raise(0);
        assert_eq!(pic.take_vector(), Some(0x20));
        // In-service ke dauran naya vector nahi.
        pic.raise(0);
        assert_eq!(pic.take_vector(), None);
        pic.eoi(MASTER_CMD);
        assert_eq!(pic.take_vector(), Some(0x20));
    }

    #[test]
    fn slave_irq_routes_through_cascade() {
        let mut pic = Pic::new();
        init(&mut pic);
        pic.raise(9); // slave IRQ1
        assert_eq!(pic.take_vector(), Some(0x29));
    }

    #[test]
    fn irr_read_reflects_pending() {
        let mut pic = Pic::new();
        init(&mut pic);
        pic.write(MASTER_DATA, 0xff);
        pic.raise(3);
        pic.write(MASTER_CMD, 0x0a); // OCW3: read IRR
        assert_eq!(pic.read(MASTER_CMD) & 0x08, 0x08);
    }
}
