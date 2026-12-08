//! sarvadrishti-dev — legacy x86 devices jo I/O port exits se chalte hain.
//!
//! Abhi **PIT (8253/8254)** aur **PIC (8259)** hain. Yahi jodi Linux ko jiffies
//! deti hai: kernel `APIC: Switch to virtual wire mode setup with no
//! configuration` ke baad IRQ0 ko legacy PIC se leta hai, aur vector `0x20` par
//! tick aata hai.
//!
//! Injection ka tarika wahi hai jo crosvm `devices/src/irqchip/whpx.rs` use
//! karta hai: PIC userspace me rehta hai aur hum seedha vector
//! (`WHvRequestInterrupt`) bhejte hain, kyunki WHPX MSI ka address+data nahi
//! leta.

pub mod address_space;
pub mod cmos;
pub mod goldfish_pipe;
pub mod hpet;
pub mod ioapic;
pub mod pic;
pub mod pit;

use std::time::Instant;

pub use cmos::Cmos;
pub use goldfish_pipe::GoldfishPipe;
pub use hpet::Hpet;
pub use ioapic::IoApic;
pub use pic::Pic;
pub use pit::Pit;

/// PIT + PIC ka facade: ek hi jagah se tick, I/O aur vector.
#[derive(Debug, Clone, Default)]
pub struct Legacy {
    pub pit: Pit,
    pub pic: Pic,
    /// Kitne IRQ0 ticks generate hue (measured, diagnostics ke liye).
    pub irq0_ticks: u64,
    /// Port 0x61 (NMI status / port B) ke low 2 bits: timer-2 gate + speaker.
    port_b: u8,
    /// Diagnostics: port 0x61 kitni baar padha gaya, aur aakhri value.
    pub port_b_reads: u64,
    pub port_b_last: u8,
}

/// Port 0x61: bit 5 = channel 2 OUT, kernel isi ka wait karta hai.
pub const PORT_B: u16 = 0x61;

impl Legacy {
    pub fn new() -> Self {
        Legacy::default()
    }

    pub fn handles(port: u16) -> bool {
        port == PORT_B || Pit::handles(port) || Pic::handles(port)
    }

    /// I/O port read. `None` = ye port humara nahi.
    pub fn io_read(&mut self, port: u16, now: Instant) -> Option<u8> {
        if port == PORT_B {
            // bit4 = refresh (yahan constant high), bit5 = timer-2 OUT.
            let out2 = if self.pit.out2(now) { 0x20 } else { 0 };
            let v = (self.port_b & 0x03) | out2 | 0x10;
            self.port_b_reads += 1;
            self.port_b_last = v;
            return Some(v);
        }
        if Pit::handles(port) {
            Some(self.pit.read(port, now))
        } else if Pic::handles(port) {
            Some(self.pic.read(port))
        } else {
            None
        }
    }

    /// I/O port write. `false` = ye port humara nahi.
    pub fn io_write(&mut self, port: u16, value: u8, now: Instant) -> bool {
        if port == PORT_B {
            self.port_b = value & 0x03;
            return true;
        }
        if Pit::handles(port) {
            self.pit.write(port, value, now);
            true
        } else if Pic::handles(port) {
            self.pic.write(port, value);
            true
        } else {
            false
        }
    }

    /// PIT poll karo; agar tick due hai to IRQ0 raise karo.
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.pit.poll_irq0(now) {
            self.pic.raise(0);
            self.irq0_ticks += 1;
            true
        } else {
            false
        }
    }

    pub fn pending(&self) -> bool {
        self.pic.pending()
    }

    /// Vector lo (PIC me in-service mark hota hai). Inject tabhi karo jab
    /// guest ka IF set ho, warna interrupt kho jayega.
    pub fn take_vector(&mut self) -> Option<u8> {
        self.pic.take_vector()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn init_pic(dev: &mut Legacy) {
        dev.io_write(pic::MASTER_CMD, 0x11, Instant::now());
        dev.io_write(pic::MASTER_DATA, 0x20, Instant::now());
        dev.io_write(pic::MASTER_DATA, 0x04, Instant::now());
        dev.io_write(pic::MASTER_DATA, 0x01, Instant::now());
        dev.io_write(pic::SLAVE_CMD, 0x11, Instant::now());
        dev.io_write(pic::SLAVE_DATA, 0x28, Instant::now());
        dev.io_write(pic::SLAVE_DATA, 0x02, Instant::now());
        dev.io_write(pic::SLAVE_DATA, 0x01, Instant::now());
    }

    fn program_pit(dev: &mut Legacy, reload: u16, now: Instant) {
        dev.io_write(0x43, 0x34, now);
        dev.io_write(0x40, (reload & 0xff) as u8, now);
        dev.io_write(0x40, (reload >> 8) as u8, now);
    }

    #[test]
    fn tick_becomes_a_vector() {
        let t0 = Instant::now();
        let mut dev = Legacy::new();
        init_pic(&mut dev);
        program_pit(&mut dev, 11932, t0);

        assert!(!dev.tick(t0), "period se pehle tick nahi");
        assert!(!dev.pending());

        assert!(dev.tick(t0 + Duration::from_millis(11)));
        assert_eq!(dev.irq0_ticks, 1);
        assert!(dev.pending());
        assert_eq!(dev.take_vector(), Some(0x20));
        assert!(!dev.pending(), "ack ke baad pending khatam");
    }

    #[test]
    fn eoi_through_io_port_frees_the_pic() {
        let t0 = Instant::now();
        let mut dev = Legacy::new();
        init_pic(&mut dev);
        program_pit(&mut dev, 11932, t0);
        dev.tick(t0 + Duration::from_millis(11));
        assert_eq!(dev.take_vector(), Some(0x20));

        dev.tick(t0 + Duration::from_millis(22));
        assert!(!dev.pending(), "in-service ke dauran naya vector nahi");

        // Guest EOI port 0x20 par likhta hai.
        dev.io_write(pic::MASTER_CMD, 0x20, t0);
        assert!(dev.pending());
        assert_eq!(dev.take_vector(), Some(0x20));
    }

    #[test]
    fn port_b_reports_timer2_out_after_the_one_shot() {
        let t0 = Instant::now();
        let mut dev = Legacy::new();
        // Channel 2, mode 0 (interrupt on terminal count), 1193 ticks ≈ 1 ms.
        dev.io_write(0x43, 0xb0, t0);
        dev.io_write(0x42, (1193 & 0xff) as u8, t0);
        dev.io_write(0x42, (1193 >> 8) as u8, t0);

        let early = dev.io_read(PORT_B, t0).unwrap();
        assert_eq!(early & 0x20, 0, "OUT2 low while counting");

        let late = dev.io_read(PORT_B, t0 + Duration::from_millis(5)).unwrap();
        assert_eq!(late & 0x20, 0x20, "OUT2 high after terminal count");
    }

    #[test]
    fn unrelated_ports_are_not_claimed() {
        let mut dev = Legacy::new();
        assert!(!Legacy::handles(0x3f8));
        assert_eq!(dev.io_read(0x3f8, Instant::now()), None);
        assert!(!dev.io_write(0x3f8, 0, Instant::now()));
    }
}
