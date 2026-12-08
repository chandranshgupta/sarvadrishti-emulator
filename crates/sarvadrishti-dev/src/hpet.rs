//! HPET (High Precision Event Timer) MMIO model (`sarvadrishti-dev` ke liye).
//!
//! `kernel-ranchu` TSC calibration ke liye `MAIN_CNT` (0xF0) aur `GCAP_ID` (0x00)
//! padhta hai, aur Timer 0 comparator (`0x100`/`0x108`) se IRQ2 (ya configured vector)
//! fire kar sakta hai. Standard base address: `0xFED0_0000` (4 KiB page).

use std::time::Instant;

pub const HPET_GPA: u64 = 0xFED0_0000;
pub const HPET_SIZE: u64 = 0x1000;

// 10 MHz clock => 100 ns period = 100_000_000 femtoseconds (0x05F5_E100)
const HPET_PERIOD_FS: u64 = 100_000_000;
const HPET_HZ: u64 = 10_000_000;

const REG_GCAP_ID: u64 = 0x000;
const REG_GEN_CONF: u64 = 0x010;
const REG_MAIN_CNT: u64 = 0x0F0;
const REG_TIM0_CONF: u64 = 0x100;
const REG_TIM0_COMP: u64 = 0x108;

#[derive(Debug, Clone)]
pub struct Hpet {
    epoch: Instant,
    gen_conf: u64,
    /// Jab ENABLE_CNF=0 ho tab counter freeze karne ke liye base offset.
    frozen_ticks: u64,
    tim0_conf: u64,
    tim0_comp: u64,
    tim0_period: u64,
    tim0_fired: bool,
}

impl Default for Hpet {
    fn default() -> Self {
        Self::new()
    }
}

impl Hpet {
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            gen_conf: 0,
            frozen_ticks: 0,
            // Timer 0: [63:32]=Tn_INT_ROUTE_CAP (IRQs 0..23), bit 4=PER_INT_CAP, bit 5=64-bit, route=IRQ2
            tim0_conf: (0x00FF_FFFFu64 << 32) | (1 << 4) | (1 << 5) | (2 << 9),
            tim0_comp: 0,
            tim0_period: 0,
            tim0_fired: false,
        }
    }

    pub fn handles(gpa: u64) -> bool {
        (HPET_GPA..HPET_GPA + HPET_SIZE).contains(&gpa)
    }

    fn current_ticks(&self, now: Instant) -> u64 {
        if (self.gen_conf & 1) == 0 {
            return self.frozen_ticks;
        }
        let elapsed = now.saturating_duration_since(self.epoch);
        let nanos = elapsed.as_nanos();
        self.frozen_ticks
            .wrapping_add(((nanos * HPET_HZ as u128) / 1_000_000_000) as u64)
    }

    /// 64-bit aligned register read; `size` (1, 2, 4 ya 8) ke hisaab se slice return karta hai.
    pub fn read(&self, gpa: u64, size: u8, now: Instant) -> u64 {
        let off = gpa.saturating_sub(HPET_GPA);
        let aligned = off & !7;
        let shift = (off & 7) * 8;

        let val64 = match aligned {
            // GCAP_ID: [63:32]=period_fs, [15]=LEG_RT_CAP, [13]=COUNT_SIZE_CAP(64-bit), [12:8]=num_timers-1, [7:0]=rev 1
            REG_GCAP_ID => (HPET_PERIOD_FS << 32) | (1 << 15) | (1 << 13) | (2 << 8) | 0x01,
            REG_GEN_CONF => self.gen_conf,
            REG_MAIN_CNT => self.current_ticks(now),
            REG_TIM0_CONF => self.tim0_conf,
            REG_TIM0_COMP => self.tim0_comp,
            _ => 0,
        };

        let mask = match size {
            1 => 0xFF,
            2 => 0xFFFF,
            4 => 0xFFFF_FFFF,
            _ => u64::MAX,
        };
        (val64 >> shift) & mask
    }

    pub fn write(&mut self, gpa: u64, size: u8, val: u64, now: Instant) {
        let off = gpa.saturating_sub(HPET_GPA);
        let merge64 = |cur: u64, v: u64| -> u64 {
            if size >= 8 {
                v
            } else if (off & 7) == 4 {
                (cur & 0x0000_0000_FFFF_FFFF) | ((v & 0xFFFF_FFFF) << 32)
            } else {
                (cur & 0xFFFF_FFFF_0000_0000) | (v & 0xFFFF_FFFF)
            }
        };
        match off & !7 {
            REG_GEN_CONF => {
                let nv = merge64(self.gen_conf, val);
                let was_enabled = (self.gen_conf & 1) != 0;
                let now_enabled = (nv & 1) != 0;
                if was_enabled && !now_enabled {
                    self.frozen_ticks = self.current_ticks(now);
                } else if !was_enabled && now_enabled {
                    self.epoch = now;
                }
                self.gen_conf = nv & 0x03;
            }
            REG_MAIN_CNT => {
                self.frozen_ticks = merge64(self.current_ticks(now), val);
                self.epoch = now;
            }
            REG_TIM0_CONF => {
                let nv = merge64(self.tim0_conf, val);
                // Bit 2: INT_ENB, Bit 3: TYPE_CNF (periodic), Bit 6: VAL_SET_CNF, Bits 13:9: INT_ROUTE
                let writable = (1 << 2) | (1 << 3) | (1 << 6) | (0x1F << 9);
                self.tim0_conf = (self.tim0_conf & !writable) | (nv & writable);
                self.tim0_fired = false;
            }
            REG_TIM0_COMP => {
                let nv = merge64(self.tim0_comp, val);
                self.tim0_comp = nv;
                if (self.tim0_conf & (1 << 6)) != 0 {
                    // VAL_SET_CNF: agle comparator write se period set hota hai
                    self.tim0_period = nv;
                    self.tim0_conf &= !(1 << 6);
                }
                self.tim0_fired = false;
            }
            _ => {}
        }
    }

    /// Agar Timer 0 enabled hai aur `MAIN_CNT >= tim0_comp` ho gaya to IRQ pin return karta hai.
    pub fn poll_irq(&mut self, now: Instant) -> Option<u8> {
        if (self.gen_conf & 1) == 0 || (self.tim0_conf & (1 << 2)) == 0 {
            return None;
        }
        let ticks = self.current_ticks(now);
        if ticks < self.tim0_comp {
            return None;
        }
        let periodic = (self.tim0_conf & (1 << 3)) != 0;
        if periodic && self.tim0_period > 0 {
            self.tim0_comp = ticks.wrapping_add(self.tim0_period);
        } else if self.tim0_fired {
            return None;
        } else {
            self.tim0_fired = true;
        }
        let irq = if (self.gen_conf & 2) != 0 {
            // LegacyReplacement route: Timer 0 -> IRQ0 (PIT) / IRQ2
            0
        } else {
            ((self.tim0_conf >> 9) & 0x1F) as u8
        };
        Some(irq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn hpet_gcap_and_monotonic_counter() {
        let mut h = Hpet::new();
        let t0 = Instant::now();
        let gcap = h.read(HPET_GPA + REG_GCAP_ID, 8, t0);
        assert_eq!(gcap >> 32, HPET_PERIOD_FS);
        assert_ne!(gcap & (1 << 15), 0); // 64-bit counter

        // Disabled state me counter freeze rehta hai
        assert_eq!(
            h.read(HPET_GPA + REG_MAIN_CNT, 8, t0 + Duration::from_millis(5)),
            0
        );

        // Enable karo aur 10 ms baad padho (~100_000 ticks @ 10 MHz)
        h.write(HPET_GPA + REG_GEN_CONF, 8, 1, t0);
        let c = h.read(HPET_GPA + REG_MAIN_CNT, 8, t0 + Duration::from_millis(10));
        assert_eq!(c, 100_000);
    }

    #[test]
    fn hpet_timer0_comparator_fires_irq() {
        let mut h = Hpet::new();
        let t0 = Instant::now();
        h.write(HPET_GPA + REG_TIM0_COMP, 8, 50_000, t0);
        h.write(HPET_GPA + REG_TIM0_CONF, 8, (1 << 2) | (2 << 9), t0); // INT_ENB, IRQ 2
        h.write(HPET_GPA + REG_GEN_CONF, 8, 1, t0);

        assert_eq!(h.poll_irq(t0 + Duration::from_millis(1)), None);
        assert_eq!(h.poll_irq(t0 + Duration::from_millis(6)), Some(2));
        // One-shot dobara fire nahi hota
        assert_eq!(h.poll_irq(t0 + Duration::from_millis(10)), None);
    }
}
